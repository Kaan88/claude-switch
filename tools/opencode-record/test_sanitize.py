"""Offline regression checks for private recordings."""

import tempfile
import unittest
from pathlib import Path

import json

from sanitize import FixtureSanitizer, check_fixtures


class ShellPathTests(unittest.TestCase):
    def test_shell_under_user_profile_keeps_only_the_executable_name(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            sanitizer = FixtureSanitizer(root, root / "work", "test-password")
            shell = str(root.parent / "profile" / "bin" / "pwsh.exe")
            entries = [{"event": {"shell": shell}}, {"shell": "bash"}]
            self.assertEqual(sanitizer.sanitize_entries(entries), [
                {"event": {"shell": "<SHELL_DIR>/pwsh.exe"}}, {"shell": "bash"},
            ])


class LeakCheckTests(unittest.TestCase):
    def check(self, text):
        with tempfile.TemporaryDirectory() as tmp:
            Path(tmp, "a.jsonl").write_text(json.dumps({"text": text}) + "\n", encoding="utf-8")
            return check_fixtures(Path(tmp))

    def test_the_isolated_home_after_a_token_is_not_a_user_path(self):
        self.assertEqual(self.check("<TEMP_ROOT>/home/.opencode/plan/*"), [])
        self.assertEqual(self.check("<TEMP_ROOT>/Users/.opencode/plan"), [])

    def test_real_user_paths_still_fail(self):
        for text in ("/home/alice/project", "see /Users/alice/x", "<WORKSPACE> /home/alice/x"):
            self.assertTrue(any("user path" in e for e in self.check(text)), text)
