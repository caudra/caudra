"""Build a fail-closed, offline-readable attribution bundle using Cargo and stdlib.

Every graph uses default features: the artifact for its release target, and the
separately locked QuickJS and tree-sitter guests for wasm32-unknown-unknown, matching
build-js-guest.py and build-syntax-guest.py. The mobile transport embeds no guest, so it
has the first only.
This inventories distributed dependency source and Rust standard-library/runtime
notices, not system libraries or compiler build tools, and is not legal clearance.
"""

import argparse
import gzip
import hashlib
import io
import json
import os
import re
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from html.parser import HTMLParser
from pathlib import Path, PurePosixPath
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parent.parent
POLICY = Path(__file__).with_name("attribution-policy.json")
GUESTS = (
    ("guest", Path("workcell/crates/js-guest/Cargo.toml"), "workcell-js-guest"),
    (
        "syntax-guest",
        Path("workcell/crates/syntax-guest/Cargo.toml"),
        "workcell-syntax-guest",
    ),
)
GUEST_TARGET = "wasm32-unknown-unknown"
# The Android app's native library, which embeds no guest.
MOBILE_PACKAGE = "caudra-mobile-transport"
EXCLUDED_DIRS = {".git", "target", "__pycache__", ".venv", "node_modules"}
BINARY_DISTRIBUTION = "binary-artifact"
WEB_UI_FEATURE = "web-ui"
COMPACT_LABEL = "CAUDRA-ATTRIBUTION compact-v2"
EVIDENCE_ARCHIVE = "attribution.tar.gz"
RUST_RUNTIME_REPORT = "COPYRIGHT-library.html"
RUST_RUNTIME_SCOPE = "Upstream Rust library-wide notices, preserved as supplied: conservative across targets, not a per-artifact link map. Canonical license texts do not by their presence alone imply applicability."
LICENSE_NAME = re.compile(
    r"licen[cs]e|copying|copyright|notice|authors|patents|credits|contributors|thanks",
    re.IGNORECASE,
)
REVIEW_REQUIRED = {"aws-lc-sys", "ring", "two-face"}
NATIVE_SUFFIXES = {".c", ".h", ".cc", ".cpp", ".hpp", ".s", ".asm"}
NATIVE_COMMENT = re.compile(
    rb"/\*.*?\*/|(?m:^\s*//[^\n]*(?:\n\s*//[^\n]*)*)", re.DOTALL
)
ASSEMBLY_COMMENT = re.compile(rb"(?m)^\s*[#;][^\n]*(?:\n\s*[#;][^\n]*)*")
LEGAL_TEXT = re.compile(
    rb"copyright|licen[cs]e|public domain|permission (?:is hereby granted|to use)",
    re.IGNORECASE,
)
EVIDENCE = {
    "MIT": ("permission is hereby granted, free of charge", "without warranty"),
    "MIT-0": ("permission is hereby granted, free of charge", "without warranty"),
    "Apache-2.0": ("apache license", "version 2.0", "end of terms and conditions"),
    "Apache-2.0 WITH LLVM-exception": ("apache license", "llvm exceptions"),
    "ISC": (
        "permission to use, copy, modify",
        "for any purpose",
        "the software is provided",
    ),
    "BSD-2-Clause": (
        "redistribution and use in source and binary forms",
        "this software is provided",
    ),
    "BSD-3-Clause": (
        "redistribution and use in source and binary forms",
        "neither the name",
    ),
    "0BSD": (
        "permission to use, copy, modify",
        "for any purpose",
        "the software is provided",
    ),
    "Zlib": (
        "this software is provided",
        "the origin of this software must not be misrepresented",
    ),
    "BSL-1.0": (
        "boost software license",
        "version 1.0",
        "permission is hereby granted",
    ),
    "Unlicense": (
        "this is free and unencumbered software released into the public domain",
    ),
    "CC0-1.0": ("creative commons", "cc0", "waiver"),
    "MPL-2.0": (
        "mozilla public license",
        "2.0",
        "3.1. distribution of source form",
        "10. versions of the license",
    ),
    "Unicode-3.0": ("unicode", "permission is hereby granted", "data files"),
    "Unicode-DFS-2016": ("unicode", "permission is hereby granted", "data files"),
    "BlueOak-1.0.0": ("blue oak model license", "1.0.0"),
    "CDLA-Permissive-2.0": ("community data license agreement", "permissive", "2.0"),
    "WTFPL": ("do what the fuck you want to public license", "version 2"),
    "curl": (
        "permission to use, copy, modify, and distribute this software",
        "except as contained in this notice",
        "prior written authorization of the copyright holder",
    ),
}


class AttributionError(Exception):
    pass


class RuntimeLinks(HTMLParser):
    def __init__(self):
        super().__init__()
        self.licenses = set()

    def handle_starttag(self, tag, attrs):
        if tag == "base":
            raise AttributionError(
                "Rust runtime report must not override its offline base path"
            )
        for name, value in attrs:
            if name not in {"href", "src"} or not value:
                continue
            link = urlsplit(value)
            if tag == "a" and name == "href" and link.scheme in {"http", "https"}:
                continue
            if link.scheme or link.netloc:
                raise AttributionError(
                    f"Rust runtime report has unsupported resource link: {value}"
                )
            if not link.path:
                continue
            path = safe_relative(unquote(link.path))
            if path.as_posix() == RUST_RUNTIME_REPORT:
                continue
            if (
                len(path.parts) != 2
                or path.parts[0] != "licenses"
                or path.suffix != ".txt"
            ):
                raise AttributionError(
                    f"Rust runtime report has unexpected local link: {value}"
                )
            self.licenses.add(path.as_posix())


def digest(data):
    return hashlib.sha256(data).hexdigest()


def safe_relative(value):
    path = PurePosixPath(value)
    if (
        not path.parts
        or path.is_absolute()
        or ".." in path.parts
        or "\\" in value
        or ":" in value
    ):
        raise AttributionError(f"Unsafe relative path: {value!r}")
    return path


def regular_file(path):
    if path.is_symlink():
        raise AttributionError(f"Refusing symlink: {path}")
    if not path.is_file():
        raise AttributionError(f"Missing regular file: {path}")
    return path.read_bytes()


def confined_file(root, relative):
    relative = safe_relative(relative)
    path = root
    for part in relative.parts:
        path = path / part
        if path.is_symlink():
            raise AttributionError(f"Refusing symlink: {path}")
    if not path.is_file():
        raise AttributionError(f"Missing regular file: {path}")
    return path


def files(root, excluded=EXCLUDED_DIRS, linked=frozenset()):
    """Every regular file under `root`. A symlink fails closed, unless it is a
    link to a file at a path relative to `root` that the policy reviewed as a
    link to a notice it supplies (`linked`), which is skipped."""
    if root.is_symlink():
        raise AttributionError(f"Refusing symlink: {root}")
    if not root.is_dir():
        raise AttributionError(f"Missing source directory: {root}")

    def unreadable(error):
        raise AttributionError(f"Cannot inventory source directory: {error}") from error

    result = []
    for directory, dirs, names in os.walk(root, followlinks=False, onerror=unreadable):
        parent = Path(directory)
        links = set()
        for name in dirs + names:
            path = parent / name
            if path.is_symlink():
                if path.relative_to(root).as_posix() not in linked or path.is_dir():
                    raise AttributionError(f"Refusing symlink: {path}")
                links.add(name)
        dirs[:] = sorted(d for d in dirs if d not in excluded and d not in links)
        for name in names:
            if name in excluded or name in links:
                continue
            path = parent / name
            if not stat.S_ISREG(path.stat().st_mode):
                raise AttributionError(f"Refusing non-regular file: {path}")
            safe_relative(path.relative_to(root).as_posix())
            result.append(path)
    return sorted(result)


