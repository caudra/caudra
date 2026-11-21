//! The bindings generator for this crate's UniFFI version, which the app's
//! builds run to write the Kotlin and Swift bindings from the built library.

fn main() {
    uniffi::uniffi_bindgen_main();
}
