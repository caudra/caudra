use std::env;

const DOCS_CONTENT: &str = "docs/content";
const DOCS_NAVIGATION: &str = "docs/navigation.json";
const RELEASE_NOTES: &str = "release-notes";
const TARGET_ENV: &str = "CARGO_CFG_TARGET_ENV";
const MSVC: &str = "msvc";
/// The main thread's stack on Linux, where Caudra is built and tested. MSVC reserves 1 MiB, which a
/// debug build overflows before it parses its arguments.
const MAIN_STACK_BYTES: u32 = 8 * 1024 * 1024;

/// `include_dir!` in `src/docs.rs` and `src/release_notes.rs` embeds the docs and the release notes, but Cargo does
/// not know those files feed the build, so an added or removed file would not rebuild the binary. Watching each
/// directory covers every file under it.
fn main() {
    println!("cargo:rustc-check-cfg=cfg(caudra_computers)");
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let apple_silicon =
        os == "macos" && env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64");
    if apple_silicon {
        println!("cargo:rustc-link-arg-bins=-Wl,-weak_framework,Hypervisor");
    }
    if os == "linux" || apple_silicon {
        println!("cargo:rustc-cfg=caudra_computers");
    }
    println!("cargo:rerun-if-changed={DOCS_CONTENT}");
    println!("cargo:rerun-if-changed={DOCS_NAVIGATION}");
    println!("cargo:rerun-if-changed={RELEASE_NOTES}");
    if env::var(TARGET_ENV).is_ok_and(|target_env| target_env == MSVC) {
        println!("cargo:rustc-link-arg-bins=/STACK:{MAIN_STACK_BYTES}");
    }
}
