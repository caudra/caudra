//! `caudra node` and `caudra link` as a user runs them, in a home of its
//! own: what they print with no hub paired, and how they refuse link
//! storage that is not private before anything dials.

#![cfg(unix)]

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use caudra_config::Feature;
use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
use caudra_serve::{NO_PAIRED_HUB_LINE, NODE_READY_LINE};
use tempfile::TempDir;
use test_case::test_case;
use wait_timeout::ChildExt;

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const CAUDRA_ENV_PREFIX: &str = "CAUDRA_";
const NAMESPACE_ENV: &str = "CAUDRA_NAMESPACE";
const NAMESPACE: &str = "caudra-node-it";
const XDG_HOMES: [(&str, &str); 4] = [
    ("XDG_CONFIG_HOME", CONFIG_HOME),
    ("XDG_STATE_HOME", "state"),
    ("XDG_DATA_HOME", "data"),
    ("XDG_CACHE_HOME", "cache"),
];
const OWNER_ONLY: u32 = 0o700;
const CONFIG_HOME: &str = "config";
/// A user whose umask keeps what Caudra creates to themselves.
const PRIVATE_UMASK: libc::mode_t = 0o077;
/// Ubuntu's default, under which the platform's state directory, the
/// parent of Caudra's, is group-writable.
const SHARED_UMASK: libc::mode_t = 0o002;
const EXIT_TIMEOUT: Duration = Duration::from_secs(60);
const NO_EXIT: &str = "caudra did not exit in time";
const FAILED: i32 = 1;
const UNPAIRED_HUB: &str = "home";
const NO_SUCH_HUB: &str = "no hub named home is paired with this machine";
const STORAGE_REFUSED: &str = "this machine's link storage refused";
const OWNER_ONLY_REMEDY: &str = "chmod 700";
const NO_LOCAL_SERVER: &str = "[link]\nauto_local = false\n";

struct Home(TempDir);

impl Home {
    /// Owner-only itself, with the web server turned on and `link` in the
    /// global config.
    fn new(link: &str) -> Self {
        let home = TempDir::new().expect("tempdir");
        fs::set_permissions(home.path(), fs::Permissions::from_mode(OWNER_ONLY))
            .expect("owner-only home");
        let config = home.path().join(CONFIG_HOME).join(NAMESPACE);
        fs::create_dir_all(&config).expect("config directory");
        fs::write(
            config.join(CONFIG_FILE),
            format!(
                "version = {CONFIG_VERSION}\n\n[experimental]\n{} = true\n\n{link}",
                Feature::Serve.key()
            ),
        )
        .expect("global config");
        Self(home)
    }

    /// Runs caudra with `args` under `umask` to its exit.
    fn run(&self, umask: libc::mode_t, args: &[&str]) -> Output {
        let mut command = Command::new(BINARY);
        for (variable, _) in env::vars_os() {
            if variable
                .to_str()
                .is_some_and(|name| name.starts_with(CAUDRA_ENV_PREFIX))
            {
                command.env_remove(variable);
            }
        }
        command
            .args(args)
            .env(NAMESPACE_ENV, NAMESPACE)
            .current_dir(self.0.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (variable, dir) in XDG_HOMES {
            command.env(variable, self.0.path().join(dir));
        }
        // SAFETY: between fork and exec the child only calls `umask`, which
        // is async-signal-safe.
        unsafe {
            command.pre_exec(move || {
                libc::umask(umask);
                Ok(())
            });
        }
        let mut child = command.spawn().expect("caudra starts");
        if child
            .wait_timeout(EXIT_TIMEOUT)
            .expect("wait for caudra")
            .is_none()
        {
            child.kill().expect("kill caudra");
            panic!("{NO_EXIT}");
        }
        child.wait_with_output().expect("output")
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test_case(&["link"] ; "bare")]
#[test_case(&["link", "list"] ; "list")]
#[test_case(&["link", "status"] ; "status")]
fn link_says_how_to_pair_while_no_hub_is_paired(args: &[&str]) {
    let home = Home::new("");

    let output = home.run(PRIVATE_UMASK, args);

    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout).trim_end(), NO_PAIRED_HUB_LINE);
}

#[test_case(&["link", "remove", UNPAIRED_HUB] ; "remove")]
#[test_case(&["link", "status", UNPAIRED_HUB] ; "status")]
#[test_case(&["node", "--hub", UNPAIRED_HUB] ; "node")]
fn naming_a_hub_that_is_not_paired_fails_naming_it(args: &[&str]) {
    let home = Home::new(NO_LOCAL_SERVER);

    let output = home.run(PRIVATE_UMASK, args);

    assert_eq!(output.status.code(), Some(FAILED));
    assert!(
        text(&output.stderr).contains(NO_SUCH_HUB),
        "{}",
        text(&output.stderr)
    );
}

#[test]
fn node_with_no_hub_to_link_to_says_how_to_pair_and_fails() {
    let home = Home::new(NO_LOCAL_SERVER);

    let output = home.run(PRIVATE_UMASK, &["node"]);

    assert_eq!(
        output.status.code(),
        Some(FAILED),
        "{}\n{}",
        output.status,
        text(&output.stderr)
    );
    assert!(
        text(&output.stderr).contains(NO_PAIRED_HUB_LINE),
        "{}",
        text(&output.stderr)
    );
    assert!(!text(&output.stdout).contains(NODE_READY_LINE));
}

#[test_case(&["node"] ; "node")]
#[test_case(&["link", "list"] ; "link")]
fn a_group_writable_state_parent_fails_before_any_dial_saying_how_to_fix_it(args: &[&str]) {
    let home = Home::new("");

    let output = home.run(SHARED_UMASK, args);

    let said = text(&output.stderr);
    assert_eq!(output.status.code(), Some(FAILED), "{said}");
    assert!(said.contains(STORAGE_REFUSED), "{said}");
    assert!(said.contains(OWNER_ONLY_REMEDY), "{said}");
    assert!(!text(&output.stdout).contains(NODE_READY_LINE));
}
