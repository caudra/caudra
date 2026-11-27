"""Keep every build of a workspace crate in one feature configuration.

Cargo only turns on the features a dev-dependency asks for when the build includes test targets.
A dev-dependency that enables features on a workspace member therefore gives that member, and every
crate that depends on it, a second configuration: `cargo nextest run --workspace` compiles one,
`cargo run -p caudra-docgen` or `cargo nextest run -p <crate>` another. Test hooks that other crates'
tests need go behind `#[cfg(debug_assertions)]` instead.

Normal and build dependencies split a member the same way when two members ask it for different
features: a build that selects only one of them compiles the member, and every crate above it, with
that one's features. Every member that depends on another member asks for the same features, which
the root `[workspace.dependencies]` declares once.
"""

import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEV = "dev"
BANNED_FEATURE = "test-support"
DEFAULT_FEATURE = "default"
FIX = "gate the test hooks on #[cfg(debug_assertions)] instead"
UNIFY = "declare the features once in the root [workspace.dependencies] and drop the member's own list"


def metadata(root: Path) -> dict:
    return json.loads(
        subprocess.run(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--offline"],
            cwd=root,
            stdout=subprocess.PIPE,
            text=True,
            check=True,
        ).stdout
    )


def requested(dependency: dict) -> frozenset[str]:
    defaults = {DEFAULT_FEATURE} if dependency["uses_default_features"] else set()
    return frozenset(dependency["features"]) | defaults


def expand(package: dict, features: frozenset[str]) -> frozenset[str]:
    enabled: set[str] = set()
    pending = list(features)
    while pending:
        feature = pending.pop()
        if feature in enabled:
            continue
        enabled.add(feature)
        pending += [
            entry
            for entry in package["features"].get(feature, [])
            if "/" not in entry and not entry.startswith("dep:")
        ]
    return frozenset(enabled)


def member_dependencies(package: dict, members: dict) -> dict[str, dict]:
    return {
        dependency.get("rename") or dependency["name"]: dependency
        for dependency in package["dependencies"]
        if dependency["kind"] != DEV and dependency["name"] in members
    }


def member_requests(packages: list[dict], root: Path) -> list[str]:
    members = {package["name"]: package for package in packages}
    requests: dict[str, dict[Path, frozenset[str]]] = {}
    for package in packages:
        manifest = Path(package["manifest_path"]).relative_to(root)
        for dependency in member_dependencies(package, members).values():
            requests.setdefault(dependency["name"], {})[manifest] = requested(
                dependency
            )
    changed = True
    while changed:
        changed = False
        for name, by_manifest in list(requests.items()):
            package = members[name]
            manifest = Path(package["manifest_path"]).relative_to(root)
            dependencies = member_dependencies(package, members)
            for features in set(by_manifest.values()):
                for feature in expand(package, features):
                    for entry in package["features"].get(feature, []):
                        dependency_name, _, enabled = entry.partition("/")
                        dependency = dependencies.get(dependency_name.removesuffix("?"))
                        if not enabled or not dependency:
                            continue
                        asked = requests[dependency["name"]]
                        if enabled not in asked[manifest]:
                            asked[manifest] |= {enabled}
                            changed = True
    found = []
    for name, by_manifest in sorted(requests.items()):
        by_features: dict[frozenset[str], list[str]] = {}
        for manifest, features in by_manifest.items():
            by_features.setdefault(expand(members[name], features), []).append(
                str(manifest)
            )
        if len(by_features) > 1:
            asks = "; ".join(
                f"{', '.join(sorted(manifests))}: {', '.join(sorted(features)) or 'no features'}"
                for features, manifests in sorted(
                    by_features.items(), key=lambda item: sorted(item[0])
                )
            )
            found.append(
                f"{name} gets different features from its dependents ({asks}), so builds that "
                f"select only some of them compile {name} and every crate above it twice; {UNIFY}"
            )
    return found


def problems(packages: list[dict], root: Path) -> list[str]:
    members = {package["name"]: package for package in packages}
    found = member_requests(packages, root)
    for package in packages:
        manifest = Path(package["manifest_path"]).relative_to(root)
        if BANNED_FEATURE in package["features"]:
            found.append(f"{manifest}: declares the `{BANNED_FEATURE}` feature; {FIX}")
        normal_defaults = {
            dependency["name"]: dependency["uses_default_features"]
            for dependency in package["dependencies"]
            if dependency["kind"] != DEV
        }
        for dependency in package["dependencies"]:
            name = dependency["name"]
            if dependency["kind"] != DEV or name not in members:
                continue
            if dependency["features"]:
                features = ", ".join(dependency["features"])
                found.append(
                    f"{manifest}: dev-dependency {name} turns on {features}, so {name} and "
                    f"every crate above it build twice; {FIX}"
                )
            has_defaults = bool(members[name]["features"].get(DEFAULT_FEATURE))
            if (
                has_defaults
                and dependency["uses_default_features"]
                and normal_defaults.get(name, True) is False
            ):
                found.append(
                    f"{manifest}: dev-dependency {name} turns on its default features, which "
                    f"the normal dependency leaves off; {FIX}"
                )
    return found


def main() -> int:
    found = problems(metadata(ROOT)["packages"], ROOT)
    for problem in found:
        print(problem, file=sys.stderr)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