def license_files(root, owned=False, linked=frozenset()):
    if owned:
        result = []
        for path in sorted(root.iterdir()):
            if LICENSE_NAME.search(path.name) and path.name != "THIRD_PARTY_LICENSES":
                if path.is_symlink():
                    raise AttributionError(f"Refusing symlink: {path}")
                result.extend(files(path) if path.is_dir() else [path])
        return result
    return [
        p
        for p in files(root, linked=linked)
        if any(LICENSE_NAME.search(part) for part in p.relative_to(root).parts)
    ]


def choose_license(expression, text, reviewed=frozenset()):
    """The preferred licence option in `expression` that `text` evidences.

    `reviewed` names licences a reviewer matched to this exact text, so they
    need neither an EVIDENCE entry nor its phrases.
    """
    if not expression:
        raise AttributionError("Missing SPDX license expression")
    expression = expression.replace("/", " OR ").replace("MPL-2.0+", "MPL-2.0")
    tokens = re.findall(r"\(|\)|[^\s()]+", expression)
    position = 0
    normalized = " ".join(re.sub(r"(?m)^\s*(?://|\*)\s?", "", text).lower().split())

    def atom():
        nonlocal position
        if position >= len(tokens):
            raise AttributionError(f"Incomplete SPDX expression: {expression}")
        token = tokens[position]
        position += 1
        if token == "(":
            options = alternatives()
            if position >= len(tokens) or tokens[position] != ")":
                raise AttributionError(f"Unclosed SPDX expression: {expression}")
            position += 1
            return options
        if position < len(tokens) and tokens[position] == "WITH":
            if position + 1 >= len(tokens):
                raise AttributionError(f"Missing SPDX exception: {expression}")
            token += " WITH " + tokens[position + 1]
            position += 2
        if token not in EVIDENCE and token not in reviewed:
            raise AttributionError(f"Unreviewed SPDX license: {token}")
        return [{token}]

    def conjunction():
        nonlocal position
        options = atom()
        while position < len(tokens) and tokens[position] == "AND":
            position += 1
            right = atom()
            options = [left | r for left in options for r in right]
        return options

    def alternatives():
        nonlocal position
        options = conjunction()
        while position < len(tokens) and tokens[position] == "OR":
            position += 1
            options += conjunction()
        return options

    options = alternatives()
    if position != len(tokens):
        raise AttributionError(f"Invalid SPDX expression: {expression}")
    supported = [
        option
        for option in options
        if all(
            item in reviewed or all(phrase in normalized for phrase in EVIDENCE[item])
            for item in option
        )
    ]
    if not supported:
        raise AttributionError(f"Missing license text evidence for {expression}")
    return sorted(
        min(
            supported,
            key=lambda option: ("MPL-2.0" in option, len(option), sorted(option)),
        )
    )


def tree_ids(tree, packages):
    selected = set()
    for line in tree.splitlines():
        line = line.removesuffix(" (*)").replace(" (proc-macro)", "")
        match = re.fullmatch(r"(\S+) v(\S+)(?: \((.+)\))?", line)
        if not match:
            raise AttributionError(f"Unrecognized cargo tree row: {line!r}")
        name, version, location = match.groups()
        candidates = [
            p for p in packages if p["name"] == name and p["version"] == version
        ]
        if location is None:
            candidates = [
                p for p in candidates if (p["source"] or "").startswith("registry+")
            ]
        elif location.startswith("/") or re.match(r"^[A-Za-z]:", location):
            candidates = [
                p
                for p in candidates
                if Path(p["manifest_path"]).parent == Path(location)
            ]
        else:
            candidates = [
                p
                for p in candidates
                if (p["source"] or "").removeprefix("git+").startswith(location)
            ]
        if len(candidates) != 1:
            raise AttributionError(
                f"Cannot identify cargo tree package uniquely: {line}"
            )
        selected.add(candidates[0]["id"])
    return selected


def tree_edges(tree, packages):
    stack, edges, identifiers = [], set(), {}
    for line in tree.splitlines():
        match = re.fullmatch(r"(\d+)(.+)", line)
        if not match:
            raise AttributionError(f"Missing cargo tree depth: {line!r}")
        depth, label = int(match[1]), match[2]
        if depth > len(stack) or (depth == 0 and stack):
            raise AttributionError(f"Invalid cargo tree depth: {line!r}")
        if label not in identifiers:
            identifiers[label] = next(iter(tree_ids(label, packages)))
        package_id = identifiers[label]
        if depth:
            edges.add((stack[depth - 1], package_id))
        stack[depth:] = [package_id]
    return set(identifiers.values()), sorted(edges)


def rust_environment(repository):
    environment = os.environ.copy()
    environment["CARGO_TERM_COLOR"] = "never"
    channel = tomllib.loads(regular_file(repository / "rust-toolchain.toml").decode())[
        "toolchain"
    ]["channel"]
    environment.setdefault("RUSTUP_TOOLCHAIN", channel)
    return environment


def load_graph(manifest, package, target, features=()):
    manifest = manifest.resolve()
    environment = rust_environment(ROOT)
    common = ["--locked", "--offline", "--manifest-path", str(manifest)]
    if features:
        common += ["--features", ",".join(features)]
    metadata = json.loads(
        subprocess.check_output(
            [
                "cargo",
                "metadata",
                "--format-version",
                "1",
                "--filter-platform",
                target,
                *common,
            ],
            text=True,
            encoding="utf-8",
            errors="strict",
            cwd=manifest.parent,
            env=environment,
        )
    )
    roots = [
        p for p in metadata["packages"] if p["name"] == package and p["source"] is None
    ]
    if len(roots) != 1:
        raise AttributionError(f"Expected exactly one local package named {package}")
    tree = subprocess.check_output(
        [
            "cargo",
            "tree",
            "--package",
            package,
            "--target",
            target,
            "--edges",
            "normal,build",
            "--prefix",
            "depth",
            "--format",
            "{p}",
            *common,
        ],
        text=True,
        encoding="utf-8",
        errors="strict",
        cwd=manifest.parent,
        env=environment,
    )
    selected, edges = tree_edges(tree, metadata["packages"])
    runtime_tree = subprocess.check_output(
        [
            "cargo",
            "tree",
            "--package",
            package,
            "--target",
            target,
            "--edges",
            "normal,build,no-proc-macro",
            "--prefix",
            "none",
            "--format",
            "{p}",
            *common,
        ],
        text=True,
        encoding="utf-8",
        errors="strict",
        cwd=manifest.parent,
        env=environment,
    )
    runtime_ids = tree_ids(runtime_tree, metadata["packages"])
    if not runtime_ids <= selected:
        raise AttributionError(
            "Runtime cargo tree contains packages absent from the complete tree"
        )
    metadata["dependency_edges"] = edges
    metadata["runtime_ids"] = sorted(runtime_ids)
    if roots[0]["id"] not in selected:
        raise AttributionError(f"Selected tree omits root {package}")
    metadata["selected"] = [p for p in metadata["packages"] if p["id"] in selected]
    for selected_package in metadata["selected"]:
        selected_package["workspace_root"] = metadata["workspace_root"]
    metadata["artifact_root"] = roots[0]
    metadata["manifest_path"] = str(manifest)
    return metadata


