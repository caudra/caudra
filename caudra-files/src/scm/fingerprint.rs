//! Cross-machine evidence about a project root, not a project identifier.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use gix::bstr::ByteSlice;
use gix::remote::Direction;
use gix::sec::Trust;
use gix::{Repository, Url};
#[cfg(unix)]
use rustix::process::geteuid;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use toml::Table;
use tracing::debug;

use super::engine::Engine;
use super::remote::WebRemote;
use crate::fs::confined::Root;

const DOT_GIT: &str = ".git";
const HEAD: &str = "HEAD";
const GITHUB: &str = "github.com";
const CARGO: &str = "Cargo.toml";
const NODE: &str = "package.json";
const PYTHON: &str = "pyproject.toml";
const GO: &str = "go.mod";
const NAME: &str = "name";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FingerprintKind {
    Git,
    Folder,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    pub kind: FingerprintKind,
    /// Fetch URL keys after rewriting, without credentials or machine-local paths.
    pub remotes: BTreeSet<String>,
    /// Key of the tracked branch's remote, else origin, else the only remote.
    pub preferred_remote: Option<String>,
    /// Parentless commits reachable from HEAD. `None` is unknown, not different.
    pub roots: Option<BTreeSet<String>>,
    /// Git directory ownership trust, or effective-user ownership of a plain folder.
    /// Plain folders on Windows are treated as trusted.
    pub trusted: bool,
    pub name: String,
    pub packages: BTreeSet<String>,
}

/// A credential-free, transport-independent key for a hosted repository.
pub fn remote_key(url: &Url) -> Option<String> {
    let remote = WebRemote::from_url(url)?;
    let mut key = format!("{}/{}", remote.authority(), remote.path());
    if remote.host() == GITHUB {
        key.make_ascii_lowercase();
    }
    Some(key)
}

/// Collects evidence from `root` itself, never a repository above it.
#[expect(
    clippy::disallowed_methods,
    reason = "metadata-only guarded open; the engine walks objects"
)]
pub fn fingerprint(root: &Path) -> Fingerprint {
    let folder = Root::new(root).ok();
    let mut result = Fingerprint {
        kind: FingerprintKind::Folder,
        remotes: BTreeSet::new(),
        preferred_remote: None,
        roots: None,
        trusted: false,
        name: root
            .file_name()
            .or_else(|| folder.as_ref()?.path().file_name())
            .map_or_else(String::new, |name| name.to_string_lossy().to_lowercase()),
        packages: folder.as_ref().map(packages).unwrap_or_default(),
    };
    match fs::symlink_metadata(root.join(DOT_GIT)) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            result.trusted = folder.is_some() && folder_owned(root);
        }
        Err(error) => debug!(%error, "cannot inspect project git directory"),
        Ok(_) => {
            result.kind = FingerprintKind::Git;
            if let Some(folder) = folder
                && let Ok(repo) = workcell_git::open(folder.path())
            {
                result.trusted =
                    matches!(Trust::from_path_ownership(repo.git_dir()), Ok(Trust::Full));
                (result.remotes, result.preferred_remote) = remote_keys(&repo);
                result.roots = Engine::current()
                    .roots(&repo)
                    .inspect_err(|error| debug!(%error, "cannot read project roots"))
                    .ok()
                    .flatten();
            }
        }
    }
    result
}

#[cfg(unix)]
fn folder_owned(root: &Path) -> bool {
    fs::metadata(root).is_ok_and(|metadata| metadata.uid() == geteuid().as_raw())
}

#[cfg(not(unix))]
fn folder_owned(_: &Path) -> bool {
    cfg!(windows)
}

fn remote_keys(repo: &Repository) -> (BTreeSet<String>, Option<String>) {
    let preferred = repo
        .find_reference(HEAD)
        .ok()
        .and_then(|head| {
            let target = head.target();
            let branch = target.try_name()?;
            repo.branch_remote_name(branch.shorten(), Direction::Fetch)
                .map(|name| name.as_bstr().to_owned())
        })
        .or_else(|| repo.remote_default_name(Direction::Fetch));
    let mut keys = BTreeSet::new();
    let mut preferred_key = None;
    for name in repo.remote_names() {
        if let Some(key) = repo
            .find_remote(name.as_bstr())
            .ok()
            .and_then(|remote| remote.url(Direction::Fetch).and_then(remote_key))
        {
            if preferred.as_ref() == Some(&name) {
                preferred_key = Some(key.clone());
            }
            keys.insert(key);
        }
    }
    (keys, preferred_key)
}

fn packages(root: &Root) -> BTreeSet<String> {
    [CARGO, NODE, PYTHON, GO]
        .into_iter()
        .filter_map(|file| {
            let bytes = root
                .read(file)
                .inspect_err(|error| debug!(file, %error, "cannot read project manifest"))
                .ok()?;
            let name = str::from_utf8(&bytes)
                .ok()
                .and_then(|text| package_name(file, text));
            if name.is_none() {
                debug!(file, "project manifest has no readable package name");
            }
            name.filter(|name| !name.trim().is_empty())
                .map(|name| name.to_lowercase())
        })
        .collect()
}

