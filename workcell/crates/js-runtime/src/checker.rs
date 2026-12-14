//! Type checks and strips TypeScript snippets with tsc running inside the guest.
//!
//! A checker instance never runs a snippet: it only parses and checks it, in a guest of its own.
//! Its base snapshot, a guest with TypeScript loaded, comes prepared from the build; each
//! declarations string gets its own snapshot taken after tsc validated it, and every check
//! restores one into a fresh instance.

use std::collections::VecDeque;
use std::fmt::{self, Display, Formatter};
use std::io;
use std::panic;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use async_lock::OnceCell;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::digest::{hex, sha256_hex};
use crate::engine::{GUEST_WASM, Origin, initialized};
use crate::typescript::{
    self, CHECKER_JS, DIGEST_LEN, LIB, STACK_BYTES, THREAD_STACK_BYTES, WASM_STACK_BYTES,
};
use crate::{Error, Image, Limits, Phase, PhaseSink, Run, RunOptions, Runtime, State, Stop};

static TYPESCRIPT_GZ: &[u8] = include_bytes!(env!("WORKCELL_TYPESCRIPT_JS_GZ"));
/// The TypeScript snapshot `build.rs` prepared: its [`typescript::key`], its prelude's SHA-256,
/// then the guest memory compressed with zstd. Empty when the build could not prepare it.
pub(crate) static TYPESCRIPT_SNAPSHOT: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/typescript.snapshot"));
/// Declaration snapshots kept in memory, least recently used evicted first. Each holds the whole
/// checker heap (70 MiB, as much as the TypeScript snapshot beside them). One agent's
/// declarations stay the same across its runs, and a miss stalls only the checks against the
/// missing set, so two cover an agent and its subagent without more memory.
const MAX_PREPARED: usize = 2;
const THREAD_NAME: &str = "js-runtime-checker";
const LIMITS: Limits = Limits {
    polls: 5_000,
    wall_time: Duration::from_secs(30),
    memory_bytes: 256 << 20,
    host_calls: 0,
    stack_bytes: STACK_BYTES,
};
const RUN_OPTIONS: RunOptions = RunOptions {
    seed: 0,
    start_unix_ms: 0,
};
const PHASE_CALL: &str = "phase";
const FIELD_SEPARATOR: &str = "\0";
const NO_RESULT: &str = "the checker returned no result";
const OVERSIZED: &str = "it declares no size within the checker's memory limit";

static SHARED: OnceCell<Checker> = OnceCell::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Error,
    Warning,
    Suggestion,
    Message,
}

/// A 1-based position. Columns count Unicode code points.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Location {
    pub line: u32,
    pub column: u32,
}

impl Display for Location {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}", self.line, self.column)
    }
}

/// One tsc diagnostic. Snippet locations are relative to the snippet as the caller passed it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Diagnostic {
    pub code: u32,
    pub category: Category,
    pub message: String,
    pub location: Option<Location>,
}

impl Display for Diagnostic {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        if let Some(location) = &self.location {
            write!(formatter, "{location}: ")?;
        }
        write!(formatter, "TS{}: {}", self.code, self.message)
    }
}

pub(crate) fn render(diagnostics: &[Diagnostic]) -> String {
    diagnostics
        .iter()
        .map(Diagnostic::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The diagnostics for a snippet and, when none of them is an error, the snippet as plain
/// JavaScript that [`crate::Run::start`] accepts.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Checked {
    pub diagnostics: Vec<Diagnostic>,
    pub javascript: Option<String>,
    #[serde(default, rename = "sourceMap")]
    pub source_map: SourceMap,
}

/// Where the emitted JavaScript came from in the snippet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct SourceMap {
    /// `[line, column, snippet line, snippet column]`, sorted by emitted position.
    marks: Vec<[u32; 4]>,
    /// Calls of a name or a method in the snippet, outer calls before the calls in their
    /// arguments.
    calls: Vec<Call>,
}

/// One TypeScript or TSX file as an ES module: its diagnostics, and when none of them is an
/// error, its JavaScript with what that loads and whether it exports a default value. Locations
/// are in the file as the caller passed it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ModuleEmit {
    pub diagnostics: Vec<Diagnostic>,
    pub javascript: Option<String>,
    pub imports: Vec<ModuleImport>,
    /// Whether the JavaScript has a default export.
    #[serde(rename = "defaultExport")]
    pub default_export: bool,
}

/// A module the emitted JavaScript may load: a static import or re-export, or a dynamic import.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ModuleImport {
    /// `None` for a dynamic import of a computed specifier.
    pub specifier: Option<String>,
    /// Where the source names it, or the `@jsxImportSource` pragma that made the compiler add
    /// it. `None` for the JSX runtime the compiler adds without one.
    pub location: Option<Location>,
}

