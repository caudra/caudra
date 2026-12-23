import os
import subprocess
import tempfile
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
        self.rea = self.base / "local" / "bin" / "rea"
        self.rea_version = self.base / "rea-version"
        self.path = f"{tools}:{os.environ['PATH']}"

    def run_script(self, mode, os_release, newer="", fail=""):
        (self.etc / "os-release").write_text(os_release)
        env = {
            "PATH": self.path,
            "CAUDRA_UPDATE_ETC": str(self.etc),
            "CAUDRA_UPDATE_PARTS": str(self.parts),
            "CAUDRA_UPDATE_REA": str(self.rea),
            "CAUDRA_UPDATE_NPM_CACHE": str(self.base / "npm"),
            "REA_VERSION": str(self.rea_version),
            "LOG": str(self.log),
            "STATE": str(self.state),
            "NEWER": newer,
            "FAIL": fail,
        }
        return subprocess.run(["sh", "-ec", SCRIPT, "caudra-update", mode], env=env,
                              capture_output=True, text=True)

    def install_rea(self, update):
        self.rea.parent.mkdir(parents=True, exist_ok=True)
        self.rea.write_text(PRELUDE + f"""case $1 in
    --version) cat "$REA_VERSION" ;;
    update) log rea update "$npm_config_prefix" "$npm_config_cache"; mkdir "$npm_config_cache"; {update} ;;
esac
""")
        self.rea.chmod(0o755)
        self.rea_version.write_text("7.1.0\n")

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

    def test_a_rea_update_alone_is_a_change(self):
        self.install_rea('echo 7.2.0 >"$REA_VERSION"')
        updated = self.run_script("direct", KALI)
        self.assertEqual(updated.returncode, 0, updated.stderr)
        self.assertEqual(self.commands()[-1], f"rea update {self.base / 'local'} {self.base / 'npm'}")
        self.assertFalse((self.base / "npm").exists())
        self.assertNotIn(WARNING, updated.stdout)
        self.assertEqual(self.run_script("direct", KALI).returncode, UNCHANGED)

    def test_a_failed_rea_update_keeps_the_system_result(self):
        self.install_rea('echo 7.2.0 >"$REA_VERSION"; rm "$0"; printf unfinished; exit 1')
        unchanged = self.run_script("direct", KALI)
        self.assertEqual(unchanged.returncode, UNCHANGED, unchanged.stderr)
        self.assertEqual(sum(line.startswith(WARNING) for line in unchanged.stdout.splitlines()), 1)
        self.install_rea("exit 1")
        upgraded = self.run_script("direct", KALI, newer="nmap 8")
        self.assertEqual(upgraded.returncode, 0, upgraded.stderr)

    def test_rea_waits_for_the_system_packages(self):
        self.install_rea("exit 0")
        self.assertEqual(self.run_script("direct", KALI, fail="1").returncode, FAILED)
        self.assertFalse(any(command.startswith("rea ") for command in self.commands()))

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
