#[allow(unsafe_code)]
mod abi;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ffi::CStr;

use rquickjs::context::EvalOptions;
use rquickjs::context::intrinsic::{
    Date, Eval, Json, MapSet, Promise as PromiseIntrinsic, Proxy, RegExp, RegExpCompiler,
    TypedArrays,
};
use rquickjs::promise::PromiseState;
use rquickjs::{
    Context, Ctx, Error, Exception, Function, Module, Object, Persistent, Promise, Runtime, Value,
};

const STATUS_OK: i32 = 0;
const STATUS_PENDING: i32 = 0;
const STATUS_FULFILLED: i32 = 1;
const STATUS_REJECTED: i32 = 2;
const STATUS_TERMINATED: i32 = 3;
const STATUS_FAILED: i32 = 4;
const HOST_STOP: i64 = -1;
const CALL_BRIDGE: &str = "__call";
const SYNC_BRIDGE: &str = "__sync";
const TERMINATION_MESSAGE: &str = "the host ended the run";
const UNKNOWN_CALL: &str = "unknown host call id";
const NOT_INITIALIZED: &str = "the guest is not initialized";
const NOT_STARTED: &str = "no script is running";
const NOT_UTF8: &str = "host input is not UTF-8";
const RUNTIME_FAILED: &str = "QuickJS could not create its runtime";
const CONTEXT_FAILED: &str = "QuickJS could not create its context";
const PRELUDE_NOT_FUNCTION: &str = "the prelude must evaluate to a result decoder function";
const RANDOM: &str = "random";
const FREEZE_RANDOM: &str =
    r#"Object.defineProperty(Math, "random", { writable: false, configurable: false });"#;
const SOURCE_NAME: &CStr = c"source";
const BODY_LINE_OFFSET: u32 = 1;
const MODULE_LINE_OFFSET: u32 = 0;
const UNKNOWN_POSITION: u32 = 0;
const RANDOM_BITS: u32 = 53;
const RANDOM_SHIFT: u32 = u64::BITS - RANDOM_BITS;

type Intrinsics = (
    Date,
    Eval,
    RegExpCompiler,
    RegExp,
    Json,
    Proxy,
    MapSet,
    TypedArrays,
    PromiseIntrinsic,
);

type Resolvers = (Persistent<Function<'static>>, Persistent<Function<'static>>);

struct Guest {
    runtime: Runtime,
    context: Context,
    decode: Persistent<Function<'static>>,
    main: Option<Persistent<Promise<'static>>>,
}

thread_local! {
    static GUEST: RefCell<Option<Guest>> = const { RefCell::new(None) };
    static PENDING: RefCell<BTreeMap<u32, Resolvers>> = const { RefCell::new(BTreeMap::new()) };
    static TERMINATED: Cell<bool> = const { Cell::new(false) };
    static OUTPUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn set_output(text: &str) {
    OUTPUT.with(|output| {
        let mut output = output.borrow_mut();
        output.clear();
        output.extend_from_slice(text.as_bytes());
    });
}

fn fail(message: &str) -> i32 {
    set_output(message);
    STATUS_FAILED
}

fn terminated() -> bool {
    TERMINATED.get()
}

fn terminate(ctx: &Ctx<'_>) -> Error {
    TERMINATED.set(true);
    let value = match Exception::from_message(ctx.clone(), TERMINATION_MESSAGE) {
        Ok(exception) => exception.into_value(),
        Err(error) => return error,
    };
    abi::set_uncatchable(ctx, &value);
    ctx.throw(value)
}

fn random_f64() -> f64 {
    let mut bytes = [0_u8; size_of::<u64>()];
    abi::fill_random(&mut bytes);
    (u64::from_le_bytes(bytes) >> RANDOM_SHIFT) as f64 / (1_u64 << RANDOM_BITS) as f64
}

fn call_bridge<'js>(ctx: Ctx<'js>, name: String, args: String) -> rquickjs::Result<Promise<'js>> {
    if terminated() {
        return Err(terminate(&ctx));
    }
    let Ok(id) = u32::try_from(abi::call(&name, &args)) else {
        return Err(terminate(&ctx));
    };
    let (promise, resolve, reject) = ctx.promise()?;
    let resolvers = (
        Persistent::save(&ctx, resolve),
        Persistent::save(&ctx, reject),
    );
    PENDING.with(|pending| pending.borrow_mut().insert(id, resolvers));
    Ok(promise)
}

fn sync_bridge(ctx: Ctx<'_>, name: String, args: String) -> rquickjs::Result<String> {
    if terminated() {
        return Err(terminate(&ctx));
    }
    let len = abi::sync(&name, &args);
    if len == HOST_STOP {
        return Err(terminate(&ctx));
    }
    let reply = abi::take(len as usize);
    String::from_utf8(reply).map_err(|_| Exception::throw_type(&ctx, NOT_UTF8))
}

