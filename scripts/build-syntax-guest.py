import argparse
import json
import subprocess
from pathlib import Path

import wasm_guest_build
from wasm_guest_build import TARGET, WASM_MAGIC, Guest

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "workcell" / "crates" / "syntax-guest"
ABI = ROOT / "workcell" / "crates" / "syntax-runtime" / "src" / "abi.rs"
ARTIFACT = "workcell_syntax_guest.wasm"
OUTPUT = "syntax-guest.wasm"
COMPAT_HEADER = Path("c") / "compat.h"
LEGACY_WASM_SOURCES = Path("c") / "legacy-wasm-src"
LANGUAGE_PACKAGE = "tree-sitter-language"
LANGUAGE_HEADERS = Path("wasm") / "include"
LINKS_OVERRIDE = f"target.{TARGET}.{LANGUAGE_PACKAGE}"
# rustc enables bulk memory for wasm32 and clang 18 does not, so the C side's variable-length
# memcpy and memset become memory.copy and memory.fill too; parses run about 2% faster.
C_TARGET_FEATURES = ("-mbulk-memory",)
WASM_VERSION = b"\1\0\0\0"
IMPORT_SECTION = 2
FUNCTION_IMPORT = 0
TABLE_IMPORT = 1
MEMORY_IMPORT = 2
GLOBAL_IMPORT = 3
TAG_IMPORT = 4
LIMITS_HAVE_MAXIMUM = 1
REFERENCE_TYPE_BYTES = 1
TAG_ATTRIBUTE_BYTES = 1
GLOBAL_DESCRIPTOR_BYTES = 2
LEB128_PAYLOAD = 0x7F
LEB128_CONTINUE = 0x80
LEB128_SHIFT = 7


def language_headers(crate: Path) -> Path:
    """The libc headers tree-sitter-language ships for wasm32, from the guest's lock."""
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
    for package in metadata["packages"]:
        if package["name"] == LANGUAGE_PACKAGE:
            return Path(package["manifest_path"]).parent / LANGUAGE_HEADERS
    raise RuntimeError(f"{crate} does not depend on {LANGUAGE_PACKAGE}")


def guest(crate: Path) -> Guest:
    """tree-sitter-language 0.1.9 hands grammar build scripts sources that refuse to
    compile, so its build script is replaced by a links override naming the guest's empty
    stand-ins. Scanners that miss a libc declaration get it from the compat header."""
    headers = language_headers(crate)
    return Guest(
        label="syntax guest",
        crate=crate,
        artifact=ARTIFACT,
        output=OUTPUT,
        scripts=(Path(__file__),),
        extra_sources=(ABI,),
        remaps=((ABI.parent, "/syntax-runtime"),),
        cflags=(
            *C_TARGET_FEATURES,
            "-isystem",
            str(headers),
            "-include",
            str(crate / COMPAT_HEADER),
        ),
        cargo_config=(
            f"{LINKS_OVERRIDE}.wasm-headers={json.dumps(str(headers))}",
            f"{LINKS_OVERRIDE}.wasm-src={json.dumps(str(crate / LEGACY_WASM_SOURCES))}",
        ),
        verify=require_no_imports,
    )


def leb128(module: bytes, offset: int) -> tuple[int, int]:
    value = shift = 0
    while True:
        if offset >= len(module):
            raise RuntimeError("the WebAssembly module ends inside a number")
        byte = module[offset]
        offset += 1
        value |= (byte & LEB128_PAYLOAD) << shift
        shift += LEB128_SHIFT
        if not byte & LEB128_CONTINUE:
            return value, offset


def name(module: bytes, offset: int) -> tuple[str, int]:
    length, offset = leb128(module, offset)
    if offset + length > len(module):
        raise RuntimeError("the WebAssembly module ends inside a name")
    return module[offset : offset + length].decode(errors="replace"), offset + length


def byte(module: bytes, offset: int) -> int:
    if offset >= len(module):
        raise RuntimeError("the WebAssembly module ends inside an import")
    return module[offset]


def limits(module: bytes, offset: int) -> int:
    flags = byte(module, offset)
    _, offset = leb128(module, offset + 1)
    if flags & LIMITS_HAVE_MAXIMUM:
        _, offset = leb128(module, offset)
    return offset


def import_descriptor(module: bytes, kind: int, offset: int) -> int:
    if kind == FUNCTION_IMPORT:
        return leb128(module, offset)[1]
    if kind == TABLE_IMPORT:
        return limits(module, offset + REFERENCE_TYPE_BYTES)
    if kind == MEMORY_IMPORT:
        return limits(module, offset)
    if kind == GLOBAL_IMPORT:
        return offset + GLOBAL_DESCRIPTOR_BYTES
    if kind == TAG_IMPORT:
        return leb128(module, offset + TAG_ATTRIBUTE_BYTES)[1]
    raise RuntimeError(f"the WebAssembly module has an import of unknown kind {kind}")


def imports(module: bytes) -> list[str]:
    """The `module.name` of every import the WebAssembly module declares."""
    if not module.startswith(WASM_MAGIC + WASM_VERSION):
        raise RuntimeError("not a WebAssembly 1.0 module")
    offset = len(WASM_MAGIC + WASM_VERSION)
    while offset < len(module):
        section = module[offset]
        size, offset = leb128(module, offset + 1)
        if section == IMPORT_SECTION:
            count, offset = leb128(module, offset)
            found = []
            for _ in range(count):
                namespace, offset = name(module, offset)
                field, offset = name(module, offset)
                offset = import_descriptor(module, byte(module, offset), offset + 1)
                found.append(f"{namespace}.{field}")
            return found
        offset += size
    return []


def require_no_imports(artifact: Path) -> None:
    found = imports(artifact.read_bytes())
    if found:
        raise RuntimeError(
            f"{artifact} imports {', '.join(found)}. The syntax guest must define "
            "every symbol itself: add a missing libc function to the guest, never "
            "to the host."
        )


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--guest", type=Path, default=CRATE)
    parser.add_argument("--root", type=Path, default=ROOT / "target" / "syntax-guest")
    parser.add_argument(
        "--target-dir", type=Path, default=ROOT / "target" / "syntax-guest-build"
    )
    parser.add_argument("--force", action="store_true")
    parser.add_argument("--lint", action="store_true")
    args = parser.parse_args()
    spec = guest(args.guest.resolve())
    if args.lint:
        wasm_guest_build.lint(spec, args.target_dir.resolve())
        return
    wasm, digest = wasm_guest_build.build(
        spec, args.root.resolve(), args.target_dir.resolve(), args.force
    )
    print(f"syntax-guest {digest}: {wasm}")


if __name__ == "__main__":
    main()
