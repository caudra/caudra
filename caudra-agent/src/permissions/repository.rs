//! Which folders git reads when it runs in one, told from the files it finds
//! there. They can name folders anywhere, so whoever lets an agent run git has
//! to ask about each.

use std::fs;
use std::path::{Component, Path, PathBuf};

use caudra_storage::paths::normalize_path;
use gix::bstr::ByteSlice;
use gix::config::File as ConfigFile;
use gix::odb::alternate;

use super::walls::entered_process;
use crate::projects::GIT_MARKER;

const GITDIR_PREFIX: &str = "gitdir: ";
/// Leads from the git directory of a linked checkout to the one it shares.
const COMMONDIR_FILE: &str = "commondir";
const HEAD_FILE: &str = "HEAD";
const REF_PREFIX: &str = "ref: refs/";
/// The hexadecimal digits of the shortest commit id.
const COMMIT_DIGITS: usize = 40;
const REFS_DIR: &str = "refs";
const OBJECTS_DIR: &str = "objects";
const ALTERNATES_FILE: &str = "info/alternates";
const CONFIG_FILE: &str = "config";
/// The configuration of one checkout among several of its repository.
const CHECKOUT_CONFIG_FILE: &str = "config.worktree";
const WORKTREE_KEY: &str = "core.worktree";
/// What else git reads in a repository, wherever a link leads it. `hooks` is
/// absent: many people link it to a folder of their own.
const LINKABLE: [&str; 8] = [
    "index",
    "info",
    "info/exclude",
    "logs",
    "logs/HEAD",
    "objects/pack",
    "packed-refs",
    REFS_DIR,
];
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// Every folder git reads when it runs in `folder`, none outside a repository,
/// or `None` when git may read another one.
pub fn opened_by_git(folder: &Path) -> Option<Vec<PathBuf>> {
    let folder = folder.canonicalize().ok()?;
    for root in folder.ancestors() {
        let marker = root.join(GIT_MARKER);
        if marker.symlink_metadata().is_ok() {
            return opened_through(&marker, root);
        }
        if may_be_bare(root) {
            return None;
        }
    }
    Some(Vec::new())
}

/// Whether git may take `folder` itself for a repository without a checkout.
fn may_be_bare(folder: &Path) -> bool {
    let holds = |entry: &str| folder.join(entry).symlink_metadata().is_ok();
    holds(HEAD_FILE) && (holds(COMMONDIR_FILE) || (holds(OBJECTS_DIR) && holds(REFS_DIR)))
}

/// What git reads through the `.git` at `marker` in the checkout `root`.
fn opened_through(marker: &Path, root: &Path) -> Option<Vec<PathBuf>> {
    let git_dir = if marker.is_dir() {
        followed(marker)?
    } else {
        recorded(marker, GITDIR_PREFIX)?
    };
    let shared = git_dir.join(COMMONDIR_FILE);
    let common = if shared.symlink_metadata().is_ok() {
        recorded(&shared, "")?
    } else {
        git_dir.clone()
    };
    // Git looks further up when it does not take this one for a repository.
    let enters = |folder: &str| common.join(folder).join(Component::CurDir).is_dir();
    if !is_head(&git_dir.join(HEAD_FILE)) || !enters(REFS_DIR) || !enters(OBJECTS_DIR) {
        return None;
    }
    let mut opened = vec![root.to_path_buf(), git_dir.clone(), common.clone()];
    for folder in [&git_dir, &common] {
        let entries = LINKABLE.iter().map(|entry| folder.join(entry));
        opened.extend(entries.filter(|entry| entry.is_symlink()));
    }
    opened.extend(object_stores(&common.join(OBJECTS_DIR))?);
    for config in [common.join(CONFIG_FILE), git_dir.join(CHECKOUT_CONFIG_FILE)] {
        opened.extend(worktrees(&config, &git_dir)?);
    }
    Some(opened)
}

/// The folder git recorded in `file` after `prefix`. It reads one that is not
/// absolute from where the file is, and only line ends do not belong to it.
fn recorded(file: &Path, prefix: &str) -> Option<PathBuf> {
    let text = contents(file)?;
    let folder = text.strip_prefix(prefix)?.trim_end_matches(['\n', '\r']);
    followed(&file.parent()?.join(folder))
}

/// `path` with its links followed, or `None` through a process, where git finds
/// something else than Caudra.
fn followed(path: &Path) -> Option<PathBuf> {
    if entered_process(path).is_some() {
        return None;
    }
    path.canonicalize().ok()
}

/// Whether git surely takes `file` for the `HEAD` of a repository. What a link
/// there leads to does not make it one.
fn is_head(file: &Path) -> bool {
    !file.is_symlink()
        && contents(file).is_some_and(|text| {
            text.starts_with(REF_PREFIX)
                || text
                    .get(..COMMIT_DIGITS)
                    .is_some_and(|id| id.bytes().all(|digit| digit.is_ascii_hexdigit()))
        })
}

/// The folder of objects at `first` and every one it borrows from. Git follows
/// a relative name from the folder that borrows, by its text.
fn object_stores(first: &Path) -> Option<Vec<PathBuf>> {
    let mut stores = vec![followed(first)?];
    let mut read = 0;
    while let Some(store) = stores.get(read).cloned() {
        read += 1;
        let alternates = optional_contents(&store.join(ALTERNATES_FILE))?;
        for named in alternate::parse(alternates.as_bytes()).ok()? {
            let borrowed = followed(&normalize_path(&store.join(named)))?;
            if !stores.contains(&borrowed) {
                stores.push(borrowed);
            }
        }
    }
    Some(stores)
}

/// The folders that the configuration in `file` names as the checkout.
fn worktrees(file: &Path, git_dir: &Path) -> Option<Vec<PathBuf>> {
    let config: ConfigFile = optional_contents(file)?.parse().ok()?;
    config
        .raw_values(WORKTREE_KEY)
        .unwrap_or_default()
        .iter()
        .map(|folder| Some(git_dir.join(folder.to_str().ok()?)))
        .collect()
}

/// [`contents`], empty when nothing is at `file`.
fn optional_contents(file: &Path) -> Option<String> {
    if file.symlink_metadata().is_err() {
        return Some(String::new());
    }
    contents(file)
}

/// The text of `file`, unless it is longer than any git itself writes there.
fn contents(file: &Path) -> Option<String> {
    let found = file.metadata().ok()?;
    if !found.is_file() || found.len() > MAX_FILE_BYTES {
        return None;
    }
    fs::read_to_string(file).ok()
}