fn install(ctx: &Ctx<'_>, prelude: &str) -> rquickjs::Result<Persistent<Function<'static>>> {
    let globals = ctx.globals();
    let math: Object = globals.get("Math")?;
    math.set(RANDOM, Function::new(ctx.clone(), random_f64)?)?;
    ctx.eval::<(), _>(FREEZE_RANDOM)?;
    globals.set(CALL_BRIDGE, Function::new(ctx.clone(), call_bridge)?)?;
    globals.set(SYNC_BRIDGE, Function::new(ctx.clone(), sync_bridge)?)?;
    let decode: Value = ctx.eval(prelude)?;
    globals.remove(CALL_BRIDGE)?;
    globals.remove(SYNC_BRIDGE)?;
    let Some(decode) = decode.into_function() else {
        return Err(Exception::throw_type(ctx, PRELUDE_NOT_FUNCTION));
    };
    Ok(Persistent::save(ctx, decode))
}

fn describe<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> String {
    if let Some(exception) = value.as_exception() {
        let name: String = exception.get("name").unwrap_or_default();
        let message = exception.message().unwrap_or_default();
        return match exception.stack().filter(|stack| !stack.is_empty()) {
            Some(stack) => format!("{name}: {message}\n{stack}"),
            None => format!("{name}: {message}"),
        };
    }
    ctx.json_stringify(value.clone())
        .ok()
        .flatten()
        .and_then(|text| text.to_string().ok())
        .unwrap_or_else(|| format!("{value:?}"))
}

fn with_guest(f: impl FnOnce(&mut Guest) -> i32) -> i32 {
    GUEST.with(|guest| match guest.borrow_mut().as_mut() {
        Some(guest) => f(guest),
        None => fail(NOT_INITIALIZED),
    })
}

fn output_ptr() -> *const u8 {
    OUTPUT.with(|output| output.borrow().as_ptr())
}

fn output_len() -> usize {
    OUTPUT.with(|output| output.borrow().len())
}

fn init(prelude: Option<&str>, stack_limit: usize) -> i32 {
    let Some(prelude) = prelude else {
        return fail(NOT_UTF8);
    };
    let Ok(runtime) = Runtime::new() else {
        return fail(RUNTIME_FAILED);
    };
    runtime.set_max_stack_size(stack_limit);
    runtime.set_interrupt_handler(Some(Box::new(|| {
        if !terminated() && abi::interrupt_requested() {
            TERMINATED.set(true);
        }
        terminated()
    })));
    let Ok(context) = Context::custom::<Intrinsics>(&runtime) else {
        return fail(CONTEXT_FAILED);
    };
    let decode =
        context.with(|ctx| install(&ctx, prelude).map_err(|_| describe(&ctx, ctx.catch())));
    match decode {
        Ok(decode) => {
            runtime.run_gc();
            GUEST.with(|guest| {
                *guest.borrow_mut() = Some(Guest {
                    runtime,
                    context,
                    decode,
                    main: None,
                });
            });
            STATUS_OK
        }
        Err(message) => fail(&message),
    }
}

fn run(body: Option<&str>) -> i32 {
    let Some(body) = body else {
        return fail(NOT_UTF8);
    };
    let source = wrap_body(body);
    let mut options = EvalOptions::default();
    options.filename = Some(String::from_utf8_lossy(SOURCE_NAME.to_bytes()).into_owned());
    with_guest(|guest| {
        let main = guest.context.with(|ctx| -> rquickjs::Result<_> {
            let promise = match ctx.eval_with_options::<Promise, _>(source, options) {
                Ok(promise) => promise,
                Err(_) if terminated() => return Ok(None),
                Err(_) => {
                    let error = ctx.catch();
                    let (promise, _, reject) = ctx.promise()?;
                    reject.call::<_, ()>((error,))?;
                    promise
                }
            };
            Ok(Some(Persistent::save(&ctx, promise)))
        });
        match main {
            Ok(Some(main)) => {
                guest.main = Some(main);
                STATUS_OK
            }
            Ok(None) => STATUS_TERMINATED,
            Err(error) => fail(&error.to_string()),
        }
    })
}

/// Line 1 of the body is line `1 + BODY_LINE_OFFSET` of the wrapped source.
fn wrap_body(body: &str) -> String {
    format!("(async () => {{\n{body}\n}})()")
}

fn source_location(stack: &str) -> Option<(u32, u32)> {
    let prefix = format!("at {}:", String::from_utf8_lossy(SOURCE_NAME.to_bytes()));
    let position = stack
        .lines()
        .find_map(|line| line.trim_start().strip_prefix(prefix.as_str()))?;
    let (line, column) = position.split_once(':')?;
    Some((line.parse().ok()?, column.parse().ok()?))
}

/// The pending syntax error as `line\ncolumn\nmessage`, with `0` for an unknown position.
fn syntax_error(ctx: &Ctx<'_>, line_offset: u32) -> String {
    let error = ctx.catch();
    let Some(exception) = error.as_exception() else {
        return format!(
            "{UNKNOWN_POSITION}\n{UNKNOWN_POSITION}\n{}",
            describe(ctx, error)
        );
    };
    let name: String = exception.get("name").unwrap_or_default();
    let message = exception.message().unwrap_or_default();
    let (line, column) = exception
        .stack()
        .as_deref()
        .and_then(source_location)
        .map_or((UNKNOWN_POSITION, UNKNOWN_POSITION), |(line, column)| {
            (line.saturating_sub(line_offset), column)
        });
    format!("{line}\n{column}\n{name}: {message}")
}

/// Compiles `source` without running it: a module, or an async function body as [`run`] wraps it.
fn compile(source: Option<&str>, module: bool) -> i32 {
    let Some(source) = source else {
        return fail(NOT_UTF8);
    };
    with_guest(|guest| {
        guest.context.with(|ctx| {
            let (compiled, line_offset) = if module {
                let declared = Module::declare(ctx.clone(), SOURCE_NAME.to_bytes(), source);
                (declared.map(drop), MODULE_LINE_OFFSET)
            } else {
                let compiled = abi::compile_script(&ctx, &wrap_body(source), SOURCE_NAME);
                (
                    compiled.then_some(()).ok_or(Error::Exception),
                    BODY_LINE_OFFSET,
                )
            };
            match compiled {
                Ok(()) => STATUS_OK,
                Err(Error::Exception) => {
                    set_output(&syntax_error(&ctx, line_offset));
                    STATUS_REJECTED
                }
                Err(error) => fail(&error.to_string()),
            }
        })
    })
}

fn drain() -> i32 {
    with_guest(|guest| {
        loop {
            if terminated() {
                return STATUS_TERMINATED;
            }
            match guest.runtime.execute_pending_job() {
                Ok(true) => {}
                Ok(false) => return STATUS_OK,
                Err(_) if terminated() => return STATUS_TERMINATED,
                Err(job) => return fail(&job.0.with(|ctx| describe(&ctx, ctx.catch()))),
            }
        }
    })
}

fn settle(call_id: u32, ok: bool, payload: Option<&str>) -> i32 {
    let Some(payload) = payload else {
        return fail(NOT_UTF8);
    };
    let Some((resolve, reject)) = PENDING.with(|pending| pending.borrow_mut().remove(&call_id))
    else {
        return fail(UNKNOWN_CALL);
    };
    with_guest(|guest| {
        let settled = guest.context.with(|ctx| -> rquickjs::Result<()> {
            let resolve = resolve.restore(&ctx)?;
            let reject = reject.restore(&ctx)?;
            if !ok {
                return reject.call((Exception::from_message(ctx.clone(), payload)?,));
            }
            let decode = guest.decode.clone().restore(&ctx)?;
            match decode.call::<_, Value>((payload,)) {
                Ok(value) => resolve.call((value,)),
                Err(_) => reject.call((ctx.catch(),)),
            }
        });
        match settled {
            Ok(()) => STATUS_OK,
            Err(_) if terminated() => STATUS_TERMINATED,
            Err(error) => fail(&error.to_string()),
        }
    })
}

fn pending_calls() -> usize {
    PENDING.with(|pending| pending.borrow().len())
}

fn fulfilled<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> i32 {
    match ctx.json_stringify(value) {
        Ok(text) => {
            set_output(
                &text
                    .and_then(|text| text.to_string().ok())
                    .unwrap_or_default(),
            );
            STATUS_FULFILLED
        }
        Err(_) => {
            set_output(&describe(ctx, ctx.catch()));
            STATUS_REJECTED
        }
    }
}

fn state() -> i32 {
    if terminated() {
        return STATUS_TERMINATED;
    }
    with_guest(|guest| {
        let Some(main) = guest.main.clone() else {
            return fail(NOT_STARTED);
        };
        guest.context.with(|ctx| {
            let promise = match main.restore(&ctx) {
                Ok(promise) => promise,
                Err(error) => return fail(&error.to_string()),
            };
            match promise.state() {
                PromiseState::Pending => STATUS_PENDING,
                PromiseState::Resolved => match promise.result::<Value>() {
                    Some(Ok(value)) => fulfilled(&ctx, value),
                    _ => fail(&describe(&ctx, ctx.catch())),
                },
                PromiseState::Rejected => {
                    let error = match promise.result::<Value>() {
                        Some(Err(_)) => describe(&ctx, ctx.catch()),
                        Some(Ok(value)) => describe(&ctx, value),
                        None => String::new(),
                    };
                    set_output(&error);
                    STATUS_REJECTED
                }
            }
        })
    })
}