#[derive(Serialize)]
struct ModuleSource<'a> {
    path: &'a str,
    source: &'a str,
}

/// A call of a name or a method: `[name, line, column, end line, end column]` in the snippet.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Call(String, u32, u32, u32, u32);

impl Call {
    fn contains(&self, position: (u32, u32)) -> bool {
        (self.1, self.2) <= position && position <= (self.3, self.4)
    }
}

impl SourceMap {
    /// The snippet position the emitted JavaScript's 1-based `line` and `column` came from: the
    /// nearest mark at or before the column on that line, else the line's first.
    pub fn original(&self, line: u32, column: u32) -> Option<Location> {
        let after = self.marks.partition_point(|&[mark_line, mark_column, ..]| {
            (mark_line, mark_column) <= (line, column)
        });
        let before = after.checked_sub(1).map(|index| &self.marks[index]);
        let [_, _, line, column] = before
            .filter(|mark| mark[0] == line)
            .or_else(|| self.marks.get(after).filter(|mark| mark[0] == line))?;
        Some(Location {
            line: *line,
            column: *column,
        })
    }

    /// The snippet position of the innermost frame of `stack` in the script itself, such as a
    /// run's rejection as [`crate::State::Rejected`] carries it. QuickJS places a call at the
    /// last position its arguments recorded, so a frame that was calling a function reads as the
    /// start of the innermost call of that name around it.
    pub fn locate(&self, stack: &str) -> Option<Location> {
        let frame = crate::run::script_frame(stack)?;
        let location = self.original(frame.line, frame.column)?;
        let position = (location.line, location.column);
        let call = frame.callee.and_then(|callee| {
            self.calls
                .iter()
                .rev()
                .find(|call| call.0 == callee && call.contains(position))
        });
        Some(call.map_or(location, |call| Location {
            line: call.1,
            column: call.2,
        }))
    }
}

/// Checks snippets, which are async function bodies (top-level `await` and `return` allowed),
/// against caller-supplied declarations and a bundled ES2022 lib with no DOM or Node types.
///
/// Holds one TypeScript snapshot and up to [`MAX_PREPARED`] declaration snapshots, so keep one
/// per process (see [`Self::shared`]). It has a guest runtime of its own, apart from the one that
/// runs scripts. Every call blocks; make it from a blocking thread.
pub struct Checker {
    runtime: Runtime,
    digest: String,
    typescript: Mutex<Option<Image>>,
    /// Held only to find or add a slot, never while a snapshot is built.
    prepared: Mutex<VecDeque<Prepared>>,
}

/// One declarations snapshot. Its own lock is held while it is built, so checks against the
/// same declarations wait for that build and checks against any other do not.
struct Prepared {
    fingerprint: String,
    image: Arc<Mutex<Option<Image>>>,
}

impl Checker {
    /// Loads the checker's own guest runtime, as [`Runtime::new`] does; prefer [`Self::shared`].
    pub fn new() -> Result<Self, Error> {
        let runtime = Runtime::with_stack(WASM_STACK_BYTES)?;
        let digest = sha256_hex(&[[
            runtime.engine_sha256(),
            runtime.wasm_sha256(),
            &sha256_hex(&[TYPESCRIPT_GZ]),
            &sha256_hex(&[CHECKER_JS.as_bytes()]),
            &sha256_hex(&[LIB.as_bytes()]),
            &format!("{LIMITS:?}"),
        ]
        .join(FIELD_SEPARATOR)
        .as_bytes()]);
        Ok(Self {
            runtime,
            digest,
            typescript: Mutex::default(),
            prepared: Mutex::default(),
        })
    }

