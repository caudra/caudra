use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

#[path = "src/stamp.rs"]
mod stamp;

use stamp::{FRONTEND_INPUTS, STAMP_FILE, sources_digest};

const WEB_DIR: &str = "web";
/// The version the bundle is built for, which the stamp names too.
const VERSION: &str = env!("CARGO_PKG_VERSION");
const DIST_DIR: &str = "dist";
const INDEX: &str = "index.html";
/// A web UI built outside Cargo, as CI and Nix build it once for every
/// target, to embed instead of running bun.
const DIST_ENV: &str = "CAUDRA_WEB_UI_DIST";
/// The directory `src/assets.rs` embeds.
const EMBED_ENV: &str = "CAUDRA_WEB_UI_EMBED";
const BUN: &str = "bun";
/// Pins the sources as the only build input, whatever bun's `.env` default.
const NO_ENV_FILE: &str = "--no-env-file";
const INSTALL: [&str; 2] = ["install", "--frozen-lockfile"];
const BUILD: [&str; 2] = ["run", "build"];
/// Vite inlines every variable with this prefix that a source reads, so the
/// bundle takes none from whoever runs the build.
const VITE_ENV_PREFIX: &str = "VITE_";
const NO_BUN: &str = "the web-ui feature builds the web UI with bun, which is not on PATH. \
    Install it from https://bun.sh (curl -fsSL https://bun.sh/install | bash), \
    set CAUDRA_WEB_UI_DIST to a web UI built from these sources, \
    or build without --features web-ui";

fn main() -> ExitCode {
    if env::var_os("CARGO_FEATURE_WEB_UI").is_none() {
        println!("cargo::rerun-if-changed=build.rs");
        return ExitCode::SUCCESS;
    }
    let web = Path::new(WEB_DIR);
    for input in FRONTEND_INPUTS {
        println!("cargo::rerun-if-changed={}", web.join(input).display());
    }
    println!("cargo::rerun-if-env-changed={DIST_ENV}");
    let embedded = match env::var_os(DIST_ENV) {
        Some(dist) => prebuilt(web, PathBuf::from(dist)),
        None => built(web),
    };
    match embedded {
        Ok(dist) => {
            println!("cargo::rustc-env={EMBED_ENV}={}", dist.display());
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

/// A dist built elsewhere, embedded only when its stamp names these sources,
/// so a binary never ships a web UI older or newer than its own code.
fn prebuilt(web: &Path, dist: PathBuf) -> Result<PathBuf, String> {
    if !dist.is_absolute() {
        return Err(format!(
            "{DIST_ENV} must be an absolute path, not {}",
            dist.display()
        ));
    }
    println!("cargo::rerun-if-changed={}", dist.display());
    if !dist.join(INDEX).is_file() {
        return Err(format!(
            "{DIST_ENV} names {}, which holds no built web UI",
            dist.display()
        ));
    }
    let stamp = dist.join(STAMP_FILE);
    let stamped = fs::read_to_string(&stamp).map_err(|error| {
        format!(
            "{} could not be read ({error}); stamp the web UI with scripts/web-ui-stamp.py",
            stamp.display()
        )
    })?;
    let sources = sources_digest(web, VERSION)
        .map_err(|error| format!("reading caudra-serve/web: {error}"))?;
    if stamped.trim() != sources {
        return Err(format!(
            "the web UI in {} was built from other sources or for another version than {VERSION} \
             (stamped {}, these are {sources}); rebuild it from this checkout",
            dist.display(),
            stamped.trim()
        ));
    }
    Ok(dist)
}

fn built(web: &Path) -> Result<PathBuf, String> {
    [INSTALL, BUILD]
        .iter()
        .try_for_each(|args| bun(web, args))?;
    let dist = Path::new(&env::var("CARGO_MANIFEST_DIR").map_err(|error| error.to_string())?)
        .join(WEB_DIR)
        .join(DIST_DIR);
    let digest = sources_digest(web, VERSION)
        .map_err(|error| format!("reading caudra-serve/web: {error}"))?;
    fs::write(dist.join(STAMP_FILE), format!("{digest}\n"))
        .map_err(|error| format!("stamping {}: {error}", dist.display()))?;
    Ok(dist)
}

fn bun(web: &Path, args: &[&str]) -> Result<(), String> {
    let command = format!("{BUN} {NO_ENV_FILE} {}", args.join(" "));
    let mut child = Command::new(BUN);
    for (key, _) in env::vars_os() {
        if key.to_string_lossy().starts_with(VITE_ENV_PREFIX) {
            child.env_remove(key);
        }
    }
    match child.arg(NO_ENV_FILE).args(args).current_dir(web).status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("`{command}` in caudra-serve/web failed: {status}")),
        Err(error) if error.kind() == ErrorKind::NotFound => Err(NO_BUN.to_owned()),
        Err(error) => Err(format!("`{command}` could not start: {error}")),
    }
}
