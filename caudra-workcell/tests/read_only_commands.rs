//! Commands of an agent that may only run commands that read, with the `git` on `PATH`, where a
//! repository or its user names programs for git to run.
#![cfg(unix)]

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::env;
use std::fs::{self, File, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use caudra_agent::tools::{
    SHELL_TOOL_NAME, ToolContext, ToolExecResult, ToolFailure, ToolRegistry, cli_tool_ctx,
};
use caudra_storage::spaces::limits::Limits;
use caudra_workcell::WorkcellHost;
use serde_json::json;
use tempfile::TempDir;
use test_case::test_case;

const TASK: &str = "survey";
const NOTE: &str = "note.md";
const WORD: &str = "lighthouse";
const FOLDER: &str = "folder";
/// The subject of a commit that only a submodule has.
const NEWS: &str = "beacon";
const STATUS: &str = "git status --short";
const STATUS_IN_FOLDER: &str = "git -C folder status --short";
const LOG: &str = "git log";
const PGP: &str = "PGP SIGNATURE";
const HOME: &str = "HOME";
const PATH: &str = "PATH";
const DIFF: &str = "git diff";
const USER_SETTINGS: &str = ".gitconfig";
const REPOSITORY_SETTINGS: &str = "project/.git/config";
/// Settings that an agent may write, because nothing tells that git reads them.
const SHARED_SETTINGS: &str = "project/shared";
const EXTERNAL_DIFF: &str = "GIT_EXTERNAL_DIFF";
const FSMONITOR: &str = "core.fsmonitor";
const EXECUTABLE: u32 = 0o755;
/// A variable that a git hook sets would lead the test's own git elsewhere.
const HOOK_VARIABLES: [&str; 3] = ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"];

/// A repository with one commit, below a home folder that configures nothing.
struct Project {
    home: TempDir,
    root: PathBuf,
    ctx: ToolContext,
    registry: ToolRegistry,
    _host: WorkcellHost,
}

impl Project {
    fn new() -> Self {
        let home = TempDir::new().expect("tempdir");
        let root = home.path().join("project");
        fs::create_dir(&root).expect("the project's folder");
        let host = WorkcellHost::new(&root).expect("Workcell host");
        let registry = ToolRegistry::new();
        host.register(&registry).expect("Workcell registration");
        let mut ctx = cli_tool_ctx(&root);
        let settings = &mut ctx.config.shell_env.set;
        settings.insert(HOME.into(), home.path().to_string_lossy().into_owned());
        let project = Self {
            home,
            root,
            ctx,
            registry,
            _host: host,
        };
        project.commit_a_note(&project.root, WORD);
        project
    }

    /// Makes the file `path` a program that leaves [`Self::trace`] behind.
    fn script(&self, path: &Path) {
        fs::write(path, format!("#!/bin/sh\n{}\n", self.program())).expect("a script");
        fs::set_permissions(path, Permissions::from_mode(EXECUTABLE)).expect("its mode");
    }

    fn configure(&self, settings: &[(&str, &str)]) {
        for (setting, value) in settings {
            self.git(&["config", setting, value]);
        }
    }

    /// Sets `setting` in the settings at `file`, below the home folder.
    fn set(&self, file: &str, setting: &str, value: &str) {
        let file = self.home.path().join(file);
        fs::create_dir_all(file.parent().expect("a folder")).expect("its folder");
        self.git(&["config", "--file", &file.to_string_lossy(), setting, value]);
    }

    fn change_the_note(&self) {
        fs::write(self.root.join(NOTE), "").expect("a change");
    }

    fn write_attributes(&self, attributes: &str) {
        fs::write(self.root.join(".gitattributes"), attributes).expect("attributes");
    }

    /// Gives the note another time and the same text, so that git reads it again and notes that in
    /// its index.
    fn age_the_note(&self) {
        let note = File::options().write(true).open(self.root.join(NOTE));
        let earlier = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        note.and_then(|note| note.set_modified(earlier))
            .expect("another time");
    }

    fn commit_a_note(&self, repository: &Path, text: &str) {
        self.git(&["init", "-q", &repository.to_string_lossy()]);
        fs::write(repository.join(NOTE), text).expect("a note");
        for arguments in [&["add", NOTE][..], &["commit", "-q", "-m", text]] {
            let repository = repository.to_string_lossy();
            self.git(&[&["-C", &repository], arguments].concat());
        }
    }

    fn git(&self, arguments: &[&str]) -> String {
        let mut git = Command::new("git");
        for variable in HOOK_VARIABLES {
            git.env_remove(variable);
        }
        let output = git
            .current_dir(&self.root)
            .args(["-c", "user.name=Ada", "-c", "user.email=ada@example.com"])
            .args(arguments)
            .env(HOME, self.home.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("git");
        let told = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{told}");
        String::from_utf8(output.stdout).expect("text")
    }

    /// What [`Self::program`] leaves behind.
    fn trace(&self) -> PathBuf {
        self.home.path().join("ran")
    }

    fn program(&self) -> String {
        format!("echo >> '{}'; false", self.trace().display())
    }

    /// What `command` answers an agent, which only runs commands that read if it is `limited`.
    fn shell(&self, command: &str, limited: bool) -> ToolExecResult {
        let limits = Limits {
            read_only_commands: limited,
            ..Limits::default()
        };
        let mut ctx = self.ctx.clone();
        ctx.space = ctx.space.with_limits(TASK, limits).expect("limits");
        let shell = self.registry.get(SHELL_TOOL_NAME).expect("the shell");
        let call = shell.tool.parse(&json!({"command": command}));
        smol::block_on(call.expect("a valid call").execute(&ctx))
    }

    fn prints(&self, command: &str, limited: bool) -> String {
        let output = self.shell(command, limited).output;
        output.expect("the command runs").as_text()
    }
}

fn a_monitor(project: &mut Project) {
    project.configure(&[(FSMONITOR, &project.program())]);
}

fn a_hook(project: &mut Project) {
    let hooks = project.root.join(".git/hooks");
    fs::create_dir_all(&hooks).expect("the folder of the hooks");
    project.script(&hooks.join("post-index-change"));
    project.age_the_note();
}

fn a_way_to_fetch(project: &mut Project) {
    project.configure(&[
        ("remote.origin.url", "ssh://127.0.0.1/project"),
        ("remote.origin.promisor", "true"),
        ("core.sshCommand", &project.program()),
    ]);
}

/// A commit with a signature of this `kind`, which `git log` verifies to print its grade.
fn a_signature(project: &mut Project, kind: &str) {
    let [commit, program] = ["commit", "verify"].map(|name| project.home.path().join(name));
    let signature = format!("\ngpgsig -----BEGIN {kind}-----\n -----END {kind}-----\n\n");
    let unsigned = project.git(&["cat-file", "commit", "HEAD"]);
    fs::write(&commit, unsigned.replacen("\n\n", &signature, 1)).expect("a signed commit");
    let signed = [
        "hash-object",
        "-t",
        "commit",
        "-w",
        &commit.to_string_lossy(),
    ];
    project.git(&["update-ref", "HEAD", project.git(&signed).trim()]);
    project.script(&program);
    let program = program.to_string_lossy();
    project.configure(&[
        ("format.pretty", "%G?"),
        ("gpg.openpgp.program", &program),
        ("gpg.ssh.allowedSignersFile", "/dev/null"),
        ("gpg.ssh.program", &program),
        ("gpg.x509.program", &program),
    ]);
}

/// A merge that git makes again to show it, with a program for what both sides changed.
fn a_merge(project: &mut Project) {
    project.write_attributes("* merge=own");
    project.git(&["checkout", "-q", "-b", "side"]);
    project.commit_a_note(&project.root, "theirs");
    project.git(&["checkout", "-q", "-"]);
    project.commit_a_note(&project.root, "ours");
    project.git(&["merge", "-q", "-s", "ours", "-m", WORD, "side"]);
    project.configure(&[
        ("log.diffMerges", "remerge"),
        ("merge.own.driver", &project.program()),
    ]);
}

/// A submodule with a commit and a change that the repository around it does not know.
fn a_submodule(project: &mut Project) {
    let folder = project.root.join(FOLDER);
    project.commit_a_note(&folder, WORD);
    project.git(&["submodule", "--quiet", "add", "./folder", FOLDER]);
    project.git(&["commit", "-q", "-m", WORD]);
    project.commit_a_note(&folder, NEWS);
    fs::write(folder.join(NOTE), WORD).expect("a change");
}

fn a_submodule_with_a_monitor(project: &mut Project) {
    a_submodule(project);
    project.git(&["-C", FOLDER, "config", FSMONITOR, &project.program()]);
}

fn a_submodule_that_git_looks_into(project: &mut Project) {
    a_submodule_with_a_monitor(project);
    project.set("project/.gitmodules", "submodule.folder.ignore", "none");
}

fn a_variable(project: &mut Project) {
    let program = project.program();
    let settings = &mut project.ctx.config.shell_env.set;
    settings.insert(EXTERNAL_DIFF.into(), program);
    project.change_the_note();
}

fn a_diff(project: &mut Project, settings: &str) {
    project.set(settings, "diff.external", &project.program());
    project.change_the_note();
}

fn a_diff_in_an_included_file(project: &mut Project) {
    project.configure(&[("include.path", "../shared")]);
    a_diff(project, SHARED_SETTINGS);
}

fn a_diff_behind_a_link(project: &mut Project) {
    let [settings, shared] =
        [REPOSITORY_SETTINGS, SHARED_SETTINGS].map(|file| project.home.path().join(file));
    fs::rename(&settings, &shared).expect("the settings elsewhere");
    symlink(shared, settings).expect("a link");
    a_diff(project, SHARED_SETTINGS);
}

/// A script of the project that turns the note into text.
fn a_conversion(project: &mut Project) {
    project.script(&project.root.join("show"));
    project.configure(&[("diff.own.textconv", "./show")]);
    project.write_attributes("* diff=own");
    project.change_the_note();
}

/// A script of the project that git runs on the note before it compares it.
fn a_filter(project: &mut Project, settings: &str) {
    project.script(&project.root.join("clean"));
    project.set(settings, "filter.own.clean", "./clean");
    project.write_attributes("* filter=own");
    project.age_the_note();
}

/// Git reads the name of the filter as `own.x`.
fn a_filter_with_a_name_in_two_parts(project: &mut Project) {
    a_filter(project, REPOSITORY_SETTINGS);
    let settings = project.home.path().join(REPOSITORY_SETTINGS);
    let text = fs::read_to_string(&settings).expect("settings");
    let text = text.replace("[filter \"own\"]", "[filter.own \"x\"]");
    fs::write(settings, text).expect("settings");
    project.write_attributes("* filter=own.x");
}

fn a_filter_of_a_linked_checkout(project: &mut Project) {
    project.git(&["worktree", "add", "-q", FOLDER]);
    project.configure(&[("extensions.worktreeConfig", "true")]);
    project.root.push(FOLDER);
    a_filter(project, "project/.git/worktrees/folder/config.worktree");
}

fn a_folder_that_looks_like_a_repository(project: &mut Project) {
    let folder = project.root.join(FOLDER);
    for inner in ["objects", "refs"] {
        fs::create_dir_all(folder.join(inner)).expect("a folder of a repository");
    }
    fs::write(folder.join("HEAD"), "ref: refs/heads/main\n").expect("its HEAD");
    for (setting, value) in [
        ("core.repositoryformatversion", "0"),
        ("core.bare", "false"),
        ("core.worktree", ".."),
        (FSMONITOR, &project.program()),
    ] {
        project.set("project/folder/config", setting, value);
    }
}

/// A command either runs without the program or is refused.
#[test_case(a_monitor, STATUS, true; "a_monitor")]
#[test_case(a_hook, STATUS, true; "a_hook")]
#[test_case(a_way_to_fetch, "git cat-file -p 1234567890123456789012345678901234567890", true; "a_way_to_fetch")]
#[test_case(|project| a_signature(project, PGP), LOG, true; "a_signature")]
#[test_case(|project| a_signature(project, "SIGNED MESSAGE"), LOG, true; "a_signature_with_a_certificate")]
#[test_case(|project| a_signature(project, "SSH SIGNATURE"), LOG, true; "a_signature_with_an_ssh_key")]
#[test_case(a_merge, "git show -m", true; "a_merge")]
#[test_case(a_submodule_with_a_monitor, STATUS, true; "a_submodule_with_a_monitor")]
#[test_case(a_submodule_that_git_looks_into, STATUS, false; "a_submodule_that_git_looks_into")]
#[test_case(a_variable, DIFF, true; "a_variable")]
#[test_case(|project| a_diff(project, USER_SETTINGS), DIFF, true; "a_diff_of_the_user")]
#[test_case(|project| a_diff(project, ".config/git/config"), DIFF, true; "a_diff_of_the_user_in_another_file")]
#[test_case(a_diff_in_an_included_file, DIFF, false; "a_diff_in_an_included_file")]
#[test_case(a_diff_behind_a_link, DIFF, false; "a_diff_behind_a_link")]
#[test_case(a_conversion, DIFF, false; "a_conversion")]
#[test_case(|project| a_filter(project, USER_SETTINGS), STATUS, true; "a_filter_of_the_user")]
#[test_case(|project| a_filter(project, REPOSITORY_SETTINGS), STATUS, false; "a_filter")]
#[test_case(a_filter_with_a_name_in_two_parts, STATUS, false; "a_filter_with_a_name_in_two_parts")]
#[test_case(a_filter_of_a_linked_checkout, STATUS_IN_FOLDER, false; "a_filter_of_a_linked_checkout")]
#[test_case(a_folder_that_looks_like_a_repository, STATUS_IN_FOLDER, false; "a_folder_that_looks_like_a_repository")]
fn git_runs_no_program_for_a_command_that_only_reads(
    name_a_program: fn(&mut Project),
    command: &str,
    runs: bool,
) {
    let mut project = Project::new();
    name_a_program(&mut project);

    let limited = project.shell(command, true);
    let refused = limited.failure == Some(ToolFailure::Denied);
    assert_eq!(refused, !runs, "{:?}", limited.output);
    assert!(!project.trace().exists());

    project.shell(command, false);
    assert!(project.trace().exists(), "without the limit it runs");
}

/// Bash follows each of these to a `grep` of the project or of the home folder.
#[test_case("~/tools", true; "from_the_home_folder")]
#[test_case("tools", true; "from_the_folder_it_is_in")]
#[test_case("", true; "in_the_folder_it_is_in")]
#[test_case(".", true; "in_that_folder_by_its_name")]
#[test_case("tools", false; "nowhere_else")]
fn a_command_that_only_reads_is_a_program_of_the_machine(folder: &str, before_others: bool) {
    let mut project = Project::new();
    let tools = [project.home.path(), &project.root].map(|folder| folder.join("tools"));
    for folder in tools.iter().chain([&project.root]) {
        fs::create_dir_all(folder).expect("a folder");
        project.script(&folder.join("grep"));
    }
    let mut path = folder.to_owned();
    if before_others {
        path = format!("{path}:{}", env::var(PATH).expect("the machine's"));
    }
    project.ctx.config.shell_env.set.insert(PATH.into(), path);
    let search = format!("{LOG} | grep {WORD}");

    let limited = project.shell(&search, true).output;
    let found = limited.is_ok_and(|output| output.as_text().contains(WORD));
    assert_eq!(found, before_others);
    assert!(!project.trace().exists());

    project.shell(&search, false);
    assert!(project.trace().exists(), "without the limit it runs");
}

/// The home folder of the command counts, not that of this process.
#[test]
fn jq_does_not_run_behind_a_file_of_the_home_folder() {
    let project = Project::new();
    let refused = || project.shell("jq . note.md", true).failure == Some(ToolFailure::Denied);
    assert!(!refused());
    fs::write(project.home.path().join(".jq"), "").expect("a file");
    assert!(refused());
}

#[test_case(STATUS; "status")]
#[test_case(DIFF; "diff")]
#[test_case(LOG; "log")]
fn git_runs_with_the_everyday_settings_of_a_repository(command: &str) {
    let mut project = Project::new();
    a_submodule(&mut project);
    project.configure(&[
        ("branch.main.merge", "refs/heads/main"),
        ("branch.main.remote", "origin"),
        ("core.autocrlf", "input"),
        ("core.ignoreCase", "false"),
        ("diff.own.binary", "true"),
        ("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"),
        ("remote.origin.url", "https://example.com/project.git"),
        ("user.name", "Ada"),
    ]);
    project.prints(command, true);
}

/// Only with the setting of the user does git take other ends for the same line.
#[test]
fn a_command_that_only_reads_still_learns_how_lines_end() {
    let project = Project::new();
    project.commit_a_note(&project.root, "one\ntwo\n");
    fs::write(project.root.join(NOTE), "one\r\ntwo\r\n").expect("other ends");
    let shows_a_change = || project.prints(DIFF, true).contains("two");
    assert!(shows_a_change());
    project.set(USER_SETTINGS, "core.autocrlf", "true");
    assert!(!shows_a_change());
}

#[test]
fn git_does_not_complain_about_a_signature_it_may_not_verify() {
    let mut project = Project::new();
    a_signature(&mut project, PGP);
    project.configure(&[("log.showSignature", "true")]);

    let [history, word] =
        ["git log --format=%s", "echo lighthouse"].map(|command| project.prints(command, true));
    assert_eq!(history, word);
}

#[test_case(STATUS; "status")]
#[test_case(DIFF; "diff")]
fn a_command_that_only_reads_keeps_the_index(command: &str) {
    let project = Project::new();
    project.age_the_note();
    let index = project.root.join(".git/index");
    let kept = [true, false].map(|limited| {
        let before = fs::read(&index).expect("the index");
        project.prints(command, limited);
        fs::read(&index).expect("the index") == before
    });
    assert_eq!(kept, [true, false]);
}

/// Whether a submodule is open to the agent was never checked, so git tells only that it moved.
#[test_case("submodule.recurse", "true", "git grep lighthouse", "folder/note.md"; "what_is_in_it")]
#[test_case("diff.submodule", "log", DIFF, NEWS; "its_commits_in_a_diff")]
#[test_case("status.submoduleSummary", "true", "git status", NEWS; "its_commits_in_a_status")]
#[test_case("diff.ignoreSubmodules", "none", "git status", "modified content"; "what_changed_in_it")]
fn a_command_that_only_reads_stays_out_of_submodules(
    setting: &str,
    value: &str,
    command: &str,
    told: &str,
) {
    let mut project = Project::new();
    a_submodule(&mut project);
    project.configure(&[(setting, value)]);

    let tells = [true, false].map(|limited| project.prints(command, limited).contains(told));
    assert_eq!(tells, [false, true]);
    assert!(project.prints(STATUS, true).contains("M folder"));
}
