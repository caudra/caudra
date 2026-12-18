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
