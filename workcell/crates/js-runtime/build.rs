use std::env;
use std::fs;
use std::path::Path;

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
    for input in INPUTS {
        input.check();
    }
}

impl Input {
    fn check(&self) {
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
    }
}
