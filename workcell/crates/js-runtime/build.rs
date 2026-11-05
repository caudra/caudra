use std::env;
use std::fs;
use std::path::Path;

use wasmtime::{Config, Engine};

#[path = "src/compilation.rs"]
mod compilation;

const INPUTS: [Input; 2] = [
    Input {
        variable: "WORKCELL_JS_GUEST_WASM",
        what: "the QuickJS guest wasm",
        file: "js-guest.wasm",
        magic: b"\0asm",
        format: "a WebAssembly module",
    },
    Input {
        variable: "WORKCELL_TYPESCRIPT_JS_GZ",
        what: "the gzipped TypeScript compiler",
        file: "typescript.js.gz",
        magic: b"\x1f\x8b",
        format: "gzip data",
    },
];
const COMPILATION_SOURCE: &str = "src/compilation.rs";
const PRECOMPILED_GUEST: &str = "js-guest.cwasm";

/// A file `make js-guest` (or `python3 scripts/build-js-guest.py`) writes to
/// `<repo>/target/js-guest/` and this crate embeds.
struct Input {
    variable: &'static str,
    what: &'static str,
    file: &'static str,
    magic: &'static [u8],
    format: &'static str,
}

fn main() {
    let [guest, _] = INPUTS.map(|input| input.read());
    precompile(&guest);
}

impl Input {
    fn read(&self) -> Vec<u8> {
        let Self {
            variable,
            what,
            file,
            magic,
            format,
        } = self;
        println!("cargo:rerun-if-env-changed={variable}");
        let Some(path) = env::var_os(variable) else {
            panic!(
                "{variable} is not set. It names {what} that workcell-js-runtime embeds. Build \
                 it with `make js-guest` (or `python3 scripts/build-js-guest.py`) and export \
                 {variable}=<repo>/target/js-guest/{file}; Make targets export it for you."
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
                "{variable} does not name a readable file at {}: {error}. Run `make js-guest`.",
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

/// Compiles the guest for the target being built, so the runtime loads it instead of compiling
/// it in every process. A target this wasmtime cannot compile for gets an empty artifact, and the
/// runtime compiles the guest itself.
fn precompile(guest: &[u8]) {
    println!("cargo:rerun-if-changed={COMPILATION_SOURCE}");
    let target = env::var("TARGET").expect("Cargo sets TARGET for build scripts");
    let artifact = compile(guest, &target).unwrap_or_else(|error| {
        println!(
            "cargo:warning=could not precompile the JavaScript guest for {target}, so the \
             runtime compiles it at startup: {error}"
        );
        Vec::new()
    });
    let out_dir = env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR for build scripts");
    let path = Path::new(&out_dir).join(PRECOMPILED_GUEST);
    fs::write(&path, artifact)
        .unwrap_or_else(|error| panic!("could not write {}: {error}", path.display()));
}

/// An explicit target also keeps wasmtime from tuning the code to the build machine's CPU, so the
/// artifact loads on any CPU of that architecture.
fn compile(guest: &[u8], target: &str) -> wasmtime::Result<Vec<u8>> {
    let mut config = Config::new();
    compilation::configure(&mut config).target(target)?;
    Engine::new(&config)?.precompile_module(guest)
}
