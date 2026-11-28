//! One guest instance: its store, limits and typed exports, and the calls the runtime makes on
//! it. Every guest result is decoded and validated before anything is built from it.

use std::collections::HashMap;
use std::mem;
use std::sync::Arc;
use std::time::Instant;

use wasmtime::{
    Engine, InstancePre, Memory, ResourceLimiter, Store, StoreLimits, StoreLimitsBuilder, Trap,
    TypedFunc, UpdateDeadline, WasmParams, WasmResults,
};

use crate::abi::{
    self, CaptureEvent, Edit, Grammar, LanguageInfo, Limits, Match, ParseOutput, QueryInfo,
    QueryRange, Status, VERSION, Violation,
};
use crate::error::{InvalidOutput, SyntaxError, TrapKind};
#[cfg(debug_assertions)]
use crate::fault;
use crate::runtime::Cancel;
use crate::tree::Language;

const MEMORY_EXPORT: &str = "memory";
const EPOCH_TICKS: u64 = 1;
/// A call's first epoch check already consults its deadline and cancellation, so a call that
/// starts past either stops before it does any work.
const FIRST_CHECK_TICKS: u64 = 0;
const MAX_TABLE_ELEMENTS: usize = 1 << 16;
/// A guest instantiates one module with one memory and one table.
const MAX_STORE_ITEMS: usize = 1;
/// Compiled queries an instance keeps before it drops them all.
const MAX_CACHED_QUERIES: usize = 64;
const KEEP: u32 = 1;
const DISCARD: u32 = 0;
/// Larger S-expressions are refused rather than copied out of the guest.
const MAX_SEXP_BYTES: usize = 64 << 20;
pub(crate) const NOT_STARTED: &str = "the syntax guest did not start before its deadline";
pub(crate) const POISONED: &str = "the syntax guest instance failed an earlier call";

/// What stops a call: the caller's deadline and cancellation, checked on every epoch tick.
#[derive(Clone, Default)]
pub(crate) struct Call {
    pub(crate) deadline: Option<Instant>,
    pub(crate) cancel: Option<Cancel>,
}

impl Call {
    /// Stops at the earlier deadline, and when either is cancelled.
    pub(crate) fn and(self, other: Self) -> Self {
        let deadline = match (self.deadline, other.deadline) {
            (Some(ours), Some(theirs)) => Some(ours.min(theirs)),
            (ours, theirs) => ours.or(theirs),
        };
        let cancel = match (self.cancel, other.cancel) {
            (Some(ours), Some(theirs)) => Some(Cancel::new(move || {
                ours.is_cancelled() || theirs.is_cancelled()
            })),
            (ours, theirs) => ours.or(theirs),
        };
        Self { deadline, cancel }
    }

    /// The error the call stops with now, if it stops.
    pub(crate) fn interrupted(&self) -> Option<SyntaxError> {
        self.interrupt().map(Interrupt::error)
    }

    fn interrupt(&self) -> Option<Interrupt> {
        if self.cancel.as_ref().is_some_and(Cancel::is_cancelled) {
            Some(Interrupt::Cancelled)
        } else if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            Some(Interrupt::Deadline)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Interrupt {
    Deadline,
    Cancelled,
}

impl Interrupt {
    fn error(self) -> SyntaxError {
        match self {
            Self::Deadline => SyntaxError::Deadline,
            Self::Cancelled => SyntaxError::Cancelled,
        }
    }
}

pub(crate) struct State {
    limits: StoreLimits,
    memory_exceeded: bool,
    call: Call,
    interrupt: Option<Interrupt>,
}

impl State {
    fn new(memory_limit_bytes: usize) -> Self {
        Self {
            limits: StoreLimitsBuilder::new()
                .memory_size(memory_limit_bytes)
                .table_elements(MAX_TABLE_ELEMENTS)
                .instances(MAX_STORE_ITEMS)
                .tables(MAX_STORE_ITEMS)
                .memories(MAX_STORE_ITEMS)
                .trap_on_grow_failure(true)
                .build(),
            memory_exceeded: false,
            call: Call::default(),
            interrupt: None,
        }
    }

    fn tick(&mut self) -> UpdateDeadline {
        match self.call.interrupt() {
            Some(interrupt) => {
                self.interrupt = Some(interrupt);
                UpdateDeadline::Interrupt
            }
            None => UpdateDeadline::Continue(EPOCH_TICKS),
        }
    }
}

impl ResourceLimiter for State {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let grown = self.limits.memory_growing(current, desired, maximum);
        if grown.is_err() {
            self.memory_exceeded = true;
        }
        grown
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        self.limits.table_growing(current, desired, maximum)
    }

    fn instances(&self) -> usize {
        self.limits.instances()
    }

    fn tables(&self) -> usize {
        self.limits.tables()
    }

    fn memories(&self) -> usize {
        self.limits.memories()
    }
}

type Words10 = (u32, u32, u32, u32, u32, u32, u32, u32, u32, u32);

struct Exports {
    input_reserve: TypedFunc<u32, u32>,
    output_ptr: TypedFunc<(), u32>,
    output_len: TypedFunc<(), u32>,
    language_info: TypedFunc<u32, u32>,
    parse: TypedFunc<(u32, u32, u32, u32, u32, u32), u32>,
    edit: TypedFunc<Words10, u32>,
    sexp: TypedFunc<(u32, u32), u32>,
    query_new: TypedFunc<u32, u32>,
    query_disable_pattern: TypedFunc<(u32, u32), u32>,
    matches: TypedFunc<Words10, u32>,
    captures: TypedFunc<Words10, u32>,
    drop_tree: TypedFunc<u32, u32>,
    drop_query: TypedFunc<u32, u32>,
    heap_bytes: TypedFunc<(), u32>,
}

/// A compiled query's identity within an instance.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct QueryKey {
    pub(crate) grammar: Grammar,
    pub(crate) source: Arc<str>,
    pub(crate) disabled: Vec<u32>,
}

