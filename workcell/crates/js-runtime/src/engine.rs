use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use async_lock::OnceCell;
use wasmtime::wasmparser::{Parser, Payload};
use wasmtime::{Config, Engine, ExternType, InstancePre, Module};

use crate::compilation;
use crate::digest::sha256_hex;
use crate::fingerprint::engine_digest;
use crate::host::{self, HostState};
use crate::{Error, Phase, PhaseSink};

pub(crate) static GUEST_WASM: &[u8] = include_bytes!(env!("WORKCELL_JS_GUEST_WASM"));
/// [`GUEST_WASM`] as `build.rs` compiled it for the target, or empty when it could not.
pub(crate) static PRECOMPILED_GUEST: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/js-guest.cwasm"));
const EPOCH_TICK: Duration = Duration::from_millis(10);
const STACK_POINTER_GLOBAL: usize = 0;
const TICKER_THREAD: &str = "js-runtime-epoch";
pub(crate) const MAX_WASM_STACK_BYTES: usize = 1 << 20;

static SHARED: OnceCell<Runtime> = OnceCell::new();

/// Starts compiling the shared [`Runtime`] in the background, so a later [`Runtime::shared`] waits
/// less or not at all.
pub fn warm() {
    if SHARED.get().is_none() {
        smol::spawn(Runtime::shared()).detach();
    }
}

/// The compiled guest and the engine that runs it. Cloning shares both.
#[derive(Clone)]
pub struct Runtime {
    inner: Arc<Inner>,
}

struct Inner {
    engine: Engine,
    pre: InstancePre<HostState>,
    engine_sha256: String,
    wasm_sha256: String,
    _ticker: Ticker,
}

impl Runtime {
    /// The process-wide runtime, compiled once on a blocking thread the first time it is needed.
    pub async fn shared() -> Result<Self, Error> {
        Self::shared_with(&|_: Phase| {}).await
    }

    /// [`Self::shared`], publishing [`Phase::InitializingRuntime`] when it has to wait.
    pub async fn shared_with(progress: &dyn PhaseSink) -> Result<Self, Error> {
        initialized(&SHARED, progress, Self::new).await.cloned()
    }

    /// Loads the guest `build.rs` precompiled. When this machine cannot use that artifact, it
    /// compiles the embedded wasm instead, which takes seconds of CPU; prefer [`Self::shared`].
    pub fn new() -> Result<Self, Error> {
        Self::with_stack(MAX_WASM_STACK_BYTES)
    }

    /// `max_wasm_stack` is native stack the guest may use on the calling thread, which must have
    /// that much to spare.
    pub(crate) fn with_stack(max_wasm_stack: usize) -> Result<Self, Error> {
        check_globals(GUEST_WASM)?;
        let engine = engine(max_wasm_stack)?;
        let (module, _) = guest_module(&engine, GUEST_WASM, PRECOMPILED_GUEST)?;
        Self::assemble(engine, module)
    }

    pub(crate) fn assemble(engine: Engine, module: Module) -> Result<Self, Error> {
        if module
            .imports()
            .any(|import| matches!(import.ty(), ExternType::Global(_)))
        {
            return Err(Error::InvalidGuest("the guest imports a global".to_owned()));
        }
        let pre = host::linker(&engine)
            .and_then(|linker| linker.instantiate_pre(&module))
            .map_err(Error::Instantiate)?;
        Ok(Self {
            inner: Arc::new(Inner {
                engine_sha256: engine_digest(&engine),
                wasm_sha256: sha256_hex(&[GUEST_WASM]),
                _ticker: Ticker::start(engine.clone())?,
                engine,
                pre,
            }),
        })
    }

    pub(crate) fn engine(&self) -> &Engine {
        &self.inner.engine
    }

    pub(crate) fn pre(&self) -> &InstancePre<HostState> {
        &self.inner.pre
    }

    pub(crate) fn engine_sha256(&self) -> &str {
        &self.inner.engine_sha256
    }