def npm_package(directory):
    manifest = json.loads(regular_file(directory / "package.json"))
    return {
        "name": manifest["name"],
        "version": manifest["version"],
        "license": manifest.get("license")
        if isinstance(manifest.get("license"), str)
        else None,
        "dependencies": sorted(
            {
                **manifest.get("dependencies", {}),
                **manifest.get("optionalDependencies", {}),
            }
        ),
        "optional": set(manifest.get("optionalDependencies", {})),
        "root": directory,
    }


def resolve_npm(name, dependent, web_root):
    for ancestor in [dependent, *dependent.parents]:
        candidate = ancestor / "node_modules" / safe_relative(name)
        if (candidate / "package.json").is_file():
            return candidate
        if ancestor == web_root:
            return None
    return None


def load_web_graph(repository, policy):
    """The npm packages whose code or styles the embedded web UI carries.

    That is the closure of package.json dependencies, which the bundle
    imports, plus the reviewed build tools that put their own code or CSS into
    it. Peer dependencies are the importer's to declare, so they are skipped,
    as are reviewed node_only optional dependencies, which only a Node caller
    loads and the bundle never contains.
    """
    review = policy.get("web_ui")
    if review is None:
        raise AttributionError("Unreviewed web UI: attribution policy has no web_ui")
    web_root = confined_file(repository, review["root"] + "/package.json").parent
    if not (web_root / "node_modules").is_dir():
        raise AttributionError(
            f"Missing {review['root']}/node_modules: run make web before attribution"
        )
    lockfile = regular_file(web_root / "bun.lock").decode()
    root = npm_package(web_root)
    pending = [(name, web_root, False) for name in root["dependencies"]]
    pending += [(name, web_root, False) for name in sorted(review["bundled_tools"])]
    packages = {}
    while pending:
        name, dependent, optional = pending.pop()
        if optional and name in review.get("node_only", {}):
            continue
        directory = resolve_npm(name, dependent, web_root)
        if directory is None:
            if optional:
                continue
            raise AttributionError(f"Uninstalled npm dependency: {name}")
        if directory in packages:
            continue
        package = npm_package(directory)
        if f'"{package["name"]}@{package["version"]}"' not in lockfile:
            raise AttributionError(
                f"npm package absent from bun.lock: {package['name']}@{package['version']}"
            )
        packages[directory] = package
        if name not in review["bundled_tools"]:
            pending += [
                (dependency, directory, dependency in package["optional"])
                for dependency in package["dependencies"]
            ]
    return {
        "name": root["name"],
        "version": root["version"],
        "lockfile": web_root / "bun.lock",
        "packages": sorted(
            packages.values(), key=lambda p: (p["name"], p["version"], str(p["root"]))
        ),
    }


def reviewed_web_license(package, found, policy):
    key = package["name"] + "@" + package["version"]
    review = policy["web_ui"].get("license_reviews", {}).get(key)
    if review is None:
        return frozenset()
    texts = {relative: path for path, relative in found}
    if review["path"] not in texts:
        raise AttributionError(f"Reviewed license text missing: {review['path']}")
    if digest(regular_file(texts[review["path"]])) != review["sha256"]:
        raise AttributionError(f"Reviewed license text changed: {review['path']}")
    return frozenset({review["license"]})


def include_web_ui(output, repository, web, manifest, policy):
    lock = emit_file(output, "graphs/web-ui/bun.lock", regular_file(web["lockfile"]))
    manifest["files"].append(lock)
    graph = {
        "name": "web-ui",
        "package": web["name"],
        "version": web["version"],
        "default_features": False,
        "lockfile": lock["path"],
        "packages": [],
        "binary_scope_exclusions": [],
    }
    manifest["graphs"].append(graph)
    errors = []
    for package in web["packages"]:
        source = "npm:" + package["name"]
        key = f"{package['name'].replace('/', '+')}-{package['version']}-{digest(source.encode())[:12]}"
        safe_relative(key)
        graph["packages"].append(key)
        if any(p["id"] == key for p in manifest["packages"]):
            continue
        try:
            found = [
                (path, path.relative_to(package["root"]).as_posix())
                for path in license_files(package["root"], owned=True)
            ]
            supplement = policy.get("packages", {}).get(
                package["name"] + "@" + package["version"], {}
            )
            for entry in supplement.get("files", []):
                path = confined_file(repository, entry["path"])
                if digest(regular_file(path)) != entry["sha256"]:
                    raise AttributionError(f"Supplement hash mismatch: {path}")
                found.append((path, "supplements/" + entry["path"]))
            if not found:
                raise AttributionError("Missing license texts")
            text = "\n".join(
                notice_bytes(path).decode("utf-8", errors="replace")
                for path, _ in found
            )
            expression = supplement.get("expression", package["license"])
            reviewed = reviewed_web_license(package, found, policy)
            record = {
                "id": key,
                "name": package["name"],
                "version": package["version"],
                "source": source,
                "declared_license": package["license"],
                "checksum": None,
                "reviewed_expression": expression,
                "selected_license": choose_license(expression, text, reviewed),
                "native_selected_licenses": {},
                "notices": [],
            }
            for path, relative in found:
                saved = emit_file(
                    output, f"packages/{key}/{relative}", notice_bytes(path)
                )
                record["notices"].append(saved["path"])
                manifest["files"].append(saved)
            manifest["packages"].append(record)
        except AttributionError as error:
            errors.append(f"web-ui: {package['name']}@{package['version']}: {error}")
    return errors


def package_checksum(package, locked):
    matching = [
        p
        for p in locked.get("package", [])
        if p["name"] == package["name"]
        and p["version"] == package["version"]
        and p.get("source") == package["source"]
    ]
    return matching[0].get("checksum") if len(matching) == 1 else None