fn package_name(file: &str, text: &str) -> Option<String> {
    match file {
        NODE => serde_json::from_str::<Json>(text)
            .ok()?
            .get(NAME)?
            .as_str()
            .map(str::to_owned),
        CARGO | PYTHON => {
            let table = text.parse::<Table>().ok()?;
            let package = if file == CARGO {
                table.get("package")?.get(NAME)
            } else {
                table
                    .get("project")
                    .and_then(|project| project.get(NAME))
                    .or_else(|| table.get("tool")?.get("poetry")?.get(NAME))
            }?;
            package.as_str().map(str::to_owned)
        }
        GO => text.lines().find_map(|line| {
            let mut fields = line.split("//").next()?.split_whitespace();
            if fields.next()? != "module" {
                return None;
            }
            let path = fields.next()?;
            let path = path
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| path.strip_prefix('`').and_then(|s| s.strip_suffix('`')))
                .unwrap_or(path);
            (fields.next().is_none() && !path.contains(['"', '`'])).then(|| path.to_owned())
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use gix::url;
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{CARGO, DOT_GIT, FingerprintKind, GO, HEAD, NODE, PYTHON, fingerprint, remote_key};

    const GITHUB_KEY: &str = "github.com/owner/repo";
    const OTHER_KEY: &str = "example.org/Mixed/Repo";
    const UPSTREAM: &str = "upstream";
    const ORIGIN: &str = "origin";
    const MAIN: &str = "main";
    const OTHER: &str = "other";
    const LINKED: &str = "linked";
    const REMOTE: &str = "remote";
    const ADD: &str = "add";
    const CONFIG: &str = "config";
    const GITHUB_URL: &str = "https://github.com/Owner/Repo.git";
    const OTHER_URL: &str = "https://example.org/Mixed/Repo";
    const GIT_FAILED: &str = "git fixture command failed";
    const MIXED: &str = "MyProject";
    const RUST_PACKAGE: &str = "[package]\nname = 'One'\n";
    const JS_PACKAGE: &str = r#"{"name":"@Scope/Two"}"#;
    const PY_PACKAGE: &str = "[project]\nname = 'Three'\n[tool.poetry]\nname = 'Ignored'\n";
    const GO_PACKAGE: &str =
        "// module ignored\nmodule example.org/Owner/Four // project\n\ngo 1.24\n";

    fn git(root: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Fingerprint",
                "-c",
                "user.email=test@example.org",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", root.join("no-global-config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{GIT_FAILED}: {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn repo() -> TempDir {
        let dir = tempdir().unwrap();
        git(dir.path(), &["init", "-b", MAIN]);
        dir
    }

    fn commit(root: &Path, message: &str) -> String {
        git(root, &["commit", "--allow-empty", "-m", message]);
        git(root, &["rev-parse", HEAD])
    }

    #[test_case("git@GitHub.com:Owner/Repo.git", Some(GITHUB_KEY); "scp")]
    #[test_case("ssh://git@github.com:2222/owner/repo.git", Some(GITHUB_KEY); "ssh")]
    #[test_case("git://github.com/Owner/Repo.git/", Some(GITHUB_KEY); "git_protocol")]
    #[test_case(GITHUB_URL, Some(GITHUB_KEY); "https")]
    #[test_case("https://user:secret@github.com/Owner/Repo.git/?token=secret", Some(GITHUB_KEY); "credentials_and_query")]
    #[test_case(OTHER_URL, Some(OTHER_KEY); "case_sensitive_host")]
    #[test_case("https://example.org:8443/Mixed/Repo.git/", Some("example.org:8443/Mixed/Repo"); "https_port")]
    #[test_case("/srv/git/repo.git", None; "local_path")]
    #[test_case("file:///srv/git/repo.git", None; "file_url")]
    fn normalizes_remote(raw: &str, expected: Option<&str>) {
        assert_eq!(remote_key(&url::parse(raw).unwrap()).as_deref(), expected);
    }

    #[test_case(repo(); "tracking_priority")]
    fn rewritten_fetch_urls_and_preferred_remote(dir: TempDir) {
        let root = dir.path();
        git(root, &[CONFIG, "url.https://github.com/.insteadOf", "gh:"]);
        git(root, &[REMOTE, ADD, UPSTREAM, "gh:Owner/Repo"]);
        let only = fingerprint(root);
        assert_eq!(only.remotes, BTreeSet::from([GITHUB_KEY.to_owned()]));
        assert_eq!(only.preferred_remote.as_deref(), Some(GITHUB_KEY));

        git(root, &[REMOTE, ADD, ORIGIN, OTHER_URL]);
        let origin = fingerprint(root);
        assert_eq!(
            origin.remotes,
            BTreeSet::from([GITHUB_KEY.to_owned(), OTHER_KEY.to_owned()])
        );
        assert_eq!(origin.preferred_remote.as_deref(), Some(OTHER_KEY));

        git(root, &[CONFIG, "branch.main.remote", UPSTREAM]);
        git(root, &[CONFIG, "branch.main.merge", "refs/heads/main"]);
        assert_eq!(
            fingerprint(root).preferred_remote.as_deref(),
            Some(GITHUB_KEY)
        );
    }

    #[test_case(repo(); "unrelated_histories")]
    fn roots_only_from_history_reachable_from_head(dir: TempDir) {
        let root = dir.path();
        let empty = fingerprint(root);
        assert_eq!(empty.kind, FingerprintKind::Git);
        assert!(empty.trusted);
        assert_eq!(empty.roots, None);

        let first = commit(root, MAIN);
        git(root, &["checkout", "--orphan", OTHER]);
        let second = commit(root, OTHER);
        git(root, &["checkout", MAIN]);
        assert_eq!(
            fingerprint(root).roots,
            Some(BTreeSet::from([first.clone()]))
        );
        git(
            root,
            &["merge", "--allow-unrelated-histories", "--no-edit", OTHER],
        );
        assert_eq!(
            fingerprint(root).roots,
            Some(BTreeSet::from([first, second]))
        );
    }

    #[test_case(repo(); "depth_one")]
    fn shallow_clone_has_unknown_roots(dir: TempDir) {
        commit(dir.path(), MAIN);
        commit(dir.path(), OTHER);
        let target = tempdir().unwrap();
        let url = format!("file://{}", dir.path().display());
        git(target.path(), &["clone", "--depth", "1", &url, LINKED]);
        let clone = fingerprint(&target.path().join(LINKED));
        assert_eq!(clone.kind, FingerprintKind::Git);
        assert_eq!(clone.roots, None);
    }

    #[test_case(repo(); "git_file")]
    fn linked_worktree_shares_roots_and_remotes(dir: TempDir) {
        commit(dir.path(), MAIN);
        git(dir.path(), &[REMOTE, ADD, ORIGIN, GITHUB_URL]);
        git(dir.path(), &["worktree", ADD, "-b", OTHER, LINKED]);
        let main = fingerprint(dir.path());
        let linked = fingerprint(&dir.path().join(LINKED));
        assert_eq!(linked.kind, FingerprintKind::Git);
        assert!(linked.trusted);
        assert!(main.roots.is_some());
        assert_eq!(linked.roots, main.roots);
        assert_eq!(linked.remotes, main.remotes);
        assert_eq!(linked.preferred_remote.as_deref(), Some(GITHUB_KEY));
    }

    #[test_case(repo(); "inside_repository")]
    fn nested_plain_folder_reports_own_manifests(outer: TempDir) {
        let dir = outer.path().join(MIXED);
        fs::create_dir(&dir).unwrap();
        for (name, contents) in [
            (CARGO, RUST_PACKAGE),
            (NODE, JS_PACKAGE),
            (PYTHON, PY_PACKAGE),
            (GO, GO_PACKAGE),
        ] {
            fs::write(dir.join(name), contents).unwrap();
        }
        let folder = fingerprint(&dir);
        assert_eq!(folder.kind, FingerprintKind::Folder);
        assert!(folder.trusted);
        assert_eq!(folder.name, MIXED.to_lowercase());
        assert_eq!(
            folder.packages,
            ["one", "@scope/two", "three", "example.org/owner/four"]
                .map(str::to_owned)
                .into()
        );
        assert!(folder.remotes.is_empty());
        assert_eq!(folder.preferred_remote, None);
        assert_eq!(folder.roots, None);
    }

    #[test_case(CARGO, "[package]\nname='Misleading'\nbroken", None; "invalid_toml")]
    #[test_case(CARGO, "[workspace.package]\nversion='1.0'", None; "workspace_defaults")]
    #[test_case(NODE, "{broken", None; "invalid_json")]
    #[test_case(PYTHON, "[project]\nversion='1'\n[tool.poetry]\nname='Poem'", Some("poem"); "poetry_fallback")]
    #[test_case(GO, "module `github.com/Owner/Quoted`", Some("github.com/owner/quoted"); "quoted_module")]
    fn manifest_names(file: &str, contents: &str, expected: Option<&str>) {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join(file), contents).unwrap();
        assert_eq!(
            fingerprint(dir.path()).packages,
            expected.into_iter().map(str::to_owned).collect()
        );
    }

    #[test_case(tempdir().unwrap(); "invalid_git_file")]
    fn unreadable_git_marker_does_not_grant_folder_trust(dir: TempDir) {
        fs::write(dir.path().join(DOT_GIT), "bad gitdir pointer").unwrap();
        let result = fingerprint(dir.path());
        assert_eq!(result.kind, FingerprintKind::Git);
        assert!(!result.trusted);
        assert_eq!(result.roots, None);
    }
}
