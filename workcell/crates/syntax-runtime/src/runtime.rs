//! The process-wide runtime: the engine, the guest module, and the pool of instances every parse
//! borrows one from.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::num::{NonZeroU16, NonZeroUsize};
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use wasmtime::{Config, Engine, InstancePre, Linker, Module};
use workcell_wasm_host::{Origin, Ticker};

use crate::abi::{self, Grammar, Limits, Status};
use crate::compilation;
use crate::error::SyntaxError;
use crate::instance::{Call, Instance, ParseRequest, State};
use crate::memo::TrapMemo;
use crate::tree::{Language, Range, SyntaxTree, wire_range};

static COMPRESSED_GUEST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/syntax-guest.wasm.zst"));
/// The guest as `build.rs` compiled it for the target, or empty when it could not, compressed:
/// 65 MB raw would be most of the binary.
static COMPRESSED_PRECOMPILED_GUEST: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/syntax-guest.cwasm.zst"));
const GUEST_NAME: &str = "tree-sitter";
const TICKER_THREAD: &str = "syntax-runtime-epoch";
const WARM_THREAD: &str = "syntax-runtime-warm";
/// Native stack the guest may use on the calling thread, which must have that much to spare.
pub(crate) const MAX_WASM_STACK_BYTES: usize = 1 << 20;
/// Bounds decompressing either embedded guest: 58 MB of wasm and 65 MB precompiled today.
const MAX_GUEST_BYTES: usize = 256 << 20;
pub const DEFAULT_MEMORY_LIMIT_BYTES: usize = 256 << 20;
/// Calls an instance serves before the pool replaces it, a backstop behind the memory rules for
/// state the guest gathers. An editor's document costs about three calls a keystroke, and each
/// replacement costs every document on the instance a fresh parse and every query a compile.
pub const MAX_CALLS_PER_INSTANCE: u32 = 1 << 16;
/// How far an instance's linear memory may grow past its size at instantiation (about 53 MiB, most
/// of it grammar tables) before the pool replaces it on return, since wasm memory never shrinks.
/// A replacement compiles again every query it meets, about 0.15 s of CPU per replacement in a
/// repository crawl, so less headroom trades crawl time for resident memory.
pub const RECYCLE_HEADROOM_BYTES: usize = 32 << 20;
/// Heap an instance may hold, documents' kept trees most of it, before the pool places new trees
/// on another instance, so one instance keeps room under its memory limit to parse.
pub const MAX_KEPT_BYTES: usize = 96 << 20;
/// The deadline of a call whose caller sets none, so no guest call runs unbounded.
pub const CALL_CEILING: Duration = Duration::from_secs(60);
/// How long the pool waits for an instance to report its heap before discarding it.
const HEAP_BYTES_DEADLINE: Duration = Duration::from_millis(100);

static SHARED: OnceLock<Result<SyntaxRuntime, SyntaxError>> = OnceLock::new();

/// Starts the shared runtime on a background thread, so a later [`SyntaxRuntime::shared`] waits
/// less or not at all.
pub fn warm() {
    if SHARED.get().is_some() {
        return;
    }
    let started = thread::Builder::new()
        .name(WARM_THREAD.to_owned())
        .spawn(|| drop(SyntaxRuntime::shared()));
    if let Err(error) = started {
        tracing::warn!(%error, "could not start warming the syntax runtime");
    }
}

/// How a caller stops a call early: polled on every epoch tick while the guest runs, so it stops
/// even a scanner looping inside one call.
#[derive(Clone)]
pub struct Cancel(Arc<dyn Fn() -> bool + Send + Sync>);

impl Cancel {
    pub fn new(is_cancelled: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(is_cancelled))
    }

    #[must_use]
    pub fn flag(flag: Arc<AtomicBool>) -> Self {
        Self::new(move || flag.load(Ordering::Acquire))
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        (self.0)()
    }
}

impl fmt::Debug for Cancel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Cancel")
    }
}