def binary_exclusions(metadata, locked, policy, distribution):
    review = policy.get("binary_scope_review", {})
    excluded = [
        p
        for p in metadata["selected"]
        if p["name"] in review.get("excluded_packages", [])
    ]
    if not excluded:
        return {}
    if distribution != BINARY_DISTRIBUTION or review["scope"] != BINARY_DISTRIBUTION:
        raise AttributionError(
            "Binary-scope review does not apply to source or build-cache distributions"
        )
    profile = review["consumer_profiles"].get(metadata["artifact_root"]["name"])
    if profile is None:
        raise AttributionError("Unreviewed binary-scope consumer profile")
    variants = [{"chain": review["chain"]}, *review.get("chain_variants", [])]
    matching = [
        variant
        for variant in variants
        if set(variant["chain"]) == set(review["chain"])
        and all(
            [p["version"] for p in metadata["selected"] if p["name"] == name]
            == [pin["version"]]
            for name, pin in variant["chain"].items()
        )
    ]
    if len(matching) != 1:
        raise AttributionError("Unreviewed or ambiguous binary-scope chain variant")
    variant = matching[0]
    chain = variant["chain"]
    checked = {}
    for name, pin in (chain | profile).items():
        candidates = [p for p in metadata["selected"] if p["name"] == name]
        if len(candidates) != 1:
            raise AttributionError(f"Binary-scope chain changed: {name}")
        package = candidates[0]
        if (
            package["version"] != pin["version"]
            or package["source"] != pin["source"]
            or package_checksum(package, locked) != pin["checksum"]
            or package["license"] != pin["declared_license"]
        ):
            raise AttributionError(
                f"Binary-scope package identity/checksum changed: {name}"
            )
        if (
            "proc_macro" in pin
            and any("proc-macro" in t["kind"] for t in package["targets"])
            != pin["proc_macro"]
        ):
            raise AttributionError(f"Binary-scope macro boundary changed: {name}")
        root = Path(package["manifest_path"]).parent
        for path, expected in pin.get("reviewed_files", {}).items():
            if digest(regular_file(confined_file(root, path))) != expected:
                raise AttributionError(
                    f"Binary-scope reviewed source changed: {name}/{path}"
                )
        checked[name] = package
    for name, pin in chain.items():
        expected_names = (
            pin["incoming"] if pin["incoming"] is not None else list(profile)
        )
        expected = {checked[parent]["id"] for parent in expected_names}
        actual = {
            parent
            for parent, child in metadata["dependency_edges"]
            if child == checked[name]["id"]
        }
        if actual != expected:
            raise AttributionError(
                f"Binary-scope incoming consumer edges changed: {name}"
            )
    if any(p["id"] in metadata["runtime_ids"] for p in excluded):
        raise AttributionError("Binary-scope excluded package is runtime reachable")
    attributed = variant.get("attributed_packages", [])
    if not set(attributed) <= {p["name"] for p in excluded}:
        raise AttributionError("Unreviewed binary-scope attributed package")
    proof = {
        "review_id": review["id"],
        "root": metadata["artifact_root"]["name"],
        "scope": BINARY_DISTRIBUTION,
        "reason": review["reason"],
        "evidence": review["evidence"],
        "runtime_tree_edges": "normal,build,no-proc-macro",
        "checked_packages": [
            {
                "name": name,
                "version": p["version"],
                "source": p["source"],
                "checksum": package_checksum(p, locked),
            }
            for name, p in sorted(checked.items())
        ],
    }
    return {p["id"]: proof for p in excluded if p["name"] not in attributed}


def load_policy(repository):
    policy = json.loads(regular_file(POLICY))
    for relative in policy.get("supplement_manifests", []):
        provenance = json.loads(regular_file(confined_file(repository, relative)))
        evidence = {item["path"]: item for item in provenance["files"]}
        for package in provenance["packages"]:
            if package["status"] != "collected":
                continue
            key = package["name"] + "@" + package["version"]
            entry = policy["packages"].setdefault(key, {})
            entry["provenance"] = {
                k: package[k]
                for k in ("source", "checksum", "declared_license", "cargo_vcs_info")
                if k in package
            }
            entry["embedded_components"] = package.get("embedded_components", [])
            entry.setdefault("files", []).extend(
                {"path": path, "sha256": evidence[path]["sha256"]}
                for path in package["license_files"] + package["notice_files"]
            )
    return policy


def notice_bytes(source):
    return source if isinstance(source, bytes) else regular_file(source)


def git_notices(package, repository, policy):
    source = package["source"]
    reviewed = policy.get("git_sources", {}).get(source)
    if reviewed is None:
        raise AttributionError(f"Unreviewed git source: {source}")
    root = Path(package["manifest_path"]).parent
    original = root / "Cargo.toml.orig"
    manifest = original if original.exists() else root / "Cargo.toml"
    expected = reviewed["packages"].get(package["name"] + "@" + package["version"], [])
    if digest(regular_file(manifest)) not in expected:
        raise AttributionError(
            f"Pinned git package manifest mismatch: {package['name']}"
        )
    result = []
    for notice in reviewed["notices"]:
        data = (
            notice["text"].encode()
            if "text" in notice
            else regular_file(confined_file(repository, notice["path"]))
        )
        if digest(data) != notice["sha256"]:
            raise AttributionError(f"Pinned git license text mismatch: {source}")
        safe_relative(notice["name"])
        result.append((data, notice["name"]))
    return result


def source_archive(root, destination):
    if destination.resolve().is_relative_to(root.resolve()):
        raise AttributionError(
            "Source archive destination must be outside the source directory"
        )
    inventory = []
    with (
        destination.open("wb") as output,
        gzip.GzipFile(filename="", mode="wb", fileobj=output, mtime=0) as compressed,
        tarfile.open(
            fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT
        ) as archive,
    ):
        for path in files(root, excluded={".git"}):
            relative = path.relative_to(root).as_posix()
            data = regular_file(path)
            entry = tarfile.TarInfo(relative)
            entry.size = len(data)
            entry.mode = 0o755 if path.stat().st_mode & 0o111 else 0o644
            archive.addfile(entry, io.BytesIO(data))
            inventory.append(
                {"path": relative, "sha256": digest(data), "size": len(data)}
            )
    return inventory


def linked_notices(package, policy):
    """The symlinks a reviewed git source may hold, as package-relative paths of links to its reviewed notices."""
    reviewed = policy.get("git_sources", {}).get(package["source"] or "", {})
    return frozenset(reviewed.get("linked_notices", []))


def native_notices(root, linked=frozenset()):
    for path in files(root, linked=linked):
        if path.suffix.lower() not in NATIVE_SUFFIXES:
            continue
        data = regular_file(path)
        patterns = [NATIVE_COMMENT]
        if path.suffix.lower() in {".s", ".asm"}:
            patterns.append(ASSEMBLY_COMMENT)
        comments = [
            match.group()
            for pattern in patterns
            for match in pattern.finditer(data)
            if LEGAL_TEXT.search(match.group())
        ]
        if comments:
            yield path.relative_to(root).as_posix(), b"\n\n".join(comments) + b"\n"


def reviewed_native_licenses(package, repository, policy):
    key = package["name"] + "@" + package["version"]
    review = policy.get("native_license_reviews", {}).get(key)
    if review is None:
        return {}
    if (
        package["source"] != review["source"]
        or package.get("checksum") != review["checksum"]
        or package["license"] != review["declared_license"]
    ):
        raise AttributionError(f"Native review package identity changed: {key}")
    root = Path(package["manifest_path"]).parent
    for base, entries in (
        (root, review["reviewed_files"]),
        (repository, review["evidence_files"]),
    ):
        for relative, expected in entries.items():
            if digest(regular_file(confined_file(base, relative))) != expected:
                raise AttributionError(
                    f"Native reviewed source changed: {key}/{relative}"
                )
    for relative in review["notices"]:
        if relative not in review["reviewed_files"]:
            raise AttributionError(f"Native review lacks source pin: {key}/{relative}")
    return review["notices"]


