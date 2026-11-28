import runpy
import tempfile
import unittest
from pathlib import Path

FUZZ = runpy.run_path(str(Path(__file__).with_name("fuzz-grammars.py")))
PARSER = "#define LANGUAGE_VERSION 15\nconst TSLanguage *tree_sitter_demo(void) {}\n"
UNRECOGNISED = "holds no grammar this script recognises"


def package(name: str, dependencies=()) -> tuple[dict, dict]:
    return {"id": name, "name": name}, {"id": name, "dependencies": list(dependencies)}


class FuzzGrammarsTests(unittest.TestCase):
    def test_only_the_guests_direct_dependencies_are_candidates(self):
        packages, nodes = zip(
            package("guest", ["tree-sitter", "tree-sitter-demo"]),
            package("tree-sitter", ["cc"]),
            package("tree-sitter-demo", ["tree-sitter-language"]),
            package("cc"),
            package("tree-sitter-language"),
        )
        data = {
            "packages": list(packages),
            "resolve": {"root": "guest", "nodes": list(nodes)},
        }
        self.assertEqual(
            [dependency["name"] for dependency in FUZZ["direct_dependencies"](data)],
            ["tree-sitter", "tree-sitter-demo"],
        )

    def test_a_package_holding_a_grammar_is_discovered(self):
        with tempfile.TemporaryDirectory(prefix="grammar fuzz ") as temporary:
            src = Path(temporary) / "src"
            src.mkdir()
            (src / "parser.c").write_text(PARSER)
            [grammar] = FUZZ["discover"]([Path(temporary)])
            self.assertEqual(
                (grammar.name, grammar.abi, grammar.src), ("demo", 15, src)
            )

    def test_a_package_without_a_recognised_grammar_fails_the_run(self):
        with tempfile.TemporaryDirectory(prefix="grammar fuzz ") as temporary:
            (Path(temporary) / "grammar.js").write_text("module.exports = {}\n")
            with self.assertRaises(SystemExit) as failure:
                FUZZ["discover"]([Path(temporary)])
            self.assertIn(UNRECOGNISED, str(failure.exception))

    def test_no_grammars_at_all_fails_the_run(self):
        with self.assertRaises(SystemExit) as failure:
            FUZZ["discover"]([])
        self.assertEqual(str(failure.exception), FUZZ["NO_GRAMMARS"])


if __name__ == "__main__":
    unittest.main()
