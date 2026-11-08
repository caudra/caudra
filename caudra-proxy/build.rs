use std::process::Command;

const GIT_PATHS: &[&str] = &["HEAD", "logs/HEAD"];

fn git(args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|text| text.trim().to_owned())
}

fn main() {
    let Some(hash) = git(&["rev-parse", "--short", "HEAD"]) else {
        return;
    };
    for path in GIT_PATHS {
        if let Some(path) = git(&["rev-parse", "--path-format=absolute", "--git-path", path]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=GIT_SHORT_HASH={hash}");
}
