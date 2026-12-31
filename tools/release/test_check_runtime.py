"""Release input checks that do not launch an application or require a device."""
import json
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch

import build_macos
import check_runtime


class RuntimeChecks(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.bins = self.root / "runtime/bin"
        self.bins.mkdir(parents=True)
        for name in ("dora", *check_runtime.STUDIO_HELPERS, "ffmpeg", "ffprobe"):
            binary = self.bins / name
            binary.touch()
            binary.chmod(0o755)

    def test_staging_preflights_every_binary_before_copying(self):
        dest = self.root / "stage"
        for name in ("imagewam_rollout", "imagewam_eval_suite"):
            with self.subTest(name=name):
                (self.bins / name).chmod(0o644)
                with self.assertRaisesRegex(ValueError, name):
                    build_macos.stage_helpers(dest, self.bins, self.bins / "dora")
                self.assertFalse(dest.exists())
                (self.bins / name).chmod(0o755)
        paths = build_macos.stage_helpers(dest, self.bins, self.bins / "dora")
        self.assertEqual({p.name for p in paths}, {"dora", *check_runtime.STUDIO_HELPERS})

    @patch.object(build_macos, "run")
    @patch.object(build_macos, "output")
    def test_relocation_preserves_the_id_required_by_mujoco_plugins(self, output, run):
        library = self.root / "libmujoco.3.11.0.dylib"
        # The framework path is also the name the plugins use to find the
        # already loaded library. Reducing that name to its basename breaks it.
        for prefix in ("@rpath/mujoco.framework/Versions/A/", "@loader_path/", "@rpath/"):
            with self.subTest(prefix=prefix):
                output.return_value = f"{library}:\n{prefix}{library.name}"
                build_macos.normalize_library_id(library)
                run.assert_not_called()
        output.return_value = f"{library}:\n/build/wheel/{library.name}"
        build_macos.normalize_library_id(library)
        run.assert_called_once_with(
            "install_name_tool", "-id", "@rpath/" + library.name,
            library, stderr=build_macos.subprocess.DEVNULL,
        )

    @patch.object(check_runtime.subprocess, "run")
    def test_runtime_rejects_unknown_or_old_helpers(self, run):
        rollout = self.bins / "imagewam_rollout"
        rollout.unlink()
        with self.assertRaisesRegex(FileNotFoundError, "imagewam_rollout"):
            check_runtime.check_helpers(self.root)
        run.assert_not_called()
        rollout.touch(mode=0o755)
        run.return_value.stdout = "--exec-horizon --checkpoint-sha256"
        with self.assertRaisesRegex(RuntimeError, "imagewam_eval_suite"):
            check_runtime.check_helpers(self.root)
        run.return_value.stdout += " --finalize --eligibility-verdict"
        check_runtime.check_helpers(self.root)

    def test_panel_lock_and_public_scope(self):
        panels = self.root / "eval_panels"
        panels.mkdir()
        for name in ["panel_lock_receipt", *check_runtime.PUBLIC_PANELS]:
            shutil.copy2(build_macos.ROOT / "eval_panels" / (name + ".json"), panels)
        check_runtime.check_panels(self.root)
        extra = panels / "holdout_60_sealed.json"
        extra.touch()  # Synthetic sentinel. The test never reads sealed inputs.
        with self.assertRaisesRegex(ValueError, "sealed"):
            check_runtime.check_panels(self.root)
        extra.unlink()
        bad = panels / "dev_30.json"
        doc = json.loads(bad.read_bytes())
        doc["entries"][0]["seed"] += 1
        bad.chmod(0o644)
        bad.write_text(json.dumps(doc))
        with self.assertRaisesRegex(ValueError, "dev_30"):
            check_runtime.check_panels(self.root)


if __name__ == "__main__":
    unittest.main()
