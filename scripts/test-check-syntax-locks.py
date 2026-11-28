import runpy
import tempfile
import unittest
from pathlib import Path

LOCKS = runpy.run_path(str(Path(__file__).with_name("check-syntax-locks.py")))
HOST_LOCK = LOCKS["HOST_LOCK"]
GUEST_LOCK = LOCKS["GUEST_LOCK"]
PARITY_LOCK = LOCKS["PARITY_LOCK"]
NATIVE = "must not link native tree-sitter"
PIN = "pin the same version in both manifests"
GRAMMARS = (("tree-sitter", "0.27.1"), ("tree-sitter-rust", "0.24.2"))


def lock(packages) -> str:
    return "version = 4\n" + "".join(
        f'\n[[package]]\nname = "{name}"\nversion = "{version}"\n'
        for name, version in packages
    )


class CheckSyntaxLocksTests(unittest.TestCase):
    def problems(self, host=(), guest=GRAMMARS, parity=GRAMMARS):
        with tempfile.TemporaryDirectory(prefix="syntax locks ") as temporary:
            root = Path(temporary)
            for path, packages in (
                (HOST_LOCK, host),
                (GUEST_LOCK, guest),
                (PARITY_LOCK, parity),
            ):
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_text(lock(packages), encoding="utf-8")
            return LOCKS["problems"](root)

    def test_matching_locks_and_a_host_without_tree_sitter_pass(self):
        self.assertEqual(self.problems(host=(("serde", "1.0.0"),)), [])

    def test_tree_sitter_in_the_host_lock_is_refused_by_name(self):
        for name in ("tree-sitter", "tree-sitter-language", "tree-sitter-rust"):
            with self.subTest(name=name):
                [problem] = self.problems(host=((name, "1.0.0"),))
                self.assertIn(f"{name} 1.0.0", problem)
                self.assertIn(NATIVE, problem)

    def test_only_tree_sitter_and_its_dashed_crates_count(self):
        self.assertEqual(self.problems(host=(("tree-sitterish", "1.0.0"),)), [])

    def test_a_version_mismatch_names_both_versions(self):
        [problem] = self.problems(
            parity=(("tree-sitter", "0.27.1"), ("tree-sitter-rust", "0.24.3"))
        )
        self.assertIn("tree-sitter-rust", problem)
        self.assertIn(f"{GUEST_LOCK} resolves 0.24.2", problem)
        self.assertIn(f"{PARITY_LOCK} 0.24.3", problem)
        self.assertIn(PIN, problem)

    def test_a_grammar_only_one_lock_resolves_is_refused(self):
        for guest, parity, missing in (
            (GRAMMARS, GRAMMARS[:1], PARITY_LOCK),
            (GRAMMARS[:1], GRAMMARS, GUEST_LOCK),
        ):
            with self.subTest(missing=missing):
                [problem] = self.problems(guest=guest, parity=parity)
                self.assertIn("tree-sitter-rust", problem)
                self.assertIn("none", problem)
                self.assertIn(str(missing), problem)


if __name__ == "__main__":
    unittest.main()