/// One parse's included ranges, deadline, cancellation, output bounds and looked-up fields.
#[derive(Debug, Clone, Default)]
pub struct ParseOptions {
    /// tree-sitter's `set_included_ranges`; empty parses the whole source. Their points must
    /// match their bytes.
    pub included_ranges: Vec<Range>,
    pub deadline: Option<Instant>,
    pub cancel: Option<Cancel>,
    pub limits: Limits,
    /// The fields [`Node::child_by_field_name`] and [`Node::child_by_field_id`] look up on the
    /// tree, or `None` for every field of the grammar. The guest checks each listed field against
    /// native tree-sitter on every node with children, so a caller that names the few it uses
    /// parses faster.
    ///
    /// Looking up another field is a bug: debug builds panic, and release builds log an error
    /// and answer from the node table without native tree-sitter's corrections for that field.
    ///
    /// [`Node::child_by_field_name`]: crate::Node::child_by_field_name
    /// [`Node::child_by_field_id`]: crate::Node::child_by_field_id
    pub fields: Option<&'static [&'static str]>,
}

impl ParseOptions {
    pub(crate) fn call(&self) -> Call {
        call(self.deadline, self.cancel.clone())
    }

    /// [`ParseOptions::fields`] as the grammar's field ids, sorted, without the names it lacks.
    pub(crate) fn field_ids(&self, language: &Language) -> Option<Vec<u16>> {
        self.fields.map(|names| {
            let mut ids: Vec<u16> = names
                .iter()
                .filter_map(|name| language.field_id_for_name(name))
                .map(NonZeroU16::get)
                .collect();
            ids.sort_unstable();
            ids.dedup();
            ids
        })
    }

    pub(crate) fn wire_ranges(&self) -> Result<Vec<abi::Range>, SyntaxError> {
        self.included_ranges
            .iter()
            .map(|range| wire_range(range).ok_or(SyntaxError::Refused(Status::InvalidRanges)))
            .collect()
    }
}

pub(crate) fn call(deadline: Option<Instant>, cancel: Option<Cancel>) -> Call {
    let ceiling = Instant::now() + CALL_CEILING;
    Call {
        deadline: Some(deadline.map_or(ceiling, |deadline| deadline.min(ceiling))),
        cancel,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeOptions {
    /// Linear memory one instance may grow to; growing past it traps.
    pub memory_limit_bytes: usize,
    /// Instances alive at once; a call waits for one when all are busy.
    pub max_instances: usize,
    pub max_calls_per_instance: u32,
    pub recycle_headroom_bytes: usize,
    /// Heap an instance holds before the pool places no new kept tree on it.
    pub max_kept_bytes: usize,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            memory_limit_bytes: DEFAULT_MEMORY_LIMIT_BYTES,
            max_instances: thread::available_parallelism().map_or(1, NonZeroUsize::get),
            max_calls_per_instance: MAX_CALLS_PER_INSTANCE,
            recycle_headroom_bytes: RECYCLE_HEADROOM_BYTES,
            max_kept_bytes: MAX_KEPT_BYTES,
        }
    }
}

/// The syntax guest and the engine that runs it. Cloning shares both.
#[derive(Clone)]
pub struct SyntaxRuntime {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    engine: Engine,
    pre: InstancePre<State>,
    options: RuntimeOptions,
    origin: Origin,
    pool: Mutex<Pool>,
    available: Condvar,
    next_instance: AtomicU64,
    languages: Mutex<HashMap<Grammar, Language>>,
    memo: TrapMemo,
    _ticker: Ticker,
}

/// Which instance a lease prefers. Documents' trees gather on few instances, so their queries are
/// compiled once, and other parses keep off them, so the memory those grow and free never
/// replaces an instance that documents need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Placement {
    /// A call that grows no memory to speak of: the instance returned last.
    Any,
    /// A call that keeps no tree.
    Passing,
    /// A call that keeps a tree: on `prefer` when it is idle, else on an instance that keeps
    /// others and has room.
    Keeping { prefer: Option<u64> },
}

/// Idle instances, most recently returned last, so a thread that parses again usually gets back
/// the instance it just used, with its compiled queries and kept trees.
#[derive(Default)]
struct Pool {
    idle: Vec<Instance>,
    /// Every instance alive, idle or leased.
    live: HashSet<u64>,
    /// Kept trees whose documents were dropped, freed the next time their instance is leased.
    orphans: HashMap<u64, Vec<u32>>,
}

impl SyntaxRuntime {
    /// The process-wide runtime, loaded once with default options.
    pub fn shared() -> Result<Self, SyntaxError> {
        SHARED
            .get_or_init(|| Self::new(RuntimeOptions::default()))
            .clone()
    }

