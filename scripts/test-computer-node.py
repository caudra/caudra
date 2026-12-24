import importlib.util
import json
import tarfile
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().with_name("computer-node.py")
SPEC = importlib.util.spec_from_file_location("computer_node", SCRIPT)
if SPEC is None or SPEC.loader is None:
    raise ImportError("Cannot load computer-node.py")
computer_node = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(computer_node)

REVISION = "revision-1"
RUNNING = {
    "id": "cmp_running",
    "name": "dev",
    "state": "running",
    "lifecycle": {"revision": REVISION},
}
STOPPED = {
    "id": "cmp_stopped",
    "name": "old",
    "state": "stopped",
    "lifecycle": {"revision": REVISION},
}
FAKE_CAUDRA = """#!/usr/bin/env python3
import json, pathlib, sys
here = pathlib.Path(__file__).parent
if sys.argv[1:3] == ["computer", "list"]:
    print((here / "computers").read_text(), end="")
else:
    (here / "staged").write_text(json.dumps(sys.argv[1:]))
    sys.exit(int((here / "exit").read_text()))
"""


class ComputerNodeTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.archive = self.root / "node.tar.gz"
        self.archive.write_bytes(b"archive")
        self.caudra = self.root / "caudra"
        self.caudra.write_text(FAKE_CAUDRA)
        self.caudra.chmod(0o755)
        (self.root / "exit").write_text("0")
        (self.root / "computers").write_text(
            "".join(json.dumps(computer) + "\n" for computer in (RUNNING, STOPPED))
        )

    def staged(self, name):
        computer_node.install(str(self.caudra), self.archive, name)
        arguments = json.loads((self.root / "staged").read_text())
        staging = [
            "computer",
            "update",
            "--stage-node",
            str(self.archive),
            "--sha256",
            computer_node.sha256(self.archive),
        ]
        self.assertEqual(arguments[: len(staging)], staging)
        return arguments[len(staging) :]

    def test_without_a_computer_the_build_is_only_staged(self):
        self.assertEqual(self.staged(None), [])

    def test_a_running_computer_restarts_caudra_at_the_revision_it_was_listed_with(
        self,
    ):
        expected = ["--for-computer", RUNNING["id"], "--restart-node", REVISION]
        self.assertEqual(self.staged(RUNNING["name"]), expected)
        self.assertEqual(self.staged(RUNNING["id"]), expected)

    def test_a_stopped_computer_restarts_nothing(self):
        self.assertEqual(
            self.staged(STOPPED["name"]), ["--for-computer", STOPPED["id"]]
        )

    def test_a_refused_archive_and_an_unknown_computer_fail(self):
        (self.root / "exit").write_text("1")
        with self.assertRaises(SystemExit):
            computer_node.install(str(self.caudra), self.archive, None)
        with self.assertRaises(SystemExit):
            computer_node.find_computer(str(self.caudra), "missing")

    def test_the_archive_holds_only_plain_entries(self):
        binary = self.root / "built"
        binary.write_bytes(b"binary")
        bundle = self.root / "licenses-key"
        bundle.mkdir()
        (bundle / "manifest.json").write_text("{}")
        archive = computer_node.pack("x86_64", binary, bundle, self.root)
        with tarfile.open(archive) as tar:
            self.assertEqual(
                tar.getnames(), ["caudra", "licenses", "licenses/manifest.json"]
            )
            self.assertFalse(any(member.pax_headers for member in tar))


if __name__ == "__main__":
    unittest.main()
