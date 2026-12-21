import json
import runpy
import tempfile
import unittest
from pathlib import Path

SYNC = runpy.run_path(str(Path(__file__).with_name("sync-skillpack.py")))


class SyncTests(unittest.TestCase):
    def test_retiring_an_overlay_preserves_other_hashes(self):
        with tempfile.TemporaryDirectory() as directory:
            pack = SYNC["Pack"]("example", directory, {})
            pack.dest.mkdir()
            pack.translated.mkdir()
            pack.manifest.write_text(json.dumps({"files": {"keep.md": "new"}}))
            pack.translations.write_text(
                json.dumps({"files": {"keep.md": "old", "gone.md": "retired"}})
            )
            (pack.translated / "keep.md").touch()
            self.assertEqual(SYNC["mark"](pack, ["gone.md"]), 0)
            self.assertEqual(SYNC["recorded_translations"](pack), {"keep.md": "old"})

    def test_marking_adds_the_change_notice_to_a_changed_file_once(self):
        notice = "Modified by Caudra."
        cases = {
            "SKILL.md": ("---\nname: x\n---\n\nOld.\n", "---\nname: x\n---\n\nNew.\n"),
            "README.md": ("Old.\n", "New.\n"),
            "run.py": (
                "#!/usr/bin/env python3\nold()\n",
                "#!/usr/bin/env python3\nnew()\n",
            ),
            "same.md": ("Same.\n", "Same.\n"),
        }
        expected = {
            "SKILL.md": f"---\nname: x\n---\n\n<!-- {notice} -->\n\nNew.\n",
            "README.md": f"<!-- {notice} -->\n\nNew.\n",
            "run.py": f"#!/usr/bin/env python3\n# {notice}\nnew()\n",
            "same.md": "Same.\n",
        }
        with tempfile.TemporaryDirectory() as directory:
            pack = SYNC["Pack"]("example", directory, {"change_notice": notice})
            pack.dest.mkdir()
            pack.translated.mkdir()
            pack.manifest.write_text(
                json.dumps({"files": {name: "hash" for name in cases}})
            )
            for name, (upstream, translation) in cases.items():
                (pack.dest / name).write_text(upstream)
                (pack.translated / name).write_text(translation)
            for _ in range(2):
                self.assertEqual(SYNC["mark"](pack, list(cases)), 0)
            for name, text in expected.items():
                self.assertEqual((pack.translated / name).read_text(), text, name)

    def test_missing_input_preserves_previous_copy(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory)
            pack = SYNC["Pack"](
                "example",
                str(source / "crate"),
                {
                    "roots": [
                        {
                            "from": "",
                            "to": "",
                            "files": ["LICENSE"],
                            "trees": ["skills"],
                        }
                    ],
                    "ported_scripts": {"root": "", "files": ["port.ts"]},
                    "version_from": "plugin.json",
                },
            )
            pack.dest.mkdir(parents=True)
            previous = pack.dest / "old.md"
            previous.write_text("original")
            for name in ("skills", "LICENSE", "port.ts", "plugin.json"):
                with self.subTest(name=name):
                    with self.assertRaises(FileNotFoundError):
                        SYNC["sync"](pack, source)
                    self.assertEqual(previous.read_text(), "original")
                    path = source / name
                    if name == "skills":
                        path.mkdir()
                    else:
                        path.touch()


if __name__ == "__main__":
    unittest.main()
