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

/// Whether a build-time artifact was used, or this process did that work itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Embedded,
    Fallback,
}

/// Loads `precompiled`, or runs `compile` when `engine` refuses it: an empty artifact, another
/// wasmtime version, another engine configuration, or CPU features this machine lacks.
pub fn guest_module(
    engine: &Engine,
    guest: &'static str,
    precompiled: &[u8],
    compile: impl FnOnce() -> wasmtime::Result<Module>,
) -> wasmtime::Result<(Module, Origin)> {
    match deserialize(engine, precompiled) {
        Ok(module) => Ok((module, Origin::Embedded)),
        Err(error) => {
            tracing::warn!(
                %error,
                guest,
                precompiled_bytes = precompiled.len(),
                "the engine refused a precompiled guest, compiling it instead"
            );
            Ok((compile()?, Origin::Fallback))
        }
    }
}

#[allow(unsafe_code)]
fn deserialize(engine: &Engine, precompiled: &[u8]) -> wasmtime::Result<Module> {
    // SAFETY: wasmtime runs `precompiled` as trusted machine code. Every caller passes an artifact
    // its own `build.rs` produced from a guest built in this repository (the QuickJS guest or the
    // tree-sitter guest) with `build::precompile`, that is `Engine::precompile_module` of this
    // same wasmtime version (the workspace pins it exactly), and it reaches here only from bytes
    // embedded in this binary, at most zstd-compressed there. Wasmtime checks the version, the
    // engine configuration and the CPU features on load, and returns an error when they differ.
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
