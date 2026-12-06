//! Which checkout of which repository a directory is, read from the files git
//! keeps. Nothing here runs git.
//!
//! A linked worktree counts as one only when git's records agree from both
//! ends: its `.git` file names an admin directory inside a repository, and
//! that admin directory names the checkout back. A directory can write what it
//! likes into its own `.git` file but not into another repository's admin
//! directories, so a crafted checkout cannot claim a repository, and with it
//! that repository's state and trust. A submodule's checkout is held to the
//! same rule: its git directory's `core.worktree` has to name it back.

use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, DirEntry, OpenOptions};
use std::io::Read;
use std::iter;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::paths::normalize_path;
use crate::projects::GIT_MARKER;

const GITDIR_PREFIX: &str = "gitdir: ";
const BRANCH_REF_PREFIX: &str = "ref: refs/heads/";
const HEAD_FILE: &str = "HEAD";
const COMMONDIR_FILE: &str = "commondir";
const GITDIR_FILE: &str = "gitdir";
const WORKTREES_DIR: &str = "worktrees";
const LOCKED_FILE: &str = "locked";
const CONFIG_FILE: &str = "config";
/// The entries of [`record_dirs`] whose change can change a listing of the
/// checkouts: the `worktrees` directory, the branch a checkout has, where a
/// linked worktree lives and whose it is, the lock `git worktree add` drops
/// once it is done, and the remotes.
const RECORD_FILES: [&str; 6] = [
    WORKTREES_DIR,
    HEAD_FILE,
    GITDIR_FILE,
    COMMONDIR_FILE,
    LOCKED_FILE,
    CONFIG_FILE,
];
const CORE_SECTION: &str = "core";
const WORKTREE_KEY: &str = "worktree";
const BARE_KEY: &str = "bare";
const SECTION_START: char = '[';
const SECTION_END: char = ']';
const KEY_SEPARATOR: char = '=';
const QUOTE: char = '"';
/// What git reads as true in a boolean config value.
const TRUE_VALUES: [&str; 4] = ["true", "yes", "on", "1"];
/// The most of a `.git` file, `HEAD`, `gitdir` or `commondir` read, as the git engine's open
/// reads them.
const MAX_RECORD_BYTES: u64 = 64 * 1024;
/// The most of a repository's `config` read, as the git engine's open reads it.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
/// The most entries of a repository's `worktrees` directory one listing of
/// its checkouts looks at: git keeps one there for each linked worktree.
const MAX_WORKTREE_ENTRIES: usize = 256;
/// The most bytes of git's records one listing of a repository's checkouts
/// reads before it stops at the next linked worktree. That last one may read
/// past it, each of its records capped on its own.
const MAX_LISTING_BYTES: u64 = 8 * 1024 * 1024;

/// A repository's identity: the canonical git common directory every checkout
/// of it shares.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RepositoryKey(PathBuf);

impl RepositoryKey {
    pub fn as_path(&self) -> &Path {
        &self.0
    }

    /// A key a record kept, which may name a repository that is gone.
    pub(crate) fn recorded(common: PathBuf) -> Self {
        Self(common)
    }

    /// The main checkout's root, or the repository itself when it is bare.
    /// A common directory named `.git` is its main checkout's, so this holds
    /// after the repository is gone too.
    pub(crate) fn main_root(&self) -> PathBuf {
        let common = self.as_path();
        if common.file_name() == Some(OsStr::new(GIT_MARKER))
            && let Some(root) = common.parent()
        {
            return root.to_path_buf();
        }
        main_checkout(common, &mut 0).unwrap_or_else(|| common.to_path_buf())
    }
}

impl fmt::Display for RepositoryKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.display().fmt(formatter)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    /// The canonical top level of this checkout.
    pub root: PathBuf,
    pub repository: RepositoryKey,
    /// The main checkout's root, or the repository itself when it is bare.
    pub main_root: PathBuf,
    /// The admin directory name of a verified linked worktree.
    pub linked: Option<String>,
    pub branch: Option<String>,
}

impl Checkout {
    pub fn is_linked(&self) -> bool {
        self.linked.is_some()
    }

