"""Local contract tests. These never load model weights or contact a remote server."""
import contextlib
import io
import json
from pathlib import Path
import tempfile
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
