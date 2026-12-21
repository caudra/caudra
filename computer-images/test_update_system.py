import os
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("update-system.sh").read_text()
UNSUPPORTED = 3
UNCHANGED = 4
FAILED = 1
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

    def run_script(self, mode, os_release, newer="", fail=""):
        (self.etc / "os-release").write_text(os_release)
        env = {
            "PATH": self.path,
            "CAUDRA_UPDATE_ETC": str(self.etc),
            "CAUDRA_UPDATE_PARTS": str(self.parts),
            "LOG": str(self.log),
            "STATE": str(self.state),
            "NEWER": newer,
            "FAIL": fail,
        }
        return subprocess.run(["sh", "-ec", SCRIPT, "caudra-update", mode], env=env,
                              capture_output=True, text=True)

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
        result = self.run_script("mirrors", "ID=kali\nID_LIKE=debian\n", newer="nmap 8")
        self.assertEqual(result.returncode, 0, result.stderr)
        override = f"-o Dir::Etc::SourceList=/dev/null -o Dir::Etc::SourceParts={self.parts}"
        self.assertEqual(self.commands()[0], f"apt-get {override} update")
        self.assertEqual((self.parts / "main.list").read_text(),
                         KALI_SOURCES.replace("http.kali.org", "kali.download"))
        self.assertEqual((self.parts / "extra.sources").read_text(),
                         "URIs: http://kali.download/kali\n")

    def test_kali_keeps_its_sources_with_direct_access(self):
        (self.etc / "apt" / "sources.list").write_text(KALI_SOURCES)
        self.run_script("direct", "ID=kali\nID_LIKE=debian\n", newer="nmap 8")
        self.assertEqual(self.commands()[0], "apt-get update")
        self.assertFalse(self.parts.exists())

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
