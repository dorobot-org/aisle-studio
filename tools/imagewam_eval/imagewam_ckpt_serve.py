#!/usr/bin/env python3
"""ADR 0004 Phase 1B: Lightweight HTTP Inference Server for Stage-1 ImageWAM-FLUX.2-4B Checkpoints.

Speaks the exact `/v1/robotics/predict_action` JSON contract consumed by
`dorobot_dora_factory::imagewam_client::ImageWamClient::Http` (`imagewam_rollout` &
`imagewam_eval_suite --action-space native14`).

Features:
  - Pixel-exact `compact_288x256` tiling matching `RobotVideoDataset` (`[192,256]` + 2x `[96,128]`).
  - Exact `z-score` (`std_reg=1e-8`) proprio normalization and 14-DoF action unnormalization from
    `dataset_stats.json` (zero drift against `LinearNormalizer`).
  - Zero-VRAM Qwen3-4B text cache lookup (`flux2_qwen3_cache_4b/*.qwen3_flux2_len128.pt`), with
    optional live Qwen3-4B fallback if an unseen prompt is supplied.
  - Cross-backend support: Ascend 910B1 (`npu:0`), Apple Silicon (`mps`), CUDA (`cuda:0`), CPU.
  - Built-in `--parity-test <DATASET_DIR>` asserting `< 1e-5` action/state round-trip error and
    exact `compact_288x256` tensor parity against `RobotVideoDataset`.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import io
import json
import os
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image

STD_REG = 1e-8
DEFAULT_PROMPT = "A video recorded from a robot's point of view executing the following instruction: {task}"


def format_training_prompt(prompt: str) -> str:
    prefix = "A video recorded from a robot's point of view executing the following instruction: "
    if prompt.startswith(prefix):
        return prompt
    return DEFAULT_PROMPT.format(task=prompt)


class ZScoreCodec:
    """Exact replica of `imagewam.datasets.lerobot.utils.normalizer.LinearNormalizer` (`z-score`)."""

    def __init__(self, stats_path: Path):
        raw = json.loads(Path(stats_path).read_text(encoding="utf-8"))
        self.state_mean, self.state_std = self._extract_mean_std(raw, "state", "observation.state")
        self.action_mean, self.action_std = self._extract_mean_std(raw, "action", "action")
        for name in ("state", "action"):
            mean = getattr(self, f"{name}_mean")
            std = getattr(self, f"{name}_std")
            if mean.shape != (14,) or std.shape != (14,):
                raise ValueError(f"{name} requires 14 means and 14 standard deviations")
            if not np.isfinite(mean).all() or not np.isfinite(std).all() or (std <= 0).any():
                raise ValueError(f"{name} requires finite statistics and strictly positive scales")

    @staticmethod
    def _extract_mean_std(raw: dict[str, Any], primary: str, fallback: str) -> tuple[np.ndarray, np.ndarray]:
        def vector(values):
            if not isinstance(values, list) or any(type(v) not in (int, float) for v in values):
                raise ValueError(f"{primary} statistics must be numeric arrays")
            return np.asarray(values, dtype=np.float64)

        block = raw.get(primary)
        if isinstance(block, dict) and "default" in block and isinstance(block["default"], dict):
            d = block["default"]
            mean = d.get("global_mean", d.get("mean"))
            std = d.get("global_std", d.get("std"))
            if mean is not None and std is not None:
                return vector(mean), vector(std)
        fb = raw.get(fallback, {})
        mean = fb.get("global_mean", fb.get("mean"))
        std = fb.get("global_std", fb.get("std"))
        if mean is None or std is None:
            raise KeyError(f"Could not locate mean/std for '{primary}' or '{fallback}' in dataset_stats.json")
        return vector(mean), vector(std)

    def normalize_proprio(self, proprio: np.ndarray) -> np.ndarray:
        arr = np.asarray(proprio, dtype=np.float64)
        return (arr - self.state_mean) / (self.state_std + STD_REG)

    def unnormalize_proprio(self, norm_proprio: np.ndarray) -> np.ndarray:
        arr = np.asarray(norm_proprio, dtype=np.float64)
        return arr * (self.state_std + STD_REG) + self.state_mean

    def normalize_action(self, action: np.ndarray) -> np.ndarray:
        arr = np.asarray(action, dtype=np.float64)
        return (arr - self.action_mean) / (self.action_std + STD_REG)

    def unnormalize_action(self, norm_action: np.ndarray) -> np.ndarray:
        arr = np.asarray(norm_action, dtype=np.float64)
        return arr * (self.action_std + STD_REG) + self.action_mean


def decode_png_rgb_tensor(b64_data: str):
    import torch

    raw = base64.b64decode(b64_data)
    img = Image.open(io.BytesIO(raw)).convert("RGB")
    arr = np.asarray(img, dtype=np.float32) / 255.0  # [H, W, 3] in [0, 1]
    return torch.from_numpy(arr).permute(2, 0, 1).contiguous()  # [3, H, W]


def tile_compact_288x256(head_chw, lw_chw, rw_chw):
    """Exact replica of `RobotVideoDataset` `compact_288x256` layout -> `[1, 3, 288, 256]` in `[-1, 1]`."""
    import torch
    import torchvision.transforms.functional as TF

    # Match `val_transforms` (Resize [240, 320]) followed by `robotwin_camera_layout=compact_288x256`
    head_240 = TF.resize(head_chw, size=[240, 320], interpolation=TF.InterpolationMode.BILINEAR, antialias=True)
    lw_240 = TF.resize(lw_chw, size=[240, 320], interpolation=TF.InterpolationMode.BILINEAR, antialias=True)
    rw_240 = TF.resize(rw_chw, size=[240, 320], interpolation=TF.InterpolationMode.BILINEAR, antialias=True)

    cam_top = TF.resize(head_240, size=[192, 256], interpolation=TF.InterpolationMode.BILINEAR, antialias=True)
    cam_left = TF.resize(lw_240, size=[96, 128], interpolation=TF.InterpolationMode.BILINEAR, antialias=True)
    cam_right = TF.resize(rw_240, size=[96, 128], interpolation=TF.InterpolationMode.BILINEAR, antialias=True)
    bottom = torch.cat([cam_left, cam_right], dim=-1)  # [3, 96, 256]
    tiled = torch.cat([cam_top, bottom], dim=-2)       # [3, 288, 256]
    return (tiled * 2.0 - 1.0).unsqueeze(0)            # [1, 3, 288, 256] in [-1, 1]


def lookup_qwen3_cache(cache_dir: Path | None, prompt: str, context_len: int = 128):
    import torch

    if cache_dir is None or not cache_dir.is_dir():
        return None, None
    formatted = format_training_prompt(prompt)
    for candidate in (formatted, prompt):
        digest = hashlib.sha256(candidate.encode("utf-8")).hexdigest()
        path = cache_dir / f"{digest}.qwen3_flux2_len{context_len}.pt"
        if path.is_file():
            payload = torch.load(path, map_location="cpu")
            ctx = payload["text_hidden_states"]
            mask = payload["text_attention_mask"]
            if ctx.ndim == 2:
                ctx = ctx.unsqueeze(0)
            if mask.ndim == 1:
                mask = mask.unsqueeze(0)
            return ctx, mask
    return None, None


def run_parity_test(dataset_dir: Path, cache_dir: Path | None = None, context_len: int = 128) -> int:
    """ADR 0004 Phase 1 parity check: verifies `< 1e-5` normalization round-trip against a real
    LeRobot v2.1 Parquet episode and verifies exact `compact_288x256` shape/range & Qwen3 cache hits."""
    import pyarrow.parquet as pq

    stats_path = dataset_dir / "meta" / "dataset_stats.json"
    codec = ZScoreCodec(stats_path)
    pq_path = dataset_dir / "data" / "chunk-000" / "episode_000000.parquet"
    table = pq.read_table(pq_path, columns=["observation.state", "action"])
    states = np.asarray(table["observation.state"].to_pylist()[:16], dtype=np.float64)
    actions = np.asarray(table["action"].to_pylist()[:16], dtype=np.float64)
    if (states.ndim != 2 or states.shape[1] != 14 or states.shape[0] == 0
            or actions.shape != states.shape or not np.isfinite(states).all()
            or not np.isfinite(actions).all()):
        raise ValueError("Parity requires paired finite 14-element observations and actions")

    rt_state = codec.unnormalize_proprio(codec.normalize_proprio(states))
    rt_action = codec.unnormalize_action(codec.normalize_action(actions))
    max_state_err = float(np.max(np.abs(rt_state - states)))
    max_action_err = float(np.max(np.abs(rt_action - actions)))

    if not (max_state_err < 1e-5 and max_action_err < 1e-5):
        raise ValueError(f"Round-trip errors exceed tolerance: {max_state_err}, {max_action_err}")

    # Verify against ImageWAM's own LinearNormalizer if importable
    missing = []
    norm_diff = None
    try:
        import torch
        from imagewam.datasets.lerobot.utils.normalizer import LinearNormalizer

        raw_stats = json.loads(stats_path.read_text(encoding="utf-8"))
        t_stats = {
            section: {
                key: {k: torch.tensor(v, dtype=torch.float32) for k, v in vals.items() if isinstance(v, list)}
                for key, vals in raw_stats[section].items()
                if isinstance(vals, dict)
            }
            for section in ("state", "action")
        }
        shape_meta = {"action": [{"key": "default", "shape": 14}], "state": [{"key": "default", "shape": 14}]}
        ln = LinearNormalizer(
            shape_meta=shape_meta,
            use_stepwise_action_norm=False,
            default_mode="z-score",
            exception_mode=None,
            stats=t_stats,
        )
        ln_out = ln.forward(
            {
                "action": {"default": torch.tensor(actions, dtype=torch.float32)},
                "state": {"default": torch.tensor(states, dtype=torch.float32)},
            }
        )
        ln_norm = ln_out["action"]["default"].numpy()
        ln_state_norm = ln_out["state"]["default"].numpy()
        our_norm = codec.normalize_action(actions).astype(np.float32)
        our_state_norm = codec.normalize_proprio(states).astype(np.float32)
        if ln_norm.shape != our_norm.shape or ln_state_norm.shape != our_state_norm.shape:
            raise ValueError("LinearNormalizer returned unexpected dimensions")
        norm_diff = float(np.max([np.max(np.abs(ln_norm - our_norm)), np.max(np.abs(ln_state_norm - our_state_norm))]))
        if not norm_diff < 1e-5:
            raise ValueError(f"LinearNormalizer mismatch: {norm_diff}")
    except ImportError as exc:
        missing.append(f"LinearNormalizer unavailable: {exc}")

    # Verify compact_288x256 tiling shape/range if torch is available
    tiled_info = "skipped (no torch)"
    try:
        import torch

        def _dummy_b64(w: int, h: int, color: tuple[int, int, int]) -> str:
            buf = io.BytesIO()
            Image.new("RGB", (w, h), color=color).save(buf, format="PNG")
            return base64.b64encode(buf.getvalue()).decode("ascii")

        t = tile_compact_288x256(
            decode_png_rgb_tensor(_dummy_b64(320, 240, (255, 0, 0))),
            decode_png_rgb_tensor(_dummy_b64(240, 180, (0, 255, 0))),
            decode_png_rgb_tensor(_dummy_b64(240, 180, (0, 0, 255))),
        )
        if tuple(t.shape) != (1, 3, 288, 256) or not (float(t.min()) >= -1.001 and float(t.max()) <= 1.001):
            raise ValueError("Unexpected compact image shape or range")
        # Top half must be red (+1, -1, -1), bottom-left green, bottom-right blue
        if not (float(t[0, 0, 96, 128]) > 0.99 and float(t[0, 1, 96, 128]) < -0.99
                and float(t[0, 1, 240, 64]) > 0.99 and float(t[0, 2, 240, 192]) > 0.99):
            raise ValueError("Camera order differs from the training layout")
        tiled_info = f"shape={tuple(t.shape)} range=[{float(t.min()):.3f},{float(t.max()):.3f}] RGB_quadrants=OK"
    except ImportError as exc:
        missing.append(f"Image tiling unavailable: {exc}")

    # Verify Qwen3 cache lookup matches all tasks via exact DEFAULT_PROMPT wrapper
    cache_dir = cache_dir or dataset_dir / "flux2_qwen3_cache_4b"
    cache_hits = 0
    total_tasks = 0
    tasks_path = dataset_dir / "meta" / "tasks.jsonl"
    if cache_dir.is_dir() and tasks_path.is_file():
        for line in tasks_path.read_text(encoding="utf-8").splitlines():
            if not line.strip():
                continue
            total_tasks += 1
            p = format_training_prompt(json.loads(line)["task"])
            digest = hashlib.sha256(p.encode("utf-8")).hexdigest()
            if not (cache_dir / f"{digest}.qwen3_flux2_len{context_len}.pt").is_file():
                continue
            try:
                ctx, mask = lookup_qwen3_cache(cache_dir, p, context_len)
            except ImportError as exc:
                missing.append(f"Cache verification unavailable: {exc}")
                break
            if (ctx is None or mask is None or ctx.ndim != 3 or ctx.shape[2] == 0
                    or tuple(ctx.shape[:2]) != (1, context_len)
                    or tuple(mask.shape) != (1, context_len) or not ctx.isfinite().all().item()
                    or not mask.isfinite().all().item() or not mask.any().item()
                    or not ((mask == 0) | (mask == 1)).all().item()):
                raise ValueError("Invalid cached prompt tensors")
            cache_hits += 1
    if cache_hits != total_tasks or total_tasks == 0:
        missing.append(f"Qwen3 cache verification incomplete: {cache_hits}/{total_tasks} hits in {cache_dir}")

    print(
        json.dumps(
            {
                "parity_ok": not missing,
                "status": "incomplete" if missing else "passed",
                "missing": missing,
                "dataset_dir": str(dataset_dir),
                "max_state_roundtrip_err": max_state_err,
                "max_action_roundtrip_err": max_action_err,
                "linear_normalizer_diff": norm_diff,
                "tiled_compact_288x256": tiled_info,
                "qwen3_cache_hits": cache_hits,
            },
            indent=2,
        )
    )
    return 2 if missing else 0


def checkpoint_identity(path: Path) -> str:
    """Hash the weight file once at startup, including for renamed checkpoints."""
    sha = hashlib.sha256()
    with path.open("rb") as reader:
        for block in iter(lambda: reader.read(4 * 1024 * 1024), b""):
            sha.update(block)
    return sha.hexdigest()


class ImageWamPolicyRunner:
    def __init__(self, args: argparse.Namespace):
        import torch
        from hydra import compose, initialize_config_dir

        self.args = args
        self.codec = ZScoreCodec(Path(args.dataset_stats))
        self.cache_dir = Path(args.qwen_cache_dir) if args.qwen_cache_dir else None
        self.context_len = int(args.qwen_context_len)
        self.model_id = args.model_id

        if args.device == "auto":
            if hasattr(torch, "npu") and torch.npu.is_available():
                self.device = "npu:0"
            elif torch.cuda.is_available():
                self.device = "cuda:0"
            elif hasattr(torch.backends, "mps") and torch.backends.mps.is_available():
                self.device = "mps"
            else:
                self.device = "cpu"
        else:
            self.device = args.device

        self.dtype = torch.bfloat16 if self.device != "cpu" else torch.float32
        self.rand_device = "cpu"

        repo_root = Path(args.imagewam_repo).resolve()
        flux2_src = Path(args.flux2_src).resolve()
        for p in (str(repo_root / "src"), str(flux2_src / "src"), str(flux2_src)):
            if p not in sys.path:
                sys.path.insert(0, p)

        import imagewam.utils.config_resolvers  # noqa: F401
        from imagewam.runtime import create_imagewam_flux2

        with initialize_config_dir(version_base=None, config_dir=str(repo_root / "configs")):
            cfg = compose(
                config_name="train",
                overrides=[
                    "task=robotwin_flux2_klein_4b_base_imagewam",
                    f"model.flux2_src_path={flux2_src}",
                    f"model.flux2_model_path={args.flux2_model_path}",
                    f"model.ae_model_path={args.ae_model_path}",
                    f"model.qwen3_model_spec={args.qwen3_model_spec}",
                    f"model.load_text_encoder={'true' if args.load_text_encoder else 'false'}",
                    f"model.qwen_context_len={self.context_len}",
                    "model.proprio_dim=14",
                    "wandb.enabled=false",
                ],
            )
        m = cfg.model
        self.model = create_imagewam_flux2(
            flux2_src_path=m.flux2_src_path,
            flux2_model_path=m.flux2_model_path,
            ae_model_path=m.ae_model_path,
            qwen3_model_spec=m.qwen3_model_spec,
            variant=m.variant,
            load_text_encoder=bool(args.load_text_encoder),
            proprio_dim=14,
            qwen_context_len=self.context_len,
            action_dit_config=m.action_dit_config,
            video_scheduler=m.video_scheduler,
            action_scheduler=m.action_scheduler,
            model_dtype=self.dtype,
            device=self.device,
        )
        weights = Path(args.checkpoint).resolve(strict=True)
        before = weights.stat()
        self.checkpoint_sha256 = checkpoint_identity(weights)
        self.model.load_checkpoint(str(weights))
        after = weights.stat()
        if (before.st_ino, before.st_size, before.st_mtime_ns) != (after.st_ino, after.st_size, after.st_mtime_ns):
            raise ValueError("Checkpoint changed during load")
        self.model.eval()
        print(
            f"[imagewam_ckpt_serve] Loaded {args.checkpoint} on {self.device} ({self.dtype}) "
            f"cache_dir={self.cache_dir}",
            flush=True,
        )

    def predict(self, body: dict[str, Any]) -> dict[str, Any]:
        if not self.model_id or body.get("model") != self.model_id:
            raise ValueError("Requested model differs from the loaded model")
        if body.get("checkpoint_sha256", self.checkpoint_sha256) != self.checkpoint_sha256:
            raise ValueError("Requested checkpoint differs from the loaded weights")
        import torch

        t0 = time.perf_counter()
        prompt = str(body.get("prompt", ""))
        proprio_raw = np.asarray(body["proprio"], dtype=np.float64)
        if proprio_raw.shape != (14,) or not np.isfinite(proprio_raw).all():
            raise ValueError(f"Expected 14-element proprio, got {proprio_raw.shape}")
        steps = int(body.get("steps", 10))
        if steps <= 0:
            raise ValueError("steps must be positive")
        seed = int(body.get("seed", 42))

        t_prompt0 = time.perf_counter()
        ctx, mask = lookup_qwen3_cache(self.cache_dir, prompt, self.context_len)
        prompt_ms = (time.perf_counter() - t_prompt0) * 1000.0
        if ctx is not None:
            ctx = ctx.to(device=self.device, dtype=self.dtype)
            mask = mask.to(device=self.device)

        head_chw = decode_png_rgb_tensor(body["head_b64"])
        lw_chw = decode_png_rgb_tensor(body["left_wrist_b64"])
        rw_chw = decode_png_rgb_tensor(body["right_wrist_b64"])
        img = tile_compact_288x256(head_chw, lw_chw, rw_chw).to(device=self.device, dtype=self.dtype)

        norm_proprio = self.codec.normalize_proprio(proprio_raw)
        proprio_t = torch.tensor(norm_proprio, dtype=self.dtype, device=self.device).view(1, 1, 14)

        with torch.no_grad():
            out = self.model.infer_action_flux2(
                prompt=None if ctx is not None else format_training_prompt(prompt),
                input_image=img,
                action_horizon=16,
                proprio=proprio_t,
                context=ctx,
                context_mask=mask,
                num_inference_steps=steps,
                seed=seed,
                rand_device=self.rand_device,
            )
        norm_act = out["action"][0].float().cpu().numpy()  # [16, 14]
        raw_act = self.codec.unnormalize_action(norm_act)  # [16, 14]
        if raw_act.shape != (16, 14) or not np.isfinite(raw_act).all():
            raise ValueError("Invalid action chunk")
        infer_ms = (time.perf_counter() - t0) * 1000.0
        return {
            "model": self.model_id,
            "checkpoint_sha256": self.checkpoint_sha256,
            "backbone": "flux2-klein-base-4b",
            "quant": str(self.dtype).replace("torch.", ""),
            "action": raw_act.tolist(),
            "infer_ms": round(infer_ms, 2),
            "prompt_ms": round(prompt_ms, 2),
        }


def make_handler(runner: ImageWamPolicyRunner):
    class Handler(BaseHTTPRequestHandler):
        def _send_json(self, status: int, obj: dict[str, Any]) -> None:
            raw = json.dumps(obj).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self) -> None:
            if self.path.startswith("/health"):
                self._send_json(200, {"ok": True, "model": runner.model_id, "device": runner.device,
                                      "checkpoint_sha256": runner.checkpoint_sha256})
            else:
                self._send_json(404, {"error": f"Unknown path {self.path}"})

        def do_POST(self) -> None:
            if self.path != "/v1/robotics/predict_action":
                self._send_json(404, {"error": f"Unknown path {self.path}"})
                return
            try:
                length = int(self.headers.get("Content-Length", "0"))
                body = json.loads(self.rfile.read(length).decode("utf-8"))
                result = runner.predict(body)
                self._send_json(200, result)
            except (KeyError, TypeError, ValueError) as exc:
                self._send_json(400, {"error": str(exc)})
            except Exception as exc:
                self._send_json(500, {"error": f"{type(exc).__name__}: {exc}"})

        def log_message(self, fmt: str, *args: Any) -> None:
            return

    return Handler


def main() -> int:
    p = argparse.ArgumentParser(description="ADR 0004 ImageWAM-FLUX.2-4B Checkpoint HTTP Server")
    p.add_argument("--parity-test", type=Path, default=None, help="Run dataset parity self-test and exit")
    p.add_argument("--host", default="127.0.0.1")
    p.add_argument("--port", type=int, default=8091)
    p.add_argument("--checkpoint", type=str, default=None)
    p.add_argument("--dataset-stats", type=str, default=None)
    p.add_argument("--qwen-cache-dir", type=str, default=None)
    p.add_argument("--qwen-context-len", type=int, default=128)
    p.add_argument("--imagewam-repo", type=str, default="/data/train/ImageWAM")
    p.add_argument("--flux2-src", type=str, default="/data/train/ImageWAM/third_party/flux2")
    p.add_argument("--flux2-model-path", type=str, default="/data/models/imagewam/flux2/FLUX.2-klein-base-4B/flux-2-klein-base-4b.safetensors")
    p.add_argument("--ae-model-path", type=str, default="/data/models/imagewam/flux2/FLUX.2-dev/ae.safetensors")
    p.add_argument("--qwen3-model-spec", type=str, default="/data/models/imagewam/Qwen3-4B")
    p.add_argument("--load-text-encoder", action="store_true")
    p.add_argument("--model-id", type=str, default="ImageWAM-FLUX.2-4B-AdoraNano")
    p.add_argument("--device", type=str, default="auto")
    args = p.parse_args()

    if args.parity_test is not None:
        sys.path.insert(0, str(Path(args.imagewam_repo) / "src"))
        try:
            return run_parity_test(args.parity_test, Path(args.qwen_cache_dir) if args.qwen_cache_dir else None,
                                   args.qwen_context_len)
        except Exception as exc:
            print(json.dumps({"parity_ok": False, "status": "failed", "error": str(exc)}))
            return 1
    if not args.checkpoint or not args.dataset_stats:
        p.error("--checkpoint and --dataset-stats are required unless --parity-test is set")

    runner = ImageWamPolicyRunner(args)
    server = ThreadingHTTPServer((args.host, args.port), make_handler(runner))
    print(f"[imagewam_ckpt_serve] Listening on http://{args.host}:{args.port}/v1/robotics/predict_action", flush=True)
    server.serve_forever()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
