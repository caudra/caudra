use std::thread;

use workcell_wasm_host::build::{Input, precompile, write, write_artifact};

#[path = "src/compilation.rs"]
mod compilation;

const GUEST: Input = Input {
    variable: "WORKCELL_SYNTAX_GUEST_WASM",
    what: "the tree-sitter guest wasm",
    make_target: "syntax-guest",
    script: "scripts/build-syntax-guest.py",
    artifact: "target/syntax-guest/syntax-guest.wasm",
    magic: b"\0asm",
    format: "a WebAssembly module",
};
const SHARED_SOURCE: &str = "src/compilation.rs";
const PRECOMPILED_GUEST: &str = "syntax-guest.cwasm.zst";
const PRECOMPILED_WHAT: &str = "the tree-sitter guest";
const COMPRESSED_GUEST: &str = "syntax-guest.wasm.zst";
/// The guest is 58 MB and its precompiled form 65 MB, nearly all grammar tables in data segments.
/// Level 19 takes them to 3.5 MB and 5.1 MB in about 20 seconds each, run side by side once per
/// guest change, and the runtime decompresses the precompiled one in about 50 ms.
const COMPRESSION_LEVEL: i32 = 19;

fn compress(bytes: &[u8], what: &str) -> Vec<u8> {
    zstd::bulk::compress(bytes, COMPRESSION_LEVEL)
        .unwrap_or_else(|error| panic!("could not compress {what}: {error}"))
}

fn main() {
    println!("cargo:rerun-if-changed={SHARED_SOURCE}");
    let guest = GUEST.read();
    let (compressed, precompiled) = thread::scope(|scope| {
        let precompiled = scope.spawn(|| {
            compress(
                &precompile(&guest, PRECOMPILED_WHAT, compilation::configure),
                "the precompiled tree-sitter guest",
            )
        });
        let compressed = compress(&guest, "the tree-sitter guest");
        (
            compressed,
            precompiled
                .join()
                .unwrap_or_else(|_| panic!("precompiling the tree-sitter guest panicked")),
        )
    });
    write(COMPRESSED_GUEST, &compressed);
    write_artifact(PRECOMPILED_GUEST, &precompiled);
}