def validate_native_licenses(text, evidence, review=None):
    decoded = text.decode("utf-8", errors="replace")
    if review is not None:
        expression = review["declared_expression"]
        alternatives = re.fullmatch(
            r"([A-Za-z0-9.+-]+) (?:OR|or) ([A-Za-z0-9.+-]+)", expression
        )
        if (
            digest(text) != review["notice_sha256"]
            or re.findall(r"SPDX-License-Identifier:\s*([^\r\n]+)", decoded)
            != [expression]
            or alternatives is None
            or review["selected_license"] not in alternatives.groups()
        ):
            raise AttributionError(
                "Native reviewed notice or license alternatives changed"
            )
        return choose_license(review["selected_license"], evidence)
    selected = set()
    for expression in re.findall(r"SPDX-License-Identifier:\s*([^\r\n]+)", decoded):
        selected.update(
            choose_license(
                expression.removesuffix("*/").strip(), evidence + "\n" + decoded
            )
        )
    if not selected and re.search(
        r"Mozilla Public License|mozilla\.org/MPL", decoded, re.IGNORECASE
    ):
        selected.update(choose_license("MPL-2.0", evidence + "\n" + decoded))
    return sorted(selected)


def package_licenses(package, repository, policy):
    root = Path(package["manifest_path"]).parent
    local = package["source"] is None and root.is_relative_to(repository)
    found = [
        (p, p.relative_to(root).as_posix())
        for p in license_files(
            root,
            owned=package["source"] is None,
            linked=linked_notices(package, policy),
        )
    ]
    license_file = package.get("license_file")
    if license_file:
        relative = safe_relative(license_file)
        path = confined_file(root, license_file)
        if path not in [p for p, _ in found]:
            found.append((path, relative.as_posix()))
    if local:
        found += [(repository / "LICENSE", "repository/LICENSE")]
    elif package["source"] is None and package.get("workspace_root"):
        workspace = Path(package["workspace_root"])
        if not root.is_relative_to(workspace):
            raise AttributionError(
                f"Local package outside its declared workspace: {root}"
            )
        ancestor = root
        while ancestor != workspace:
            ancestor = ancestor.parent
            found += [
                (p, "workspace/" + p.relative_to(workspace).as_posix())
                for p in sorted(ancestor.iterdir())
                if p.is_file() and LICENSE_NAME.search(p.name)
            ]
    if (package["source"] or "").startswith("git+"):
        found += git_notices(package, repository, policy)
    key = package["name"] + "@" + package["version"]
    supplement = policy.get("packages", {}).get(key, {})
    provenance = supplement.get("provenance")
    if provenance:
        if package["license"] != provenance["declared_license"]:
            raise AttributionError(f"Supplement declared-license mismatch: {key}")
        if package["source"] == provenance["source"] or (
            package["source"] is None and (root / ".cargo_vcs_info.json").exists()
        ):
            if (
                package.get("checksum")
                and package["checksum"] != provenance["checksum"]
            ):
                raise AttributionError(f"Supplement package checksum mismatch: {key}")
            actual_vcs = json.loads(regular_file(root / ".cargo_vcs_info.json"))
            if actual_vcs != provenance["cargo_vcs_info"]:
                raise AttributionError(f"Supplement source revision mismatch: {key}")
        else:
            supplement = {}
    if package["name"] in REVIEW_REQUIRED and not supplement:
        raise AttributionError(f"Unreviewed native/asset license inventory: {key}")
    for component in supplement.get("embedded_components", []):
        evidence = component.get("revision_evidence")
        if (
            evidence
            and digest(regular_file(confined_file(root, evidence["package_path"])))
            != evidence["sha256"]
        ):
            raise AttributionError(
                f"Embedded component revision mismatch: {key}: {component['name']}"
            )
    for entry in supplement.get("files", []):
        path = confined_file(repository, entry["path"])
        if digest(regular_file(path)) != entry["sha256"]:
            raise AttributionError(f"Supplement hash mismatch: {path}")
        found.append((path, "supplements/" + entry["path"]))
    expression = supplement.get("expression", package["license"])
    if not found:
        raise AttributionError(f"Missing license texts for {key}")
    text = "\n".join(
        notice_bytes(p).decode("utf-8", errors="replace") for p, _ in found
    )
    chosen = choose_license(expression, text)
    required = supplement.get("required_files", [])
    names = {name for _, name in found}
    for name in required:
        if name not in names:
            raise AttributionError(
                f"Required subcomponent license missing for {key}: {name}"
            )
    return sorted(set(found), key=lambda item: item[1]), expression, chosen


def emit_file(output, relative, data):
    path = output / safe_relative(relative)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return {"path": relative, "sha256": digest(data), "size": len(data)}


def runtime_legal_file(path):
    # Nix assembles toolchains with legal files symlinked into other store paths.
    # Only compiler-supplied fixed report/license paths use this resolution rule.
    try:
        data = regular_file(path.resolve(strict=True))
    except (OSError, RuntimeError, AttributionError) as error:
        raise AttributionError(
            f"Missing Rust runtime legal evidence: {path}; install the pinned toolchain's library copyright report and license texts"
        ) from error
    if not data.strip():
        raise AttributionError(f"Empty Rust runtime legal evidence: {path}")
    return data


def discover_rust_runtime(manifest, repository, policy):
    manifest = manifest.resolve()
    environment = rust_environment(repository)
    expected = policy.get("rust_runtime", {})
    if not isinstance(expected, dict):
        raise AttributionError("Rust runtime policy must be an object")
    required_files = expected.get("required_license_files")
    if not isinstance(required_files, list) or not required_files:
        raise AttributionError(
            "Rust runtime policy requires a nonempty required_license_files list"
        )
    required = {"licenses/MIT.txt", "licenses/Apache-2.0.txt"}
    reviewed = set()
    for relative in required_files:
        if (
            not isinstance(relative, str)
            or not re.fullmatch(r"licenses/[A-Za-z0-9][A-Za-z0-9.+_-]*\.txt", relative)
            or relative in reviewed
        ):
            raise AttributionError(
                f"Invalid Rust runtime required license path: {relative!r}"
            )
        reviewed.add(relative)
    required.update(reviewed)
    pinned_release = tomllib.loads(
        regular_file(repository / "rust-toolchain.toml").decode()
    )["toolchain"]["channel"]
    if pinned_release != expected.get("release"):
        raise AttributionError(
            "Rust runtime policy does not match rust-toolchain.toml; review the release/commit pin"
        )
    try:
        version = subprocess.check_output(
            ["rustc", "-vV"],
            text=True,
            encoding="utf-8",
            errors="strict",
            cwd=manifest.parent,
            env=environment,
        )
        fields = dict(
            line.split(": ", 1) for line in version.splitlines() if ": " in line
        )
        if (
            fields.get("release") != pinned_release
            or fields.get("commit-hash") != expected.get("commit_hash")
            or not re.fullmatch(r"[A-Za-z0-9_.-]+", fields.get("host", ""))
        ):
            raise AttributionError(
                f"Rust runtime toolchain mismatch: expected {pinned_release} ({expected.get('commit_hash')}), "
                f"got {fields.get('release', 'missing release')} ({fields.get('commit-hash', 'missing commit')}); "
                "rustc -vV must also identify its host. Propagate the build's pinned compiler across manifest directories "
                "(with rustup, set RUSTUP_TOOLCHAIN); do not substitute unrelated legal documents."
            )
        reported_root = subprocess.check_output(
            ["rustc", "--print", "sysroot"],
            text=True,
            encoding="utf-8",
            errors="strict",
            cwd=manifest.parent,
            env=environment,
        ).strip()
    except (OSError, subprocess.CalledProcessError) as error:
        raise AttributionError(
            "Rust runtime discovery failed; install the pinned Rust toolchain and its legal documentation"
        ) from error
    if (
        not reported_root
        or len(reported_root.splitlines()) != 1
        or not Path(reported_root).is_absolute()
    ):
        raise AttributionError("Rust runtime discovery returned an invalid sysroot")
    docs = Path(reported_root) / "share/doc/rust"
    report = runtime_legal_file(docs / RUST_RUNTIME_REPORT)
    if b"Copyright notices for The Rust Standard Library" not in report:
        raise AttributionError(
            "Rust runtime copyright report is not the standard-library report"
        )
    links = RuntimeLinks()
    links.feed(report.decode("utf-8"))
    links.close()
    collected = {RUST_RUNTIME_REPORT: report}
    for path in sorted((docs / "licenses").glob("*.txt")):
        relative = "licenses/" + path.name
        safe_relative(relative)
        collected[relative] = runtime_legal_file(path)
    required.update(links.licenses)
    if missing := required - collected.keys():
        raise AttributionError(
            "Rust runtime license text missing: " + ", ".join(sorted(missing))
        )
    return {
        "release": fields["release"],
        "commit_hash": fields["commit-hash"],
        "host": fields["host"],
        "files": collected,
    }


