use std::env;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, ExitCode};

const WEB_DIR: &str = "web";
const BUN: &str = "bun";
/// Pins the sources as the only build input, whatever bun's `.env` default.
const NO_ENV_FILE: &str = "--no-env-file";
const INSTALL: [&str; 2] = ["install", "--frozen-lockfile"];
const BUILD: [&str; 2] = ["run", "build"];
const FRONTEND_INPUTS: [&str; 7] = [
    "src",
    "index.html",
    "package.json",
    "bun.lock",
    "vite.config.ts",
    "tsconfig.json",
    "components.json",
];
/// Vite inlines every variable with this prefix that a source reads, so the
/// bundle takes none from whoever runs the build.
const VITE_ENV_PREFIX: &str = "VITE_";
const NO_BUN: &str = "the web-ui feature builds the web UI with bun, which is not on PATH. \
    Install it from https://bun.sh (curl -fsSL https://bun.sh/install | bash), \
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
    match [INSTALL, BUILD].iter().try_for_each(|args| bun(web, args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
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
