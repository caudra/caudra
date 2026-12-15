import argparse
import gzip
import json
import os
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request
from dataclasses import replace
from pathlib import Path

import wasm_guest_build
from wasm_guest_build import Guest, cached, publish, sha256

ROOT = Path(__file__).resolve().parent.parent
GUEST = Guest(
    label="JS guest",
    crate=ROOT / "workcell" / "crates" / "js-guest",
    artifact="workcell_js_guest.wasm",
    output="js-guest.wasm",
    scripts=(Path(__file__),),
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
QUICKJS_SYS = "rquickjs-sys"
WASI_LIBC_INCLUDE = ("vendor", "wasi-libc", "include")
WASI_LIBC_HEADERS = "wasi-libc-include"


def wasi_libc_include(crate: Path, target_dir: Path) -> str:
    """On Windows, rquickjs-sys hands clang its libc headers as a canonicalized `\\\\?\\` path,
    under which clang cannot open `bits/alltypes.h`. clang ignores a second search path naming
    the same directory, so it searches a copy instead."""
    metadata = json.loads(
        subprocess.check_output(
            [
                "cargo",
                "metadata",
                "--locked",
                "--format-version",
                "1",
                "--manifest-path",
                str(crate / "Cargo.toml"),
            ],
            cwd=crate,
        )
    )
    manifest = next(
        Path(package["manifest_path"])
        for package in metadata["packages"]
        if package["name"] == QUICKJS_SYS
    )
    headers = target_dir / WASI_LIBC_HEADERS
    shutil.rmtree(headers, ignore_errors=True)
    shutil.copytree(manifest.parent.joinpath(*WASI_LIBC_INCLUDE), headers)
    return f"-isystem{headers.as_posix()}"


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
    parser.add_argument("--guest", type=Path, default=GUEST.crate)
    parser.add_argument("--root", type=Path, default=ROOT / "target" / "js-guest")
    parser.add_argument(
        "--target-dir", type=Path, default=ROOT / "target" / "js-guest-build"
    )
    parser.add_argument("--force", action="store_true")
    parser.add_argument("--lint", action="store_true")
    args = parser.parse_args()
    guest = replace(GUEST, crate=args.guest.resolve())
    target_dir = args.target_dir.resolve()
    if os.name == "nt":
        guest = replace(guest, cflags=(wasi_libc_include(guest.crate, target_dir),))
    if args.lint:
        wasm_guest_build.lint(guest, target_dir)
        return
    root = args.root.resolve()
    wasm, digest = wasm_guest_build.build(guest, root, target_dir, args.force)
    print(f"js-guest {digest}: {wasm}")
    typescript, digest = prepare_typescript(root, args.force)
    print(f"typescript {TYPESCRIPT_VERSION} {digest}: {typescript}")


if __name__ == "__main__":
    main()
