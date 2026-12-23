import base64
import io
import json
import os
import runpy
import stat
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch


HELPER = runpy.run_path(str(Path(__file__).with_name("initial-home.py")))
LIMIT = HELPER["MAX_FILE"]


def index(rows):
    return {row["path"]: row for row in rows}


class InitialHome(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name)
        self.initial = self.base / "initial"
        self.initial.mkdir()
        self.initial.chmod(0o755)
        self.draft = self.base / "draft"
        self.draft.mkdir()

    def call(self, action, **args):
        return HELPER["handle"](self.initial, self.draft, dict(action=action, **args))

    def entries(self, area="initial"):
        return index(self.call("list", area=area)["entries"])

    def write(self, path, data, expected=None, executable=False):
        return self.call("write", path=path, expected=expected, executable=executable,
                         content=base64.b64encode(data).decode())

    def test_edit_dotfiles_and_reject_stale_changes(self):
        self.call("mkdir", path=".config")
        path = ".config/run"
        first = index(self.write(path, b"\x00\xff")["entries"])
        self.assertIn("warning", first[path])
        self.assertIn("error", self.write(path, b"new"))
        token = first[path]["token"]
        read = self.call("read", area="initial", path=path, token=token)
        self.assertEqual(base64.b64decode(read["content"]), b"\x00\xff")
        updated = index(self.write(path, b"echo hi", token, True)["entries"])
        self.assertEqual(updated, self.entries())
        self.assertTrue(updated[path]["executable"])
        self.assertEqual(stat.S_IMODE((self.initial / path).stat().st_mode), 0o755)
        self.assertIn("error", self.write(path, b"other", token))
        self.assertIn("error", self.call("read", area="initial", path=path, token=token))
        self.assertIn("error", self.call("remove", path=".config", token=first[".config"]["token"]))
        moved = self.call("rename", path=".config", to="bin", token=updated[".config"]["token"])
        self.assertEqual(index(moved["entries"]), self.entries())
        self.assertEqual((self.initial / "bin/run").read_bytes(), b"echo hi")
        self.assertEqual(self.call("remove", path="bin", token=self.entries()["bin"]["token"]), {"entries": []})

    def test_new_file_and_rename_never_clobber_a_racing_destination(self):
        entry = index(self.write("old", b"old")["entries"])["old"]
        destination = self.initial / "new"

        def race(src, name, dst, target):
            destination.write_text("concurrent")
            HELPER["move_new"](src, name, dst, target)

        with patch.dict(HELPER["handle"].__globals__, move_new=race):
            self.assertIn("error", self.call("rename", path="old", token=entry["token"], to="new"))
            self.assertEqual(destination.read_text(), "concurrent")
            destination.unlink()
            self.assertIn("error", self.write("new", b"replacement"))
        self.assertEqual(destination.read_text(), "concurrent")
        self.assertEqual(set(self.entries()), {"old", "new"})

    def test_initial_tokens_survive_recreation_but_draft_tokens_bind_identity(self):
        self.write(".bashrc", b"alias ll=ls")
        source = self.draft / ".bashrc"
        source.write_bytes((self.initial / ".bashrc").read_bytes())
        initial, draft = self.entries(), self.entries("draft")
        for root in (self.initial, self.draft):
            path = root / ".bashrc"
            new = root / "replacement"
            new.write_bytes(path.read_bytes())
            new.chmod(path.stat().st_mode)
            new.replace(path)
        self.assertEqual(self.entries(), initial)
        self.assertNotEqual(self.entries("draft"), draft)

    def test_reject_unsafe_paths_and_malformed_requests(self):
        for path in ("", ".", "..", "./a", "../a", "a/../b", "a//b", "/etc/skel/a", "a/", "a\\b",
                     "a\x00b", "a\nb", "a\u202eb", "a" * 256, "a/" * 32 + "b", ".SSH/key", ".env.local"):
            with self.subTest(path=path):
                self.assertIn("error", self.write(path, b"data"))
        self.assertIn("error", self.call("mkdir", area="draft", path="a"))
        self.assertIn("error", self.call("list", area="initial", initial=str(self.base)))
        self.assertIn("error", self.call("write", path="a", expected=None, content="!", executable=True))
        self.assertIn("error", self.write("a", b"data", executable=1))
        self.assertFalse(list(self.initial.iterdir()))

    def test_do_not_follow_links_or_open_special_or_private_files(self):
        outside = self.base / "outside"
        outside.write_text("private")
        (self.draft / "sym").symlink_to(outside)
        (self.draft / "hard").hardlink_to(outside)
        os.mkfifo(self.draft / "fifo")
        for name in (".ssh", ".gnupg", ".cache", "chromium", "keyrings", ".aws", "Documents", ".caudra-managed"):
            (self.draft / name).mkdir()
            (self.draft / name / "hidden").write_text("private")
        for name in (".env", "fish_history", "credentials.json", ".git-credentials", "id_ed25519", "saved.pem"):
            (self.draft / name).write_text("private")
        with patch.object(HELPER["Tree"], "read", side_effect=AssertionError):
            entries = self.entries("draft")
            self.assertEqual(len(entries), len(list(self.draft.iterdir())))
            self.assertTrue(all(row["kind"] == "excluded" and not row["token"] for row in entries.values()))
            self.assertIn("error", self.call("read", area="draft", path=".ssh/hidden", token=""))
            self.assertIn("error", self.call("read", area="draft", path=".caudra-managed/hidden", token=""))
            self.assertIn("error", self.call("mkdir", area="initial", path=".caudra-managed"))
        (self.initial / "folder").symlink_to(self.base)
        (self.initial / "hard").hardlink_to(outside)
        self.assertIn("error", self.write("folder/outside", b"changed"))
        self.assertIn("error", self.write("hard", b"changed"))
        self.assertEqual(outside.read_text(), "private")
        self.initial = self.initial / "folder"
        self.assertIn("error", self.call("list", area="initial"))

    def test_exclude_another_mount_even_on_the_same_device(self):
        (self.draft / "folder").mkdir()
        (self.draft / "folder/hidden").write_text("private")
        (self.draft / "file").write_text("private")
        root = self.draft.stat().st_ino
        with patch.dict(HELPER["handle"].__globals__, mount_id=lambda fd: int(os.fstat(fd).st_ino == root)):
            entries = self.entries("draft")
            self.assertEqual(set(entries), {"folder", "file"})
            self.assertTrue(all(entry["kind"] == "excluded" for entry in entries.values()))
            self.assertIn("error", self.call("review", paths=["folder/hidden"]))

    def test_symlink_swap_after_stat_is_rejected_before_reading(self):
        file = self.draft / "normal"
        file.write_text("old")
        outside = self.base / "outside"
        outside.write_text("private")
        real_open = os.open

        def swap(path, flags, **kwargs):
            if flags & os.O_PATH:
                file.unlink()
                file.symlink_to(outside)
            self.assertFalse(str(path).startswith("/proc/self/fd/"))
            return real_open(path, flags, **kwargs)

        with patch("os.open", side_effect=swap):
            result = self.call("list", area="draft")
        self.assertEqual(result, {"error": HELPER["STALE"]})

    def test_import_only_checked_files_with_implicit_parents_and_explicit_exclusions(self):
        folder = self.draft / ".config/autostart"
        folder.mkdir(parents=True)
        script = folder / "run.desktop"
        script.write_text("Exec=example")
        script.chmod(0o6700)
        (folder / "other").write_text("not selected")
        (folder / "passwords").write_text("private")
        (folder / "notes").write_text("-----BEGIN OPENSSH PRIVATE KEY-----")
        review = self.call("review", paths=[".config"])
        self.assertEqual(set(index(review["exclusions"])), {".config/autostart/passwords", ".config/autostart/notes"})
        file = index(review["changes"])[".config/autostart/run.desktop"]
        self.assertIn("warning", file)
        self.assertIn("error", self.call("import", changes=[dict(file, warning="")]))
        self.assertFalse(list(self.initial.iterdir()))
        result = self.call("import", changes=[file])
        self.assertEqual(index(result["entries"]), self.entries())
        self.assertEqual(set(self.entries()), {".config", ".config/autostart", file["path"]})
        installed = self.initial / file["path"]
        self.assertEqual(stat.S_IMODE(installed.stat().st_mode), 0o755)
        self.assertEqual(installed.read_bytes(), script.read_bytes())
        self.assertEqual(stat.S_IMODE(script.stat().st_mode), 0o6700)

    def test_review_conflicts_and_revalidate_entire_selection_before_writing(self):
        for name in ("a", "b"):
            (self.draft / name).write_text("updated")
        self.write("b", b"original")
        changes = self.call("review", paths=["a", "b"])["changes"]
        conflict = index(changes)["b"]
        for area, key, content in (("draft", "source", b"updated"), ("initial", "destination", b"original")):
            read = self.call("read", path="b", area=area, token=conflict[key])
            self.assertEqual(base64.b64decode(read["content"]), content)
        self.write("b", b"changed", conflict["destination"])
        self.assertIn("error", self.call("import", changes=changes))
        self.assertNotIn("a", self.entries())
        current = self.call("review", paths=["a", "b"])["changes"]
        (self.draft / "b").write_text("another")
        self.assertIn("error", self.call("import", changes=current))
        self.assertNotIn("a", self.entries())
        self.call("import", changes=[index(current)["a"]])
        self.assertEqual((self.initial / "b").read_bytes(), b"changed")
        self.assertEqual((self.initial / "a").read_bytes(), b"updated")

    def test_directory_review_does_not_authorize_later_additions_or_type_changes(self):
        folder = self.draft / "folder"
        folder.mkdir()
        (folder / "one").write_text("one")
        changes = self.call("review", paths=["folder"])["changes"]
        (folder / "two").write_text("two")
        self.assertIn("error", self.call("import", changes=changes))
        self.assertFalse(list(self.initial.iterdir()))
        changes = self.call("review", paths=["folder"])["changes"]
        self.call("import", changes=[index(changes)["folder"]])
        self.assertEqual(set(self.entries()), {"folder"})
        self.write("folder/one", b"existing")
        (folder / "one").unlink()
        (folder / "one").mkdir()
        self.assertIn("error", self.call("review", paths=["folder"]))

    def test_limits_and_secret_errors_do_not_leak_data_or_change_files(self):
        self.assertIn("entries", self.write("fits", b"a" * LIMIT))
        self.assertIn("error", self.write("large", b"a" * (LIMIT + 1)))
        self.assertIn("error", self.write("larger", b"a" * HELPER["MAX_REQUEST"]))
        denied = self.write("private-name", b"export API_KEY=private-value")
        self.assertIn("error", denied)
        self.assertNotIn("private-", str(denied))
        self.assertEqual(set(self.entries()), {"fits"})
        folder = self.draft / "many"
        folder.mkdir()
        for i in range(HELPER["MAX_CHANGES"]):
            (folder / str(i)).touch()
        self.assertEqual(len(self.entries("draft")), HELPER["MAX_CHANGES"] + 1)
        self.assertIn("error", self.call("review", paths=["many"]))

    def test_response_bound_is_checked_before_mutation(self):
        with patch.dict(HELPER["handle"].__globals__, MAX_RESPONSE=100):
            result = self.write("too-large", b"ok")
        self.assertEqual(result, {"error": HELPER["TOO_LARGE"]})
        self.assertFalse(list(self.initial.iterdir()))

    def test_main_bounds_input_and_uses_exclusive_private_output_only(self):
        out = self.base / "output"
        real_open = os.open
        data = io.BytesIO(b"x" * (HELPER["MAX_REQUEST"] + 2))
        logs = io.StringIO()
        with (patch("sys.argv", ["-c", "/dev/shm/caudra-home-test", "kali"]),
              patch("sys.stdin", buffer=data),
              patch("os.open", side_effect=lambda _, flags, mode: real_open(out, flags, mode)),
              redirect_stdout(logs), redirect_stderr(logs)):
            HELPER["main"]()
            with self.assertRaises(SystemExit):
                HELPER["main"]()
        self.assertFalse(logs.getvalue())
        self.assertEqual(data.tell(), HELPER["MAX_REQUEST"] + 1)
        self.assertEqual(stat.S_IMODE(out.stat().st_mode), 0o600)
        self.assertIn("error", json.loads(out.read_bytes()))

    def test_main_serves_the_home_of_the_named_user(self):
        handled = []
        with (patch("sys.argv", ["-c", "/dev/shm/caudra-home-test", "kali"]),
              patch("sys.stdin", buffer=io.BytesIO(b"{}")),
              patch("os.open", return_value=os.open(os.devnull, os.O_WRONLY)),
              patch.dict(HELPER["main"].__globals__,
                         handle=lambda *args: handled.append(args[:2]) or {})):
            HELPER["main"]()
        self.assertEqual(handled, [("/etc/skel", "/home/kali")])

    def test_main_refuses_a_malformed_user_before_writing(self):
        for user in ("Kali", "../root", "kali/x", ""):
            with (self.subTest(user=user),
                  patch("sys.argv", ["-c", "/dev/shm/caudra-home-test", user]),
                  patch("os.open") as opened,
                  self.assertRaises(SystemExit)):
                HELPER["main"]()
            opened.assert_not_called()


if __name__ == "__main__":
    unittest.main()
