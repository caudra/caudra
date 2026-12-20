//! The bindings generator for this crate's UniFFI version, which `build.py` runs to write the Kotlin
//! bindings from the host build of the library.

fn main() {
    uniffi::uniffi_bindgen_main();
}
