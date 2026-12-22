import hashlib
import json
import os
import re
import subprocess
import tomllib
from collections import defaultdict
from pathlib import Path

from release import ROOT, digest, require

TARGET = "x86_64-unknown-linux-gnu"
DOCKERFILE = Path("caudra-relay/Dockerfile")
ROW = re.compile(r"(\d+)\t(\S+) v(\S+)( \(proc-macro\))?(?: \((.+)\))?\t(.*)")


def builder_recipe() -> str:
    text = (ROOT / DOCKERFILE).read_text()
    stages = list(re.finditer(r"(?im)^[ \t]*FROM[ \t]+.*", text))
    require(
        len(stages) >= 2 and stages[0].group().lower().endswith(" as builder"),
        "Expected the relay Dockerfile to start with the builder stage",
    )
    return text[: stages[1].start()]


def cargo_tree() -> str:
    channel = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())["toolchain"][
        "channel"
    ]
    return subprocess.check_output(
        [
            "cargo",
            "tree",
            "--locked",
            "--package",
            "caudra-relay",
            "--target",
            TARGET,
            "--edges",
            "normal,build",
            "--prefix",
            "depth",
            "--format",
            "\t{p}\t{f}",
        ],
        cwd=ROOT,
        env=dict(os.environ, RUSTUP_TOOLCHAIN=channel, CARGO_TERM_COLOR="never"),
        encoding="utf-8",
    )


def graph(workspace_version: str) -> tuple[list, set[Path], set[str]]:
    locked = defaultdict(list)
    for package in tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]:
        locked[package["name"], package["version"]].append(package)

    rows, local, names = [], set(), set()
    previous_depth = -1
    for line in cargo_tree().splitlines():
        match = ROW.fullmatch(line)
        if not match:
            raise ValueError(f"Unexpected cargo tree row: {line!r}")
        level, name, version, macro, location, features = match.groups()
        depth = int(level)
        if depth > previous_depth + 1 or (rows and depth == 0):
            raise ValueError(f"Invalid cargo tree depth: {line}")
        previous_depth = depth
        candidates = locked[name, version]
        require(
            len(candidates) == 1, f"Cannot identify {name} v{version} in Cargo.lock"
        )
        package = candidates[0]
        source = package.get("source")
        checksum = package.get("checksum")
        if source is None:
            path = Path(location or "").relative_to(ROOT)
            require(
                path != Path() and ".." not in path.parts, f"Invalid local path: {path}"
            )
            manifest = tomllib.loads((ROOT / path / "Cargo.toml").read_text())
            if manifest["package"]["version"] == {"workspace": True}:
                require(
                    version == workspace_version, f"Wrong workspace version: {name}"
                )
                version = None
            local.add(path)
            source = path.as_posix()
        elif source.startswith("git+"):
            require(
                source.startswith(f"git+{location}")
                and re.search(r"#[a-f0-9]{40}$", source) is not None,
                f"Missing locked git revision for {name}",
            )
        else:
            require(
                location is None
                and source.startswith("registry+")
                and re.fullmatch(r"[a-f0-9]{64}", checksum or "") is not None,
                f"Missing locked registry checksum for {name}",
            )
        names.add(name)
        rows.append((depth, name, version, macro, source, checksum, features))
    require(
        bool(rows) and rows[0][1] == "caudra-relay" and DOCKERFILE.parent in local,
        "Missing relay dependency tree",
    )
    return rows, local, names


def files(local: set[Path]) -> dict[str, tuple[str, str]]:
    paths = [".cargo", ".dockerignore", "rust-toolchain.toml", *sorted(local)]
    tracked = subprocess.check_output(
        ["git", "ls-files", "--stage", "-z", "--", *paths], cwd=ROOT
    )
    inputs = {}
    for entry in tracked.decode().removesuffix("\0").split("\0"):
        metadata, name = entry.split("\t", 1)
        mode, _, stage = metadata.split()
        path = ROOT / name
        require(
            mode in {"100644", "100755"} and stage == "0" and not path.is_symlink(),
            f"Expected a regular tracked file: {name}",
        )
        if Path(name) != DOCKERFILE:
            inputs[name] = (mode, digest(path))
    for path in local:
        require(f"{path}/Cargo.toml" in inputs, f"Untracked relay dependency: {path}")
    return inputs


def fingerprint(builder: str) -> str:
    require(
        re.fullmatch(r"[^@\s]+@sha256:[a-f0-9]{64}", builder) is not None,
        "Pin the relay builder image by digest",
    )
    manifest = tomllib.loads((ROOT / "Cargo.toml").read_text())
    workspace = manifest["workspace"]
    rows, local, names = graph(workspace["package"].pop("version"))
    dependencies = {
        key: spec
        for key, spec in workspace["dependencies"].items()
        if (spec.get("package", key) if isinstance(spec, dict) else key) in names
    }
    inputs = {
        "schema": 1,
        "target": TARGET,
        "builder": builder,
        "recipe": builder_recipe(),
        "release": manifest["profile"]["release"],
        "resolver": workspace["resolver"],
        "package": workspace["package"],
        "lints": workspace.get("lints"),
        "dependencies": dependencies,
        "tree": rows,
        "files": files(local),
    }
    return hashlib.sha256(json.dumps(inputs, sort_keys=True).encode()).hexdigest()
