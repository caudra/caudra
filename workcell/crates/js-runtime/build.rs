use std::env;
use std::fs;
use std::path::Path;

const GUEST_ENV: &str = "WORKCELL_JS_GUEST_WASM";
const WASM_MAGIC: &[u8] = b"\0asm";

fn main() {
    println!("cargo:rerun-if-env-changed={GUEST_ENV}");
    let Some(guest) = env::var_os(GUEST_ENV) else {
        panic!(
            "{GUEST_ENV} is not set. It names the QuickJS guest wasm that workcell-js-runtime \
             embeds. Build it with `make js-guest` (or `python3 scripts/build-js-guest.py`) and \
             export {GUEST_ENV}=<repo>/target/js-guest/js-guest.wasm; Make targets export it \
             for you."
        );
    };
    let guest = Path::new(&guest);
    println!("cargo:rerun-if-changed={}", guest.display());
    assert!(
        guest.is_absolute(),
        "{GUEST_ENV} must be an absolute path, got {}",
        guest.display()
    );
    let bytes = fs::read(guest).unwrap_or_else(|error| {
        panic!(
            "{GUEST_ENV} does not name a readable file at {}: {error}. Run `make js-guest`.",
            guest.display()
        )
    });
    assert!(
        bytes.starts_with(WASM_MAGIC),
        "{GUEST_ENV} at {} is not a WebAssembly module",
        guest.display()
    );
}