    /// Loads the guest `build.rs` precompiled. When this machine cannot use that artifact, it
    /// decompresses and compiles the embedded wasm instead, which takes seconds of CPU.
    pub fn new(options: RuntimeOptions) -> Result<Self, SyntaxError> {
        let engine = engine()?;
        let (module, origin) = guest_module(&engine, &precompiled_guest())?;
        Self::assemble(engine, &module, origin, options)
    }

    #[cfg(test)]
    pub(crate) fn from_wasm(wasm: &[u8], options: RuntimeOptions) -> Result<Self, SyntaxError> {
        let engine = engine()?;
        let module = Module::new(&engine, wasm).map_err(unavailable)?;
        Self::assemble(engine, &module, Origin::Fallback, options)
    }

    pub(crate) fn assemble(
        engine: Engine,
        module: &Module,
        origin: Origin,
        options: RuntimeOptions,
    ) -> Result<Self, SyntaxError> {
        let imports = module.imports().count();
        if imports != 0 {
            return Err(SyntaxError::Unavailable(
                format!("the syntax guest has {imports} imports, and may have none").into(),
            ));
        }
        let pre = Linker::new(&engine)
            .instantiate_pre(module)
            .map_err(unavailable)?;
        let runtime = Self {
            inner: Arc::new(Inner {
                _ticker: Ticker::start(engine.clone(), TICKER_THREAD)
                    .map_err(|error| SyntaxError::Unavailable(error.to_string().into()))?,
                engine,
                pre,
                options,
                origin,
                pool: Mutex::default(),
                available: Condvar::new(),
                next_instance: AtomicU64::new(0),
                languages: Mutex::default(),
                memo: TrapMemo::default(),
            }),
        };
        drop(runtime.lease(Placement::Passing)?);
        Ok(runtime)
    }

    #[cfg(test)]
    pub(crate) fn origin(&self) -> Origin {
        self.inner.origin
    }

    /// Instances alive now, idle or leased.
    #[must_use]
    pub fn live_instances(&self) -> usize {
        self.inner.lock_pool().live.len()
    }

    /// A grammar's symbols and fields, read from the guest once per runtime.
    pub fn language(&self, grammar: Grammar) -> Result<Language, SyntaxError> {
        if let Some(language) = lock(&self.inner.languages).get(&grammar) {
            return Ok(language.clone());
        }
        let mut lease = self.lease(Placement::Any)?;
        let info = lease.guarded(&call(None, None), |instance| {
            instance.language_info(grammar)
        })?;
        drop(lease);
        let language = Language::new(grammar, info);
        lock(&self.inner.languages)
            .entry(grammar)
            .or_insert(language.clone());
        Ok(language)
    }

    /// Parses `source` into a table of its nodes, keeping no tree in the guest.
    pub fn parse(
        &self,
        grammar: Grammar,
        source: &[u8],
        options: &ParseOptions,
    ) -> Result<SyntaxTree, SyntaxError> {
        let language = self.language(grammar)?;
        let ranges = options.wire_ranges()?;
        let fields = options.field_ids(&language);
        self.guard(grammar, source, || {
            let mut lease = self.lease(Placement::Passing)?;
            let request = ParseRequest {
                language: &language,
                source,
                ranges: &ranges,
                limits: &options.limits,
                fields: fields.as_deref(),
            };
            let output = lease.guarded(&options.call(), |instance| {
                instance.parse(&request, 0, false)
            })?;
            Ok(SyntaxTree::new(language.clone(), output, fields.clone()))
        })
    }

    /// Refuses a source that trapped before, and logs and remembers a call on it that fails.
    pub(crate) fn guard<R>(
        &self,
        grammar: Grammar,
        source: &[u8],
        operation: impl FnOnce() -> Result<R, SyntaxError>,
    ) -> Result<R, SyntaxError> {
        if let Some(kind) = self.inner.memo.recall(grammar, source) {
            return Err(SyntaxError::Remembered { kind });
        }
        let started = Instant::now();
        let result = operation();
        if let Err(error) = &result
            && error.poisons()
        {
            tracing::warn!(
                grammar = grammar.name(),
                source_bytes = source.len(),
                trap = error.label(),
                %error,
                elapsed_ms = started.elapsed().as_millis(),
                "a syntax guest call failed, so its instance was discarded"
            );
            if let Some(kind) = error.memorable() {
                self.inner.memo.remember(grammar, source, kind);
            }
        }
        result
    }

