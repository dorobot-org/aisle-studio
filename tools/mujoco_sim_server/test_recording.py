"""Control ticks, joint samples and native replay must share one timeline."""

import json
from pathlib import Path
import tempfile
import unittest

from mujoco_sim_server import MuJoCoNanoSession


class RecordingTest(unittest.TestCase):
    def test_aligned_and_partial_stop(self):
        root = Path(__file__).resolve().parents[2]
        sim = MuJoCoNanoSession(str(root / "data/adora_nano/adora_nano.urdf"))
        for steps in (100, 98, 0, 11):
            with self.subTest(steps=steps), tempfile.TemporaryDirectory() as out:
                start = sim.tick
                sim.record_start(stride=10)
                if steps:
                    sim.act_step(steps)
                result = sim.record_stop(out)
                replay = json.loads((Path(out) / "gpu_frames.json").read_text())
                trace = json.loads((Path(out) / "recording.json").read_text())
                ticks = [frame["tick"] for frame in replay["frames"]]
                self.assertEqual(ticks, sorted(set(ticks)))
                self.assertEqual((ticks[0], ticks[-1]), (start, start + steps))
                self.assertEqual(len(ticks), result["gpu_frames"])
                self.assertEqual(ticks, trace["video_steps"])
                self.assertEqual(ticks, [sample["step"] for sample in trace["samples"]])


if __name__ == "__main__":
    unittest.main()
