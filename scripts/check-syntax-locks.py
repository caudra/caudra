"""Keep native tree-sitter out of the host and the parity suite on the guest's grammars.

Every host crate parses in the syntax guest, so the root Cargo.lock must resolve no tree-sitter
crate: one that does links native tree-sitter and its C scanners into Caudra again. The parity
suite in workcell/crates/syntax-parity compares the guest against native tree-sitter, which only
means something while both build the same tree-sitter and grammar versions, so its lockfile must
resolve exactly the tree-sitter packages the guest's lockfile does.
"""

import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HOST_LOCK = Path("Cargo.lock")
GUEST_LOCK = Path("workcell/crates/syntax-guest/Cargo.lock")
PARITY_LOCK = Path("workcell/crates/syntax-parity/Cargo.lock")
TREE_SITTER = "tree-sitter"
MISSING = "none"


def is_tree_sitter(name: str) -> bool:
    return name == TREE_SITTER or name.startswith(f"{TREE_SITTER}-")


def tree_sitter_packages(lock: Path) -> dict[str, set[str]]:
    versions: dict[str, set[str]] = {}
    for package in tomllib.loads(lock.read_text(encoding="utf-8")).get("package", []):
        if is_tree_sitter(package["name"]):
            versions.setdefault(package["name"], set()).add(package["version"])
    return versions


def problems(root: Path) -> list[str]:
    found = [
        f"{HOST_LOCK} resolves {name} {', '.join(sorted(versions))}: host crates parse in the "
        "syntax guest and must not link native tree-sitter"
        for name, versions in sorted(tree_sitter_packages(root / HOST_LOCK).items())
    ]
    guest = tree_sitter_packages(root / GUEST_LOCK)
    parity = tree_sitter_packages(root / PARITY_LOCK)
    for name in sorted(guest.keys() | parity.keys()):
        guest_versions = ", ".join(sorted(guest.get(name, ()))) or MISSING
        parity_versions = ", ".join(sorted(parity.get(name, ()))) or MISSING
        if guest_versions != parity_versions:
            found.append(
                f"{name}: {GUEST_LOCK} resolves {guest_versions}, {PARITY_LOCK} "
                f"{parity_versions}; pin the same version in both manifests"
            )
    return found


def main() -> int:
    found = problems(ROOT)
    for problem in found:
        print(problem, file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