    pub fn is_bare(&self) -> bool {
        self.main_root == self.repository.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutMember {
    pub root: PathBuf,
    pub branch: Option<String>,
    /// `None` for the main checkout.
    pub admin: Option<String>,
    /// Git still records the checkout, but it is gone from disk.
    pub prunable: bool,
}

impl CheckoutMember {
    /// The checkout's own git directory in `repository`: the common one for
    /// the main checkout, else its admin directory.
    pub fn git_dir(&self, repository: &RepositoryKey) -> PathBuf {
        let common = repository.as_path();
        match &self.admin {
            Some(name) => common.join(WORKTREES_DIR).join(name),
            None => common.to_path_buf(),
        }
    }

    /// When git added this linked worktree: when it wrote the admin
    /// directory's `commondir`, which nothing but `git worktree add` writes.
    /// `None` for the main checkout.
    pub fn added(&self, repository: &RepositoryKey) -> Option<SystemTime> {
        self.admin.as_ref()?;
        fs::metadata(self.git_dir(repository).join(COMMONDIR_FILE))
            .and_then(|metadata| metadata.modified())
            .ok()
    }
}

/// Where a project's trust grant was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustSource {
    Exact,
    /// Granted to the same place in another checkout of the repository.
    Inherited(PathBuf),
}

impl TrustSource {
    /// Asks `granted` about `project`, then about its counterpart in each
    /// sibling checkout, stopping at the first grant.
    pub(crate) fn find<E>(
        project: &Path,
        mut granted: impl FnMut(&Path) -> Result<bool, E>,
    ) -> Result<Option<Self>, E> {
        if granted(project)? {
            return Ok(Some(Self::Exact));
        }
        for sibling in sibling_projects(project) {
            if granted(&sibling)? {
                return Ok(Some(Self::Inherited(sibling)));
            }
        }
        Ok(None)
    }
}

/// The checkout `cwd` is in, found at the nearest `.git` above it, or `None`
/// outside any. A `.git` file that verifies as neither a linked worktree nor
/// a submodule makes a checkout of its own.
pub fn discover(cwd: &Path) -> Option<Checkout> {
    checkout_at(cwd, &mut 0)
}

/// [`discover`], adding what it read to `spent`.
fn checkout_at(cwd: &Path, spent: &mut u64) -> Option<Checkout> {
    let cwd = cwd.canonicalize().ok()?;
    let root = cwd.ancestors().find(|dir| dir.join(GIT_MARKER).exists())?;
    let marker = root.join(GIT_MARKER).canonicalize().ok()?;
    Some(
        linked(root, &marker, spent)
            .or_else(|| submodule(root, &marker, spent))
            .unwrap_or_else(|| Checkout {
                root: root.to_path_buf(),
                main_root: root.to_path_buf(),
                branch: branch(&marker, spent),
                repository: RepositoryKey(marker),
                linked: None,
            }),
    )
}

/// The bare repository at `path`: a git directory with no checkout of its
/// own, whose checkouts are all linked worktrees.
pub fn bare_repository(path: &Path) -> Option<RepositoryKey> {
    let path = path.canonicalize().ok()?;
    let bare = core_value(&path, BARE_KEY, &mut 0).is_some_and(|value| {
        TRUE_VALUES
            .iter()
            .any(|truth| value.eq_ignore_ascii_case(truth))
    });
    (bare && path.join(HEAD_FILE).is_file()).then_some(RepositoryKey(path))
}

/// Every checkout git records for `repository`: the main checkout first
/// unless the repository is bare, then each linked worktree whose records
/// agree from both ends. One deleted without telling git is reported as
/// prunable, at the root git recorded for it. Past [`MAX_WORKTREE_ENTRIES`]
/// entries of the `worktrees` directory, or once what it read passes
/// [`MAX_LISTING_BYTES`], it lists only the linked worktrees read so far.
pub fn members(repository: &RepositoryKey) -> Vec<CheckoutMember> {
    let common = repository.as_path();
    let mut spent = 0;
    let main = main_checkout(common, &mut spent).map(|root| CheckoutMember {
        root,
        branch: branch(common, &mut spent),
        admin: None,
        prunable: false,
    });
    let mut linked = Vec::new();
    for (seen, entry) in admin_entries(common).enumerate() {
        if seen == MAX_WORKTREE_ENTRIES || spent > MAX_LISTING_BYTES {
            warn!(
                %repository,
                listed = linked.len(),
                read_bytes = spent,
                "listing only the linked worktrees that fit the listing's budget"
            );
            break;
        }
        linked.extend(linked_member(repository, &entry.path(), &mut spent));
    }
    linked.sort_by(|left, right| left.root.cmp(&right.root));
    main.into_iter().chain(linked).collect()
}

/// The directories holding what [`members`] reads: the common directory,
/// its `worktrees` directory, and the admin directory of each linked worktree
/// among the [`MAX_WORKTREE_ENTRIES`] entries [`members`] looks at. A watch
/// has to cover each on its own, since git writes what changes a listing
/// directly in them.
pub fn record_dirs(repository: &RepositoryKey) -> Vec<PathBuf> {
    let common = repository.as_path();
    let worktrees = common.join(WORKTREES_DIR);
    let admins: Vec<PathBuf> = admin_entries(common)
        .take(MAX_WORKTREE_ENTRIES)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    [common.to_path_buf(), worktrees]
        .into_iter()
        .chain(admins)
        .collect()
}

/// The entries of the `worktrees` directory of the git directory `common`.
fn admin_entries(common: &Path) -> impl Iterator<Item = DirEntry> {
    fs::read_dir(common.join(WORKTREES_DIR))
        .into_iter()
        .flatten()
        .flatten()
}

/// Whether a change to `path`, an entry of one of the [`record_dirs`], can
/// change what [`members`] reads. Everything else there, the index a
/// `git status` rewrites first among them, cannot.
pub fn records_change(path: &Path) -> bool {
    path.parent().and_then(Path::file_name) == Some(OsStr::new(WORKTREES_DIR))
        || path
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| RECORD_FILES.contains(&name))
}