    /// The process-wide checker, compiled on a blocking thread the first time it is needed.
    pub async fn shared(progress: &dyn PhaseSink) -> Result<&'static Self, Error> {
        initialized(&SHARED, progress, Self::new).await
    }

    /// Starts compiling the shared checker in the background.
    pub fn warm() {
        if SHARED.get().is_none() {
            smol::spawn(async { Self::shared(&|_: Phase| {}).await.map(drop) }).detach();
        }
    }

    /// Identifies the snapshot for `declarations`: the engine, the guest, TypeScript, the lib,
    /// the compiler options, the limits and the declarations themselves.
    pub fn fingerprint(&self, declarations: &str) -> String {
        sha256_hex(&[[self.digest.as_str(), declarations]
            .join(FIELD_SEPARATOR)
            .as_bytes()])
    }

    /// Type checks `snippet` against `declarations`. Declarations that do not compile fail with
    /// [`Error::Declarations`].
    pub fn check(
        &self,
        declarations: &str,
        snippet: &str,
        progress: &Arc<dyn PhaseSink>,
    ) -> Result<Vec<Diagnostic>, Error> {
        on_checker_thread(|| {
            let image = self.prepared(declarations, progress)?;
            progress.publish(Phase::TypeChecking);
            self.call(&image, "check", snippet, progress)
        })
    }

    /// Removes the types from `snippet`. Only syntax errors stop it.
    pub fn strip(&self, snippet: &str, progress: &Arc<dyn PhaseSink>) -> Result<Checked, Error> {
        on_checker_thread(|| {
            let image = self.typescript(Some(progress))?;
            progress.publish(Phase::StrippingTypes);
            self.call(&image, "strip", snippet, progress)
        })
    }

    /// Compiles `source`, the TypeScript or TSX module at `path` (its extension picks the syntax),
    /// to an ES2022 module with JSX through `react/jsx-runtime`. Only syntax errors stop it: it
    /// checks no types and evaluates nothing. The compiler runs for at most `wall_time`, and
    /// never longer than its own limit, then stops with [`Termination::WallTime`].
    pub fn transpile_tsx(
        &self,
        path: &str,
        source: &str,
        wall_time: Duration,
        progress: &Arc<dyn PhaseSink>,
    ) -> Result<ModuleEmit, Error> {
        let argument = serde_json::to_string(&ModuleSource { path, source })
            .map_err(|error| Error::Checker(error.to_string()))?;
        on_checker_thread(|| {
            let image = self.typescript(Some(progress))?;
            progress.publish(Phase::StrippingTypes);
            self.start(
                &image,
                "transpileModule",
                &argument,
                wall_time.min(LIMITS.wall_time),
                progress,
            )
            .map(|(value, _)| value)
        })
    }

    /// Identifies the compiler: the engine, the guest, TypeScript, the checker, its lib and its
    /// limits. Output compiled by another compiler may differ.
    pub fn compiler_digest(&self) -> &str {
        &self.digest
    }

    /// [`Self::check`] then, only when no diagnostic is an error, [`Self::strip`], in one guest
    /// instance.
    pub fn check_and_strip(
        &self,
        declarations: &str,
        snippet: &str,
        progress: &Arc<dyn PhaseSink>,
    ) -> Result<Checked, Error> {
        on_checker_thread(|| {
            let image = self.prepared(declarations, progress)?;
            progress.publish(Phase::TypeChecking);
            self.call(&image, "checkAndStrip", snippet, progress)
        })
    }

    /// The TypeScript snapshot, restored on first use while every other caller waits for it.
    /// `loading` hears that it has to be loaded, unless the caller already said so.
    fn typescript(&self, loading: Option<&Arc<dyn PhaseSink>>) -> Result<Image, Error> {
        let mut typescript = lock(&self.typescript);
        if let Some(image) = typescript.as_ref() {
            return Ok(image.clone());
        }
        if let Some(progress) = loading {
            progress.publish(Phase::LoadingChecker);
        }
        let (image, _) = typescript_image(&self.runtime, TYPESCRIPT_SNAPSHOT)?;
        *typescript = Some(image.clone());
        Ok(image)
    }

    /// The slot for `fingerprint`, most recently used first. Evicting a slot only drops the
    /// cache's hold on it: a build under way finishes for the callers already waiting on it.
    fn slot(&self, fingerprint: String) -> Arc<Mutex<Option<Image>>> {
        let mut prepared = lock(&self.prepared);
        let slot = prepared
            .iter()
            .position(|slot| slot.fingerprint == fingerprint)
            .and_then(|index| prepared.remove(index))
            .unwrap_or_else(|| Prepared {
                fingerprint,
                image: Arc::default(),
            });
        let image = Arc::clone(&slot.image);
        prepared.push_front(slot);
        prepared.truncate(MAX_PREPARED);
        image
    }

    fn prepared(&self, declarations: &str, progress: &Arc<dyn PhaseSink>) -> Result<Image, Error> {
        let slot = self.slot(self.fingerprint(declarations));
        let mut prepared = lock(&slot);
        if let Some(image) = prepared.as_ref() {
            return Ok(image.clone());
        }
        progress.publish(Phase::LoadingChecker);
        let typescript = self.typescript(None)?;
        let (errors, run): (Vec<Diagnostic>, Run) = self.start(
            &typescript,
            "prepare",
            declarations,
            LIMITS.wall_time,
            progress,
        )?;
        if !errors.is_empty() {
            return Err(Error::Declarations(errors));
        }
        let image = typescript.snapshot(&run);
        *prepared = Some(image.clone());
        Ok(image)
    }

    fn call<T: DeserializeOwned>(
        &self,
        image: &Image,
        method: &str,
        argument: &str,
        progress: &Arc<dyn PhaseSink>,
    ) -> Result<T, Error> {
        self.start(image, method, argument, LIMITS.wall_time, progress)
            .map(|(value, _)| value)
    }

    fn start<T: DeserializeOwned>(
        &self,
        image: &Image,
        method: &str,
        argument: &str,
        wall_time: Duration,
        progress: &Arc<dyn PhaseSink>,
    ) -> Result<(T, Run), Error> {
        let sink = Arc::clone(progress);
        let mut run = image.instantiate(RUN_OPTIONS, move |name: &str, _: &str| {
            if name != PHASE_CALL {
                return Err(Stop {
                    reason: format!("the checker called {name}"),
                });
            }
            sink.publish(Phase::StrippingTypes);
            Ok(String::new())
        })?;
        run.reset_budget(LIMITS.polls, wall_time);
        let argument =
            serde_json::to_string(argument).map_err(|error| Error::Checker(error.to_string()))?;
        let state = run
            .start(&format!("return __checker.{method}({argument});"))?
            .state;
        let json = match state {
            State::Fulfilled(Some(json)) => json,
            State::Terminated(termination) => return Err(Error::CheckerStopped(termination)),
            State::Rejected(message) => return Err(Error::Checker(message)),
            State::Fulfilled(None) | State::Pending => {
                return Err(Error::Checker(NO_RESULT.to_owned()));
            }
        };
        let value = serde_json::from_str(&json)
            .map_err(|error| Error::Checker(format!("unexpected checker output: {error}")))?;
        Ok((value, run))
    }
}

