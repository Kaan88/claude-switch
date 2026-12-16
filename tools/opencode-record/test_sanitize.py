"""Offline regression checks for private recordings."""

import tempfile
import unittest
from pathlib import Path

from sanitize import FixtureSanitizer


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
