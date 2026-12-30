"""Local contract tests. These never load model weights or contact a remote server."""
import contextlib
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import numpy as np

import imagewam_ckpt_serve as serve


class CheckpointTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.path = self.root / "meta/dataset_stats.json"
        self.path.parent.mkdir()
        self.stats = {
            key: {"default": {"global_mean": [0.0] * 14, "global_std": [0.25] * 14}}
            for key in ("state", "action")
        }
        self.path.write_text(json.dumps(self.stats))

    def test_valid_normalization(self):
        codec = serve.ZScoreCodec(self.path)
        row = np.arange(14, dtype=np.float64)
        np.testing.assert_allclose(codec.normalize_action(row), row / (0.25 + serve.STD_REG))
        np.testing.assert_allclose(codec.unnormalize_proprio(codec.normalize_proprio(row)), row)

    def test_invalid_stats_cannot_broadcast(self):
        for field in ("state", "action"):
            for key, value in [
                ("global_std", [-1]), ("global_std", 0.1), ("global_std", [1.0] * 13),
                ("global_std", [-0.1] * 14), ("global_std", [0.0] * 14),
                ("global_std", [float("nan")] * 14), ("global_mean", [float("inf")] * 14),
                ("global_std", [True] * 14), ("global_mean", ["0"] * 14),
            ]:
                with self.subTest(field=field, key=key, value=value):
                    raw = json.loads(json.dumps(self.stats))
                    raw[field]["default"][key] = value
                    self.path.write_text(json.dumps(raw))
                    with self.assertRaises(ValueError):
                        serve.ZScoreCodec(self.path)

    def test_partial_check_cannot_claim_parity(self):
        import pyarrow as pa
        import pyarrow.parquet as pq

        episode = self.root / "data/chunk-000/episode_000000.parquet"
        episode.parent.mkdir(parents=True)
        table = pa.table({k: [[0.0] * 14] for k in ("observation.state", "action")})
        pq.write_table(table, episode)
        out = io.StringIO()
        with patch.dict("sys.modules", {"torch": None}), contextlib.redirect_stdout(out):
            self.assertNotEqual(serve.run_parity_test(self.root), 0)
        result = json.loads(out.getvalue())
        self.assertFalse(result["parity_ok"])
        self.assertEqual(result["status"], "incomplete")
        self.assertEqual(len(result["missing"]), 3)

    @unittest.skipUnless(
        importlib.util.find_spec("torch") and importlib.util.find_spec("torchvision"),
        "Complete parity fixtures require CPU torch and torchvision",
    )
    def test_matching_reference_requires_both_channels_and_real_cache_tensors(self):
        import pyarrow as pa
        import pyarrow.parquet as pq
        import torch

        episode = self.root / "data/chunk-000/episode_000000.parquet"
        episode.parent.mkdir(parents=True)
        pq.write_table(pa.table({
            "observation.state": [[0.25] * 14],
            "action": [[-0.5] * 14],
        }), episode)
        task = "move a cube"
        (self.root / "meta/tasks.jsonl").write_text(json.dumps({"task": task}))
        cache = self.root / "flux2_qwen3_cache_4b"
        cache.mkdir()
        key = hashlib.sha256(serve.format_training_prompt(task).encode()).hexdigest()
        path = cache / f"{key}.qwen3_flux2_len128.pt"

        class Reference:
            # Fixed answers for the two observations, independent of ZScoreCodec.
            state = 1.0

            def __init__(self, **kwargs):
                pass

            def forward(self, sample):
                return {
                    "state": {"default": torch.full_like(sample["state"]["default"], self.state)},
                    "action": {"default": torch.full_like(sample["action"]["default"], -2.0)},
                }

        def run():
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                code = serve.run_parity_test(self.root)
            return code, json.loads(out.getvalue())

        module = "imagewam.datasets.lerobot.utils.normalizer"
        with patch.dict("sys.modules", {module: SimpleNamespace(LinearNormalizer=Reference)}):
            code, result = run()
            self.assertEqual((code, result["status"]), (2, "incomplete"))
            self.assertFalse(result["parity_ok"])
            payload = {"text_hidden_states": torch.ones(128, 4), "text_attention_mask": torch.ones(128)}
            torch.save(payload, path)
            code, result = run()
            self.assertEqual((code, result["status"]), (0, "passed"))
            self.assertTrue(result["parity_ok"])
            self.assertEqual(result["qwen3_cache_hits"], 1)
            self.assertLess(result["linear_normalizer_diff"], 1e-5)
            self.assertIn("RGB_quadrants=OK", result["tiled_compact_288x256"])
            with patch.object(Reference, "state", 0.0), self.assertRaisesRegex(ValueError, "mismatch"):
                run()
            torch.save(dict(payload, text_hidden_states=torch.empty(128, 0)), path)
            with self.assertRaisesRegex(ValueError, "Invalid cached prompt"):
                run()

    def test_checkpoint_identity_and_request_mismatch(self):
        runner = serve.ImageWamPolicyRunner.__new__(serve.ImageWamPolicyRunner)
        runner.model_id = "same-label"
        weights = self.root / "checkpoint.pt"
        weights.write_bytes(b"checkpoint A")
        runner.checkpoint_sha256 = serve.checkpoint_identity(weights)
        weights.write_bytes(b"checkpoint B")
        updated = serve.checkpoint_identity(weights)
        self.assertNotEqual(runner.checkpoint_sha256, updated)
        for request in ({}, {"model": "other"}, {"model": runner.model_id, "checkpoint_sha256": updated}):
            with self.assertRaises(ValueError):
                runner.predict(request)


if __name__ == "__main__":
    unittest.main()
