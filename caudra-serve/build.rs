use std::env;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use flate2::{Compression, GzBuilder};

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
const EMBED_DIR: &str = "web-ui";
const OUT_DIR_ENV: &str = "OUT_DIR";
const NO_OUT_DIR: &str = "OUT_DIR is not set";
/// The suffix `src/assets.rs` looks for after an asset's own name.
const GZIP_SUFFIX: &str = ".gz";
const MIN_GZIP_BYTES: usize = 1024;
const MIN_GZIP_SAVING_DIVISOR: usize = 10;
const COMPRESSIBLE: [&str; 11] = [
    "html",
    "js",
    "mjs",
    "css",
    "json",
    "webmanifest",
    "svg",
    "wasm",
    "map",
    "txt",
    "xml",
];
const BUN: &str = "bun";
/// The oldest bun that reads `web/bun.lock`, which bun 1.4 writes as lockfile version 2.
const MIN_BUN: [u32; 3] = [1, 4, 0];
const VERSION_FLAG: &str = "--version";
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
    println!("cargo::rustc-check-cfg=cfg(caudra_computers)");
    if matches!(
        (
            env::var("CARGO_CFG_TARGET_OS").as_deref(),
            env::var("CARGO_CFG_TARGET_ARCH").as_deref()
        ),
        (Ok("linux"), _) | (Ok("macos"), Ok("aarch64"))
    ) {
        println!("cargo::rustc-cfg=caudra_computers");
    }
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed=src/stamp.rs");
    if env::var_os("CARGO_FEATURE_WEB_UI").is_none() {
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
    match embedded.and_then(|dist| {
        let output = PathBuf::from(env::var_os(OUT_DIR_ENV).ok_or(NO_OUT_DIR)?).join(EMBED_DIR);
        embed(&dist, &output).map_err(|error| format!("embedding {}: {error}", dist.display()))?;
        Ok(output)
    }) {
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

fn embed(source: &Path, output: &Path) -> io::Result<()> {
    fs::create_dir_all(output)?;
    let mut entries = fs::read_dir(source)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    let mut retained = Vec::with_capacity(entries.len());
    for entry in entries {
        let path = entry.path();
        let mut name = entry.file_name();
        if entry.file_type()?.is_dir() {
            embed(&path, &output.join(&name))?;
        } else {
            let raw = fs::read(&path)?;
            let compressed = compress(&path, &raw)?;
            let bytes = if let Some(ref gzip) = compressed {
                name.push(GZIP_SUFFIX);
                if source.join(&name).exists() {
                    return Err(io::Error::new(
                        ErrorKind::AlreadyExists,
                        format!(
                            "compressed asset conflicts with {}",
                            source.join(&name).display()
                        ),
                    ));
                }
                gzip.as_slice()
            } else {
                raw.as_slice()
            };
            let destination = output.join(&name);
            match fs::read(&destination) {
                Ok(existing) if existing == bytes => {}
                Ok(_) => fs::write(&destination, bytes)?,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    fs::write(&destination, bytes)?
                }
                Err(error) => return Err(error),
            }
        }
        retained.push(name);
    }
    for entry in fs::read_dir(output)? {
        let entry = entry?;
        if !retained.contains(&entry.file_name()) {
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

fn compress(path: &Path, bytes: &[u8]) -> io::Result<Option<Vec<u8>>> {
    if bytes.len() < MIN_GZIP_BYTES
        || path
            .file_name()
            .is_some_and(|name| name == INDEX || name == STAMP_FILE)
        || !path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| COMPRESSIBLE.contains(&extension))
    {
        return Ok(None);
    }
    let mut encoder = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::best());
    encoder.write_all(bytes)?;
    let gzip = encoder.finish()?;
    Ok((gzip.len() <= bytes.len() - bytes.len().div_ceil(MIN_GZIP_SAVING_DIVISOR)).then_some(gzip))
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
    check_bun_version()?;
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

fn check_bun_version() -> Result<(), String> {
    let output = match Command::new(BUN).arg(VERSION_FLAG).output() {
        Ok(output) => output,
        Err(error) if error.kind() == ErrorKind::NotFound => return Err(NO_BUN.to_owned()),
        Err(error) => return Err(format!("`{BUN} {VERSION_FLAG}` could not start: {error}")),
    };
    let reported = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let minimum = MIN_BUN.map(|part| part.to_string()).join(".");
    match parse_version(&reported) {
        Some(version) if version >= MIN_BUN => Ok(()),
        Some(_) => Err(format!(
            "the web UI needs bun {minimum} or newer to read web/bun.lock, and this bun is \
             {reported}. Run `bun upgrade`, or build without the web UI: `WEB_UI=0` for make, \
             no `--features web-ui` for cargo"
        )),
        None => Err(format!(
            "`{BUN} {VERSION_FLAG}` printed `{reported}`, not a version; the web UI needs bun \
             {minimum} or newer"
        )),
    }
}

fn parse_version(reported: &str) -> Option<[u32; 3]> {
    let mut parts = reported.split(['.', '-', '+']).map(str::parse);
    Some([
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    ])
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
