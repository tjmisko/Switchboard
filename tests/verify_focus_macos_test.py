import importlib.util
import os
from pathlib import Path
import tempfile
import unittest
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts/verify-focus-macos.py"
# Like the real CLI, `split-pane` needs a pane id from its flag or from WEZTERM_PANE.
WEZTERM = """#!/bin/sh
case "$2" in
list) cat "$FAKE_PANES" ;;
split-pane)
    case " $* " in *" --pane-id "*) ;; *) [ -n "${WEZTERM_PANE:-}" ] || exit 1 ;; esac
    echo "$*" >> "$FAKE_LOG" ;;
*) echo "$*" >> "$FAKE_LOG" ;;
esac
"""


def load():
    spec = importlib.util.spec_from_file_location("verify_focus_macos", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class OpenAgents(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.dir = Path(scratch.name)
        fake = self.dir / "wezterm"
        fake.write_text(WEZTERM)
        fake.chmod(0o755)
        self.panes = self.dir / "panes.json"
        self.log = self.dir / "log"
        path = f"{self.dir}:{os.environ['PATH']}"
        patched = mock.patch.dict(os.environ, {"PATH": path})
        patched.start()
        self.addCleanup(patched.stop)
        self.env = {**os.environ, "FAKE_PANES": str(self.panes), "FAKE_LOG": str(self.log)}
        self.env.pop("WEZTERM_PANE", None)
        self.script = load()

    def test_should_name_the_throwaway_pane_when_run_outside_wezterm(self):
        self.panes.write_text('[{"pane_id": 7, "window_id": 1}]')
        cli = self.script.outside_wezterm(self.env, self.dir / "sock")
        self.script.open_agents(cli, ["agent"])
        self.assertEqual(self.log.read_text().splitlines(), [
            "cli split-pane --pane-id 7 --right -- agent",
            "cli spawn --pane-id 7 --new-window -- agent",
        ])

    def test_should_drop_the_callers_pane_when_run_inside_wezterm(self):
        cli = self.script.outside_wezterm({**self.env, "WEZTERM_PANE": "42"}, self.dir / "sock")
        self.assertNotIn("WEZTERM_PANE", cli)
        self.assertEqual(cli["WEZTERM_UNIX_SOCKET"], str(self.dir / "sock"))

    def test_should_stop_when_the_gui_lists_no_pane(self):
        for listed in ("", "[]"):
            self.panes.write_text(listed)
            with self.assertRaises(SystemExit):
                self.script.open_agents(self.env, ["agent"], timeout=0.05)
        self.assertFalse(self.log.exists())


if __name__ == "__main__":
    unittest.main()
