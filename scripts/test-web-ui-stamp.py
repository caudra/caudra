#!/usr/bin/env python3

import importlib.util
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("web-ui-stamp.py")
SPEC = importlib.util.spec_from_file_location("web_ui_stamp", SCRIPT)
if SPEC is None or SPEC.loader is None:
    raise ImportError("Cannot load web-ui-stamp.py")
STAMP = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(STAMP)

# `caudra-serve/src/stamp.rs` pins the same digest for the same tree.
FIXTURE_DIGEST = "476dc7d0ddac7b7df3677a39ab0f83c438b7b98009071a711a73b585cd8ca59a"
FIXTURE_SOURCES = "src"
SOURCES = {"main.tsx": "main\n", "chat/view.tsx": "view\n"}


def inputs() -> tuple[list[str], str]:
    return STAMP.stamp_consts(STAMP.STAMP_SOURCE.read_text())


def fixture(root: Path) -> Path:
    web = root / "web"
    for name in inputs()[0]:
        if name != FIXTURE_SOURCES:
            (web / name).parent.mkdir(parents=True, exist_ok=True)
            (web / name).write_text(name)
    for name, text in SOURCES.items():
        path = web / FIXTURE_SOURCES / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    return web


class WebUiStampTests(unittest.TestCase):
    def test_digest_matches_the_rust_stamp(self) -> None:
        with tempfile.TemporaryDirectory() as root:
            web = fixture(Path(root))
            self.assertEqual(STAMP.sources_digest(web, inputs()[0]), FIXTURE_DIGEST)

    def test_reads_the_inputs_from_the_rust_source(self) -> None:
        names, stamp_file = inputs()
        self.assertIn(FIXTURE_SOURCES, names)
        self.assertTrue(stamp_file)

    def test_writes_the_stamp_into_the_dist(self) -> None:
        with tempfile.TemporaryDirectory() as root:
            web = fixture(Path(root))
            dist = Path(root) / "dist"
            dist.mkdir()
            (dist / STAMP.INDEX).write_text("<!doctype html>")
            subprocess.run(
                [sys.executable, SCRIPT, dist, "--web", web],
                check=True,
                capture_output=True,
            )
            self.assertEqual((dist / inputs()[1]).read_text(), f"{FIXTURE_DIGEST}\n")

    def test_refuses_a_dist_without_a_page(self) -> None:
        with tempfile.TemporaryDirectory() as root:
            web = fixture(Path(root))
            result = subprocess.run(
                [sys.executable, SCRIPT, Path(root), "--web", web],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(result.returncode, 0)


if __name__ == "__main__":
    unittest.main()