#[derive(Clone, Copy)]
pub(crate) enum QueryKind {
    Matches,
    Captures,
}

pub(crate) enum QueryRows {
    Matches(Vec<Match>),
    Captures(Vec<CaptureEvent>),
}

pub(crate) struct Instance {
    pub(crate) id: u64,
    store: Store<State>,
    memory: Memory,
    /// The linear memory's size at instantiation, which [`Instance::grown_bytes`] counts from.
    initial_memory_bytes: usize,
    exports: Exports,
    pub(crate) calls: u32,
    /// Trees the guest keeps for documents, which the pool replaces the instance for only when
    /// they fill its memory.
    pub(crate) kept_trees: u32,
    /// Holds enough that the pool places no new kept tree on it.
    pub(crate) full: bool,
    /// Set by any error that leaves the guest suspect; the pool discards the instance.
    pub(crate) poisoned: bool,
    queries: HashMap<QueryKey, (u32, Arc<QueryInfo>)>,
}

impl Instance {
    /// Instantiates the guest and checks its ABI version, both of which run guest code, within
    /// `call`.
    pub(crate) fn new(
        engine: &Engine,
        pre: &InstancePre<State>,
        id: u64,
        memory_limit_bytes: usize,
        call: Call,
    ) -> Result<Self, SyntaxError> {
        let unavailable =
            |error: wasmtime::Error| SyntaxError::Unavailable(error.to_string().into());
        let mut state = State::new(memory_limit_bytes);
        state.call = call;
        let mut store = Store::new(engine, state);
        store.limiter(|state| state as &mut dyn ResourceLimiter);
        store.epoch_deadline_callback(|mut context| Ok(context.data_mut().tick()));
        store.set_epoch_deadline(FIRST_CHECK_TICKS);
        let started = |store: &Store<State>, error: wasmtime::Error| {
            if store.data().interrupt.is_some() {
                SyntaxError::Unavailable(NOT_STARTED.into())
            } else {
                unavailable(error)
            }
        };
        let instance = pre
            .instantiate(&mut store)
            .map_err(|error| started(&store, error))?;
        let memory = instance
            .get_memory(&mut store, MEMORY_EXPORT)
            .ok_or_else(|| SyntaxError::Unavailable("the syntax guest exports no memory".into()))?;
        let mut typed = |name: &str| {
            instance
                .get_export(&mut store, name)
                .and_then(wasmtime::Extern::into_func)
                .ok_or_else(|| {
                    SyntaxError::Unavailable(
                        format!("the syntax guest does not export {name}").into(),
                    )
                })
        };
        let funcs = [
            typed(abi::export::ABI_VERSION)?,
            typed(abi::export::INPUT_RESERVE)?,
            typed(abi::export::OUTPUT_PTR)?,
            typed(abi::export::OUTPUT_LEN)?,
            typed(abi::export::LANGUAGE_INFO)?,
            typed(abi::export::PARSE)?,
            typed(abi::export::EDIT)?,
            typed(abi::export::SEXP)?,
            typed(abi::export::QUERY_NEW)?,
            typed(abi::export::QUERY_DISABLE_PATTERN)?,
            typed(abi::export::MATCHES)?,
            typed(abi::export::CAPTURES)?,
            typed(abi::export::DROP_TREE)?,
            typed(abi::export::DROP_QUERY)?,
            typed(abi::export::HEAP_BYTES)?,
        ];
        let [
            abi_version,
            input_reserve,
            output_ptr,
            output_len,
            language_info,
            parse,
            edit,
            sexp,
            query_new,
            query_disable_pattern,
            matches,
            captures,
            drop_tree,
            drop_query,
            heap_bytes,
        ] = funcs;
        let abi_version: TypedFunc<(), u32> = abi_version.typed(&store).map_err(unavailable)?;
        let exports = Exports {
            input_reserve: input_reserve.typed(&store).map_err(unavailable)?,
            output_ptr: output_ptr.typed(&store).map_err(unavailable)?,
            output_len: output_len.typed(&store).map_err(unavailable)?,
            language_info: language_info.typed(&store).map_err(unavailable)?,
            parse: parse.typed(&store).map_err(unavailable)?,
            edit: edit.typed(&store).map_err(unavailable)?,
            sexp: sexp.typed(&store).map_err(unavailable)?,
            query_new: query_new.typed(&store).map_err(unavailable)?,
            query_disable_pattern: query_disable_pattern.typed(&store).map_err(unavailable)?,
            matches: matches.typed(&store).map_err(unavailable)?,
            captures: captures.typed(&store).map_err(unavailable)?,
            drop_tree: drop_tree.typed(&store).map_err(unavailable)?,
            drop_query: drop_query.typed(&store).map_err(unavailable)?,
            heap_bytes: heap_bytes.typed(&store).map_err(unavailable)?,
        };
        let found = abi_version
            .call(&mut store, ())
            .map_err(|error| started(&store, error))?;
        store.data_mut().call = Call::default();
        if found != VERSION {
            return Err(SyntaxError::Unavailable(
                InvalidOutput::Version {
                    found,
                    expected: VERSION,
                }
                .to_string()
                .into(),
            ));
        }
        Ok(Self {
            id,
            initial_memory_bytes: memory.data_size(&store),
            store,
            memory,
            exports,
            calls: 0,
            kept_trees: 0,
            full: false,
            poisoned: false,
            queries: HashMap::new(),
        })
    }