    /// An instance for one operation: an idle one `placement` suits, returned last first, else a
    /// new one, else any idle one. Waits while [`RuntimeOptions::max_instances`] are leased.
    pub(crate) fn lease(&self, placement: Placement) -> Result<Lease<'_>, SyntaxError> {
        let inner = &*self.inner;
        let mut pool = inner.lock_pool();
        let instance = loop {
            let idle = &pool.idle;
            let suited = match placement {
                Placement::Any => idle.len().checked_sub(1),
                Placement::Passing => idle.iter().rposition(|instance| instance.kept_trees == 0),
                Placement::Keeping { prefer } => prefer
                    .and_then(|id| idle.iter().position(|instance| instance.id == id))
                    .or_else(|| {
                        idle.iter()
                            .rposition(|instance| instance.kept_trees > 0 && !instance.full)
                    })
                    .or_else(|| idle.iter().rposition(|instance| !instance.full)),
            };
            if let Some(position) = suited {
                break pool.idle.remove(position);
            }
            if pool.live.len() >= inner.options.max_instances.max(1)
                && let Some(instance) = pool.idle.pop()
            {
                break instance;
            }
            if pool.live.len() < inner.options.max_instances.max(1) {
                let id = inner.next_instance.fetch_add(1, Ordering::Relaxed);
                pool.live.insert(id);
                drop(pool);
                return match Instance::new(
                    &inner.engine,
                    &inner.pre,
                    id,
                    inner.options.memory_limit_bytes,
                ) {
                    Ok(instance) => Ok(Lease {
                        inner,
                        instance: Some(instance),
                    }),
                    Err(error) => {
                        inner.lock_pool().live.remove(&id);
                        inner.available.notify_one();
                        Err(error)
                    }
                };
            }
            pool = inner
                .available
                .wait(pool)
                .unwrap_or_else(PoisonError::into_inner);
        };
        let orphans = pool.orphans.remove(&instance.id).unwrap_or_default();
        drop(pool);
        let mut lease = Lease {
            inner,
            instance: Some(instance),
        };
        for tree in orphans {
            if lease
                .guarded(&call(None, None), |instance| instance.drop_tree(tree))
                .is_err()
            {
                break;
            }
        }
        Ok(lease)
    }

    /// Frees a kept tree the next time its instance is leased, unless the instance is gone.
    pub(crate) fn orphan(&self, instance: u64, tree: u32) {
        let mut pool = self.inner.lock_pool();
        if pool.live.contains(&instance) {
            pool.orphans.entry(instance).or_default().push(tree);
        }
    }
}

impl fmt::Debug for SyntaxRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyntaxRuntime")
            .field("options", &self.inner.options)
            .field("origin", &self.inner.origin)
            .finish_non_exhaustive()
    }
}

impl PartialEq for SyntaxRuntime {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for SyntaxRuntime {}

impl Inner {
    fn lock_pool(&self) -> MutexGuard<'_, Pool> {
        lock(&self.pool)
    }

    /// Whether the pool replaces `instance` rather than keep it, marking it full when it holds
    /// [`RuntimeOptions::max_kept_bytes`]. Replacing an instance that keeps documents' trees costs
    /// each of them a fresh parse and each query a compile, so only the memory the guest grew and
    /// freed counts against [`RuntimeOptions::recycle_headroom_bytes`].
    fn retires(&self, instance: &mut Instance) -> bool {
        if instance.poisoned || instance.calls >= self.options.max_calls_per_instance {
            return true;
        }
        let grown = instance.grown_bytes();
        if instance.kept_trees == 0 {
            instance.full = false;
            return grown > self.options.recycle_headroom_bytes;
        }
        let bounds = call(Some(Instant::now() + HEAP_BYTES_DEADLINE), None);
        let Ok(held) = instance.heap_bytes(&bounds) else {
            return true;
        };
        instance.full = held > self.options.max_kept_bytes;
        grown.saturating_sub(held) > self.options.recycle_headroom_bytes
    }
}

/// An instance leased from the pool, returned to it when dropped unless it must be replaced.
pub(crate) struct Lease<'runtime> {
    inner: &'runtime Inner,
    instance: Option<Instance>,
}