/// Roots of the other verified checkouts of the repository `project` is in.
pub fn sibling_roots(project: &Path) -> Vec<PathBuf> {
    discover(project).map_or_else(Vec::new, |checkout| other_roots(&checkout))
}

/// `project` followed by its counterpart in each sibling checkout.
pub(crate) fn with_siblings(project: &Path) -> Vec<PathBuf> {
    iter::once(project.to_path_buf())
        .chain(sibling_projects(project))
        .collect()
}

/// `project`'s counterpart in each sibling checkout: the same path relative
/// to that checkout's root, where it exists and stays inside it.
fn sibling_projects(project: &Path) -> Vec<PathBuf> {
    let Ok(project) = project.canonicalize() else {
        return Vec::new();
    };
    let Some(checkout) = discover(&project) else {
        return Vec::new();
    };
    let Ok(relative) = project.strip_prefix(&checkout.root) else {
        return Vec::new();
    };
    other_roots(&checkout)
        .into_iter()
        .filter_map(|root| {
            root.join(relative)
                .canonicalize()
                .ok()
                .filter(|path| path.starts_with(&root))
        })
        .collect()
}

fn other_roots(checkout: &Checkout) -> Vec<PathBuf> {
    members(&checkout.repository)
        .into_iter()
        .filter(|member| !member.prunable && member.root != checkout.root)
        .map(|member| member.root)
        .collect()
}

/// The linked worktree at `root`, when git's records agree from both ends.
fn linked(root: &Path, marker: &Path, spent: &mut u64) -> Option<Checkout> {
    let admin = recorded_path(marker, GITDIR_PREFIX, spent)?;
    let common = admin
        .parent()
        .filter(|worktrees| worktrees.file_name() == Some(OsStr::new(WORKTREES_DIR)))?
        .parent()?;
    if recorded_path(&admin.join(COMMONDIR_FILE), "", spent)? != common
        || recorded_path(&admin.join(GITDIR_FILE), "", spent)? != marker
    {
        return None;
    }
    Some(Checkout {
        root: root.to_path_buf(),
        main_root: main_checkout(common, spent).unwrap_or_else(|| common.to_path_buf()),
        repository: RepositoryKey(common.to_path_buf()),
        linked: Some(admin.file_name()?.to_string_lossy().into_owned()),
        branch: branch(&admin, spent),
    })
}

/// The submodule checkout at `root`, when the git directory its `.git` file
/// names has a `core.worktree` naming `root` back.
fn submodule(root: &Path, marker: &Path, spent: &mut u64) -> Option<Checkout> {
    let git_dir = recorded_path(marker, GITDIR_PREFIX, spent)?;
    (main_checkout(&git_dir, spent)? == root).then(|| Checkout {
        root: root.to_path_buf(),
        main_root: root.to_path_buf(),
        branch: branch(&git_dir, spent),
        repository: RepositoryKey(git_dir),
        linked: None,
    })
}

fn linked_member(
    repository: &RepositoryKey,
    admin: &Path,
    spent: &mut u64,
) -> Option<CheckoutMember> {
    let name = admin.file_name()?.to_string_lossy().into_owned();
    let recorded = record(&admin.join(GITDIR_FILE), MAX_RECORD_BYTES, spent)?;
    let marker = admin.join(recorded.trim_end());
    let root = marker.parent()?;
    if !marker.exists() {
        return Some(CheckoutMember {
            root: normalize_path(root),
            branch: branch(admin, spent),
            admin: Some(name),
            prunable: true,
        });
    }
    checkout_at(root, spent)
        .filter(|checkout| {
            checkout.repository == *repository && checkout.linked.as_ref() == Some(&name)
        })
        .map(|checkout| CheckoutMember {
            root: checkout.root,
            branch: checkout.branch,
            admin: checkout.linked,
            prunable: false,
        })
}

/// A path git recorded in `file`, resolved as git resolves it: relative to
/// the directory holding the file.
fn recorded_path(file: &Path, prefix: &str, spent: &mut u64) -> Option<PathBuf> {
    let content = record(file, MAX_RECORD_BYTES, spent)?;
    let recorded =
        Some(content.strip_prefix(prefix)?.trim_end()).filter(|recorded| !recorded.is_empty())?;
    file.parent()?.join(recorded).canonicalize().ok()
}

/// The main checkout of the repository whose git directory is `common`: the
/// directory holding it when it is a checkout's `.git`, else the directory
/// its `core.worktree` names, as a submodule's does, when that directory's
/// `.git` file names `common` back. `None` for a bare repository.
fn main_checkout(common: &Path, spent: &mut u64) -> Option<PathBuf> {
    if common.file_name() == Some(OsStr::new(GIT_MARKER)) {
        return common
            .parent()
            .filter(|_| common.is_dir())
            .map(Path::to_path_buf);
    }
    let worktree = common
        .join(core_value(common, WORKTREE_KEY, spent)?)
        .canonicalize()
        .ok()?;
    (recorded_path(&worktree.join(GIT_MARKER), GITDIR_PREFIX, spent)? == common).then_some(worktree)
}