/// Why [`typescript_image`] prepared TypeScript itself.
#[derive(Debug, thiserror::Error)]
enum Refusal {
    #[error("the build embedded no snapshot")]
    Missing,
    #[error("the snapshot was prepared from another guest, TypeScript or checker")]
    Mismatch,
    #[error("the snapshot does not decompress: {0}")]
    Corrupt(io::Error),
}

/// The TypeScript snapshot `snapshot` holds, or one prepared in `runtime` when it does not fit
/// this guest and TypeScript: that takes over a second of one core.
pub(crate) fn typescript_image(
    runtime: &Runtime,
    snapshot: &[u8],
) -> Result<(Image, Origin), Error> {
    match restore(runtime, snapshot) {
        Ok(image) => Ok((image, Origin::Embedded)),
        Err(refusal) => {
            tracing::warn!(
                %refusal,
                snapshot_bytes = snapshot.len(),
                "the checker refused the TypeScript snapshot from the build, preparing it instead"
            );
            let prelude = typescript::prelude(TYPESCRIPT_GZ).map_err(|error| {
                Error::Checker(format!("the bundled TypeScript is corrupt: {error}"))
            })?;
            Ok((Image::prepare(runtime, &prelude, LIMITS)?, Origin::Fallback))
        }
    }
}

fn restore(runtime: &Runtime, snapshot: &[u8]) -> Result<Image, Refusal> {
    let (key, rest) = snapshot
        .split_first_chunk::<DIGEST_LEN>()
        .ok_or(Refusal::Missing)?;
    let (prelude_sha256, compressed) = rest
        .split_first_chunk::<DIGEST_LEN>()
        .ok_or(Refusal::Missing)?;
    if *key != typescript::key(GUEST_WASM, TYPESCRIPT_GZ) {
        return Err(Refusal::Mismatch);
    }
    let size = zstd::zstd_safe::get_frame_content_size(compressed)
        .ok()
        .flatten()
        .and_then(|size| usize::try_from(size).ok())
        .filter(|&size| size <= LIMITS.memory_bytes)
        .ok_or_else(|| Refusal::Corrupt(io::Error::other(OVERSIZED)))?;
    let memory = zstd::bulk::decompress(compressed, size).map_err(Refusal::Corrupt)?;
    Ok(Image::from_snapshot(
        runtime,
        memory.into(),
        hex(prelude_sha256),
        LIMITS,
    ))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs `work` on a thread with room for [`WASM_STACK_BYTES`] of guest stack.
fn on_checker_thread<T: Send>(work: impl FnOnce() -> Result<T, Error> + Send) -> Result<T, Error> {
    thread::scope(|scope| {
        thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .stack_size(THREAD_STACK_BYTES)
            .spawn_scoped(scope, work)
            .map_err(Error::CheckerThread)?
            .join()
            .unwrap_or_else(|payload| panic::resume_unwind(payload))
    })
}

#[cfg(test)]
mod tests;
