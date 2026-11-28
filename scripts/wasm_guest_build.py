"""Builds a Rust guest crate for wasm32-unknown-unknown into a fingerprint-cached artifact.

Shared by build-js-guest.py and build-syntax-guest.py. Each guest has its own Cargo.lock and
`[workspace]`, so it builds outside the host workspace, with clang as its C compiler.
"""

import hashlib
import json
import os
import shutil
import subprocess
import tempfile
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

TARGET = "wasm32-unknown-unknown"
TARGET_KEY = TARGET.replace("-", "_")
STAMP = "build-fingerprint"
WASM_MAGIC = b"\0asm"
CC_VARIABLE = f"CC_{TARGET_KEY}"
AR_VARIABLE = f"AR_{TARGET_KEY}"
CFLAGS_VARIABLE = f"CFLAGS_{TARGET_KEY}"
SKIPPED_SOURCES = {"target"}
CLANG_SUFFIXES = ("", "-22", "-21", "-20", "-19", "-18")
LLVM_DIRECTORIES = (
    Path("/opt/homebrew/opt/llvm/bin"),
    Path("/opt/homebrew/opt/llvm@18/bin"),
    Path("/usr/local/opt/llvm/bin"),
    Path("/usr/local/opt/llvm@18/bin"),
    Path("C:/Program Files/LLVM/bin"),
)
AMBIENT_PREFIXES = ("CARGO_PROFILE_", "CARGO_BUILD_TARGET", "CARGO_TARGET_WASM32")
AMBIENT_VARIABLES = ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CFLAGS", "CC", "AR")
RUSTFLAGS_SEPARATOR = "\x1f"


@dataclass(frozen=True)
class Guest:
    """A guest crate and what its build needs beyond the shared defaults."""

    label: str
    crate: Path
    artifact: str
    output: str
    scripts: tuple[Path, ...]
    extra_sources: tuple[Path, ...] = ()
    remaps: tuple[tuple[Path, str], ...] = ()
    cflags: tuple[str, ...] = ()
    cargo_config: tuple[str, ...] = ()
    verify: Callable[[Path], None] = lambda _artifact: None


def toolchain_error(label: str) -> str:
    return (
        f"The {label} needs clang with the WebAssembly backend and llvm-ar. Install "
        "LLVM (apt install clang llvm, brew install llvm, or nix develop), or set "
        f"{CC_VARIABLE} and {AR_VARIABLE}."
    )


def supports_wasm(clang: str) -> bool:
    try:
        targets = subprocess.check_output(
            [clang, "--print-targets"], text=True, stderr=subprocess.DEVNULL
        )
    except (OSError, subprocess.SubprocessError):
        return False
    return "wasm32" in targets


def candidates():
    for suffix in CLANG_SUFFIXES:
        yield f"clang{suffix}", f"llvm-ar{suffix}"
    for directory in LLVM_DIRECTORIES:
        yield str(directory / "clang"), str(directory / "llvm-ar")


def compiler(label: str) -> tuple[str, str]:
    configured = os.environ.get(CC_VARIABLE), os.environ.get(AR_VARIABLE)
    if all(configured):
        return configured[0] or "", configured[1] or ""
    for clang, archiver in candidates():
        clang_path, archiver_path = shutil.which(clang), shutil.which(archiver)
        if clang_path and archiver_path and supports_wasm(clang_path):
            return clang_path, archiver_path
    raise RuntimeError(toolchain_error(label))


def sources(crate: Path) -> list[Path]:
    return sorted(
        path
        for path in crate.rglob("*")
        if path.is_file()
        and not SKIPPED_SOURCES.intersection(path.relative_to(crate).parts)
    )


