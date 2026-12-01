use std::ffi::CStr;

use rquickjs::{Ctx, Value, qjs};

const COMPILE_SCRIPT: u32 =
    qjs::JS_EVAL_TYPE_GLOBAL | qjs::JS_EVAL_FLAG_STRICT | qjs::JS_EVAL_FLAG_COMPILE_ONLY;

#[link(wasm_import_module = "caudra")]
unsafe extern "C" {
    fn host_call(name: *const u8, name_len: usize, args: *const u8, args_len: usize) -> i64;
    fn host_sync(name: *const u8, name_len: usize, args: *const u8, args_len: usize) -> i64;
    fn host_take(destination: *mut u8);
    fn random_fill(destination: *mut u8, len: usize);
    fn interrupt() -> i32;
}

pub(crate) fn call(name: &str, args: &str) -> i64 {
    // SAFETY: both slices stay valid for the whole call and the host only reads them.
    unsafe { host_call(name.as_ptr(), name.len(), args.as_ptr(), args.len()) }
}

pub(crate) fn sync(name: &str, args: &str) -> i64 {
    // SAFETY: both slices stay valid for the whole call and the host only reads them.
    unsafe { host_sync(name.as_ptr(), name.len(), args.as_ptr(), args.len()) }
}

pub(crate) fn take(len: usize) -> Vec<u8> {
    let mut reply = vec![0_u8; len];
    // SAFETY: `len` is the length the host returned from `host_sync`, and `host_take` writes exactly
    // that many bytes, so the write stays inside `reply`.
    unsafe { host_take(reply.as_mut_ptr()) };
    reply
}

pub(crate) fn fill_random(bytes: &mut [u8]) {
    // SAFETY: the host writes exactly `bytes.len()` bytes into the exclusively borrowed slice.
    unsafe { random_fill(bytes.as_mut_ptr(), bytes.len()) };
}

pub(crate) fn interrupt_requested() -> bool {
    // SAFETY: the import takes no arguments and touches no guest memory.
    unsafe { interrupt() != 0 }
}

pub(crate) fn set_uncatchable(ctx: &Ctx<'_>, value: &Value<'_>) {
    // SAFETY: `ctx` is a live context and `value` belongs to it; QuickJS only flips a flag on the
    // error object and takes no ownership.
    unsafe { qjs::JS_SetUncatchableError(ctx.as_raw().as_ptr(), value.as_raw()) };
}

/// Compiles `source` as strict global code without running it. On `false` the syntax error is the
/// pending exception of `ctx`.
pub(crate) fn compile_script(ctx: &Ctx<'_>, source: &str, name: &CStr) -> bool {
    let mut input = Vec::with_capacity(source.len() + 1);
    input.extend_from_slice(source.as_bytes());
    input.push(0);
    let raw = ctx.as_raw().as_ptr();
    // SAFETY: `raw` is the live context `ctx` holds, `input` is NUL-terminated after `source.len()`
    // bytes as JS_Eval requires, and both strings outlive the call.
    let compiled = unsafe {
        qjs::JS_Eval(
            raw,
            input.as_ptr().cast(),
            source.len() as qjs::size_t,
            name.as_ptr(),
            COMPILE_SCRIPT as i32,
        )
    };
    // SAFETY: `compiled` is a value JS_Eval just returned; reading its tag touches no memory.
    if unsafe { qjs::JS_IsException(compiled) } {
        return false;
    }
    // SAFETY: a compile-only global eval returns function bytecode that the caller owns and frees
    // once; it is never used afterwards.
    unsafe { qjs::JS_FreeValue(raw, compiled) };
    true
}

/// # Safety
/// `ptr..ptr+len` must be initialized guest memory that stays untouched while the result lives.
unsafe fn text<'a>(ptr: *const u8, len: usize) -> Option<&'a str> {
    // SAFETY: the caller guarantees the range is initialized and stable.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(bytes).ok()
}

#[unsafe(no_mangle)]
pub extern "C" fn guest_alloc(len: usize) -> *mut u8 {
    let mut buffer = Vec::<u8>::with_capacity(len);
    let ptr = buffer.as_mut_ptr();
    std::mem::forget(buffer);
    ptr
}

/// # Safety
/// `ptr` and `len` must come from one `guest_alloc` call that was not freed yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guest_free(ptr: *mut u8, len: usize) {
    // SAFETY: the caller passes a pointer and capacity that `guest_alloc` produced.
    drop(unsafe { Vec::from_raw_parts(ptr, 0, len) });
}

#[unsafe(no_mangle)]
pub extern "C" fn guest_output_ptr() -> *const u8 {
    crate::output_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn guest_output_len() -> usize {
    crate::output_len()
}

/// # Safety
/// `ptr..ptr+len` is the prelude source the host wrote into a `guest_alloc` buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guest_init(ptr: *const u8, len: usize, stack_limit: usize) -> i32 {
    // SAFETY: the host wrote the prelude into this buffer and keeps it until the call returns.
    let prelude = unsafe { text(ptr, len) };
    crate::init(prelude, stack_limit)
}

/// # Safety
/// `ptr..ptr+len` is the async function body the host wrote into a `guest_alloc` buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guest_run(ptr: *const u8, len: usize) -> i32 {
    // SAFETY: the host wrote the body into this buffer and keeps it until the call returns.
    let body = unsafe { text(ptr, len) };
    crate::run(body)
}

/// # Safety
/// `ptr..ptr+len` is the JSON result (`ok != 0`) or error message the host wrote into a
/// `guest_alloc` buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guest_settle(call_id: u32, ok: u32, ptr: *const u8, len: usize) -> i32 {
    // SAFETY: the host wrote the payload into this buffer and keeps it until the call returns.
    let payload = unsafe { text(ptr, len) };
    crate::settle(call_id, ok != 0, payload)
}

/// # Safety
/// `ptr..ptr+len` is the source the host wrote into a `guest_alloc` buffer: a module when
/// `module != 0`, otherwise an async function body.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guest_compile(ptr: *const u8, len: usize, module: u32) -> i32 {
    // SAFETY: the host wrote the source into this buffer and keeps it until the call returns.
    let source = unsafe { text(ptr, len) };
    crate::compile(source, module != 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn guest_drain() -> i32 {
    crate::drain()
}

#[unsafe(no_mangle)]
pub extern "C" fn guest_state() -> i32 {
    crate::state()
}

#[unsafe(no_mangle)]
pub extern "C" fn guest_pending_calls() -> usize {
    crate::pending_calls()
}

#[unsafe(no_mangle)]
pub extern "C" fn guest_unhandled() -> i32 {
    crate::unhandled()
}