def include_rust_runtime(output, repository, graphs, policy):
    records, emitted, identities = [], [], {}
    for label, metadata in graphs:
        manifest = Path(
            metadata["manifest_path"]
            if "manifest_path" in metadata
            else metadata["artifact_root"]["manifest_path"]
        )
        runtime = discover_rust_runtime(manifest, repository, policy)
        identity = digest(
            json.dumps(
                {
                    "release": runtime["release"],
                    "commit_hash": runtime["commit_hash"],
                    "host": runtime["host"],
                    "files": {
                        path: digest(data) for path, data in runtime["files"].items()
                    },
                },
                sort_keys=True,
            ).encode()
        )
        if identity in identities:
            identities[identity]["graphs"].append(label)
            continue
        directory = (
            "rust-runtime" if not records else "rust-runtime/variants/" + identity
        )
        record = {
            "release": runtime["release"],
            "commit_hash": runtime["commit_hash"],
            "host": runtime["host"],
            "graphs": [label],
            "scope": RUST_RUNTIME_SCOPE,
            "report": directory + "/" + RUST_RUNTIME_REPORT,
            "files": [],
        }
        for relative, data in sorted(runtime["files"].items()):
            file = emit_file(output, directory + "/" + relative, data)
            record["files"].append(file)
            emitted.append(file)
        records.append(record)
        identities[identity] = record
    return records, emitted


def caudra_build(revision):
    if revision is not None and not re.fullmatch(
        r"[0-9a-f]{40}(?:[0-9a-f]{24})?", revision
    ):
        raise AttributionError(
            "CAUDRA_BUILD_REVISION must be a full lowercase Git commit ID"
        )
    link = (ROOT / "caudra-link/src/lib.rs").read_text(encoding="utf-8")
    build = {} if revision is None else {"revision": revision}
    for key, name in (
        ("computer_protocol", "COMPUTER_PROTOCOL_VERSION"),
        ("link_wire", "WIRE_VERSION"),
    ):
        versions = re.findall(
            rf"^pub const {name}: u16 = ([0-9]+);$", link, re.MULTILINE
        )
        if len(versions) != 1:
            raise AttributionError(f"Cannot determine {name}")
        build[key] = int(versions[0])
    return build


