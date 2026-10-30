use std::fmt::Write as _;
use std::hash::{Hash, Hasher};

use sha2::{Digest, Sha256};
use wasmtime::Engine;

use crate::Limits;

const FIELD_SEPARATOR: &[u8] = b"\0";

/// Everything that can change what a script does: a journal recorded under one fingerprint only
/// replays under the same one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Fingerprint {
    /// wasmtime version, compiler target and flags, and engine configuration.
    pub engine_sha256: String,
    pub wasm_sha256: String,
    pub prelude_sha256: String,
    pub limits: Limits,
}

impl Fingerprint {
    pub fn digest(&self) -> String {
        let limits = &self.limits;
        let mut digest = Sha256::new();
        for field in [
            self.engine_sha256.clone(),
            self.wasm_sha256.clone(),
            self.prelude_sha256.clone(),
            limits.polls.to_string(),
            limits.wall_time.as_nanos().to_string(),
            limits.memory_bytes.to_string(),
            limits.host_calls.to_string(),
            limits.stack_bytes.to_string(),
        ] {
            digest.update(field.as_bytes());
            digest.update(FIELD_SEPARATOR);
        }
        hex(&digest.finalize())
    }
}

struct DigestHasher(Sha256);

impl Hasher for DigestHasher {
    fn finish(&self) -> u64 {
        u64::from_le_bytes(
            self.0.clone().finalize()[..size_of::<u64>()]
                .try_into()
                .unwrap_or_default(),
        )
    }

    fn write(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }
}

pub(crate) fn engine_digest(engine: &Engine) -> String {
    let mut hasher = DigestHasher(Sha256::new());
    engine.precompile_compatibility_hash().hash(&mut hasher);
    hex(&hasher.0.finalize())
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}