/// The last value `key` has in the `[core]` section of the config in
/// `git_dir`, read the way git writes it: one key per line, unquoted or in
/// plain double quotes.
fn core_value(git_dir: &Path, key: &str, spent: &mut u64) -> Option<String> {
    let config = record(&git_dir.join(CONFIG_FILE), MAX_CONFIG_BYTES, spent)?;
    let mut in_core = false;
    let mut value = None;
    for line in config.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix(SECTION_START) {
            in_core = header
                .split(SECTION_END)
                .next()
                .is_some_and(|section| section.trim().eq_ignore_ascii_case(CORE_SECTION));
        } else if in_core
            && let Some((name, rest)) = line.split_once(KEY_SEPARATOR)
            && name.trim().eq_ignore_ascii_case(key)
        {
            value = Some(rest.trim().trim_matches(QUOTE).to_owned());
        }
    }
    value
}

/// `None` when `HEAD` is detached or unreadable.
fn branch(git_dir: &Path, spent: &mut u64) -> Option<String> {
    let head = record(&git_dir.join(HEAD_FILE), MAX_RECORD_BYTES, spent)?;
    head.strip_prefix(BRANCH_REF_PREFIX)
        .map(|name| name.trim_end().to_owned())
}

/// The text of the file git keeps at `path`, `None` unless it is a regular file of at most
/// `limit` bytes, adding what it read to `spent`. `O_NONBLOCK` keeps the open of a FIFO from waiting for a writer.
fn record(path: &Path, limit: u64, spent: &mut u64) -> Option<String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text).ok()?;
    *spent += text.len() as u64;
    (text.len() as u64 <= limit).then_some(text)
}

/// Git layouts written by hand, so tests need no git binary.
#[cfg(test)]
pub(crate) mod fixture {
    use std::fs;
    use std::iter;
    use std::path::{Component, Path, PathBuf};

    use tempfile::TempDir;

    use super::{
        BARE_KEY, BRANCH_REF_PREFIX, COMMONDIR_FILE, CONFIG_FILE, GITDIR_FILE, GITDIR_PREFIX,
        HEAD_FILE, WORKTREE_KEY, WORKTREES_DIR,
    };
    use crate::StateDir;
    use crate::projects::GIT_MARKER;

    pub(crate) const MAIN_BRANCH: &str = "main";
    pub(crate) const ADMIN: &str = "login";
    pub(crate) const BRANCH: &str = "feature/login";
    const MAIN_DIR: &str = "repo";
    const SUPER_DIR: &str = "super";
    const SUB_DIR: &str = "sub";
    const MODULES_DIR: &str = "modules/sub";
    const FORGED_DIR: &str = "forged";
    const STATE_DIR: &str = "state";

    /// How a linked worktree's records name each other.
    #[derive(Debug, Clone, Copy)]
    pub(crate) enum Links {
        Absolute,
        Relative,
    }

    /// Canonical, because git records canonical paths and a temp root can sit
    /// behind a symlink.
    pub(crate) fn canonical_tempdir() -> (TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        (temp, base)
    }

    /// Makes `root` a main checkout on [`MAIN_BRANCH`], returning its git dir.
    pub(crate) fn main_checkout(root: &Path) -> PathBuf {
        let common = root.join(GIT_MARKER);
        git_dir(&common, MAIN_BRANCH);
        common
    }

    pub(crate) fn git_dir(path: &Path, branch: &str) {
        fs::create_dir_all(path).unwrap();
        fs::write(
            path.join(HEAD_FILE),
            format!("{BRANCH_REF_PREFIX}{branch}\n"),
        )
        .unwrap();
    }

    /// Registers `root` as linked worktree `admin` of `common`, returning the
    /// admin directory.
    pub(crate) fn linked_worktree(
        common: &Path,
        admin: &str,
        root: &Path,
        branch: &str,
        links: Links,
    ) -> PathBuf {
        let admin_dir = common.join(WORKTREES_DIR).join(admin);
        git_dir(&admin_dir, branch);
        fs::create_dir_all(root).unwrap();
        let marker = root.join(GIT_MARKER);
        let (to_common, to_marker, to_admin) = match links {
            Links::Absolute => (common.to_path_buf(), marker.clone(), admin_dir.clone()),
            Links::Relative => (
                relative(&admin_dir, common),
                relative(&admin_dir, &marker),
                relative(root, &admin_dir),
            ),
        };
        fs::write(
            admin_dir.join(COMMONDIR_FILE),
            format!("{}\n", to_common.display()),
        )
        .unwrap();
        fs::write(
            admin_dir.join(GITDIR_FILE),
            format!("{}\n", to_marker.display()),
        )
        .unwrap();
        write_git_file(root, &to_admin);
        admin_dir
    }

    /// A main checkout with linked worktree [`ADMIN`] on [`BRANCH`], returning
    /// both roots.
    pub(crate) fn linked_pair(base: &Path) -> (PathBuf, PathBuf) {
        let main = base.join(MAIN_DIR);
        let worktree = base.join(ADMIN);
        linked_worktree(
            &main_checkout(&main),
            ADMIN,
            &worktree,
            BRANCH,
            Links::Absolute,
        );
        (main, worktree)
    }

