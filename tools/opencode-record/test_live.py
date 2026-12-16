"""Offline checks for live.py. No server or Cargo invocation."""

import io
import json
import os
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import Mock, patch

import live
from isolation import MAGIC_PLUGIN, IsolatedRoot, system_env


class IsolationTests(unittest.TestCase):
    def test_refuse_temp_inside_checkout_or_linked_worktree_before_creation(self):
        repo = Path(__file__).resolve().parents[2]
        with tempfile.TemporaryDirectory() as tmp:
            linked = Path(tmp) / "linked tree"
            (linked / "nested").mkdir(parents=True)
            listing = b"worktree " + os.fsencode(repo) + b"\0\0worktree " + os.fsencode(linked) + b"\0\0"
            for parent in (repo, repo / "tools", linked, linked / "nested", linked / "nested" / ".."):
                with (
                    self.subTest(parent=parent),
                    patch("tempfile.gettempdir", return_value=str(parent)),
                    patch("subprocess.check_output", return_value=listing),
                    patch("tempfile.mkdtemp") as create,
                ):
                    with self.assertRaisesRegex(RuntimeError, "inside a repository worktree"):
                        IsolatedRoot.create("http://127.0.0.1:1", live=True)
                    create.assert_not_called()

    def test_only_system_variables_inherited(self):
        with patch.dict(os.environ, {"PATH": "test", "UNRELATED": "x", "OPENCODE_CONFIG": "y"}, clear=True):
            self.assertEqual(system_env(), {"PATH": "test"})

    def test_reject_other_plugins_before_creating_root(self):
        with patch("isolation.tempfile.mkdtemp") as create:
            for plugin in ("./index.js", "file:///plugin", "@cortexkit/opencode-magic-context@latest",
                           "@cortexkit/opencode-magic-context@0.49.142", "other@0.49.143"):
                with self.subTest(plugin=plugin), self.assertRaises(ValueError):
                    IsolatedRoot.create("http://127.0.0.1:1", live=True, magic_context_plugin=plugin)
            create.assert_not_called()

    def test_only_completed_pinned_install_counts(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Mock(spec=IsolatedRoot)
            root.xdg_cache = Path(tmp)
            root.is_inside_root.return_value = True
            cache = root.xdg_cache / "opencode" / "npm" / MAGIC_PLUGIN
            self.assertFalse(live.plugin_installed(root, timeout=0))
            package, _, version = MAGIC_PLUGIN.rpartition("@")
            staging = cache / ".staging-test"
            location = staging / "node_modules" / package
            location.mkdir(parents=True)
            (location / "package.json").write_text(json.dumps({"name": package, "version": version}))
            self.assertFalse(live.plugin_installed(root, timeout=0))
            staging.rename(cache / "123")
            self.assertTrue(live.plugin_installed(root, timeout=0))

    def test_missing_dependencies_skip_before_build(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(live, "build_tests") as build:
            for args in ([], ["--binary", str(Path(tmp) / "missing")],
                         ["--binary", __file__, "--filter", "opencode_chat::live_tests::live_20"]):
                with self.subTest(args=args), redirect_stdout(io.StringIO()) as output:
                    self.assertEqual(live.main(args), 0)
                    self.assertIn("SKIP", output.getvalue())
            build.assert_not_called()


if __name__ == "__main__":
    unittest.main()