    /// How far the guest's linear memory, which never shrinks, grew past its size at
    /// instantiation.
    pub(crate) fn grown_bytes(&self) -> usize {
        self.memory
            .data_size(&self.store)
            .saturating_sub(self.initial_memory_bytes)
    }

    /// Bytes the guest's heap holds now: kept trees, compiled queries and parsers. The guest
    /// reports it, so a lie costs at most memory up to the store's limit. Not counted as a call.
    pub(crate) fn heap_bytes(&mut self, bounds: &Call) -> Result<usize, SyntaxError> {
        self.bounded(bounds, |instance| {
            instance
                .invoke(|exports| &exports.heap_bytes, ())
                .map(|bytes| bytes as usize)
        })
    }

    /// Runs `operation` under `call`'s deadline and cancellation, marking the instance poisoned
    /// when it fails in a way that leaves the guest suspect.
    pub(crate) fn guarded<R>(
        &mut self,
        call: &Call,
        operation: impl FnOnce(&mut Self) -> Result<R, SyntaxError>,
    ) -> Result<R, SyntaxError> {
        self.calls = self.calls.saturating_add(1);
        self.bounded(call, operation)
    }

    fn bounded<R>(
        &mut self,
        call: &Call,
        operation: impl FnOnce(&mut Self) -> Result<R, SyntaxError>,
    ) -> Result<R, SyntaxError> {
        let state = self.store.data_mut();
        state.call = call.clone();
        state.interrupt = None;
        self.store.set_epoch_deadline(FIRST_CHECK_TICKS);
        let result = operation(self);
        self.store.data_mut().call = Call::default();
        if result.as_ref().is_err_and(SyntaxError::poisons) {
            self.poisoned = true;
        }
        result
    }

    /// Calls an export, unless an earlier call left the instance suspect, which then stays so.
    fn invoke<P: WasmParams, R: WasmResults>(
        &mut self,
        export: impl FnOnce(&Exports) -> &TypedFunc<P, R>,
        params: P,
    ) -> Result<R, SyntaxError> {
        if self.poisoned {
            return Err(SyntaxError::Unavailable(POISONED.into()));
        }
        export(&self.exports)
            .call(&mut self.store, params)
            .map_err(|error| {
                self.poisoned = true;
                self.classify(&error)
            })
    }