    /// A [`linked_pair`] with a state directory beside it, returning the
    /// state directory, the main root, and the worktree root.
    pub(crate) fn linked_pair_with_state() -> (TempDir, StateDir, PathBuf, PathBuf) {
        let (temp, base) = canonical_tempdir();
        let (main, worktree) = linked_pair(&base);
        (
            temp,
            StateDir::from_path(base.join(STATE_DIR)),
            main,
            worktree,
        )
    }

    /// A directory whose `.git` file claims the admin directory of
    /// [`linked_pair`]'s worktree, which does not name it back.
    pub(crate) fn forged_worktree(base: &Path, main: &Path) -> PathBuf {
        let forged = base.join(FORGED_DIR);
        write_git_file(
            &forged,
            &main.join(GIT_MARKER).join(WORKTREES_DIR).join(ADMIN),
        );
        forged
    }

    /// A submodule checkout `super/sub` whose git directory lives in the
    /// superproject's `.git/modules/sub` and names the checkout back in
    /// `core.worktree`, relative to itself as git writes it. Returns the
    /// checkout and its git directory.
    pub(crate) fn submodule(base: &Path) -> (PathBuf, PathBuf) {
        let modules = main_checkout(&base.join(SUPER_DIR)).join(MODULES_DIR);
        git_dir(&modules, MAIN_BRANCH);
        let sub = base.join(SUPER_DIR).join(SUB_DIR);
        fs::write(
            modules.join(CONFIG_FILE),
            format!(
                "[core]\n\tbare = false\n\t{WORKTREE_KEY} = {}\n",
                relative(&modules, &sub).display()
            ),
        )
        .unwrap();
        write_git_file(&sub, &modules);
        (sub, modules)
    }

    /// A bare repository with `core.bare` set, as `git clone --bare` makes.
    pub(crate) fn bare(path: &Path) {
        git_dir(path, MAIN_BRANCH);
        fs::write(
            path.join(CONFIG_FILE),
            format!("[core]\n\t{BARE_KEY} = true\n"),
        )
        .unwrap();
    }

    pub(crate) fn write_git_file(root: &Path, git_dir: &Path) {
        fs::create_dir_all(root).unwrap();
        fs::write(
            root.join(GIT_MARKER),
            format!("{GITDIR_PREFIX}{}\n", git_dir.display()),
        )
        .unwrap();
    }