    pub(crate) fn wasm_sha256(&self) -> &str {
        &self.inner.wasm_sha256
    }

    #[cfg(test)]
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

/// Whether a build-time artifact was used, or this process did that work itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    Embedded,
    Fallback,
}

pub(crate) fn engine(max_wasm_stack: usize) -> Result<Engine, Error> {
    let mut config = Config::new();
    compilation::configure(&mut config)
        .max_wasm_stack(max_wasm_stack)
        // Unused without async support, but Engine::new still refuses a wasm stack above it.
        .async_stack_size(max_wasm_stack);
    Engine::new(&config).map_err(Error::Compile)
}

/// Loads `precompiled`, or compiles `wasm` when `engine` refuses it: an empty artifact, another
/// wasmtime version, another engine configuration, or CPU features this machine lacks.
pub(crate) fn guest_module(
    engine: &Engine,
    wasm: &[u8],
    precompiled: &[u8],
) -> Result<(Module, Origin), Error> {
    match deserialize(engine, precompiled) {
        Ok(module) => Ok((module, Origin::Embedded)),
        Err(error) => {
            tracing::warn!(
                %error,
                precompiled_bytes = precompiled.len(),
                wasm_bytes = wasm.len(),
                "the engine refused the precompiled JavaScript guest, compiling it instead"
            );
            let module = Module::new(engine, wasm).map_err(Error::Compile)?;
            Ok((module, Origin::Fallback))
        }
    }
}

#[allow(unsafe_code)]
fn deserialize(engine: &Engine, precompiled: &[u8]) -> wasmtime::Result<Module> {
    // SAFETY: wasmtime runs `precompiled` as trusted machine code. `build.rs` produced it from our
    // own guest with `Engine::precompile_module` of this same wasmtime version (the workspace pins
    // it exactly), and it reaches here only embedded in this binary. Wasmtime checks the version,
    // the engine configuration and the CPU features on load, and returns an error when they differ.
    unsafe { Module::deserialize(engine, precompiled) }
}

/// Initializes `cell` on a blocking thread, publishing [`Phase::InitializingRuntime`] when the
/// caller has to wait for it.
pub(crate) async fn initialized<'cell, T: Send + 'static>(
    cell: &'cell OnceCell<T>,
    progress: &dyn PhaseSink,
    initialize: fn() -> Result<T, Error>,
) -> Result<&'cell T, Error> {
    if cell.get().is_none() {
        progress.publish(Phase::InitializingRuntime);
    }
    cell.get_or_try_init(|| smol::unblock(initialize)).await
}

/// A snapshot restore copies only linear memory, so the only mutable global may be the stack
/// pointer, which is back at its initial value whenever no guest call is running.
pub(crate) fn check_globals(wasm: &[u8]) -> Result<(), Error> {
    let mut mutable = Vec::new();
    for payload in Parser::new(0).parse_all(wasm) {
        let invalid =
            |error: wasmtime::wasmparser::BinaryReaderError| Error::InvalidGuest(error.to_string());
        if let Payload::GlobalSection(globals) = payload.map_err(invalid)? {
            for (index, global) in globals.into_iter().enumerate() {
                if global.map_err(invalid)?.ty.mutable {
                    mutable.push(index);
                }
            }
        }
    }
    if mutable == [STACK_POINTER_GLOBAL] {
        return Ok(());
    }
    Err(Error::InvalidGuest(format!(
        "snapshots need exactly one mutable global (the stack pointer at index \
         {STACK_POINTER_GLOBAL}), found mutable globals {mutable:?}"
    )))
}

struct Ticker {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Ticker {
    fn start(engine: Engine) -> Result<Self, Error> {
        let (stop, ticks) = mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name(TICKER_THREAD.to_owned())
            .spawn(move || {
                while let Err(RecvTimeoutError::Timeout) = ticks.recv_timeout(EPOCH_TICK) {
                    engine.increment_epoch();
                }
            })
            .map_err(Error::Ticker)?;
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
