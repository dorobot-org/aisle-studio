#!/usr/bin/env python3
"""Check a relocated AISLE Studio runtime without opening the desktop or using a device."""

import argparse
import json
from pathlib import Path
import socket
import struct
import subprocess
import tempfile
import time
import urllib.request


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
    for name in ("dora", "nano_sim_server", "dora_skill_factory", "nano_dora_node",
                 "imagewam_rollout", "ffmpeg", "ffprobe"):
        helper = resources / "runtime/bin" / name
        if not helper.is_file() or not (helper.stat().st_mode & 0o111):
            raise FileNotFoundError(f"Missing executable helper {helper}")
    check_mujoco(resources)


if __name__ == "__main__":
    main()
