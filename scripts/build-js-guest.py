import argparse
import gzip
import hashlib
import json
import os
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GUEST = ROOT / "workcell" / "crates" / "js-guest"
TARGET = "wasm32-unknown-unknown"
TARGET_KEY = TARGET.replace("-", "_")
ARTIFACT = "workcell_js_guest.wasm"
OUTPUT = "js-guest.wasm"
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
TOOLCHAIN_ERROR = (
    "The JS guest needs clang with the WebAssembly backend and llvm-ar. Install LLVM "
    "(apt install clang llvm, brew install llvm, or nix develop), or set "
    f"{CC_VARIABLE} and {AR_VARIABLE}."
)
TYPESCRIPT_VERSION = "5.9.3"
TYPESCRIPT_URL = (
    f"https://registry.npmjs.org/typescript/-/typescript-{TYPESCRIPT_VERSION}.tgz"
)
TYPESCRIPT_SHA256 = "10e108c9cf7d5f2879053dff18515fb405abf2ccef63eaaf017d9c571687a1d3"
TYPESCRIPT_TARBALL = f"typescript-{TYPESCRIPT_VERSION}.tgz"
TYPESCRIPT_MEMBER = "package/lib/typescript.js"
TYPESCRIPT_OUTPUT = "typescript.js.gz"
TYPESCRIPT_STAMP = "typescript-fingerprint"
TYPESCRIPT_GZIP_LEVEL = 9
FETCH_TIMEOUT_SECONDS = 120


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


def compiler() -> tuple[str, str]:
    configured = os.environ.get(CC_VARIABLE), os.environ.get(AR_VARIABLE)
    if all(configured):
        return configured[0] or "", configured[1] or ""
    for clang, archiver in candidates():
        clang_path, archiver_path = shutil.which(clang), shutil.which(archiver)
        if clang_path and archiver_path and supports_wasm(clang_path):
            return clang_path, archiver_path
    raise RuntimeError(TOOLCHAIN_ERROR)


def sources(guest: Path) -> list[Path]:
    return sorted(
        path
        for path in guest.rglob("*")
        if path.is_file()
        and not SKIPPED_SOURCES.intersection(path.relative_to(guest).parts)
    )


def fingerprint(guest: Path, toolchain: str, clang_version: str) -> str:
    digest = hashlib.sha256(Path(__file__).read_bytes())
    for value in (toolchain, TARGET, clang_version):
        digest.update(b"\0")
        digest.update(value.encode())
    for path in sources(guest):
        digest.update(b"\0")
        digest.update(path.relative_to(guest).as_posix().encode())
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


def build_environment(clang: str, archiver: str, guest: Path, target_dir: Path):
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")).resolve()
    remaps = ((cargo_home, "/cargo"), (guest, "/guest"), (target_dir, "/target"))
    environment = {
        name: value
        for name, value in os.environ.items()
        if name not in AMBIENT_VARIABLES and not name.startswith(AMBIENT_PREFIXES)
    }
    return environment | {
        "SOURCE_DATE_EPOCH": "0",
        CC_VARIABLE: clang,
        AR_VARIABLE: archiver,
        CFLAGS_VARIABLE: " ".join(f"-ffile-prefix-map={p}={r}" for p, r in remaps),
        "CARGO_ENCODED_RUSTFLAGS": RUSTFLAGS_SEPARATOR.join(
            f"--remap-path-prefix={p}={r}" for p, r in remaps
        ),
    }


def lint(guest: Path, target_dir: Path) -> None:
    manifest = str(guest / "Cargo.toml")
    subprocess.run(
        ["cargo", "fmt", "--check", "--manifest-path", manifest], cwd=guest, check=True
    )
    clang, archiver = compiler()
    subprocess.run(
        [
            "cargo",
            "clippy",
            "--locked",
            "--target",
            TARGET,
            "--manifest-path",
            manifest,
            "--target-dir",
            str(target_dir),
            "--",
            "-D",
            "warnings",
        ],
        env=build_environment(clang, archiver, guest, target_dir),
        cwd=guest,
        check=True,
    )