impl Deref for Lease<'_> {
    type Target = Instance;

    fn deref(&self) -> &Instance {
        self.instance
            .as_ref()
            .unwrap_or_else(|| unreachable!("a lease holds its instance until dropped"))
    }
}

impl DerefMut for Lease<'_> {
    fn deref_mut(&mut self) -> &mut Instance {
        self.instance
            .as_mut()
            .unwrap_or_else(|| unreachable!("a lease holds its instance until dropped"))
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let Some(mut instance) = self.instance.take() else {
            return;
        };
        let retired = if self.inner.retires(&mut instance) {
            let mut pool = self.inner.lock_pool();
            pool.live.remove(&instance.id);
            pool.orphans.remove(&instance.id);
            Some(instance)
        } else {
            self.inner.lock_pool().idle.push(instance);
            None
        };
        self.inner.available.notify_one();
        drop(retired);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unavailable(error: wasmtime::Error) -> SyntaxError {
    SyntaxError::Unavailable(error.to_string().into())
}

pub(crate) fn engine() -> Result<Engine, SyntaxError> {
    let mut config = Config::new();
    compilation::configure(&mut config)
        .max_wasm_stack(MAX_WASM_STACK_BYTES)
        // Unused without async support, but Engine::new still refuses a wasm stack above it.
        .async_stack_size(MAX_WASM_STACK_BYTES);
    Engine::new(&config).map_err(unavailable)
}

/// The embedded precompiled guest, or nothing when it does not decompress, which
/// [`guest_module`] answers by compiling the guest.
pub(crate) fn precompiled_guest() -> Vec<u8> {
    zstd::bulk::decompress(COMPRESSED_PRECOMPILED_GUEST, MAX_GUEST_BYTES).unwrap_or_else(|error| {
        tracing::warn!(%error, "could not decompress the precompiled syntax guest");
        Vec::new()
    })
}

/// Loads `precompiled`, or decompresses and compiles the embedded guest when `engine` refuses it.
pub(crate) fn guest_module(
    engine: &Engine,
    precompiled: &[u8],
) -> Result<(Module, Origin), SyntaxError> {
    workcell_wasm_host::guest_module(engine, GUEST_NAME, precompiled, || {
        let wasm = zstd::bulk::decompress(COMPRESSED_GUEST, MAX_GUEST_BYTES)?;
        Module::new(engine, wasm)
    })
    .map_err(unavailable)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Instant;

    use test_case::test_case;
    use wasm_encoder::{
        BlockType, CodeSection, ConstExpr, DataSection, EntityType, ExportKind, ExportSection,
        Function, FunctionSection, ImportSection, InstructionSink, MemArg, MemorySection,
        MemoryType, Module, TypeSection, ValType,
    };
    use workcell_wasm_host::Origin;

    use super::{
        Cancel, ParseOptions, RuntimeOptions, SyntaxRuntime, engine, guest_module,
        precompiled_guest,
    };
    use crate::abi::{self, Grammar, LanguageInfo, Status, Symbol, VERSION};
    use crate::error::{InvalidOutput, SyntaxError, TrapKind};

    const OUTPUT_AT: i32 = 1024;
    const INPUT_AT: i32 = 8192;
    const PAGES: u64 = 1;
    const MEMORY_LIMIT_BYTES: usize = 4 << 20;
    /// More pages than [`MEMORY_LIMIT_BYTES`] allows.
    const GROW_PAGES: i32 = 128;
    const WASM_PAGE_BYTES: usize = 64 << 10;
    const HEADROOM_PAGES: i32 = 2;
    const UNKNOWN_STATUS: u32 = 999;
    const TRAPPING_BYTE: u8 = b'x';
    const TRAPPING_SOURCE: &[u8] = b"x";
    const CLEAN_SOURCE: &[u8] = b"y";
    const IMPORT_MODULE: &str = "env";
    const IMPORT_NAME: &str = "f";

    /// Emits one export's body.
    type Body = Box<dyn Fn(&mut InstructionSink<'_>)>;

    /// What the hostile `parse` export does.
    #[derive(Clone, Copy)]
    enum Parse {
        Loop,
        Grow,
        /// Grows memory by this many pages, then refuses the source.
        GrowAndRefuse(i32),
        Unreachable,
        /// Traps when the source starts with [`TRAPPING_BYTE`], else refuses it.
        TrapOn,
        UnknownStatus,
        /// Reports success over output that is not a parse result.
        Malformed,
    }

    fn language_info() -> Vec<u8> {
        let info = LanguageInfo {
            abi_version: 15,
            symbols: vec![Symbol {
                name: "end".to_owned(),
                flags: 0,
                named_lookup: 0,
                anonymous_lookup: 0,
            }],
            fields: Vec::new(),
        };
        let mut out = Vec::new();
        info.encode(&mut out);
        out
    }

    fn status(code: Status) -> i32 {
        i32::try_from(code.code()).expect("status codes fit i32")
    }

    fn parse_body(behaviour: Parse, sink: &mut InstructionSink<'_>) {
        match behaviour {
            Parse::Loop => {
                sink.loop_(BlockType::Empty).br(0).end().i32_const(0);
            }
            Parse::Grow => {
                sink.i32_const(GROW_PAGES)
                    .memory_grow(0)
                    .drop()
                    .i32_const(0);
            }
            Parse::GrowAndRefuse(pages) => {
                sink.i32_const(pages)
                    .memory_grow(0)
                    .drop()
                    .i32_const(status(Status::ParseFailed));
            }
            Parse::Unreachable => {
                sink.unreachable();
            }
            Parse::TrapOn => {
                sink.i32_const(INPUT_AT)
                    .i32_load8_u(MemArg {
                        offset: 0,
                        align: 0,
                        memory_index: 0,
                    })
                    .i32_const(i32::from(TRAPPING_BYTE))
                    .i32_eq()
                    .if_(BlockType::Empty)
                    .unreachable()
                    .end()
                    .i32_const(status(Status::ParseFailed));
            }
            Parse::UnknownStatus => {
                sink.i32_const(i32::try_from(UNKNOWN_STATUS).expect("small"));
            }
            Parse::Malformed => {
                sink.i32_const(0);
            }
        }
    }

    /// A guest with every export the runtime needs, answering one grammar with one symbol, whose
    /// `parse` misbehaves as told.
    fn hostile(behaviour: Parse, version: u32, import: bool) -> Vec<u8> {
        let info = language_info();
        let info_len = i32::try_from(info.len()).expect("small");
        let exports: [(&str, usize, Body); 15] = [
            (
                abi::export::ABI_VERSION,
                0,
                Box::new(move |sink| {
                    sink.i32_const(i32::try_from(version).expect("small"));
                }),
            ),
            (
                abi::export::INPUT_RESERVE,
                1,
                Box::new(|sink| {
                    sink.i32_const(INPUT_AT);
                }),
            ),
            (
                abi::export::OUTPUT_PTR,
                0,
                Box::new(|sink| {
                    sink.i32_const(OUTPUT_AT);
                }),
            ),
            (
                abi::export::OUTPUT_LEN,
                0,
                Box::new(move |sink| {
                    sink.i32_const(info_len);
                }),
            ),
            (
                abi::export::LANGUAGE_INFO,
                1,
                Box::new(|sink| {
                    sink.i32_const(0);
                }),
            ),
            (
                abi::export::PARSE,
                6,
                Box::new(move |sink| parse_body(behaviour, sink)),
            ),
            (
                abi::export::EDIT,
                10,
                Box::new(|sink| {
                    sink.i32_const(0);
                }),
            ),
            (
                abi::export::SEXP,
                2,
                Box::new(|sink| {
                    sink.i32_const(0);
                }),
            ),
            (
                abi::export::QUERY_NEW,
                1,
                Box::new(|sink| {
                    sink.i32_const(0);
                }),
            ),
            (
                abi::export::QUERY_DISABLE_PATTERN,
                2,
                Box::new(|sink| {
                    sink.i32_const(0);
                }),
            ),
            (
                abi::export::MATCHES,
                10,
                Box::new(|sink| {
                    sink.i32_const(0);
                }),
            ),
            (
                abi::export::CAPTURES,
                10,
                Box::new(|sink| {
                    sink.i32_const(0);
                }),
            ),
            (
                abi::export::DROP_TREE,
                1,
                Box::new(|sink| {
                    sink.i32_const(0);
                }),
            ),
            (
                abi::export::DROP_QUERY,
                1,
                Box::new(|sink| {
                    sink.i32_const(0);
                }),
            ),
            (
                abi::export::HEAP_BYTES,
                0,
                Box::new(|sink| {
                    sink.i32_const(0);
                }),
            ),
        ];
        let mut types = TypeSection::new();
        let mut functions = FunctionSection::new();
        let mut export_section = ExportSection::new();
        let mut code = CodeSection::new();
        let mut imports = ImportSection::new();
        let imported = u32::from(import);
        if import {
            types.ty().function([], []);
            imports.import(IMPORT_MODULE, IMPORT_NAME, EntityType::Function(0));
        }
        for (index, (name, params, body)) in (0..).zip(&exports) {
            let type_index = index + imported;
            types
                .ty()
                .function(vec![ValType::I32; *params], [ValType::I32]);
            functions.function(type_index);
            export_section.export(name, ExportKind::Func, index + imported);
            let mut function = Function::new([]);
            body(&mut function.instructions());
            function.instructions().end();
            code.function(&function);
        }
        let mut memories = MemorySection::new();
        memories.memory(MemoryType {
            minimum: PAGES,
            maximum: None,
            memory64: false,
            shared: false,
            page_size_log2: None,
        });
        export_section.export("memory", ExportKind::Memory, 0);
        let mut data = DataSection::new();
        data.active(0, &ConstExpr::i32_const(OUTPUT_AT), info);
        let mut module = Module::new();
        module.section(&types);
        if import {
            module.section(&imports);
        }
        module
            .section(&functions)
            .section(&memories)
            .section(&export_section)
            .section(&code)
            .section(&data);
        module.finish()
    }

    fn runtime(behaviour: Parse) -> SyntaxRuntime {
        SyntaxRuntime::from_wasm(
            &hostile(behaviour, VERSION, false),
            RuntimeOptions {
                memory_limit_bytes: MEMORY_LIMIT_BYTES,
                ..RuntimeOptions::default()
            },
        )
        .expect("the hostile guest loads")
    }

    fn parse(runtime: &SyntaxRuntime, source: &[u8], options: &ParseOptions) -> SyntaxError {
        runtime
            .parse(Grammar::Json, source, options)
            .expect_err("the hostile guest never parses")
    }

    #[test_case(Parse::Grow, SyntaxError::Trapped { kind: TrapKind::OutOfMemory }; "memory_past_its_limit")]
    #[test_case(Parse::Unreachable, SyntaxError::Trapped { kind: TrapKind::Unreachable }; "unreachable")]
    #[test_case(Parse::UnknownStatus, SyntaxError::InvalidOutput(InvalidOutput::Status(UNKNOWN_STATUS)); "unknown_status")]
    fn a_misbehaving_guest_costs_one_instance(behaviour: Parse, expected: SyntaxError) {
        let runtime = runtime(behaviour);
        assert_eq!(runtime.live_instances(), 1);
        assert_eq!(
            parse(&runtime, CLEAN_SOURCE, &ParseOptions::default()),
            expected
        );
        assert_eq!(runtime.live_instances(), 0);
    }

    #[test_case(HEADROOM_PAGES, 1 ; "within_its_headroom_stays_pooled")]
    #[test_case(HEADROOM_PAGES + 1, 0 ; "past_its_headroom_is_replaced")]
    fn an_instance_that_grew(pages: i32, live: usize) {
        let headroom = usize::try_from(HEADROOM_PAGES).expect("small") * WASM_PAGE_BYTES;
        let runtime = SyntaxRuntime::from_wasm(
            &hostile(Parse::GrowAndRefuse(pages), VERSION, false),
            RuntimeOptions {
                memory_limit_bytes: MEMORY_LIMIT_BYTES,
                recycle_headroom_bytes: headroom,
                ..RuntimeOptions::default()
            },
        )
        .expect("the hostile guest loads");
        assert_eq!(
            parse(&runtime, CLEAN_SOURCE, &ParseOptions::default()),
            SyntaxError::Refused(Status::ParseFailed)
        );
        assert_eq!(runtime.live_instances(), live);
    }

    #[test]
    fn malformed_output_is_refused_before_anything_is_built() {
        let runtime = runtime(Parse::Malformed);
        let error = parse(&runtime, CLEAN_SOURCE, &ParseOptions::default());
        assert!(
            matches!(error, SyntaxError::InvalidOutput(InvalidOutput::Decode(_))),
            "{error:?}"
        );
        assert_eq!(runtime.live_instances(), 0);
    }

    #[test]
    fn a_looping_guest_stops_at_its_deadline() {
        let runtime = runtime(Parse::Loop);
        let options = ParseOptions {
            deadline: Some(Instant::now()),
            ..ParseOptions::default()
        };
        assert_eq!(
            parse(&runtime, CLEAN_SOURCE, &options),
            SyntaxError::Deadline
        );
        assert_eq!(runtime.live_instances(), 0);
    }

    #[test]
    fn another_thread_cancels_a_looping_guest() {
        let runtime = runtime(Parse::Loop);
        let cancelled = Arc::new(AtomicBool::new(false));
        let (running, polled) = mpsc::channel();
        let running = Mutex::new(Some(running));
        let flag = cancelled.clone();
        let cancel = Cancel::new(move || {
            if let Some(running) = running.lock().expect("unpoisoned").take() {
                running.send(()).expect("the canceller waits");
            }
            flag.load(Ordering::Acquire)
        });
        let canceller = thread::spawn(move || {
            polled.recv().expect("the guest runs");
            cancelled.store(true, Ordering::Release);
        });
        let options = ParseOptions {
            cancel: Some(cancel),
            ..ParseOptions::default()
        };
        assert_eq!(
            parse(&runtime, CLEAN_SOURCE, &options),
            SyntaxError::Cancelled
        );
        canceller.join().expect("the canceller finishes");
        let already = ParseOptions {
            cancel: Some(Cancel::flag(Arc::new(AtomicBool::new(true)))),
            ..ParseOptions::default()
        };
        assert_eq!(
            parse(&runtime, CLEAN_SOURCE, &already),
            SyntaxError::Cancelled,
            "cancellation is not remembered against the source"
        );
    }

    #[test]
    fn a_trapping_source_is_refused_until_it_changes() {
        let runtime = runtime(Parse::TrapOn);
        let options = ParseOptions::default();
        let trapped = SyntaxError::Trapped {
            kind: TrapKind::Unreachable,
        };
        assert_eq!(parse(&runtime, TRAPPING_SOURCE, &options), trapped);
        assert_eq!(
            parse(&runtime, TRAPPING_SOURCE, &options),
            SyntaxError::Remembered {
                kind: TrapKind::Unreachable
            }
        );
        assert_eq!(runtime.live_instances(), 0);
        assert_eq!(
            parse(&runtime, CLEAN_SOURCE, &options),
            SyntaxError::Refused(Status::ParseFailed)
        );
        assert_eq!(
            runtime.live_instances(),
            1,
            "a fresh instance served the changed source"
        );
    }

    #[test]
    fn a_guest_with_imports_is_refused() {
        let error = SyntaxRuntime::from_wasm(
            &hostile(Parse::Malformed, VERSION, true),
            RuntimeOptions::default(),
        )
        .expect_err("imports are refused");
        assert!(matches!(error, SyntaxError::Unavailable(_)), "{error:?}");
    }

    #[test]
    fn a_guest_of_another_abi_version_is_refused() {
        let error = SyntaxRuntime::from_wasm(
            &hostile(Parse::Malformed, VERSION + 1, false),
            RuntimeOptions::default(),
        )
        .expect_err("another ABI version is refused");
        assert!(matches!(error, SyntaxError::Unavailable(_)), "{error:?}");
    }

    #[test]
    fn the_embedded_guest_loads_precompiled_and_imports_nothing() {
        let engine = engine().expect("the engine starts");
        let (module, origin) =
            guest_module(&engine, &precompiled_guest()).expect("the guest loads");
        assert_eq!(origin, Origin::Embedded);
        assert_eq!(module.imports().count(), 0);
        let runtime = SyntaxRuntime::new(RuntimeOptions::default()).expect("the runtime starts");
        assert_eq!(runtime.origin(), Origin::Embedded);
    }

    #[test]
    fn a_refused_artifact_falls_back_to_compiling_the_guest() {
        let engine = engine().expect("the engine starts");
        let (module, origin) =
            guest_module(&engine, b"not a precompiled module").expect("the fallback compiles");
        assert_eq!(origin, Origin::Fallback);
        assert_eq!(module.imports().count(), 0);
    }
}
