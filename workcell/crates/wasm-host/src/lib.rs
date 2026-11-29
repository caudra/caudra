//! What Workcell's embedded wasm guests share on the host: loading the artifact `build.rs`
//! precompiled for the target, compiling the guest when the engine refuses that artifact, and the
//! thread that advances an engine's epoch so guest calls can be interrupted.

pub mod build;

use std::io;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use wasmtime::{Engine, Module};

/// How often a [`Ticker`] advances its engine's epoch.
pub const EPOCH_TICK: Duration = Duration::from_millis(10);
const DIGEST_MISMATCH: &str = "the precompiled guest does not match the digest its build wrote";

/// Whether a build-time artifact was used, or this process did that work itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Embedded,
    Fallback,
}

/// How an [`Artifact`]'s bytes are stored in the binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Raw,
    /// zstd-compressed, decompressing to at most `max_bytes`.
    Zstd {
        max_bytes: usize,
    },
}

/// A guest precompiled by its crate's `build.rs`, which wrote it with [`build::write_artifact`],
/// embedded in this binary with [`embedded_artifact!`]. Wasmtime runs a precompiled module as
/// trusted machine code. Loading checks the bytes against the digest written beside them, which
/// catches a truncated or mismatched file but says nothing about where the bytes came from: anyone
/// can compute a digest, and `Artifact::embedded` is public for the macro's sake.
#[derive(Debug, Clone, Copy)]
pub struct Artifact {
    bytes: &'static [u8],
    digest: &'static [u8; build::DIGEST_BYTES],
    encoding: Encoding,
}

impl Artifact {
    /// For [`embedded_artifact!`], which passes the files `build::write_artifact` wrote. Any other
    /// caller vouches for `bytes` itself: they run as machine code once they match `digest`.
    #[doc(hidden)]
    #[must_use]
    pub const fn embedded(
        bytes: &'static [u8],
        digest: &'static [u8; build::DIGEST_BYTES],
        encoding: Encoding,
    ) -> Self {
        Self {
            bytes,
            digest,
            encoding,
        }
    }

    /// Bytes stored in the binary, which may be compressed.
    #[must_use]
    pub fn stored_bytes(&self) -> usize {
        self.bytes.len()
    }

    fn load(&self, engine: &Engine) -> wasmtime::Result<Module> {
        if build::digest(self.bytes) != *self.digest {
            return Err(wasmtime::Error::msg(DIGEST_MISMATCH));
        }
        match self.encoding {
            Encoding::Raw => deserialize(engine, self.bytes),
            Encoding::Zstd { max_bytes } => {
                deserialize(engine, &zstd::bulk::decompress(self.bytes, max_bytes)?)
            }
        }
    }
}

/// Embeds the artifact `build.rs` wrote to `file` in `OUT_DIR` with [`build::write_artifact`],
/// and the digest beside it, as an [`Artifact`]: `embedded_artifact!("guest.cwasm")`, or
/// `embedded_artifact!("guest.cwasm.zst", zstd: max_bytes)` for a compressed one.
#[macro_export]
macro_rules! embedded_artifact {
    ($file:literal) => {
        $crate::embedded_artifact!(@ $file, $crate::Encoding::Raw)
    };
    ($file:literal, zstd: $max_bytes:expr) => {
        $crate::embedded_artifact!(@ $file, $crate::Encoding::Zstd { max_bytes: $max_bytes })
    };
    (@ $file:literal, $encoding:expr) => {
        $crate::Artifact::embedded(
            include_bytes!(concat!(env!("OUT_DIR"), "/", $file)),
            // The suffix is build::DIGEST_SUFFIX, which concat! cannot read.
            include_bytes!(concat!(env!("OUT_DIR"), "/", $file, ".sha256")),
            $encoding,
        )
    };
}

/// Loads `artifact`, or runs `compile` when it does not load: a digest that does not match, an
/// empty artifact, another wasmtime version, another engine configuration, or CPU features this
/// machine lacks.
pub fn guest_module(
    engine: &Engine,
    guest: &'static str,
    artifact: &Artifact,
    compile: impl FnOnce() -> wasmtime::Result<Module>,
) -> wasmtime::Result<(Module, Origin)> {
    match artifact.load(engine) {
        Ok(module) => Ok((module, Origin::Embedded)),
        Err(error) => {
            tracing::warn!(
                %error,
                guest,
                stored_bytes = artifact.stored_bytes(),
                "the engine refused a precompiled guest, compiling it instead"
            );
            Ok((compile()?, Origin::Fallback))
        }
    }
}

#[allow(unsafe_code)]
fn deserialize(engine: &Engine, precompiled: &[u8]) -> wasmtime::Result<Module> {
    // SAFETY: wasmtime runs `precompiled` as trusted machine code. Only `Artifact::load` calls
    // this, with an `Artifact`'s bytes, at most zstd-decompressed here, once they match the
    // SHA-256 stored beside them. That check is for integrity only: `Artifact::embedded` takes any
    // `'static` bytes with their digest. Soundness rests on every `Artifact` coming from
    // `embedded_artifact!`, which embeds the files the crate's `build.rs` wrote with
    // `build::write_artifact` from a guest built in this repository (the QuickJS guest or the
    // tree-sitter guest) with `build::precompile`, that is `Engine::precompile_module` of this same
    // wasmtime version (the workspace pins it exactly). Wasmtime checks the version, the engine
    // configuration and the CPU features on load, and returns an error when they differ.
    unsafe { Module::deserialize(engine, precompiled) }
}

/// Advances an engine's epoch every [`EPOCH_TICK`] on a thread of its own, until dropped.
pub struct Ticker {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Ticker {
    pub fn start(engine: Engine, thread_name: &str) -> io::Result<Self> {
        let (stop, ticks) = mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name(thread_name.to_owned())
            .spawn(move || {
                while let Err(RecvTimeoutError::Timeout) = ticks.recv_timeout(EPOCH_TICK) {
                    engine.increment_epoch();
                }
            })?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use wasmtime::{Engine, Module};

    use super::{Artifact, DIGEST_MISMATCH, Encoding, Origin, build, guest_module};

    /// The smallest valid module: its magic and version.
    const EMPTY_MODULE: &[u8] = b"\0asm\x01\0\0\0";
    const GUEST: &str = "test";

    #[test]
    fn an_artifact_off_its_digest_never_reaches_the_engine() {
        let engine = Engine::default();
        let precompiled: &'static [u8] = engine
            .precompile_module(EMPTY_MODULE)
            .expect("the module precompiles")
            .leak();
        let digest: &'static [u8; build::DIGEST_BYTES] = Box::leak(Box::new(build::digest(b"")));
        let artifact = Artifact::embedded(precompiled, digest, Encoding::Raw);
        let error = artifact.load(&engine).expect_err("the digest differs");
        assert_eq!(error.to_string(), DIGEST_MISMATCH);
        let (_, origin) = guest_module(&engine, GUEST, &artifact, || {
            Module::new(&engine, EMPTY_MODULE)
        })
        .expect("the fallback compiles");
        assert_eq!(origin, Origin::Fallback);
        let matching = Artifact::embedded(
            precompiled,
            Box::leak(Box::new(build::digest(precompiled))),
            Encoding::Raw,
        );
        assert!(matching.load(&engine).is_ok(), "a matching artifact loads");
    }
}
