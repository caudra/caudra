import os
import shutil
import signal
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("update-system.sh").read_text()
UNSUPPORTED = 3
UNCHANGED = 4
FAILED = 1
KALI = "ID=kali\nID_LIKE=debian\n"
WARNING = "caudra-warning: "
KALI_SOURCES = "deb http://http.kali.org/kali kali-last-snapshot main contrib non-free\n"
TOOLS = {
    "dpkg-query": "cat \"$STATE\"",
    "rpm": "cat \"$STATE\"",
    "apk": "case $1 in info) cat \"$STATE\" ;; *) log apk \"$@\"; upgrade ;; esac",
    "pacman": "case $1 in -Q) cat \"$STATE\" ;; *) log pacman \"$@\"; upgrade ;; esac",
    "apt-get": "log apt-get \"$@\"; case \" $* \" in *' full-upgrade '*) upgrade ;; esac",
    "dnf": "log dnf \"$@\"; upgrade",
}
PRELUDE = """#!/bin/sh
log() { printf '%s\\n' "$*" >>"$LOG"; }
upgrade() { test -z "$NEWER" || echo "$NEWER" >>"$STATE"; test -z "$FAIL" || exit 100; }
"""


class UpdateSystem(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name)
        self.etc = self.base / "etc"
        (self.etc / "apt" / "sources.list.d").mkdir(parents=True)
        self.scripts = self.etc / "caudra" / "upgrade.d"
        self.scripts.mkdir(parents=True)
        for directory in (self.etc, self.scripts.parent, self.scripts):
            directory.chmod(0o755)
        self.parts = self.base / "parts"
        self.log = self.base / "log"
        self.log.touch()
        self.state = self.base / "state"
        self.state.write_text("base 1\n")
        tools = self.base / "bin"
        tools.mkdir()
        for name, body in TOOLS.items():
            tool = tools / name
            tool.write_text(PRELUDE + body + "\n")
            tool.chmod(0o755)
        self.path = f"{tools}:{os.environ['PATH']}"

    def start(self, mode, os_release, newer="", fail="", script=SCRIPT, **changed):
        (self.etc / "os-release").write_text(os_release)
        env = {
            "PATH": self.path,
            "CAUDRA_UPDATE_ETC": str(self.etc),
            "CAUDRA_UPDATE_PARTS": str(self.parts),
            "CAUDRA_UPDATE_OWNER": str(os.getuid()),
            "LOG": str(self.log),
            "STATE": str(self.state),
            "NEWER": newer,
            "FAIL": fail,
            **changed,
        }
        return subprocess.Popen(["/bin/sh", "-ec", script, "caudra-update", mode], env=env,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                                start_new_session=True)

    def run_script(self, *args, **changed):
        update = self.start(*args, **changed)
        output = update.communicate(timeout=60)
        return subprocess.CompletedProcess(update.args, update.returncode, *output)

    def install(self, name, body, mode=0o755):
        script = self.scripts / name
        script.write_text(PRELUDE + f"log {name}\n{body}\n")
        script.chmod(mode)
        return script

    def warnings(self, result):
        return [line.removeprefix(WARNING) for line in result.stdout.splitlines()
                if line.startswith(WARNING)]

    def commands(self):
        return self.log.read_text().splitlines()

    def test_check_names_the_system_and_refuses_unknown_ones(self):
        checked = self.run_script("check", "ID=ubuntu\nID_LIKE=debian\n")
        self.assertEqual((checked.returncode, checked.stdout), (0, "ubuntu\n"))
        like = self.run_script("check", "ID=rocky\nID_LIKE='rhel centos fedora'\n")
        self.assertEqual((like.returncode, like.stdout), (0, "rocky\n"))
        self.assertEqual(self.run_script("check", "ID=nixos\n").returncode, UNSUPPORTED)
        self.assertEqual(self.run_script("direct", "ID=nixos\n").returncode, UNSUPPORTED)
        self.assertEqual(self.commands(), [])

    def test_apt_upgrades_unattended_and_reports_changes(self):
        upgraded = self.run_script("direct", "ID=ubuntu\n", newer="libc 2")
        self.assertEqual(upgraded.returncode, 0, upgraded.stderr)
        self.assertEqual(self.commands(), [
            "apt-get update",
            "apt-get -y -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold full-upgrade",
            "apt-get clean",
        ])
        self.assertEqual(self.run_script("direct", "ID=ubuntu\n").returncode, UNCHANGED)

    def test_a_failed_upgrade_fails(self):
        self.assertEqual(self.run_script("direct", "ID=debian\n", fail="1").returncode, FAILED)
        self.assertEqual(self.run_script("direct", "ID=fedora\n", fail="1").returncode, FAILED)

    def test_kali_reaches_its_mirror_host_with_mirror_only_access(self):
        (self.etc / "apt" / "sources.list").write_text(KALI_SOURCES)
        (self.etc / "apt" / "sources.list.d" / "extra.sources").write_text(
            "URIs: http://http.kali.org/kali\n")
        result = self.run_script("mirrors", KALI, newer="nmap 8")
        self.assertEqual(result.returncode, 0, result.stderr)
        override = f"-o Dir::Etc::SourceList=/dev/null -o Dir::Etc::SourceParts={self.parts}"
        self.assertEqual(self.commands()[0], f"apt-get {override} update")
        self.assertEqual((self.parts / "main.list").read_text(),
                         KALI_SOURCES.replace("http.kali.org", "kali.download"))
        self.assertEqual((self.parts / "extra.sources").read_text(),
                         "URIs: http://kali.download/kali\n")

    def test_kali_keeps_its_sources_with_direct_access(self):
        (self.etc / "apt" / "sources.list").write_text(KALI_SOURCES)
        self.run_script("direct", KALI, newer="nmap 8")
        self.assertEqual(self.commands()[0], "apt-get update")
        self.assertFalse(self.parts.exists())

    def test_a_script_reports_whether_it_changed_anything(self):
        self.install("rea", "exit 0")
        changed = self.run_script("direct", KALI)
        self.assertEqual(changed.returncode, 0, changed.stderr)
        self.assertEqual(self.commands()[-1], "rea")
        self.assertEqual(self.warnings(changed), [])
        self.install("rea", f"exit {UNCHANGED}")
        unchanged = self.run_script("direct", KALI)
        self.assertEqual(unchanged.returncode, UNCHANGED, unchanged.stderr)
        self.assertEqual(self.warnings(unchanged), [])

    def test_a_failed_script_warns_and_keeps_the_rest(self):
        self.install("frida", "printf unfinished; exit 7")
        self.install("rea", f"exit {UNCHANGED}")
        unchanged = self.run_script("direct", KALI)
        self.assertEqual(unchanged.returncode, UNCHANGED, unchanged.stderr)
        self.assertEqual(self.commands()[-2:], ["frida", "rea"])
        [warning] = self.warnings(unchanged)
        self.assertIn("frida failed (exit code 7)", warning)
        upgraded = self.run_script("direct", KALI, newer="nmap 8")
        self.assertEqual(upgraded.returncode, 0, upgraded.stderr)

    def test_a_script_that_takes_too_long_is_stopped(self):
        self.install("rea", "exec sleep 60")
        script = SCRIPT.replace("script_minutes * 60", "script_minutes / 10")
        self.assertNotEqual(script, SCRIPT)
        result = self.run_script("direct", KALI, script=script)
        self.assertEqual(result.returncode, UNCHANGED, result.stderr)
        [warning] = self.warnings(result)
        self.assertIn("rea was stopped", warning)

    def test_nothing_a_script_starts_outlives_it(self):
        self.install("rea", "sleep 60 &")
        started = time.monotonic()
        self.assertEqual(self.run_script("direct", KALI).returncode, 0)
        self.install("rea", "sleep 60; true")
        script = SCRIPT.replace("script_minutes * 60", "script_minutes / 10")
        self.assertEqual(len(self.warnings(self.run_script("direct", KALI, script=script))), 1)
        self.assertLess(time.monotonic() - started, 30)

    def test_stop_ends_the_script_a_killed_update_left(self):
        os.mkfifo(self.base / "started")
        self.install("rea", f"echo >'{self.base}/started'; sleep 60; true")
        update = self.start("direct", KALI)
        (self.base / "started").read_text()
        os.killpg(update.pid, signal.SIGKILL)
        self.assertEqual(self.run_script("stop", KALI).returncode, 0)
        update.communicate(timeout=30)
        self.assertEqual(self.run_script("stop", KALI).returncode, 0)

    def test_scripts_someone_else_could_change_do_not_run(self):
        self.install("group", "exit 0", mode=0o775)
        self.install("world", "exit 0", mode=0o757)
        self.install("plain", "exit 0", mode=0o644)
        (self.scripts / "link").symlink_to(self.install("safe", "exit 0"))
        result = self.run_script("direct", KALI)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.commands()[-1], "safe")
        self.assertEqual([warning.split()[3] for warning in self.warnings(result)],
                         ["group", "link", "plain", "world"])
        self.log.write_text("")
        other = self.run_script("direct", KALI, CAUDRA_UPDATE_OWNER=str(os.getuid() + 1))
        self.assertEqual(other.returncode, UNCHANGED, other.stderr)
        self.assertNotIn("safe", self.commands())
        for directory in (self.etc, self.scripts.parent, self.scripts):
            with self.subTest(directory=directory):
                self.log.write_text("")
                directory.chmod(0o777)
                result = self.run_script("direct", KALI)
                directory.chmod(0o755)
                self.assertEqual(result.returncode, UNCHANGED, result.stderr)
                self.assertNotIn("safe", self.commands())
                self.assertIn(str(directory), self.warnings(result)[0])

    def test_scripts_wait_for_the_system_packages(self):
        self.install("rea", "exit 0")
        self.assertEqual(self.run_script("direct", KALI, fail="1").returncode, FAILED)
        self.assertNotIn("rea", self.commands())

    def test_scripts_update_a_system_without_a_known_package_manager(self):
        self.install("tool", "exit 0")
        checked = self.run_script("check", "ID=nixos\n")
        self.assertEqual((checked.returncode, checked.stdout.strip()), (0, ""))
        result = self.run_script("direct", "ID=nixos\n")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.commands(), ["tool"])

    def test_scripts_update_a_system_stripped_of_its_package_manager(self):
        self.install("tool", "exit 0")
        tools = self.base / "few"
        tools.mkdir()
        for name in ("cksum", "find", "ls", "rm", "sort", "timeout"):
            (tools / name).symlink_to(shutil.which(name))
        for mode in ("check", "direct"):
            result = self.run_script(mode, "ID=debian\n", PATH=str(tools))
            self.assertEqual((result.returncode, self.warnings(result)), (0, []), result.stderr)
        self.assertEqual(self.commands(), ["tool"])

    def test_image_scripts_run_in_the_images_that_install_their_tools(self):
        root = Path(__file__).parent
        shipped = {path.name for path in (root / "upgrade.d").iterdir()}
        copied = set()
        for dockerfile in root.glob("*/Dockerfile"):
            for line in dockerfile.read_text().splitlines():
                if line.endswith(" /etc/caudra/upgrade.d/"):
                    self.assertTrue(line.startswith("COPY --chmod=755 "), line)
                    copied |= {Path(name).name for name in line.split()[2:-1]}
        self.assertEqual(copied, shipped)

    def test_other_package_managers(self):
        for os_release, command in [
            ("ID=fedora\n", "dnf -y upgrade --refresh"),
            ("ID=alpine\n", "apk upgrade --update-cache"),
            ("ID=arch\n", "pacman -Syu --noconfirm"),
        ]:
            with self.subTest(command=command):
                self.log.write_text("")
                result = self.run_script("direct", os_release, newer=command)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.commands(), [command])


if __name__ == "__main__":
    unittest.main()
