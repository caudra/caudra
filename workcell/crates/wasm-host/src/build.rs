//! For the `build.rs` of a crate that embeds a guest: reading the artifact a guest build script
//! wrote, and precompiling the guest for the target.

use std::env;
use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};
use wasmtime::{Config, Engine};

pub const DIGEST_BYTES: usize = 32;
/// What [`write_artifact`] appends to an artifact's file name for its digest.
pub const DIGEST_SUFFIX: &str = ".sha256";

/// A file a guest build script writes under `<repo>/target/` and a crate embeds.
pub struct Input {
    pub variable: &'static str,
    pub what: &'static str,
    /// The Make target that builds it.
    pub make_target: &'static str,
    /// The script behind [`Self::make_target`], relative to the repository.
    pub script: &'static str,
    /// Where the script writes it, relative to the repository.
    pub artifact: &'static str,
    pub magic: &'static [u8],
    pub format: &'static str,
}

impl Input {
    /// Reads the file the environment variable names, panicking with how to build it when the
    /// variable is unset or the file is missing or of another format.
    pub fn read(&self) -> Vec<u8> {
        let Self {
            variable,
            what,
            make_target,
            script,
            artifact,
            magic,
            format,
        } = self;
        println!("cargo:rerun-if-env-changed={variable}");
        let embedder = env::var("CARGO_PKG_NAME").unwrap_or_default();
        let Some(path) = env::var_os(variable) else {
            panic!(
                "{variable} is not set. It names {what} that {embedder} embeds. Build it with \
                 `make {make_target}` (or `python3 {script}`) and export \
                 {variable}=<repo>/{artifact}; Make targets export it for you."
            );
        };
        let path = Path::new(&path);
        println!("cargo:rerun-if-changed={}", path.display());
        assert!(
            path.is_absolute(),
            "{variable} must be an absolute path, got {}",
            path.display()
        );
        let bytes = fs::read(path).unwrap_or_else(|error| {
            panic!(
                "{variable} does not name a readable file at {}: {error}. Run `make {make_target}`.",
                path.display()
            )
        });
        assert!(
            bytes.starts_with(magic),
            "{variable} at {} is not {format}",
            path.display()
        );
        bytes
    }
}

/// Compiles `guest` for the target being built, so the runtime loads it instead of compiling it
/// in every process. A target this wasmtime cannot compile for gets an empty artifact, and the
/// runtime compiles the guest itself.
///
/// `configure` holds the engine settings that shape the compiled code, the same ones every
/// runtime engine applies, so the engine accepts the artifact.
pub fn precompile(guest: &[u8], what: &str, configure: fn(&mut Config) -> &mut Config) -> Vec<u8> {
    let target = env::var("TARGET").expect("Cargo sets TARGET for build scripts");
    compile(guest, &target, configure).unwrap_or_else(|error| {
        println!(
            "cargo:warning=could not precompile {what} for {target}, so the runtime compiles it \
             at startup: {error}"
        );
        Vec::new()
    })
}

/// An explicit target also keeps wasmtime from tuning the code to the build machine's CPU, so the
/// artifact loads on any CPU of that architecture.
fn compile(
    guest: &[u8],
    target: &str,
    configure: fn(&mut Config) -> &mut Config,
) -> wasmtime::Result<Vec<u8>> {
    let mut config = Config::new();
    configure(&mut config).target(target)?;
    Engine::new(&config)?.precompile_module(guest)
}

/// Writes `bytes` to `file` in `OUT_DIR`.
pub fn write(file: &str, bytes: &[u8]) {
    let out_dir = env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR for build scripts");
    let path = Path::new(&out_dir).join(file);
    fs::write(&path, bytes)
        .unwrap_or_else(|error| panic!("could not write {}: {error}", path.display()));
}

/// Writes a precompiled artifact to `file` in `OUT_DIR` and its digest beside it, for
/// [`embedded_artifact!`](crate::embedded_artifact) to embed and [`crate::guest_module`] to check.
pub fn write_artifact(file: &str, bytes: &[u8]) {
    write(file, bytes);
    write(&format!("{file}{DIGEST_SUFFIX}"), &digest(bytes));
}

/// The SHA-256 of `bytes`, which [`write_artifact`] writes beside an artifact so loading catches a
/// truncated or mismatched file. It is a checksum, not a signature.
#[must_use]
pub fn digest(bytes: &[u8]) -> [u8; DIGEST_BYTES] {
    Sha256::digest(bytes).into()
}