    fn relative(from: &Path, to: &Path) -> PathBuf {
        let from: Vec<_> = from.components().collect();
        let to: Vec<_> = to.components().collect();
        let shared = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
        iter::repeat_n(Component::ParentDir, from.len() - shared)
            .chain(to[shared..].iter().copied())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::process::Command;
    #[cfg(unix)]
    use std::sync::mpsc;
    #[cfg(unix)]
    use std::thread;
    #[cfg(unix)]
    use std::time::Duration;

    use test_case::test_case;

    use super::fixture::{
        ADMIN, BRANCH, Links, MAIN_BRANCH, bare, canonical_tempdir, forged_worktree, git_dir,
        linked_pair, linked_worktree, main_checkout, submodule, write_git_file,
    };
    use super::*;

    const BARE_DIR: &str = "app.git";
    const CHECKOUT_DIR: &str = "repo";
    const CLAIMING_DIR: &str = "claiming";
    const NOT_BARE_CONFIG: &str = "[core]\n\tbare = false\n";
    const ELSEWHERE_DIR: &str = "elsewhere.git";
    const BARE_ELSEWHERE_CONFIG: &str = "[remote \"origin\"]\n\tbare = true\n";
    const OTHER_ADMIN: &str = "gone";
    const OTHER_BRANCH: &str = "feature/gone";
    const NESTED: &str = "crates/app";
    const NOT_LINKED: &str = "an unverifiable .git file must not join a repository";
    #[cfg(unix)]
    const MKFIFO: &str = "mkfifo";
    /// How long reading a checkout's records may take: far longer than reading them does.
    #[cfg(unix)]
    const ANSWERS_WITHIN: Duration = Duration::from_secs(5);
    #[cfg(unix)]
    const WAITED_ON_A_FIFO: &str = "reading the checkout's records waited on a FIFO";
    const OVERSIZED: &str = "a record past its limit must be refused";

    /// A linked pair's file git keeps, by the main checkout and the worktree.
    #[cfg(unix)]
    type RecordOf = fn(&Path, &Path) -> PathBuf;

    #[cfg(unix)]
    fn admin(main: &Path) -> PathBuf {
        main.join(GIT_MARKER).join(WORKTREES_DIR).join(ADMIN)
    }

    /// Each file git keeps for a checkout, made a FIFO no one writes, is passed over at once,
    /// so a listing of every project never waits on one.
    #[cfg(unix)]
    #[test_case(|_, worktree| worktree.join(GIT_MARKER) ; "git_file")]
    #[test_case(|main, _| admin(main).join(GITDIR_FILE) ; "gitdir")]
    #[test_case(|main, _| admin(main).join(COMMONDIR_FILE) ; "commondir")]
    #[test_case(|main, _| admin(main).join(HEAD_FILE) ; "worktree_head")]
    #[test_case(|main, _| main.join(GIT_MARKER).join(HEAD_FILE) ; "head")]
    #[test_case(|main, _| main.join(GIT_MARKER).join(CONFIG_FILE) ; "config")]
    fn a_record_that_is_a_fifo_is_passed_over_at_once(record: RecordOf) {
        let (_temp, base) = canonical_tempdir();
        let (main, worktree) = linked_pair(&base);
        let fifo = record(&main, &worktree);
        fs::remove_file(&fifo).ok();
        let made = Command::new(MKFIFO).arg(&fifo).status().unwrap();
        assert!(made.success(), "{made}");
        let repository = RepositoryKey(main.join(GIT_MARKER));
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let read = (
                discover(&worktree),
                members(&repository),
                bare_repository(repository.as_path()),
            );
            sender.send(read).ok();
        });
        assert!(
            receiver.recv_timeout(ANSWERS_WITHIN).is_ok(),
            "{WAITED_ON_A_FIFO}"
        );
    }

    #[test]
    fn a_head_past_its_limit_names_no_branch() {
        let (_temp, base) = canonical_tempdir();
        let common = main_checkout(&base.join(CHECKOUT_DIR));
        let branch_name = "b".repeat(MAX_RECORD_BYTES as usize);
        git_dir(&common, &branch_name);

        assert_eq!(branch(&common, &mut 0), None, "{OVERSIZED}");
    }

    #[test]
    fn a_config_past_its_limit_is_not_read() {
        let (_temp, base) = canonical_tempdir();
        let common = base.join(BARE_DIR);
        bare(&common);
        let padding = " ".repeat(MAX_CONFIG_BYTES as usize);
        fs::write(
            common.join(CONFIG_FILE),
            format!("[core]\n\t{BARE_KEY} = true\n{padding}"),
        )
        .unwrap();

        assert_eq!(bare_repository(&common), None, "{OVERSIZED}");
    }

    #[test]
    fn a_git_directory_is_a_main_checkout_from_any_subdirectory() {
        let (_temp, base) = canonical_tempdir();
        let root = base.join("repo");
        let common = main_checkout(&root);
        let nested = root.join(NESTED);
        fs::create_dir_all(&nested).unwrap();

        assert_eq!(
            discover(&nested),
            Some(Checkout {
                root: root.clone(),
                repository: RepositoryKey(common),
                main_root: root,
                linked: None,
                branch: Some(MAIN_BRANCH.into()),
            })
        );
    }

    #[test]
    fn outside_any_checkout_there_is_none() {
        let (_temp, base) = canonical_tempdir();

        assert_eq!(discover(&base), None);
    }

    #[test_case(Links::Absolute ; "absolute_links")]
    #[test_case(Links::Relative ; "relative_links")]
    fn a_linked_worktree_verifies_from_both_ends(links: Links) {
        let (_temp, base) = canonical_tempdir();
        let main = base.join("repo");
        let common = main_checkout(&main);
        let root = base.join(ADMIN);
        linked_worktree(&common, ADMIN, &root, BRANCH, links);
        let nested = root.join(NESTED);
        fs::create_dir_all(&nested).unwrap();

        assert_eq!(
            discover(&nested),
            Some(Checkout {
                root,
                repository: RepositoryKey(common),
                main_root: main,
                linked: Some(ADMIN.into()),
                branch: Some(BRANCH.into()),
            })
        );
    }

    #[test]
    fn a_bare_repository_is_its_own_main_root() {
        let (_temp, base) = canonical_tempdir();
        let common = base.join("app.git");
        git_dir(&common, MAIN_BRANCH);
        let root = base.join(ADMIN);
        linked_worktree(&common, ADMIN, &root, BRANCH, Links::Absolute);

        let checkout = discover(&root).unwrap();

        assert!(checkout.is_linked() && checkout.is_bare());
        assert_eq!(checkout.main_root, common);
        assert_eq!(
            members(&checkout.repository)
                .into_iter()
                .map(|member| member.root)
                .collect::<Vec<_>>(),
            vec![root]
        );
    }

    #[test]
    fn a_bare_repository_is_found_at_its_own_directory_and_nowhere_else() {
        let (_temp, base) = canonical_tempdir();
        let common = base.join(BARE_DIR);
        bare(&common);
        let checkout_git_dir = main_checkout(&base.join(CHECKOUT_DIR));
        fs::write(checkout_git_dir.join(CONFIG_FILE), NOT_BARE_CONFIG).unwrap();

        let elsewhere = base.join(ELSEWHERE_DIR);
        bare(&elsewhere);
        fs::write(elsewhere.join(CONFIG_FILE), BARE_ELSEWHERE_CONFIG).unwrap();

        assert_eq!(bare_repository(&common), Some(RepositoryKey(common)));
        assert_eq!(bare_repository(&checkout_git_dir), None);
        assert_eq!(bare_repository(&elsewhere), None);
        assert_eq!(bare_repository(&base), None);
    }

    #[test]
    fn a_core_worktree_whose_checkout_does_not_name_it_back_is_no_main_checkout() {
        let (_temp, base) = canonical_tempdir();
        let (sub, modules) = submodule(&base);
        write_git_file(&sub, &main_checkout(&base.join(CLAIMING_DIR)));
        let worktree = base.join(ADMIN);
        linked_worktree(&modules, ADMIN, &worktree, BRANCH, Links::Absolute);

        let admins: Vec<_> = members(&RepositoryKey(modules.clone()))
            .into_iter()
            .map(|member| member.admin)
            .collect();

        assert_eq!(admins, [Some(ADMIN.to_owned())]);
        assert_eq!(discover(&worktree).unwrap().main_root, modules);
    }

    #[test]
    fn a_submodule_is_the_main_checkout_its_linked_worktrees_group_under() {
        let (_temp, base) = canonical_tempdir();
        let (sub, modules) = submodule(&base);
        let worktree = base.join(ADMIN);
        linked_worktree(&modules, ADMIN, &worktree, BRANCH, Links::Absolute);

        let checkout = discover(&sub).unwrap();

        assert_eq!(
            checkout,
            Checkout {
                root: sub.clone(),
                repository: RepositoryKey(modules),
                main_root: sub.clone(),
                linked: None,
                branch: Some(MAIN_BRANCH.into()),
            }
        );
        assert_eq!(discover(&worktree).unwrap().main_root, sub);
        assert_eq!(
            members(&checkout.repository)
                .into_iter()
                .map(|member| (member.root, member.admin))
                .collect::<Vec<_>>(),
            vec![(sub.clone(), None), (worktree.clone(), Some(ADMIN.into()))]
        );
        assert_eq!(sibling_roots(&sub), vec![worktree]);
    }

    fn forged_back_link_layout(base: &Path) -> PathBuf {
        let (main, _) = linked_pair(base);
        forged_worktree(base, &main)
    }

    /// A submodule's git dir has no `commondir`, so it is no linked worktree.
    fn submodule_layout(base: &Path) -> PathBuf {
        let common = main_checkout(&base.join("super"));
        let modules = common.join("modules/sub");
        git_dir(&modules, MAIN_BRANCH);
        let sub = base.join("super/sub");
        write_git_file(&sub, &modules);
        sub
    }

    /// A `commondir` naming another repository than the one holding the admin
    /// directory.
    fn foreign_commondir_layout(base: &Path) -> PathBuf {
        let common = main_checkout(&base.join("repo"));
        let other = main_checkout(&base.join("other"));
        let root = base.join(ADMIN);
        let admin = linked_worktree(&common, ADMIN, &root, BRANCH, Links::Absolute);
        fs::write(
            admin.join(COMMONDIR_FILE),
            other.to_string_lossy().as_bytes(),
        )
        .unwrap();
        root
    }

    /// A `.git` file naming a submodule's git directory, whose `core.worktree`
    /// names the submodule's own checkout instead.
    fn claimed_submodule_layout(base: &Path) -> PathBuf {
        let (_, modules) = submodule(base);
        let claiming = base.join(CLAIMING_DIR);
        write_git_file(&claiming, &modules);
        claiming
    }

    #[test_case(forged_back_link_layout ; "forged_back_link")]
    #[test_case(submodule_layout ; "submodule_without_core_worktree")]
    #[test_case(claimed_submodule_layout ; "claimed_submodule")]
    #[test_case(foreign_commondir_layout ; "foreign_commondir")]
    fn an_unverifiable_git_file_is_a_checkout_of_its_own(layout: fn(&Path) -> PathBuf) {
        let (_temp, base) = canonical_tempdir();
        let root = layout(&base);

        let checkout = discover(&root).unwrap();

        assert_eq!(checkout.linked, None, "{NOT_LINKED}");
        assert_eq!(checkout.root, root);
        assert_eq!(checkout.main_root, root);
        assert_eq!(checkout.repository.as_path(), root.join(GIT_MARKER));
        assert!(sibling_roots(&root).is_empty(), "{NOT_LINKED}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_path_resolves_to_the_canonical_checkout() {
        let (_temp, base) = canonical_tempdir();
        let (_, worktree) = linked_pair(&base);
        let link = base.join("link");
        std::os::unix::fs::symlink(&worktree, &link).unwrap();

        let checkout = discover(&link).unwrap();

        assert_eq!(checkout.root, worktree);
        assert_eq!(checkout.linked.as_deref(), Some(ADMIN));
    }

    #[test]
    fn members_list_the_main_checkout_first_and_flag_removed_worktrees() {
        let (_temp, base) = canonical_tempdir();
        let (main, worktree) = linked_pair(&base);
        let common = main.join(GIT_MARKER);
        let removed = base.join(OTHER_ADMIN);
        linked_worktree(
            &common,
            OTHER_ADMIN,
            &removed,
            OTHER_BRANCH,
            Links::Relative,
        );
        fs::remove_dir_all(&removed).unwrap();

        assert_eq!(
            members(&RepositoryKey(common)),
            vec![
                CheckoutMember {
                    root: main,
                    branch: Some(MAIN_BRANCH.into()),
                    admin: None,
                    prunable: false,
                },
                CheckoutMember {
                    root: removed,
                    branch: Some(OTHER_BRANCH.into()),
                    admin: Some(OTHER_ADMIN.into()),
                    prunable: true,
                },
                CheckoutMember {
                    root: worktree,
                    branch: Some(BRANCH.into()),
                    admin: Some(ADMIN.into()),
                    prunable: false,
                },
            ]
        );
    }

    /// A main checkout with `count` linked worktrees, each recording where it
    /// lives followed by `padding` bytes of trailing blanks, which git reads
    /// past.
    fn many_linked(base: &Path, count: usize, padding: usize) -> RepositoryKey {
        let common = main_checkout(&base.join(CHECKOUT_DIR));
        for index in 0..count {
            let name = format!("w{index}");
            let admin = linked_worktree(
                &common,
                &name,
                &base.join(&name),
                OTHER_BRANCH,
                Links::Absolute,
            );
            let recorded = admin.join(GITDIR_FILE);
            let mut text = fs::read_to_string(&recorded).unwrap();
            text.push_str(&" ".repeat(padding));
            fs::write(recorded, text).unwrap();
        }
        RepositoryKey(common)
    }

    fn linked_members(repository: &RepositoryKey) -> usize {
        members(repository)
            .iter()
            .filter(|member| member.admin.is_some() && !member.prunable)
            .count()
    }

    #[test_case(MAX_WORKTREE_ENTRIES => MAX_WORKTREE_ENTRIES ; "at_the_limit")]
    #[test_case(MAX_WORKTREE_ENTRIES + 1 => MAX_WORKTREE_ENTRIES ; "past_the_limit")]
    fn members_list_the_worktree_entries_that_fit_the_budget(count: usize) -> usize {
        let (_temp, base) = canonical_tempdir();

        linked_members(&many_linked(&base, count, 0))
    }

    #[test]
    fn members_stop_listing_once_their_reads_pass_the_budget() {
        let (_temp, base) = canonical_tempdir();
        let padding = MAX_RECORD_BYTES as usize / 2;
        let count = (MAX_LISTING_BYTES as usize).div_ceil(padding);
        let repository = many_linked(&base, count, padding);

        let listed = linked_members(&repository);

        assert!(0 < listed && listed < count, "{listed} of {count}");
    }

    #[test]
    fn sibling_roots_exclude_the_checkout_itself_and_removed_worktrees() {
        let (_temp, base) = canonical_tempdir();
        let (main, worktree) = linked_pair(&base);
        let removed = base.join(OTHER_ADMIN);
        linked_worktree(
            &main.join(GIT_MARKER),
            OTHER_ADMIN,
            &removed,
            OTHER_BRANCH,
            Links::Absolute,
        );
        fs::remove_dir_all(&removed).unwrap();
        let nested = worktree.join(NESTED);
        fs::create_dir_all(&nested).unwrap();

        assert_eq!(sibling_roots(&main), vec![worktree]);
        assert_eq!(sibling_roots(&nested), vec![main]);
    }

    #[test]
    fn a_subdirectory_maps_to_the_same_subdirectory_of_each_sibling() {
        let (_temp, base) = canonical_tempdir();
        let (main, worktree) = linked_pair(&base);
        let only_here = worktree.join("crates/new");
        fs::create_dir_all(main.join(NESTED)).unwrap();
        fs::create_dir_all(worktree.join(NESTED)).unwrap();
        fs::create_dir_all(&only_here).unwrap();

        assert_eq!(
            with_siblings(&worktree.join(NESTED)),
            vec![worktree.join(NESTED), main.join(NESTED)]
        );
        assert_eq!(with_siblings(&only_here), vec![only_here]);
    }

    #[test]
    fn record_dirs_name_the_common_directory_and_every_admin_directory() {
        let (_temp, base) = canonical_tempdir();
        let (main, _) = linked_pair(&base);
        let common = main.join(GIT_MARKER);

        assert_eq!(
            record_dirs(&RepositoryKey(common.clone())),
            vec![
                common.clone(),
                common.join(WORKTREES_DIR),
                common.join(WORKTREES_DIR).join(ADMIN),
            ]
        );
    }

    #[test_case("worktrees", true ; "worktrees_directory")]
    #[test_case("worktrees/login", true ; "admin_directory")]
    #[test_case("HEAD", true ; "head_renamed_from_its_lock")]
    #[test_case("worktrees/login/HEAD", true ; "linked_head")]
    #[test_case("worktrees/login/gitdir", true ; "linked_gitdir")]
    #[test_case("worktrees/login/commondir", true ; "linked_commondir")]
    #[test_case("worktrees/login/locked", true ; "add_finished")]
    #[test_case("config", true ; "remotes")]
    #[test_case("HEAD.lock", false ; "head_lock")]
    #[test_case("ORIG_HEAD", false ; "orig_head")]
    #[test_case("index", false ; "index")]
    #[test_case("index.lock", false ; "index_lock")]
    #[test_case("worktrees/login/index", false ; "linked_index")]
    fn records_change_only_for_what_a_listing_reads(relative: &str, changes: bool) {
        let common = Path::new("/repo").join(GIT_MARKER);

        assert_eq!(records_change(&common.join(relative)), changes);
    }
}
