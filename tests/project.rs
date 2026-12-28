#![cfg(unix)]

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::env;
use std::fs;
use std::process::Command;

use caudra_agent::projects::MARKER_PATH;
use caudra_storage::project_registry::{BindingState, DecidedBy};
use serde_json::Value;
use tempfile::TempDir;

const CAUDRA: &str = env!("CARGO_BIN_EXE_caudra");
const NAME: &str = "checkout";
const SOURCE: &str = "src";
const XDG: [&str; 4] = [
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
];

#[test]
fn project_show_bind_unbind_from_a_subdirectory() {
    let home = TempDir::new().unwrap();
    let root = home.path().join(NAME);
    let source = root.join(SOURCE);
    fs::create_dir_all(&source).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()
            .unwrap()
            .success()
    );
    let project = |args: &[&str]| -> Value {
        let mut cmd = Command::new(CAUDRA);
        for (key, _) in env::vars_os() {
            if key.to_string_lossy().starts_with("CAUDRA_") {
                cmd.env_remove(key);
            }
        }
        for key in XDG {
            cmd.env(key, home.path().join(key));
        }
        let output = cmd
            .env("HOME", home.path())
            .current_dir(home.path())
            .arg("project")
            .args(args)
            .arg("--path")
            .arg(&source)
            .arg("--json")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let initial = project(&[]);
    assert_eq!(initial["decided_by"], DecidedBy::Auto.as_str());
    let bound = project(&["bind", NAME, "--marker"]);
    assert_eq!(bound["project"], initial["project"]["id"]);
    assert_eq!(
        bound["root"],
        root.canonicalize().unwrap().to_str().unwrap()
    );
    assert!(root.join(MARKER_PATH).is_file());
    let shown = project(&["show"]);
    assert_eq!(shown["decided_by"], DecidedBy::Operator.as_str());
    assert_eq!(shown["confirmed"], true);
    assert_eq!(project(&["unbind"])["root"], bound["root"]);
    let refused = project(&["show"]);
    assert_eq!(refused["state"], BindingState::Refused.as_str());
    assert!(refused["project"].is_null());
}