def write_bundle(
    output,
    repository,
    graphs,
    target,
    policy,
    distribution=BINARY_DISTRIBUTION,
    web=None,
):
    policy_file = emit_file(
        output,
        "policy.json",
        (json.dumps(policy, indent=2, sort_keys=True) + "\n").encode(),
    )
    manifest = {
        "schema_version": 1,
        "target": target,
        "distribution": distribution,
        "scope": "Selected normal/build dependencies, separately locked QuickJS and tree-sitter guests, and Rust standard-library/runtime notices; excludes system libraries and compiler build tools.",
        "policy": {
            "sha256": policy_file["sha256"],
            "path": policy_file["path"],
            "generator_sha256": digest(Path(__file__).read_bytes()),
            "spdx_identifiers": sorted(EVIDENCE),
        },
        "graphs": [],
        "packages": [],
        "files": [policy_file],
    }
    if distribution == BINARY_DISTRIBUTION:
        manifest["caudra_build"] = caudra_build(os.environ.get("CAUDRA_BUILD_REVISION"))
    manifest["rust_runtime"], runtime_files = include_rust_runtime(
        output, repository, graphs, policy
    )
    manifest["files"].extend(runtime_files)
    for name in ("LICENSE", "NOTICE"):
        source = repository / name
        if name == "NOTICE" and not source.exists():
            source = repository / "NOTICE.md"
        manifest["files"].append(emit_file(output, name, regular_file(source)))
    supplement_root = repository / "THIRD_PARTY_LICENSES"
    if not supplement_root.is_dir():
        raise AttributionError("Missing THIRD_PARTY_LICENSES directory")
    for path in files(supplement_root):
        manifest["files"].append(
            emit_file(
                output,
                "THIRD_PARTY_LICENSES/" + path.relative_to(supplement_root).as_posix(),
                regular_file(path),
            )
        )
    errors = []
    for label, metadata in graphs:
        workspace = Path(metadata["workspace_root"])
        lock = emit_file(
            output, f"graphs/{label}/Cargo.lock", regular_file(workspace / "Cargo.lock")
        )
        manifest["files"].append(lock)
        locked = tomllib.loads((workspace / "Cargo.lock").read_text())
        exclusions = binary_exclusions(metadata, locked, policy, distribution)
        graph = {
            "name": label,
            "package": metadata["artifact_root"]["name"],
            "version": metadata["artifact_root"]["version"],
            "default_features": True,
            "lockfile": lock["path"],
            "packages": [],
            "binary_scope_exclusions": [],
        }
        manifest["graphs"].append(graph)
        for package in sorted(
            metadata["selected"], key=lambda p: (p["name"], p["version"], p["id"])
        ):
            package["checksum"] = package_checksum(package, locked)
            root = Path(package["manifest_path"]).parent
            source = package["source"] or (
                "path:" + root.relative_to(repository).as_posix()
                if root.is_relative_to(repository)
                else "external-root"
            )
            key = (
                f"{package['name']}-{package['version']}-{digest(source.encode())[:12]}"
            )
            safe_relative(key)
            graph["packages"].append(key)
            excluded = package["id"] in exclusions
            if excluded:
                graph["binary_scope_exclusions"].append(key)
            existing = next((p for p in manifest["packages"] if p["id"] == key), None)
            if existing is not None:
                if excluded:
                    existing["binary_scope_checks"].append(
                        {"graph": label, **exclusions[package["id"]]}
                    )
                continue
            try:
                if excluded:
                    manifest["packages"].append(
                        {
                            "id": key,
                            "name": package["name"],
                            "version": package["version"],
                            "source": source,
                            "declared_license": package["license"],
                            "checksum": package["checksum"],
                            "distribution_status": "binary-scope-excluded",
                            "license_text_status": "unresolved",
                            "selected_license": [],
                            "native_selected_licenses": {},
                            "notices": [],
                            "binary_scope_checks": [
                                {"graph": label, **exclusions[package["id"]]}
                            ],
                        }
                    )
                    continue
                notices, expression, chosen = package_licenses(
                    package, repository, policy
                )
                record = {
                    "id": key,
                    "name": package["name"],
                    "version": package["version"],
                    "source": source,
                    "declared_license": package["license"],
                    "checksum": package["checksum"],
                    "reviewed_expression": expression,
                    "selected_license": chosen,
                    "native_selected_licenses": {},
                    "notices": [],
                }
                for path, relative in notices:
                    saved = emit_file(
                        output, f"packages/{key}/{relative}", notice_bytes(path)
                    )
                    record["notices"].append(saved["path"])
                    manifest["files"].append(saved)
                native_reviews = reviewed_native_licenses(package, repository, policy)
                native_reviewed_selections = {}
                if package["source"] is not None:
                    evidence = "\n".join(
                        notice_bytes(path).decode("utf-8", errors="replace")
                        for path, _ in notices
                    )
                    for relative, text in native_notices(
                        root, linked_notices(package, policy)
                    ):
                        try:
                            native_selected = validate_native_licenses(
                                text, evidence, native_reviews.get(relative)
                            )
                        except AttributionError as error:
                            raise AttributionError(
                                f"Native subcomponent {relative}: {error}"
                            ) from error
                        saved = emit_file(
                            output,
                            f"packages/{key}/native-notices/{relative}.txt",
                            text,
                        )
                        if native_selected:
                            record["native_selected_licenses"][relative] = (
                                native_selected
                            )
                        if relative in native_reviews:
                            native_reviewed_selections[relative] = native_reviews[
                                relative
                            ]
                        record["notices"].append(saved["path"])
                        manifest["files"].append(saved)
                if native_reviewed_selections:
                    record["native_reviewed_selections"] = native_reviewed_selections
                if "MPL-2.0" in chosen or any(
                    "MPL-2.0" in licenses
                    for licenses in record["native_selected_licenses"].values()
                ):
                    archive = f"sources/{key}.tar.gz"
                    destination = output / archive
                    destination.parent.mkdir(exist_ok=True)
                    record["source_files"] = source_archive(root, destination)
                    record["source_archive"] = archive
                    data = destination.read_bytes()
                    manifest["files"].append(
                        {"path": archive, "sha256": digest(data), "size": len(data)}
                    )
                manifest["packages"].append(record)
            except AttributionError as error:
                errors.append(
                    f"{label}: {package['name']}@{package['version']}: {error}"
                )
    if web is not None:
        errors += include_web_ui(output, repository, web, manifest, policy)
    if errors:
        raise AttributionError(
            "Unresolved attribution; bundle not published:\n"
            + "\n".join(sorted(set(errors)))
        )
    manifest["packages"].sort(key=lambda p: p["id"])
    lines = [
        "THIRD-PARTY ATTRIBUTION",
        "",
        f"Target: {target}",
        manifest["scope"],
        "This inventory is not legal clearance. Preserve LICENSE, NOTICE and THIRD_PARTY_LICENSES.",
        "Binary-scope exclusions, if listed below, do not apply to source or build-cache distributions.",
        "",
        "MPL source availability: complete corresponding package source is supplied in sources/.",
        "Archives preserve file bytes; manifest.json records every source file SHA-256.",
        "Extract each archive into its own directory. Cargo.lock files are in graphs/.",
        "",
    ]
    for graph in manifest["graphs"]:
        lines.append(
            f"{graph['name']}: {graph['package']} {graph['version']} ({len(graph['packages'])} packages)"
        )
    for runtime in manifest["rust_runtime"]:
        lines += [
            "",
            f"Rust standard-library/runtime {runtime['release']} (commit {runtime['commit_hash']}, compiler host {runtime['host']})",
            "  Graphs: " + ", ".join(runtime["graphs"]),
            "  Library copyright report: " + runtime["report"],
            "  " + runtime["scope"],
        ]
    for package in manifest["packages"]:
        lines += [
            "",
            f"{package['name']} {package['version']}",
            f"Source: {package['source']}",
            f"Declared: {package['declared_license']}; selected: {' AND '.join(package['selected_license'])}",
            *[f"  License/notice: {path}" for path in package["notices"]],
        ]
        if package.get("distribution_status") == "binary-scope-excluded":
            proof = package["binary_scope_checks"][0]
            lines += [
                "  BINARY-ARTIFACT SCOPE EXCLUSION: legal text unresolved; declared MIT is NOT verified.",
                "  No package source or build artifacts are emitted. Not applicable to source/build-cache distributions.",
                "  Registry checksum: " + package["checksum"],
                "  Review: " + proof["review_id"],
                "  Reason: " + proof["reason"],
                *["  Evidence: " + evidence for evidence in proof["evidence"]],
            ]
        if package.get("source_archive"):
            lines.append("  Corresponding source: " + package["source_archive"])
        if package["native_selected_licenses"]:
            licenses = sorted(
                {
                    license
                    for values in package["native_selected_licenses"].values()
                    for license in values
                }
            )
            lines.append(
                "  Native subcomponent licenses (see manifest for paths): "
                + ", ".join(licenses)
            )
    manifest["files"].append(
        emit_file(output, "ATTRIBUTION.txt", ("\n".join(lines) + "\n").encode())
    )
    manifest["files"].sort(key=lambda f: f["path"])
    emit_file(
        output,
        "manifest.json",
        (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode(),
    )
    return manifest


def validated_bundle(root):
    inventory = {p.relative_to(root).as_posix() for p in files(root, excluded=set())}
    manifest_bytes = regular_file(confined_file(root, "manifest.json"))
    manifest = json.loads(manifest_bytes.decode("utf-8"))
    if manifest["schema_version"] != 1:
        raise AttributionError("Compact layout requires schema 1 evidence")
    entries = manifest.get("files")
    if not isinstance(entries, list):
        raise AttributionError("Evidence inventory files must be a list")
    expected = {"manifest.json"}
    for entry in entries:
        if not isinstance(entry, dict):
            raise AttributionError("Evidence inventory entry must be an object")
        relative = entry.get("path")
        if (
            not isinstance(relative, str)
            or safe_relative(relative).as_posix() != relative
            or relative in expected
        ):
            raise AttributionError(f"Invalid evidence inventory path: {relative!r}")
        data = regular_file(confined_file(root, relative))
        if entry["size"] != len(data) or entry["sha256"] != digest(data):
            raise AttributionError(f"Evidence hash/size mismatch: {relative}")
        expected.add(relative)
    if expected != inventory:
        raise AttributionError("Evidence inventory does not match staged files")
    return manifest, manifest_bytes, inventory


def compact_notices(root, manifest, inventory):
    references = {}

    def reference(path, association):
        safe_relative(path)
        if path not in inventory:
            raise AttributionError(f"Missing legal evidence member: {path}")
        references.setdefault(path, set()).add(association)

    for path in inventory:
        if path in ("LICENSE", "NOTICE") or path.startswith("THIRD_PARTY_LICENSES/"):
            reference(path, "Distribution legal evidence")
    for runtime in manifest["rust_runtime"]:
        for entry in runtime["files"]:
            reference(
                entry["path"],
                f"Rust runtime {runtime['release']} ({runtime['commit_hash']}); "
                + "graphs: "
                + ", ".join(runtime["graphs"]),
            )
    for package in manifest["packages"]:
        graphs = sorted(
            graph["name"]
            for graph in manifest["graphs"]
            if package["id"] in graph["packages"]
        )
        association = (
            f"Package: {package['name']} {package['version']}; id: {package['id']}; "
            f"source: {package['source']}; graphs: {', '.join(graphs)}; "
            f"declared: {package['declared_license']}; "
            f"selected: {' AND '.join(package['selected_license'])}"
        )
        for path in package["notices"]:
            reference(path, association)
            native_prefix = f"packages/{package['id']}/native-notices/"
            if path.startswith(native_prefix):
                reference(
                    path,
                    "Native source path: "
                    + path[len(native_prefix) :].removesuffix(".txt"),
                )
    texts = {}
    for path, associations in sorted(references.items()):
        data = regular_file(confined_file(root, path))
        data.decode("utf-8")
        texts.setdefault(data, []).append((path, sorted(associations)))
    sections = [
        (
            b"THIRD-PARTY NOTICES\n\n"
            b"Identical byte-for-byte texts are printed once, with every evidence association.\n"
            b"Member paths below are inside attribution.tar.gz, not loose files.\n"
            b"The companion manifest.json retains complete graph, package, native-source-path,\n"
            b"license-selection and corresponding-source associations. No legal text is filtered.\n"
        )
    ]
    for data, associations in texts.items():
        lines = ["", "=" * 72, "Text SHA-256: " + digest(data)]
        for path, owners in associations:
            lines.append("Companion member: " + path)
            lines.extend("  " + owner for owner in owners)
        lines.append("--- BEGIN ORIGINAL TEXT ---\n")
        sections.extend(
            [
                "\n".join(lines).encode("utf-8"),
                data,
                b"\n--- END ORIGINAL TEXT ---\n",
            ]
        )
    return b"".join(sections)


def require_fresh_output(output):
    if output.exists() or output.is_symlink():
        raise AttributionError(f"Output must not already exist: {output}")


def write_compact_bundle(output, evidence):
    require_fresh_output(output)
    if output.resolve().is_relative_to(evidence.resolve()):
        raise AttributionError("Compact output must be outside the evidence directory")
    manifest, manifest_bytes, inventory = validated_bundle(evidence)
    notices = compact_notices(evidence, manifest, inventory)
    attribution = regular_file(confined_file(evidence, "ATTRIBUTION.txt"))
    attribution.decode("utf-8")
    output.mkdir()
    emitted = [
        emit_file(output, name, regular_file(confined_file(evidence, name)))
        for name in ("LICENSE", "NOTICE")
    ]
    emitted.append(emit_file(output, "THIRD_PARTY_NOTICES.txt", notices))
    instructions = f"""{COMPACT_LABEL}

Preserve all six files in this compact attribution bundle together.
This inventory is not legal clearance. THIRD_PARTY_NOTICES.txt preserves
deduplicated legal texts and their evidence associations without filtering.

Complete original evidence is supplied offline in {EVIDENCE_ARCHIVE}.
Extract it into a fresh directory to obtain the original schema 1 manifest.json,
LICENSE, NOTICE, THIRD_PARTY_LICENSES, policy, locked graphs, package/native
notices, Rust runtime notices, and corresponding-source archives.
The outer manifest.json hashes the five companion/document files; the inner
manifest.json hashes the expanded evidence and each corresponding source file.

MPL source availability: complete corresponding package sources are in the
companion's sources/*.tar.gz members. After expanding {EVIDENCE_ARCHIVE},
extract each source archive into its own fresh directory, entirely offline.
Cargo.lock files are in the companion's graphs/ directory.

ORIGINAL INVENTORY (all file paths below are relative to the companion root):

""".encode()
    emitted.append(emit_file(output, "ATTRIBUTION.txt", instructions + attribution))
    with (
        (output / EVIDENCE_ARCHIVE).open("wb") as destination,
        gzip.GzipFile(
            filename="", mode="wb", fileobj=destination, mtime=0
        ) as compressed,
        tarfile.open(
            fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT
        ) as archive,
    ):
        for relative in sorted(inventory):
            data = regular_file(confined_file(evidence, relative))
            entry = tarfile.TarInfo(relative)
            entry.size = len(data)
            entry.mode = 0o644
            archive.addfile(entry, io.BytesIO(data))
    data = regular_file(output / EVIDENCE_ARCHIVE)
    emitted.append(
        {"path": EVIDENCE_ARCHIVE, "sha256": digest(data), "size": len(data)}
    )
    compact = {
        "schema_version": 2,
        "layout": "compact",
        "target": manifest["target"],
        "distribution": manifest["distribution"],
        "scope": manifest["scope"],
        "graphs": [
            {
                key: graph[key]
                for key in ("name", "package", "version", "default_features")
            }
            for graph in manifest["graphs"]
        ],
        "evidence_manifest": {
            "archive": EVIDENCE_ARCHIVE,
            "member": "manifest.json",
            "sha256": digest(manifest_bytes),
            "size": len(manifest_bytes),
        },
        "files": sorted(emitted, key=lambda entry: entry["path"]),
    }
    if "caudra_build" in manifest:
        compact["caudra_build"] = manifest["caudra_build"]
    emit_file(
        output,
        "manifest.json",
        (json.dumps(compact, indent=2, sort_keys=True) + "\n").encode(),
    )
    return compact


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest-path", type=Path, required=True)
    parser.add_argument("--package", choices=("caudra", MOBILE_PACKAGE), required=True)
    parser.add_argument("--target", required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--layout", choices=("compact", "expanded"), default="compact")
    parser.add_argument(
        "--features",
        choices=(WEB_UI_FEATURE,),
        action="append",
        default=[],
        help="Cargo features the artifact was built with",
    )
    args = parser.parse_args()
    try:
        require_fresh_output(args.output_dir)
        policy = load_policy(ROOT)
        graphs = [
            (
                "artifact",
                load_graph(
                    args.manifest_path.resolve(),
                    args.package,
                    args.target,
                    features=args.features,
                ),
            ),
        ]
        if args.package != MOBILE_PACKAGE:
            graphs += [
                (label, load_graph(ROOT / manifest, package, GUEST_TARGET))
                for label, manifest, package in GUESTS
            ]
        args.output_dir.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(
            prefix="attribution-", dir=args.output_dir.parent
        ) as temporary:
            staged = Path(temporary) / "licenses"
            staged.mkdir()
            web = (
                load_web_graph(ROOT, policy)
                if WEB_UI_FEATURE in args.features
                else None
            )
            manifest = write_bundle(staged, ROOT, graphs, args.target, policy, web=web)
            if args.layout == "compact":
                compact = Path(temporary) / "compact"
                write_compact_bundle(compact, staged)
                staged = compact
            require_fresh_output(args.output_dir)
            staged.rename(args.output_dir)
        size = sum(p.stat().st_size for p in args.output_dir.rglob("*") if p.is_file())
        print(
            f"Wrote {len(manifest['packages'])} packages, {size} bytes to {args.output_dir}"
        )
    except (
        AttributionError,
        OSError,
        ValueError,
        subprocess.CalledProcessError,
    ) as error:
        print(f"Attribution failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