    fn classify(&self, error: &wasmtime::Error) -> SyntaxError {
        let state = self.store.data();
        match state.interrupt {
            Some(interrupt) => interrupt.error(),
            None if state.memory_exceeded => SyntaxError::Trapped {
                kind: TrapKind::OutOfMemory,
            },
            None => SyntaxError::Trapped {
                kind: TrapKind::of(error.downcast_ref::<Trap>().copied()),
            },
        }
    }

    /// Poisons the instance as soon as `result` shows the guest suspect, so no later export of
    /// the same operation runs.
    fn poison_on<R>(&mut self, result: Result<R, SyntaxError>) -> Result<R, SyntaxError> {
        if result.as_ref().is_err_and(SyntaxError::poisons) {
            self.poisoned = true;
        }
        result
    }

    /// Checks a status, reading the compile error a failed query leaves as output.
    fn status(&mut self, code: u32) -> Result<(), SyntaxError> {
        let checked = match Status::from_u32(code) {
            Some(Status::Ok) => Ok(()),
            Some(Status::QueryError) => {
                let error = self.output(|bytes| Ok(abi::decode_query_error(bytes)?))?;
                Err(SyntaxError::Query(error))
            }
            Some(status) => Err(SyntaxError::Refused(status)),
            None => Err(InvalidOutput::Status(code).into()),
        };
        self.poison_on(checked)
    }

    fn write_input(&mut self, parts: &[&[u8]]) -> Result<(), SyntaxError> {
        let len = parts.iter().map(|part| part.len()).sum::<usize>();
        let len = u32::try_from(len).map_err(|_| SyntaxError::Refused(Status::SourceTooLarge))?;
        let address = self.invoke(|exports| &exports.input_reserve, len)?;
        if address == 0 {
            return Err(SyntaxError::Refused(Status::SourceTooLarge));
        }
        let mut offset = address as usize;
        for part in parts {
            if self.memory.write(&mut self.store, offset, part).is_err() {
                return self.poison_on(Err(InvalidOutput::OutOfBounds.into()));
            }
            offset += part.len();
        }
        Ok(())
    }

    /// Decodes the last call's output in place in guest memory.
    fn output<R>(
        &mut self,
        decode: impl FnOnce(&[u8]) -> Result<R, SyntaxError>,
    ) -> Result<R, SyntaxError> {
        let address = self.invoke(|exports| &exports.output_ptr, ())? as usize;
        let len = self.invoke(|exports| &exports.output_len, ())? as usize;
        let decoded = match address
            .checked_add(len)
            .and_then(|end| self.memory.data(&self.store).get(address..end))
        {
            Some(bytes) => decode(bytes),
            None => Err(InvalidOutput::OutOfBounds.into()),
        };
        self.poison_on(decoded)
    }

    pub(crate) fn language_info(&mut self, grammar: Grammar) -> Result<LanguageInfo, SyntaxError> {
        let status = self.invoke(|exports| &exports.language_info, grammar.id())?;
        self.status(status)?;
        self.output(|bytes| Ok(abi::decode_language_info(bytes)?))
    }

    /// Parses `source`, against `old_tree` when it is nonzero, keeping the new tree when `keep`.
    pub(crate) fn parse(
        &mut self,
        request: &ParseRequest<'_>,
        old_tree: u32,
        keep: bool,
    ) -> Result<ParseOutput, SyntaxError> {
        #[cfg(debug_assertions)]
        fault::check(request.source, old_tree != 0, !request.ranges.is_empty())?;
        let mut ranges = Vec::new();
        abi::encode_ranges(request.ranges, &mut ranges);
        let mut fields = Vec::new();
        abi::encode_fields(request.fields.unwrap_or_default(), &mut fields);
        self.write_input(&[&ranges, &fields, request.source])?;
        let range_count = u32::try_from(request.ranges.len())
            .map_err(|_| SyntaxError::Refused(Status::InvalidRanges))?;
        let field_count = match request.fields {
            Some(fields) => u32::try_from(fields.len())
                .map_err(|_| SyntaxError::Refused(Status::InvalidInput))?,
            None => abi::ALL_FIELDS,
        };
        let params = (
            request.language.grammar().id(),
            old_tree,
            range_count,
            field_count,
            request.limits.max_nodes,
            if keep { KEEP } else { DISCARD },
        );
        let status = self.invoke(|exports| &exports.parse, params)?;
        self.status(status)?;
        let output = self.output(|bytes| {
            Ok(abi::decode_parse(
                bytes,
                request.source,
                request.language.info(),
                request.limits,
            )?)
        })?;
        let handled = match (keep, output.tree) {
            (true, 0) => {
                Err(InvalidOutput::Decode(abi::DecodeError::Invalid(Violation::TreeHandle)).into())
            }
            (false, tree) if tree != 0 => Err(InvalidOutput::TreeHandle(tree).into()),
            (keep, _) => {
                self.kept_trees += u32::from(keep);
                Ok(output)
            }
        };
        self.poison_on(handled)
    }

