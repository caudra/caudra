//! What the checker's TypeScript snapshot is made of. `build.rs` prepares the snapshot from these
//! and the crate embeds it; the checker prepares the same snapshot itself when it cannot use that
//! one.

use std::io::{self, Read};

use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};

pub(crate) const CHECKER_JS: &str = include_str!("checker.js");
pub(crate) const LIB: &str = include_str!("lib.es2022.d.ts");
/// Guest stack tsc may use, under the checker's limits.
pub(crate) const STACK_BYTES: usize = 768 << 10;
/// tsc recurses deeply through QuickJS's native frames: 1 MiB overflows at about 100 nested
/// array literals.
pub(crate) const WASM_STACK_BYTES: usize = 8 << 20;
pub(crate) const THREAD_STACK_BYTES: usize = WASM_STACK_BYTES + (2 << 20);
/// A snapshot artifact opens with its [`key`], then the SHA-256 of its [`prelude`], each this long.
pub(crate) const DIGEST_LEN: usize = 32;

/// The prelude that loads TypeScript and the checker with its lib into a fresh guest.
pub(crate) fn prelude(typescript_gz: &[u8]) -> io::Result<String> {
    let mut source = String::new();
    GzDecoder::new(typescript_gz).read_to_string(&mut source)?;
    let lib = serde_json::to_string(LIB).map_err(io::Error::other)?;
    Ok(format!("{source}\n;\n({CHECKER_JS})({lib})"))
}

/// Identifies what a snapshot was prepared from: the guest, TypeScript, the checker, its lib and
/// tsc's guest stack.
pub(crate) fn key(guest_wasm: &[u8], typescript_gz: &[u8]) -> [u8; DIGEST_LEN] {
    let mut hasher = Sha256::new();
    for part in [
        guest_wasm,
        typescript_gz,
        CHECKER_JS.as_bytes(),
        LIB.as_bytes(),
        &(STACK_BYTES as u64).to_le_bytes(),
    ] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hasher.finalize().into()
}
