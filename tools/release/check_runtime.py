#!/usr/bin/env python3
"""Check a relocated AISLE Studio runtime without opening the desktop or using a device."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import socket
import struct
import subprocess
import tempfile
import time
import urllib.request


STUDIO_HELPERS = ("nano_sim_server", "dora_skill_factory", "nano_dora_node",
                  "imagewam_rollout", "imagewam_eval_suite")
PUBLIC_PANELS = ("dev_30", "ood_18")


def check_panels(studio):
    panels = studio / "eval_panels"
    locks = json.loads((panels / "panel_lock_receipt.json").read_bytes())["panels"]
    for name, count in zip(PUBLIC_PANELS, (30, 18)):
        raw = (panels / (name + ".json")).read_bytes()
        panel = json.loads(raw)
        if (hashlib.sha256(raw).hexdigest() != locks[name]["file_sha256"]
                or panel["panel_id"] != name or panel["sealed"]
                or len(panel["entries"]) != count):
            raise ValueError(f"Invalid packaged evaluation panel {name}")
        print(f"Verified {count} locked public trials in {name}")
    if (panels / "holdout_60_sealed.json").exists():
        raise ValueError("The sealed evaluation panel cannot ship with Studio")


def check_helpers(resources):
    tools = resources / "runtime/bin"
    for name in ("dora", *STUDIO_HELPERS, "ffmpeg", "ffprobe"):
        helper = tools / name
        if not helper.is_file() or not os.access(helper, os.X_OK):
            raise FileNotFoundError(f"Missing executable helper {helper}")
    with tempfile.TemporaryDirectory() as work:
        for name in ("imagewam_rollout", "imagewam_eval_suite"):
            help_text = subprocess.run(
                [tools / name, "--help"], cwd=work, text=True, stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT, timeout=20, check=True,
            ).stdout
            required = ["--checkpoint-sha256", "--exec-horizon"]
            if name == "imagewam_eval_suite":
                required.extend(["--finalize", "--eligibility-verdict"])
            if any(option not in help_text for option in required):
                raise RuntimeError(f"Outdated evaluation helper {name}")
            print(f"Verified {name} startup and evaluation options")


def check_mujoco(resources):
    studio = resources / "studio"
    python = resources / "runtime/python/bin/python3"
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        address = f"127.0.0.1:{sock.getsockname()[1]}"
    client = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def request(path, body=None):
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(
            "http://" + address + path, data=data, headers={"Content-Type": "application/json"}
        )
        with client.open(req, timeout=10) as response:
            return json.load(response)

    with tempfile.TemporaryDirectory() as work:
        server = subprocess.Popen(
            [
                python, "-I", "-B", studio / "tools/mujoco_sim_server/mujoco_sim_server.py",
                "--bind", address,
                "--urdf", studio / "data/adora_nano/adora_nano.urdf",
                "--scene", studio / "tools/dora_skill_factory/scenarios/tidybot_10_bimanual_tshirt_fold.json",
            ],
            cwd=work,
        )
        try:
            deadline = time.monotonic() + 45
            while True:
                if server.poll() is not None:
                    raise RuntimeError("The packaged MuJoCo server exited during startup")
                try:
                    request("/health")
                    break
                except OSError:
                    if time.monotonic() > deadline:
                        raise
                    time.sleep(0.2)
            request("/reset", {})
            tick = request("/debug/eval")["tick"]
            for camera, width, height in [
                ("observer", 800, 450), ("head", 640, 480), ("head", 1280, 800),
                ("left_wrist", 640, 400), ("right_wrist", 64, 64), ("head", 320, 200),
                ("observer", 640, 400), ("topdown", 1280, 800),
            ]:
                url = f"http://{address}/camera/{camera}.png?w={width}&h={height}"
                with client.open(url, timeout=30) as response:
                    image = response.read()
                if (not image.startswith(b"\x89PNG\r\n\x1a\n") or len(image) < 24
                        or struct.unpack(">II", image[16:24]) != (width, height)):
                    raise RuntimeError(f"Unexpected {camera} image at {width}x{height}")
                print(f"MuJoCo camera {camera} returned {width}x{height}")
            for step in range(2):
                if step:
                    request("/act/step", {"steps": 1})
                judge = request("/debug/judge", {})
                if judge["tick"] != tick + step or len(judge["checks"]) != 8:
                    raise RuntimeError("Unexpected folding judge clock or check count")
                print(f"MuJoCo judge returned 8 checks at tick {judge['tick']}")
            # Stop both on and between recording boundaries.
            for steps in (10, 9):
                start = request("/debug/eval")["tick"]
                request("/record/start", {"fps": 10, "stride": 10})
                request("/act/step", {"steps": steps})
                dest = Path(work) / f"replay-{steps}"
                stopped = request("/record/stop", {"out_dir": str(dest)})
                frames = json.loads((dest / "gpu_frames.json").read_bytes())["frames"]
                samples = json.loads((dest / "recording.json").read_bytes())["samples"]
                if (not stopped["ok"] or [f["tick"] for f in frames] != [start, start + steps]
                        or [f["step"] for f in frames] != [s["step"] for s in samples]
                        or not all(f["link_poses"] for f in frames)):
                    raise RuntimeError(f"Invalid packaged replay with {steps} steps")
                print(f"MuJoCo replay retained one final sample after {steps} steps")
        finally:
            if server.poll() is None:
                server.terminate()
                try:
                    server.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    server.kill()
                    server.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", type=Path, help="Path to AISLE Studio.app")
    args = parser.parse_args()
    resources = args.app.resolve() / "Contents/Resources"
    check_helpers(resources)
    check_panels(resources / "studio")
    check_mujoco(resources)


if __name__ == "__main__":
    main()
