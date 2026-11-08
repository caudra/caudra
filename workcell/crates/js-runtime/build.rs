use std::env;
use std::fs;
use std::path::Path;
use std::thread;

use sha2::{Digest, Sha256};
use wasmtime::{Caller, Config, Engine, Linker, Module, Store};
use zstd::bulk::Compressor;
use zstd::zstd_safe::CParameter;

use splitmix::SplitMix;

#[path = "src/compilation.rs"]
mod compilation;
#[path = "src/splitmix.rs"]
mod splitmix;
#[path = "src/typescript.rs"]
mod typescript;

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
/// Crate sources this script reads as well.
const SHARED_SOURCES: [&str; 5] = [
    "src/compilation.rs",
    "src/splitmix.rs",
    "src/typescript.rs",
    "src/checker.js",
    "src/lib.es2022.d.ts",
];
const PRECOMPILED_GUEST: &str = "js-guest.cwasm";
const TYPESCRIPT_SNAPSHOT: &str = "typescript.snapshot";
/// With long-distance matching over the whole 70 MiB memory, level 9 compresses it to about
/// 11 MB in about a second; level 19 without it takes 40 times as long for 13 MB.
const SNAPSHOT_LEVEL: i32 = 9;
const SNAPSHOT_WINDOW_LOG: u32 = 27;
/// The seed and clock `Image::prepare` gives every prelude.
const PREPARE_SEED: u64 = 0;
const PREPARE_CLOCK_MICROS: f64 = 0.0;
const CLOCK_MODULE: &str = "env";
const CLOCK_IMPORT: &str = "__rquickjs_host_now_us";
const IMPORT_MODULE: &str = "caudra";
const RANDOM_IMPORT: &str = "random_fill";
const INTERRUPT_IMPORT: &str = "interrupt";
const POLL_CONTINUE: i32 = 0;
const MEMORY_EXPORT: &str = "memory";
const NO_MEMORY: &str = "the guest exports no memory";
const STATUS_OK: i32 = 0;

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
    for source in SHARED_SOURCES {
        println!("cargo:rerun-if-changed={source}");
    }
    let [guest, typescript_gz] = INPUTS.map(|input| input.read());
    write(PRECOMPILED_GUEST, &precompile(&guest));
    write(TYPESCRIPT_SNAPSHOT, &snapshot(&guest, &typescript_gz));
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
fn precompile(guest: &[u8]) -> Vec<u8> {
    let target = env::var("TARGET").expect("Cargo sets TARGET for build scripts");
    compile(guest, &target).unwrap_or_else(|error| {
        println!(
            "cargo:warning=could not precompile the JavaScript guest for {target}, so the \
             runtime compiles it at startup: {error}"
        );
        Vec::new()
    })
}

/// An explicit target also keeps wasmtime from tuning the code to the build machine's CPU, so the
/// artifact loads on any CPU of that architecture.
fn compile(guest: &[u8], target: &str) -> wasmtime::Result<Vec<u8>> {
    let mut config = Config::new();
    compilation::configure(&mut config).target(target)?;
    Engine::new(&config)?.precompile_module(guest)
}

/// Prepares the checker's TypeScript snapshot on this machine: guest memory is the same on every
/// target. When that fails the artifact is empty, and the checker prepares the snapshot itself.
fn snapshot(guest: &[u8], typescript_gz: &[u8]) -> Vec<u8> {
    let prepared = thread::scope(|scope| {
        thread::Builder::new()
            .stack_size(typescript::THREAD_STACK_BYTES)
            .spawn_scoped(scope, || prepare(guest, typescript_gz))
            .expect("could not start a thread to prepare the TypeScript snapshot")
            .join()
            .expect("preparing the TypeScript snapshot panicked")
    });
    prepared.unwrap_or_else(|error| {
        println!(
            "cargo:warning=could not prepare the TypeScript snapshot, so the checker prepares it \
             at first use: {error}"
        );
        Vec::new()
    })
}

/// Runs the TypeScript prelude as `Image::prepare` does, with the host imports a prelude may call
/// answering as they do there, and returns the artifact `checker::restore` reads.
fn prepare(guest: &[u8], typescript_gz: &[u8]) -> wasmtime::Result<Vec<u8>> {
    let prelude = typescript::prelude(typescript_gz)?;
    let mut config = Config::new();
    compilation::configure(&mut config)
        .max_wasm_stack(typescript::WASM_STACK_BYTES)
        .async_stack_size(typescript::WASM_STACK_BYTES);
    let engine = Engine::new(&config)?;
    let module = Module::new(&engine, guest)?;
    let mut linker = Linker::new(&engine);
    linker.func_wrap(CLOCK_MODULE, CLOCK_IMPORT, || PREPARE_CLOCK_MICROS)?;
    linker.func_wrap(
        IMPORT_MODULE,
        RANDOM_IMPORT,
        |mut caller: Caller<'_, SplitMix>, destination: i32, len: i32| -> wasmtime::Result<()> {
            let bytes = caller.data_mut().fill(len as u32 as usize);
            let memory = caller
                .get_export(MEMORY_EXPORT)
                .and_then(wasmtime::Extern::into_memory)
                .ok_or_else(|| wasmtime::format_err!(NO_MEMORY))?;
            memory.write(&mut caller, destination as u32 as usize, &bytes)?;
            Ok(())
        },
    )?;
    linker.func_wrap(IMPORT_MODULE, INTERRUPT_IMPORT, || POLL_CONTINUE)?;
    linker.define_unknown_imports_as_traps(&module)?;
    let mut store = Store::new(&engine, SplitMix::new(PREPARE_SEED));
    // Nothing advances the epoch here, so the deadline is never reached.
    store.set_epoch_deadline(1);
    let instance = linker.instantiate(&mut store, &module)?;
    let memory = instance
        .get_memory(&mut store, MEMORY_EXPORT)
        .ok_or_else(|| wasmtime::format_err!(NO_MEMORY))?;
    let alloc = instance.get_typed_func::<u32, u32>(&mut store, "guest_alloc")?;
    let init = instance.get_typed_func::<(u32, u32, u32), i32>(&mut store, "guest_init")?;
    let free = instance.get_typed_func::<(u32, u32), ()>(&mut store, "guest_free")?;
    let len = u32::try_from(prelude.len())?;
    let ptr = alloc.call(&mut store, len)?;
    memory.write(&mut store, ptr as usize, prelude.as_bytes())?;
    let status = init.call(
        &mut store,
        (ptr, len, u32::try_from(typescript::STACK_BYTES)?),
    )?;
    free.call(&mut store, (ptr, len))?;
    wasmtime::ensure!(
        status == STATUS_OK,
        "the TypeScript prelude failed with status {status}"
    );
    let mut compressor = Compressor::new(SNAPSHOT_LEVEL)?;
    compressor.set_parameter(CParameter::EnableLongDistanceMatching(true))?;
    compressor.set_parameter(CParameter::WindowLog(SNAPSHOT_WINDOW_LOG))?;
    let compressed = compressor.compress(memory.data(&store))?;
    let prelude_sha256: [u8; typescript::DIGEST_LEN] = Sha256::digest(&prelude).into();
    Ok([
        &typescript::key(guest, typescript_gz)[..],
        &prelude_sha256,
        &compressed,
    ]
    .concat())
}

fn write(file: &str, bytes: &[u8]) {
    let out_dir = env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR for build scripts");
    let path = Path::new(&out_dir).join(file);
    fs::write(&path, bytes)
        .unwrap_or_else(|error| panic!("could not write {}: {error}", path.display()));
}