def fingerprint(guest: Guest, toolchain: str, clang_version: str) -> str:
    digest = hashlib.sha256(Path(__file__).read_bytes())
    for script in guest.scripts:
        digest.update(b"\0")
        digest.update(script.read_bytes())
    for value in (toolchain, TARGET, clang_version):
        digest.update(b"\0")
        digest.update(value.encode())
    named = [
        (path.relative_to(guest.crate).as_posix(), path)
        for path in sources(guest.crate)
    ]
    named += [(path.name, path) for path in guest.extra_sources]
    for name, path in named:
        digest.update(b"\0")
        digest.update(name.encode())
        digest.update(b"\0")
        digest.update(path.read_bytes())
    return digest.hexdigest()


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def cached(wasm: Path, stamp: Path, expected: str) -> bool:
    try:
        recorded = json.loads(stamp.read_text())
        return recorded == {"fingerprint": expected, "sha256": sha256(wasm)}
    except (OSError, ValueError):
        return False


def build_environment(clang: str, archiver: str, guest: Guest, target_dir: Path):
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")).resolve()
    remaps = (
        (cargo_home, "/cargo"),
        (guest.crate, "/guest"),
        (target_dir, "/target"),
        *guest.remaps,
    )
    environment = {
        name: value
        for name, value in os.environ.items()
        if name not in AMBIENT_VARIABLES and not name.startswith(AMBIENT_PREFIXES)
    }
    cflags = [f"-ffile-prefix-map={p}={r}" for p, r in remaps] + list(guest.cflags)
    return environment | {
        "SOURCE_DATE_EPOCH": "0",
        CC_VARIABLE: clang,
        AR_VARIABLE: archiver,
        CFLAGS_VARIABLE: " ".join(cflags),
        "CARGO_ENCODED_RUSTFLAGS": RUSTFLAGS_SEPARATOR.join(
            f"--remap-path-prefix={p}={r}" for p, r in remaps
        ),
    }


def cargo(subcommand: str, guest: Guest, target_dir: Path, *profile: str) -> list[str]:
    configs = [
        argument for value in guest.cargo_config for argument in ("--config", value)
    ]
    return [
        "cargo",
        subcommand,
        "--locked",
        *profile,
        "--target",
        TARGET,
        "--manifest-path",
        str(guest.crate / "Cargo.toml"),
        "--target-dir",
        str(target_dir),
        *configs,
    ]


def lint(guest: Guest, target_dir: Path) -> None:
    manifest = str(guest.crate / "Cargo.toml")
    subprocess.run(
        ["cargo", "fmt", "--check", "--manifest-path", manifest],
        cwd=guest.crate,
        check=True,
    )
    clang, archiver = compiler(guest.label)
    subprocess.run(
        [*cargo("clippy", guest, target_dir), "--", "-D", "warnings"],
        env=build_environment(clang, archiver, guest, target_dir),
        cwd=guest.crate,
        check=True,
    )


def build(guest: Guest, root: Path, target_dir: Path, force: bool) -> tuple[Path, str]:
    clang, archiver = compiler(guest.label)
    toolchain = subprocess.check_output(["rustc", "-vV"], text=True, cwd=guest.crate)
    clang_version = subprocess.check_output([clang, "--version"], text=True)
    wasm = root / guest.output
    stamp = root / STAMP
    expected = fingerprint(guest, toolchain, clang_version)
    if not force and cached(wasm, stamp, expected):
        return wasm, sha256(wasm)

    subprocess.run(
        cargo("build", guest, target_dir, "--release"),
        env=build_environment(clang, archiver, guest, target_dir),
        cwd=guest.crate,
        check=True,
    )
    artifact = target_dir / TARGET / "release" / guest.artifact
    if not artifact.read_bytes().startswith(WASM_MAGIC):
        raise RuntimeError(f"{artifact} is not a WebAssembly module")
    guest.verify(artifact)
    return publish(
        root,
        guest.output,
        STAMP,
        expected,
        lambda staged: shutil.copy2(artifact, staged),
    )


def publish(
    root: Path, output: str, stamp_name: str, expected: str, write
) -> tuple[Path, str]:
    root.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f"{root.name}-", dir=root) as directory:
        staged = Path(directory) / output
        write(staged)
        digest = sha256(staged)
        staged_stamp = Path(directory) / stamp_name
        staged_stamp.write_text(json.dumps({"fingerprint": expected, "sha256": digest}))
        stamp = root / stamp_name
        stamp.unlink(missing_ok=True)
        staged.replace(root / output)
        staged_stamp.replace(stamp)
    return root / output, digest