def build(guest: Path, root: Path, target_dir: Path, force: bool) -> tuple[Path, str]:
    clang, archiver = compiler()
    toolchain = subprocess.check_output(["rustc", "-vV"], text=True, cwd=guest)
    clang_version = subprocess.check_output([clang, "--version"], text=True)
    wasm = root / OUTPUT
    stamp = root / STAMP
    expected = fingerprint(guest, toolchain, clang_version)
    if not force and cached(wasm, stamp, expected):
        return wasm, sha256(wasm)

    subprocess.run(
        [
            "cargo",
            "build",
            "--locked",
            "--release",
            "--target",
            TARGET,
            "--manifest-path",
            str(guest / "Cargo.toml"),
            "--target-dir",
            str(target_dir),
        ],
        env=build_environment(clang, archiver, guest, target_dir),
        cwd=guest,
        check=True,
    )
    artifact = target_dir / TARGET / "release" / ARTIFACT
    if not artifact.read_bytes().startswith(WASM_MAGIC):
        raise RuntimeError(f"{artifact} is not a WebAssembly module")
    return publish(
        root, OUTPUT, STAMP, expected, lambda staged: shutil.copy2(artifact, staged)
    )


def publish(
    root: Path, output: str, stamp_name: str, expected: str, write
) -> tuple[Path, str]:
    root.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="js-guest-", dir=root) as directory:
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


def fetch(url: str, destination: Path, expected: str) -> None:
    if destination.is_file() and sha256(destination) == expected:
        return
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=destination.parent, delete=False) as staged:
        staged_path = Path(staged.name)
    try:
        with (
            urllib.request.urlopen(url, timeout=FETCH_TIMEOUT_SECONDS) as response,
            staged_path.open("wb") as file,
        ):
            shutil.copyfileobj(response, file)
        actual = sha256(staged_path)
        if actual != expected:
            raise RuntimeError(f"{url} has sha256 {actual}, expected {expected}")
        staged_path.replace(destination)
    finally:
        staged_path.unlink(missing_ok=True)


def prepare_typescript(root: Path, force: bool) -> tuple[Path, str]:
    """Fetches the pinned TypeScript tarball once and gzips its lib/typescript.js."""
    output = root / TYPESCRIPT_OUTPUT
    stamp = root / TYPESCRIPT_STAMP
    expected = sha256(Path(__file__))
    if not force and cached(output, stamp, expected):
        return output, sha256(output)
    tarball = root / TYPESCRIPT_TARBALL
    fetch(TYPESCRIPT_URL, tarball, TYPESCRIPT_SHA256)
    with tarfile.open(tarball) as archive:
        member = archive.extractfile(TYPESCRIPT_MEMBER)
        if member is None:
            raise RuntimeError(f"{tarball} has no {TYPESCRIPT_MEMBER}")
        source = member.read()
    compressed = gzip.compress(source, TYPESCRIPT_GZIP_LEVEL, mtime=0)
    return publish(
        root,
        TYPESCRIPT_OUTPUT,
        TYPESCRIPT_STAMP,
        expected,
        lambda staged: staged.write_bytes(compressed),
    )


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--guest", type=Path, default=GUEST)
    parser.add_argument("--root", type=Path, default=ROOT / "target" / "js-guest")
    parser.add_argument(
        "--target-dir", type=Path, default=ROOT / "target" / "js-guest-build"
    )
    parser.add_argument("--force", action="store_true")
    parser.add_argument("--lint", action="store_true")
    args = parser.parse_args()
    if args.lint:
        lint(args.guest.resolve(), args.target_dir.resolve())
        return
    root = args.root.resolve()
    wasm, digest = build(
        args.guest.resolve(), root, args.target_dir.resolve(), args.force
    )
    print(f"js-guest {digest}: {wasm}")
    typescript, digest = prepare_typescript(root, args.force)
    print(f"typescript {TYPESCRIPT_VERSION} {digest}: {typescript}")


if __name__ == "__main__":
    main()
