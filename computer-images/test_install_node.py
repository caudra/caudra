import hashlib
import io
import json
import os
import shutil
import struct
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("install-node.sh").read_text()
FAILED = 1
USAGE = 2
UNSUPPORTED = 3
NEEDED = 4
TARGET = "x86_64-unknown-linux-musl"
ARM_TARGET = "aarch64-unknown-linux-musl"
MACHINES = {TARGET: 62, ARM_TARGET: 183}
PT_LOAD = 1
PT_INTERP = 3
PT_GNU_STACK = 0x6474E551
COMPACT_MARKER = "CAUDRA-ATTRIBUTION compact-v2\n"
CHUNK = 4096


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def elf(target, segments=(PT_LOAD, PT_GNU_STACK), tag="v0.3.0"):
    header = b"\x7fELF" + bytes([2, 1, 1, 0]) + bytes(8)
    header += struct.pack("<HHIQQQIHHHHHH", 3, MACHINES[target], 1, 0x1000, 64, 0, 0, 64, 56,
                          len(segments), 64, 0, 0)
    program = b"".join(struct.pack("<IIQQQQQQ", kind, 5, 0, 0, 0, 0, 0, 0x1000)
                       for kind in segments)
    return header + program + f"caudra {tag}\n".encode() * 2000


def compact_licenses(target):
    evidence = io.BytesIO()
    with tarfile.open(fileobj=evidence, mode="w:gz") as companion:
        manifest = b'{"schema_version": 1}\n'
        info = tarfile.TarInfo("manifest.json")
        info.size = len(manifest)
        companion.addfile(info, io.BytesIO(manifest))
    files = {
        "ATTRIBUTION.txt": (COMPACT_MARKER + "caudra\n").encode(),
        "LICENSE": b"MIT License\n",
        "NOTICE": b"Caudra\n",
        "THIRD_PARTY_NOTICES.txt": b"third-party notices\n",
        "attribution.tar.gz": evidence.getvalue(),
    }
    manifest = {
        "evidence_manifest": {"archive": "attribution.tar.gz", "member": "manifest.json",
                              "sha256": sha256(b"x"), "size": 1},
        "files": [{"path": name, "sha256": sha256(data), "size": len(data)}
                  for name, data in sorted(files.items())],
        "graphs": [],
        "layout": "compact",
        "schema_version": 2,
        "target": target,
    }
    files["manifest.json"] = (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode()
    return files


def expanded_licenses(target):
    manifest = {"files": [], "graphs": [], "packages": [], "schema_version": 1, "target": target}
    return {
        "ATTRIBUTION.txt": b"Caudra attribution\n",
        "LICENSE": b"MIT License\n",
        "NOTICE": b"Caudra\n",
        "graphs/artifact/Cargo.lock": b"version = 4\n",
        "manifest.json": (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode(),
    }


class Release:
    def __init__(self, base, tag, target=TARGET, binary=None, licenses=None):
        self.tag = tag
        self.target = target
        self.binary = elf(target, tag=tag) if binary is None else binary
        self.licenses = compact_licenses(target) if licenses is None else licenses
        package = base / f"package-{tag}-{len(list(base.glob('package-*')))}"
        for name, data in self.licenses.items():
            path = package / "licenses" / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        (package / "caudra").write_bytes(self.binary)
        (package / "caudra").chmod(0o755)
        self.archive = base / f"{package.name}.tar.gz"
        subprocess.run(["tar", "czf", self.archive, "caudra", "licenses"], cwd=package, check=True)

    def args(self, archive_sha256=None, binary_sha256=None):
        return [self.tag, self.target,
                archive_sha256 or sha256(self.archive.read_bytes()),
                binary_sha256 or sha256(self.binary)]


class InstallNode(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name)
        self.root = self.base / "opt" / "caudra-node"
        self.root.mkdir(parents=True)
        self.root.chmod(0o755)
        self.mountinfo = self.base / "mountinfo"
        self.mount()
        self.tools = self.base / "tools"
        self.tools.mkdir()
        mawk = shutil.which("mawk")
        if mawk:
            (self.tools / "awk").symlink_to(mawk)

    def mount(self, entry=None, after=""):
        if entry is None:
            entry = f"31 22 254:32 / {self.root} rw,nosuid,nodev,relatime - ext4 /dev/vdc rw"
        self.mountinfo.write_text(
            "22 1 0:21 / / rw,relatime - virtiofs rootfs rw\n"
            "23 22 0:5 / /dev rw,nosuid,relatime - devtmpfs devtmpfs rw\n"
            "30 22 254:16 / /home rw,nosuid,relatime - ext4 /dev/vdb rw\n"
            f"{entry}\n{after}")

    def script(self, arch):
        text = SCRIPT
        for old, new in [
            ("PATH=/usr/sbin:/usr/bin:/sbin:/bin\n", f"PATH={self.tools}:/usr/sbin:/usr/bin:/sbin:/bin\n"),
            ("root=/opt/caudra-node\n", f"root={self.root}\n"),
            ("mountinfo=/proc/self/mountinfo\n", f"mountinfo={self.mountinfo}\n"),
            ("uid=0\n", f"uid={os.getuid()}\n"),
            ("gid=0\n", f"gid={os.getgid()}\n"),
            ("arch=$(uname -m)\n", f"arch={arch}\n"),
        ]:
            self.assertEqual(text.count(old), 1, old)
            text = text.replace(old, new)
        return text

    def run_script(self, action, args, arch="x86_64", env=None):
        return subprocess.run(["sh", "-ec", self.script(arch), "caudra-install-node", action, *args],
                              env=env or {"PATH": os.environ["PATH"]}, capture_output=True, text=True,
                              check=False)

    def stream(self, release, data=None, arch="x86_64"):
        prepared = self.run_script("prepare", release.args(), arch=arch)
        self.assertEqual(prepared.returncode, 0, prepared.stderr)
        staged = Path(prepared.stdout.strip())
        self.assertEqual(staged, self.root / "staging" / "caudra.tar.gz")
        data = release.archive.read_bytes() if data is None else data
        for offset in range(0, len(data), CHUNK):
            with staged.open("ab") as chunk:
                chunk.write(data[offset:offset + CHUNK])

    def install(self, release):
        self.stream(release)
        installed = self.run_script("install", release.args())
        self.assertEqual(installed.returncode, 0, installed.stderr)
        return installed

    def binary(self, tag):
        return self.root / "versions" / tag / "bin" / "caudra"

    def active(self):
        return (self.root / "active").read_text()

    def test_install_activates_the_exact_build_at_fixed_paths(self):
        release = Release(self.base, "v0.3.0-preview.3")
        installed = self.install(release)
        self.assertEqual(installed.stdout, f"{self.binary(release.tag)}\n")
        version = self.root / "versions" / release.tag
        self.assertEqual(self.binary(release.tag).read_bytes(), release.binary)
        self.assertEqual(self.binary(release.tag).stat().st_mode & 0o777, 0o755)
        licenses = version / "share" / "licenses" / "caudra"
        self.assertEqual({path.name: path.read_bytes() for path in licenses.iterdir()}, release.licenses)
        self.assertEqual((licenses / "LICENSE").stat().st_mode & 0o777, 0o644)
        self.assertEqual(self.active(), " ".join(release.args()) + "\n")
        self.assertEqual((self.root / "caudra").resolve(), self.binary(release.tag).resolve())
        self.assertFalse((self.root / "staging").exists())
        checked = self.run_script("check", release.args())
        self.assertEqual((checked.returncode, checked.stdout), (0, installed.stdout))

    def test_check_asks_for_an_installation_without_reading_an_archive(self):
        release = Release(self.base, "v0.3.0")
        self.assertEqual(self.run_script("check", release.args()).returncode, NEEDED)
        self.install(release)
        other = Release(self.base, "v0.3.1")
        self.assertEqual(self.run_script("check", other.args()).returncode, NEEDED)
        rebuilt = release.args(archive_sha256="0" * 64)
        self.assertEqual(self.run_script("check", rebuilt).returncode, NEEDED)
        self.assertEqual(self.run_script("check", release.args()).returncode, 0)

    def test_damage_is_found_at_boot_and_repaired_from_a_new_transfer(self):
        release = Release(self.base, "v0.3.0")
        self.install(release)
        licenses = self.root / "versions" / release.tag / "share" / "licenses" / "caudra"
        for name, damage in [
            ("changed notice", lambda: (licenses / "NOTICE").write_bytes(b"changed\n")),
            ("extra file", lambda: shutil.copy(licenses / "LICENSE", licenses / "extra")),
            ("writable license", lambda: (licenses / "LICENSE").chmod(0o666)),
            ("private binary", lambda: self.binary(release.tag).chmod(0o700)),
            ("missing binary", lambda: self.binary(release.tag).unlink()),
        ]:
            with self.subTest(name):
                damage()
                self.assertEqual(self.run_script("check", release.args()).returncode, NEEDED)
                self.assertEqual(self.run_script("install", release.args()).returncode, NEEDED)
                self.install(release)
                self.assertEqual(self.run_script("check", release.args()).returncode, 0)

    def test_an_interrupted_transfer_keeps_the_active_build(self):
        old = Release(self.base, "v0.3.0")
        self.install(old)
        new = Release(self.base, "v0.3.1")
        data = new.archive.read_bytes()
        self.stream(new, data[:len(data) // 2])
        interrupted = self.run_script("install", new.args())
        self.assertEqual(interrupted.returncode, NEEDED, interrupted.stderr)
        self.assertFalse((self.root / "staging" / "caudra.tar.gz").exists())
        self.assertEqual(self.run_script("install", new.args()).returncode, NEEDED)
        self.assertEqual(self.run_script("check", old.args()).returncode, 0)
        self.install(new)
        self.assertEqual(self.run_script("check", new.args()).returncode, 0)

    def test_leftovers_of_an_interrupted_install_are_replaced(self):
        release = Release(self.base, "v0.3.0")
        self.stream(release)
        work = self.root / "staging" / "work" / "tree" / "bin"
        work.mkdir(parents=True)
        (work / "caudra").write_bytes(b"partial")
        partial = self.root / "versions" / release.tag / "bin"
        partial.mkdir(parents=True)
        (partial / "caudra").write_bytes(release.binary[:100])
        (self.root / "active.new").write_text("stale\n")
        (self.root / "caudra.new").write_text("stale\n")
        installed = self.run_script("install", release.args())
        self.assertEqual(installed.returncode, 0, installed.stderr)
        self.assertEqual(self.run_script("check", release.args()).returncode, 0)
        self.assertFalse((self.root / "active.new").exists())

    def test_the_previous_build_stays_for_rollback_without_an_archive(self):
        first = Release(self.base, "v0.3.0")
        second = Release(self.base, "v0.3.1")
        third = Release(self.base, "v0.3.2")
        self.install(first)
        self.install(second)
        rolled_back = self.run_script("install", first.args())
        self.assertEqual(rolled_back.returncode, 0, rolled_back.stderr)
        self.assertEqual((self.root / "caudra").resolve(), self.binary(first.tag).resolve())
        self.assertEqual(self.active(), " ".join(first.args()) + "\n")
        self.install(third)
        self.assertEqual(sorted(path.name for path in (self.root / "versions").iterdir()),
                         [first.tag, third.tag])
        self.assertEqual(self.run_script("install", second.args()).returncode, NEEDED)

    def test_activation_only_reuses_verified_revisions_without_unpacking(self):
        first = Release(self.base, "v0.3.0+" + "a" * 40)
        second = Release(self.base, "v0.3.0+" + "b" * 40)
        self.install(first)
        self.stream(second)
        self.assertEqual(self.run_script("activate", second.args()).returncode, NEEDED)
        self.assertEqual(self.run_script("check", first.args()).returncode, 0)
        self.assertEqual(self.run_script("install", second.args()).returncode, 0)
        self.assertEqual(self.run_script("activate", first.args()).returncode, 0)
        self.assertEqual(self.run_script("check", first.args()).returncode, 0)
        self.binary(second.tag).write_bytes(b"corrupt")
        self.assertEqual(self.run_script("activate", second.args()).returncode, NEEDED)
        self.assertEqual(self.run_script("check", first.args()).returncode, 0)

    def test_a_failed_install_keeps_the_active_build(self):
        old = Release(self.base, "v0.3.0")
        self.install(old)
        new = Release(self.base, "v0.3.1")
        self.stream(new)
        failed = self.run_script("install", new.args(binary_sha256="0" * 64))
        self.assertEqual(failed.returncode, FAILED)
        self.assertFalse((self.root / "versions" / new.tag).exists())
        self.assertEqual(self.active(), " ".join(old.args()) + "\n")
        self.assertFalse((self.root / "staging" / "work").exists())
        self.assertEqual(self.run_script("check", old.args()).returncode, 0)

    def test_unsafe_archives_are_refused_before_extraction(self):
        release = Release(self.base, "v0.3.0", licenses=expanded_licenses(TARGET))
        outside = self.base / "outside"
        outside.mkdir()
        for name, entries, keep in [
            ("parent", [("../escape", tarfile.REGTYPE, "")], "licenses"),
            ("absolute", [("/etc/passwd", tarfile.REGTYPE, "")], "licenses"),
            ("symlink", [("licenses/link", tarfile.SYMTYPE, "/etc/shadow")], "licenses"),
            ("hard link", [("licenses/hard", tarfile.LNKTYPE, "caudra")], "licenses"),
            ("fifo", [("licenses/fifo", tarfile.FIFOTYPE, "")], "licenses"),
            ("unexpected", [("install.sh", tarfile.REGTYPE, "")], "licenses"),
            ("duplicate", [("caudra", tarfile.REGTYPE, "")], "licenses"),
            ("linked directory", [("licenses", tarfile.SYMTYPE, str(outside)),
                                  ("licenses/NOTICE", tarfile.REGTYPE, "")], "caudra"),
        ]:
            with self.subTest(name):
                archive = io.BytesIO()
                with tarfile.open(release.archive) as source, tarfile.open(fileobj=archive, mode="w:gz") as target:
                    for member in source.getmembers():
                        if member.name == "caudra" or keep == "licenses":
                            target.addfile(member, source.extractfile(member) if member.isfile() else None)
                    for entry, kind, link in entries:
                        info = tarfile.TarInfo(entry)
                        info.type = kind
                        info.linkname = link
                        target.addfile(info, io.BytesIO(b"") if kind == tarfile.REGTYPE else None)
                self.stream(release, archive.getvalue())
                refused = self.run_script("install", release.args(sha256(archive.getvalue())))
                self.assertEqual(refused.returncode, FAILED, refused.stderr)
                self.assertFalse((self.root / "versions" / release.tag).exists())
                self.assertFalse((self.root / "staging" / "work").exists())
                self.assertFalse((self.base / "etc").exists())
                self.assertEqual(list(outside.iterdir()), [])

    def test_only_the_trusted_binary_for_this_cpu_installs(self):
        for name, release, args in [
            ("binary digest", Release(self.base, "v0.3.0"), {"binary_sha256": "0" * 64}),
            ("other CPU", Release(self.base, "v0.3.0", binary=elf(ARM_TARGET)), {}),
            ("dynamic", Release(self.base, "v0.3.0", binary=elf(TARGET, (PT_LOAD, PT_INTERP))), {}),
            ("not ELF", Release(self.base, "v0.3.0", binary=b"#!/bin/sh\necho caudra\n"), {}),
        ]:
            with self.subTest(name):
                self.stream(release)
                refused = self.run_script("install", release.args(**args))
                self.assertEqual(refused.returncode, FAILED, refused.stderr)
                self.assertFalse((self.root / "active").exists())

    def test_arm_computers_take_the_arm_build(self):
        release = Release(self.base, "v0.3.0", target=ARM_TARGET)
        self.assertEqual(self.run_script("prepare", release.args()).returncode, UNSUPPORTED)
        self.stream(release, arch="aarch64")
        installed = self.run_script("install", release.args(), arch="aarch64")
        self.assertEqual(installed.returncode, 0, installed.stderr)

    def test_license_bundles_must_be_complete_and_for_this_target(self):
        compact = compact_licenses(TARGET)
        for name, licenses, status in [
            ("expanded", expanded_licenses(TARGET), 0),
            ("compact for another target", compact_licenses(ARM_TARGET), FAILED),
            ("expanded for another target", expanded_licenses(ARM_TARGET), FAILED),
            ("changed notice", {**compact, "NOTICE": b"changed\n"}, FAILED),
            ("missing notice", {key: value for key, value in compact.items() if key != "NOTICE"}, FAILED),
            ("extra file", {**compact, "extra": b"extra\n"}, FAILED),
            ("corrupt companion", {**compact, "attribution.tar.gz": b"not gzip"}, FAILED),
        ]:
            with self.subTest(name):
                release = Release(self.base, "v0.3.0", licenses=licenses)
                if name == "corrupt companion":
                    manifest = json.loads(licenses["manifest.json"])
                    for entry in manifest["files"]:
                        if entry["path"] == "attribution.tar.gz":
                            entry["sha256"] = sha256(b"not gzip")
                    release = Release(self.base, "v0.3.0", licenses={
                        **licenses,
                        "manifest.json": (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode(),
                    })
                self.stream(release)
                result = self.run_script("install", release.args())
                self.assertEqual(result.returncode, status, result.stderr)

    def test_only_the_computers_own_disk_is_used(self):
        release = Release(self.base, "v0.3.0")
        self.install(release)
        root = self.root
        for name, entry, after, actions in [
            ("missing", "31 22 254:48 / /opt/other rw - ext4 /dev/vdd rw", "", ("check", "install")),
            ("tmpfs", f"31 22 0:40 / {root} rw - tmpfs tmpfs rw", "", ("check", "install")),
            ("bind of a directory", f"31 22 254:32 /node {root} rw - ext4 /dev/vdc rw", "", ("check",)),
            ("home disk", f"31 22 254:16 / {root} rw - ext4 /dev/vdb rw", "", ("check",)),
            ("noexec", f"31 22 254:32 / {root} rw,noexec - ext4 /dev/vdc rw", "", ("check",)),
            ("read-only", f"31 22 254:32 / {root} ro - ext4 /dev/vdc ro", "", ("install",)),
            ("covered", None, f"40 31 0:41 / {root}/versions rw - tmpfs tmpfs rw\n", ("check",)),
            ("covered parent", None, f"40 22 0:41 / {root.parent} rw - tmpfs tmpfs rw\n", ("check",)),
        ]:
            with self.subTest(name):
                self.mount(entry, after)
                for action in actions:
                    self.assertEqual(self.run_script(action, release.args()).returncode, UNSUPPORTED)
        self.mount(f"31 22 254:32 / {root} ro - ext4 /dev/vdc ro")
        self.assertEqual(self.run_script("check", release.args()).returncode, 0)

    def test_prepare_does_not_change_permissions_through_a_link(self):
        release = Release(self.base, "v0.3.0")
        outside = self.base / "outside"
        outside.mkdir(mode=0o700)
        (self.root / "versions").symlink_to(outside)
        result = self.run_script("prepare", release.args())
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(outside.stat().st_mode & 0o777, 0o700)

    def test_arguments_are_exact(self):
        args = ["v0.3.0", TARGET, "a" * 64, "b" * 64]
        for action, values in [
            ("update", args),
            ("check", args[:3]),
            ("check", ["0.3.0", *args[1:]]),
            ("check", ["v0.3.0/../x", *args[1:]]),
            ("check", ["v0.3.0\nv0.3.1", *args[1:]]),
            ("check", ["v0.3.00", *args[1:]]),
            ("check", [args[0], "x86_64-unknown-linux-gnu", *args[2:]]),
            ("check", [*args[:2], "A" * 64, args[3]]),
            ("check", [*args[:3], "b" * 63]),
        ]:
            with self.subTest(action=action, values=values):
                self.assertEqual(self.run_script(action, values).returncode, USAGE)
        self.assertEqual(self.run_script("check", ["v0.3.0", ARM_TARGET, *args[2:]]).returncode,
                         UNSUPPORTED)

    def test_the_callers_environment_is_ignored(self):
        release = Release(self.base, "v0.3.0")
        fake = self.base / "fake"
        fake.mkdir()
        log = self.base / "log"
        for tool in ["sha256sum", "tar", "awk", "find"]:
            (fake / tool).write_text(f"#!/bin/sh\necho {tool} >>{log}\nexit 0\n")
            (fake / tool).chmod(0o755)
        env = {
            "PATH": f"{fake}:{os.environ['PATH']}",
            "TAR_OPTIONS": f"--to-command=touch {self.base}/ran",
            "GZIP": "-S .evil",
            "IFS": "/",
            "CDPATH": str(self.base),
        }
        self.stream(release)
        installed = self.run_script("install", release.args(), env=env)
        self.assertEqual(installed.returncode, 0, installed.stderr)
        self.assertFalse(log.exists())
        self.assertFalse((self.base / "ran").exists())
        self.assertEqual(self.run_script("check", release.args(binary_sha256="0" * 64),
                                         env=env).returncode, NEEDED)


if __name__ == "__main__":
    unittest.main()
