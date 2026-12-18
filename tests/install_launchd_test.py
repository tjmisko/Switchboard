import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

REPO = Path(__file__).resolve().parent.parent
CACHE = Path.home() / ".cache"


class InstallLaunchdTest(unittest.TestCase):
    def setUp(self):
        CACHE.mkdir(exist_ok=True)
        self._tmp = tempfile.TemporaryDirectory(dir=CACHE, prefix="switchboard-launchd-test-")
        self.addCleanup(self._tmp.cleanup)
        self.base = Path(self._tmp.name)
        self.home = self.base / "home"
        self.home.mkdir()
        self.tree = self.base / "tree"
        (self.tree / "scripts").mkdir(parents=True)
        (self.tree / "examples").mkdir()
        shutil.copy(REPO / "scripts/install-launchd.sh", self.tree / "scripts/install-launchd.sh")
        for name in ("build-launcher", "switchboard-launch.c", "switchboard-launch.plist"):
            shutil.copy(REPO / "scripts" / name, self.tree / "scripts" / name)
        for name in ("switchboard.plist", "switchboard-ui.plist"):
            shutil.copy(REPO / "examples" / name, self.tree / "examples" / name)
        self.bin = self.base / "switchboard"
        self.bin.write_text("#!/bin/sh\n")
        self.bin.chmod(0o755)
        self.stubs = self.base / "stubs"
        self.stubs.mkdir()
        self.log = self.base / "calls.log"
        # print succeeds only for the gui domain itself, and only when a GUI login exists.
        self.stub("launchctl", f'echo "launchctl $*" >> {self.log}\nif [ "$1" = print ]; then\n  case $2 in gui/*/*) exit 1 ;; gui/*) [ -z "$NO_GUI" ] && exit 0 ;; esac\n  exit 1\nfi\nexit 0')
        for name in ("plutil", "codesign", "tccutil", "lsregister"):
            self.stub(name, f'echo "{name} $*" >> {self.log}\nexit 0')
        self.uid = os.getuid()
        self.agents = self.home / "Library/LaunchAgents"
        self.stub("cc", f'echo "cc $*" >> {self.log}\nwhile [ "$1" != -o ]; do shift; done\necho built > "$2"\nchmod +x "$2"')
        self.support = self.home / "Library/Application Support/switchboard"
        self.app = self.support / "Switchboard.app"
        self.launcher = self.app / "Contents/MacOS/switchboard-launch"
        self.source = self.support / "switchboard-launch.c"

    def stub(self, name, body):
        path = self.stubs / name
        path.write_text("#!/bin/sh\n" + body + "\n")
        path.chmod(0o755)

    def ship(self, text):
        shipped = self.tree / "scripts/Switchboard.app/Contents/MacOS/switchboard-launch"
        shipped.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(self.tree / "scripts/switchboard-launch.plist", shipped.parents[1] / "Info.plist")
        shipped.write_text(text)
        shipped.chmod(0o755)

    def run_script(self, *args, gui=True):
        env = dict(os.environ, HOME=str(self.home), PATH=f"{self.stubs}:{os.environ['PATH']}")
        for name in ("NO_GUI", "XDG_STATE_HOME", "SWITCHBOARD_STATE_DIR"):
            env.pop(name, None)
        env["SWITCHBOARD_LSREGISTER"] = str(self.stubs / "lsregister")
        if not gui:
            env["NO_GUI"] = "1"
        args = args or (str(self.bin),)
        return subprocess.run(["bash", str(self.tree / "scripts/install-launchd.sh"), *args], env=env, text=True, capture_output=True)

    def bootstraps(self):
        return [line for line in self.calls().splitlines() if line.startswith("launchctl bootstrap")]

    def calls(self):
        return self.log.read_text() if self.log.exists() else ""

    def test_should_install_the_shipped_launcher_without_cc_when_one_sits_next_to_the_script(self):
        self.ship("shipped-1")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.launcher.read_text(), "shipped-1")
        self.assertTrue(os.access(self.launcher, os.X_OK))
        self.assertNotIn("cc ", self.calls())
        self.assertIn("installed", result.stdout)
        plist = (self.home / "Library/LaunchAgents/com.switchboard.daemon.plist").read_text()
        self.assertIn(str(self.launcher), plist)
        self.assertIn(str(self.bin), plist)

    def test_should_leave_the_launcher_file_alone_when_the_shipped_one_is_identical(self):
        self.ship("shipped-1")
        self.run_script()
        before = self.launcher.stat()
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        after = self.launcher.stat()
        self.assertEqual((before.st_ino, before.st_mtime_ns), (after.st_ino, after.st_mtime_ns))
        self.assertNotIn("installed", result.stdout)

    def change_source(self):
        source = self.tree / "scripts/switchboard-launch.c"
        source.write_text(source.read_text() + "\n// changed\n")

    def test_should_keep_the_installed_launcher_when_the_shipped_one_differs_but_the_source_is_the_same(self):
        # The Accessibility grant pins the launcher's cdhash: another build of the same
        # source, such as the release's after a local one, would void it.
        self.ship("shipped-1")
        self.run_script()
        self.ship("shipped-2")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.launcher.read_text(), "shipped-1")
        self.assertNotIn("installed", result.stdout)

    def test_should_keep_a_locally_built_launcher_when_a_release_ships_one_with_the_same_source(self):
        self.assertEqual(self.run_script().returncode, 0)
        self.ship("shipped-1")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.launcher.read_text(), "built\n")

    def test_should_replace_the_launcher_when_its_source_changes(self):
        self.ship("shipped-1")
        self.run_script()
        self.ship("shipped-2")
        self.change_source()
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.launcher.read_text(), "shipped-2")
        self.assertIn("installed", result.stdout)
        self.assertEqual(sorted(p.name for p in self.support.iterdir()), ["Switchboard.app", "switchboard-launch.c"])

    def test_should_replace_the_launcher_when_its_info_plist_changes(self):
        self.ship("shipped-1")
        self.run_script()
        info = self.tree / "scripts/switchboard-launch.plist"
        info.write_text(info.read_text() + "<!-- changed -->\n")
        self.ship("shipped-2")
        self.assertEqual(self.run_script().returncode, 0)
        self.assertEqual(self.launcher.read_text(), "shipped-2")

    def test_should_register_the_bundle_then_reset_old_grants_before_loading_the_daemon_when_the_launcher_is_replaced(self):
        self.ship("shipped-1")
        self.assertEqual(self.run_script().returncode, 0)
        calls = self.calls()
        order = [calls.index(c) for c in (
            f"lsregister -f {self.app}", "tccutil reset Accessibility com.switchboard.launch",
            "tccutil reset AppleEvents com.switchboard.launch", "launchctl bootstrap")]
        self.assertEqual(order, sorted(order))

    def test_should_keep_the_grant_when_the_launcher_is_unchanged(self):
        self.ship("shipped-1")
        self.run_script()
        self.log.write_text("")
        self.assertEqual(self.run_script().returncode, 0)
        self.assertNotIn("tccutil", self.calls())

    def test_should_still_load_the_agents_when_there_is_no_grant_to_reset(self):
        self.ship("shipped-1")
        for name in ("tccutil", "lsregister"):
            self.stub(name, "exit 64")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.bootstraps()), 2)

    def test_should_make_the_daemon_ask_again_when_it_asked_before(self):
        marker = self.home / ".local/state/switchboard/ax-prompted"
        marker.parent.mkdir(parents=True)
        marker.write_text("old")
        self.ship("shipped-1")
        self.assertEqual(self.run_script().returncode, 0)
        self.assertFalse(marker.exists())

    def test_should_remove_the_bare_launcher_when_an_older_release_left_one(self):
        self.support.mkdir(parents=True)
        bare = self.support / "switchboard-launch"
        bare.write_text("old")
        self.ship("shipped-1")
        self.assertEqual(self.run_script().returncode, 0)
        self.assertFalse(bare.exists())
        self.assertTrue(self.launcher.exists())

    def test_should_rebuild_the_launcher_when_its_source_changes_and_none_is_shipped(self):
        self.assertEqual(self.run_script().returncode, 0)
        self.log.write_text("")
        self.change_source()
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("cc -O2", self.calls())

    def test_should_replace_the_launcher_when_no_source_was_recorded_with_it(self):
        self.ship("shipped-1")
        self.run_script()
        self.source.unlink()
        self.ship("shipped-2")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.launcher.read_text(), "shipped-2")

    def test_should_install_the_launcher_when_it_is_missing_even_though_its_source_is_recorded(self):
        self.ship("shipped-1")
        self.run_script()
        self.launcher.unlink()
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.launcher.read_text(), "shipped-1")
        self.assertTrue(os.access(self.launcher, os.X_OK))

    def test_should_replace_the_launcher_when_it_is_not_executable(self):
        self.ship("shipped-1")
        self.run_script()
        self.launcher.chmod(0o644)
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(os.access(self.launcher, os.X_OK))

    def test_should_build_the_launcher_with_cc_when_none_is_shipped(self):
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("cc -O2", self.calls())
        self.assertIn("codesign --force --sign -", self.calls())
        self.assertEqual(self.launcher.read_text(), "built\n")

    def test_should_load_the_daemon_and_the_board_in_the_gui_domain_when_a_gui_login_exists(self):
        self.ship("shipped-1")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.bootstraps(), [
            f"launchctl bootstrap gui/{self.uid} {self.agents}/com.switchboard.daemon.plist",
            f"launchctl bootstrap gui/{self.uid} {self.agents}/com.switchboard.ui.plist",
        ])
        daemon = (self.agents / "com.switchboard.daemon.plist").read_text()
        self.assertIn("<string>Aqua</string>", daemon)
        self.assertNotIn("Background", daemon)

    def test_should_load_only_the_daemon_in_the_background_session_when_there_is_no_gui_login(self):
        self.ship("shipped-1")
        result = self.run_script(gui=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.bootstraps(), [
            f"launchctl bootstrap user/{self.uid} {self.agents}/com.switchboard.daemon.plist",
        ])
        daemon = (self.agents / "com.switchboard.daemon.plist").read_text()
        self.assertIn("<key>LimitLoadToSessionType</key>\n  <string>Background</string>", daemon)
        self.assertNotIn("Aqua", daemon)
        self.assertFalse((self.agents / "com.switchboard.ui.plist").exists())
        self.assertIn("needs a GUI login", result.stdout)

    def test_should_leave_an_existing_board_agent_alone_when_installing_without_a_gui_login(self):
        self.ship("shipped-1")
        self.assertEqual(self.run_script().returncode, 0)
        board = (self.agents / "com.switchboard.ui.plist").read_text()
        self.log.write_text("")
        self.assertEqual(self.run_script(gui=False).returncode, 0)
        self.assertEqual((self.agents / "com.switchboard.ui.plist").read_text(), board)
        self.assertNotIn("com.switchboard.ui", self.calls())

    def test_should_boot_out_the_daemon_from_both_domains_before_loading_it(self):
        self.ship("shipped-1")
        self.assertEqual(self.run_script(gui=False).returncode, 0)
        calls = self.calls().splitlines()
        load = calls.index(f"launchctl bootstrap user/{self.uid} {self.agents}/com.switchboard.daemon.plist")
        before = calls[:load]
        self.assertIn(f"launchctl bootout gui/{self.uid}/com.switchboard.daemon", before)
        self.assertIn(f"launchctl bootout user/{self.uid}/com.switchboard.daemon", before)

    def test_should_unload_every_agent_from_both_domains_when_uninstalling(self):
        self.ship("shipped-1")
        self.assertEqual(self.run_script().returncode, 0)
        result = self.run_script("--uninstall", gui=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        for label in ("com.switchboard.daemon", "com.switchboard.ui", "com.switchboard.keys"):
            self.assertIn(f"launchctl bootout gui/{self.uid}/{label}", self.calls())
            self.assertIn(f"launchctl bootout user/{self.uid}/{label}", self.calls())
            self.assertFalse((self.agents / f"{label}.plist").exists())


if __name__ == "__main__":
    unittest.main()
