"""Offline checks for compatibility run retention."""

import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import compat


class CacheTests(unittest.TestCase):
    def test_prune_only_completed_runs_and_release_versions(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(compat, "CACHE", Path(tmp)):
            cache = Path(tmp)
            runs = cache / "runs"
            runs.mkdir()
            active = runs / "tmp00000000"
            active.mkdir()
            (active / ".running").touch()
            custom = runs / "custom"
            custom.mkdir()
            for i in range(1, 8):
                for path in (runs / f"tmp{i:08}", cache / f"2.5.{i}"):
                    path.mkdir()
                    (path / "data").touch()
                    os.utime(path, (i, i))
            compat.prune_cache()
            self.assertEqual(set(runs.iterdir()), {active, custom, *(runs / f"tmp{i:08}" for i in range(3, 8))})
            self.assertEqual(set(cache.iterdir()), {runs, *(cache / f"2.5.{i}" for i in range(5, 8))})

    def test_failed_run_removes_scratch_and_preserves_report(self):
        def fail(args, scratch, out, report):
            (scratch / "private.jsonl").touch()
            raise RuntimeError("failed check")

        with tempfile.TemporaryDirectory() as tmp, patch.object(compat, "CACHE", Path(tmp)):
            with patch("sys.argv", ["compat.py"]), patch.object(compat, "check", fail), patch("os.chdir"):
                with self.assertRaisesRegex(RuntimeError, "failed check"):
                    compat.main()
            self.assertFalse(list(Path(tmp).rglob("*.jsonl")))
            report, = Path(tmp).rglob("report.md")
            self.assertIn("ERROR failed check", report.read_text())