    pub(crate) fn edit(&mut self, tree: u32, edit: &Edit) -> Result<(), SyntaxError> {
        let [a, b, c, d, e, f, g, h, i] = edit.params();
        let status = self.invoke(|exports| &exports.edit, (tree, a, b, c, d, e, f, g, h, i))?;
        self.status(status)
    }

    pub(crate) fn sexp(&mut self, tree: u32, node: u32) -> Result<String, SyntaxError> {
        let status = self.invoke(|exports| &exports.sexp, (tree, node))?;
        self.status(status)?;
        self.output(|bytes| Ok(abi::decode_text(bytes, MAX_SEXP_BYTES)?))
    }

    /// The query's handle in this instance and what compiling it reported, compiling it on first
    /// use.
    pub(crate) fn query(&mut self, key: &QueryKey) -> Result<(u32, Arc<QueryInfo>), SyntaxError> {
        if let Some((handle, info)) = self.queries.get(key) {
            return Ok((*handle, info.clone()));
        }
        if self.queries.len() >= MAX_CACHED_QUERIES {
            for (_, (handle, _)) in mem::take(&mut self.queries) {
                let status = self.invoke(|exports| &exports.drop_query, handle)?;
                self.status(status)?;
            }
        }
        self.write_input(&[key.source.as_bytes()])?;
        let status = self.invoke(|exports| &exports.query_new, key.grammar.id())?;
        self.status(status)?;
        let info = self.output(|bytes| Ok(abi::decode_query_info(bytes, key.source.len())?))?;
        for &pattern in &key.disabled {
            let status = self.invoke(
                |exports| &exports.query_disable_pattern,
                (info.query, pattern),
            )?;
            self.status(status)?;
        }
        let handle = info.query;
        let info = Arc::new(info);
        self.queries.insert(key.clone(), (handle, info.clone()));
        Ok((handle, info))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_query(
        &mut self,
        kind: QueryKind,
        tree: u32,
        query: u32,
        info: &QueryInfo,
        node: u32,
        range: &QueryRange,
        node_count: usize,
        limits: &Limits,
    ) -> Result<QueryRows, SyntaxError> {
        let [a, b, c, d, e, f] = range.params();
        let params = (tree, query, node, a, b, c, d, e, f, limits.max_captures);
        let status = self.invoke(
            |exports| match kind {
                QueryKind::Matches => &exports.matches,
                QueryKind::Captures => &exports.captures,
            },
            params,
        )?;
        self.status(status)?;
        self.output(|bytes| {
            Ok(match kind {
                QueryKind::Matches => {
                    QueryRows::Matches(abi::decode_matches(bytes, info, node_count, limits)?)
                }
                QueryKind::Captures => {
                    QueryRows::Captures(abi::decode_captures(bytes, info, node_count, limits)?)
                }
            })
        })
    }

    /// Frees a kept tree. An instance that fails to is poisoned, since it keeps a tree no
    /// document owns.
    pub(crate) fn drop_tree(&mut self, tree: u32) -> Result<(), SyntaxError> {
        let dropped = self
            .invoke(|exports| &exports.drop_tree, tree)
            .and_then(|status| self.status(status));
        match dropped {
            Ok(()) => self.kept_trees = self.kept_trees.saturating_sub(1),
            Err(_) => self.poisoned = true,
        }
        dropped
    }
}

/// What one parse reads: the source, the grammar's symbols it is checked against, the included
/// ranges, and the bounds on its table.
pub(crate) struct ParseRequest<'a> {
    pub(crate) language: &'a Language,
    pub(crate) source: &'a [u8],
    pub(crate) ranges: &'a [abi::Range],
    pub(crate) limits: &'a Limits,
    /// The fields the guest checks lookups of, or `None` for every field.
    pub(crate) fields: Option<&'a [u16]>,
}
