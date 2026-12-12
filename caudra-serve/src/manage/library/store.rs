//! The node's library on disk: its own skills, profiles and commands, and the
//! copies its hub assigned it. A write lands whole or not at all: a skill is
//! staged beside its directory and renamed into place, a profile or command
//! is written to a temporary file and renamed over its own. Nothing here
//! follows a symlink inside an entry or writes one. Reads follow the
//! directory the loaders select for the user's own entries, as they do, but
//! a write refuses it while it, or a directory between it and the user's
//! config or home directory, is a symbolic link.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::str;
#[cfg(unix)]
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use caudra_agent::command::command_summary;
use caudra_agent::library::LibraryRoots;
use caudra_agent::prompt::profile::{
    MAX_PROFILE_BYTES, PROFILE_EXTENSION, PromptProfileError, parse_profile, validate_profile_name,
};
use caudra_agent::tools::native::skill::{SKILL_FILE, parse_frontmatter};
use caudra_storage::hub_managed::{self, lock_library_writes};
use caudra_storage::id::LibraryEntryId;
use caudra_storage::{StorageError, atomic_write_permissions};
#[cfg(target_os = "linux")]
use rustix::fs::{CWD, RenameFlags, renameat_with};
#[cfg(target_os = "linux")]
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::mirror::read_manifest;

pub(super) const MAX_SKILL_FILES: usize = 256;
pub(crate) const MAX_SKILL_BYTES: u64 = 8 * 1024 * 1024;
pub(crate) const MAX_COMMAND_BYTES: u64 = 256 * 1024;
pub(crate) const MAX_NAME_BYTES: usize = 128;
pub(crate) const MAX_PATH_BYTES: usize = 1024;
/// How many hex digits a revision or a file digest has: a SHA-256.
const DIGEST_DIGITS: usize = 64;
const PATH_SEPARATOR: char = '/';
const CURRENT_DIRECTORY: &str = ".";
const PARENT_DIRECTORY: &str = "..";
pub(crate) const HIDDEN_PREFIX: char = '.';
const EXTENSION_SEPARATOR: char = '.';
/// What a Windows file name may not end in.
const TRAILING_REFUSED: [char; 2] = [' ', '.'];
const SEGMENT_REFUSED: [char; 3] = [PATH_SEPARATOR, '\\', ':'];
/// What a staged or retired skill directory is called, beside the directory
/// its kind lives in. Loaders and listings skip hidden names.
pub(crate) const STAGING_PREFIX: &str = ".caudra-library-";
const DESCRIPTION_FIELD: &str = "description";
const NAME_FIELD: &str = "name";
const FRONTMATTER_FENCE: &str = "---";
const NAME_QUOTES: [char; 2] = ['"', '\''];
/// What a new file is made with: only its owner reads it. A replaced file
/// keeps the mode it had.
pub(crate) const FILE_MODE: u32 = 0o600;
/// What a directory a write makes is made with.
#[cfg(unix)]
const DIRECTORY_MODE: u32 = 0o700;
#[cfg(unix)]
const EXECUTABLE_BITS: u32 = 0o111;
#[cfg(unix)]
const READ_BITS: u32 = 0o444;
/// How far each read bit sits above the execute bit of its class.
#[cfg(unix)]
const READ_TO_EXECUTE: u32 = 2;
#[cfg(unix)]
const PERMISSION_BITS: u32 = 0o7777;
const SKILL_KIND: &str = "skill";
const PROFILE_KIND: &str = "profile";
const COMMAND_KIND: &str = "command";
/// What the hub library's id of one of the hub's own entries starts with,
/// before `<kind>:<name>`.
const OWN_ID_PREFIX: &str = "own:";
const OWN_ID_SEPARATOR: char = ':';
#[cfg(unix)]
const GENERATION_SEPARATOR: char = ':';
/// The longest id the hub library gives an entry: one of the hub's own with
/// a name of [`MAX_NAME_BYTES`] and the longest kind.
pub(crate) const MAX_ENTRY_ID_BYTES: usize = OWN_ID_PREFIX.len()
    + longer(
        SKILL_KIND.len(),
        longer(PROFILE_KIND.len(), COMMAND_KIND.len()),
    )
    + OWN_ID_SEPARATOR.len_utf8()
    + MAX_NAME_BYTES;
const SKILLS_SEGMENT: &str = "skills";
const PROFILES_SEGMENT: &str = "profiles";
const COMMANDS_SEGMENT: &str = "commands";
const INVALID_NAME: &str = "A skill or command name is one file name of at most 128 bytes, without '/', '\\', ':' or control characters, not starting with '.' and not ending in a space or '.'. A profile name is 1 to 64 letters, digits, '-' or '_', and never 'builtin'";
const INVALID_PATH: &str = "A file path is relative, with no empty, '.' or '..' part, no '\\' or ':', at most 1024 bytes, and no file inside another file's path";
const TOO_MANY_FILES: &str = "A skill holds at most 256 files";
const SKILL_TOO_LARGE: &str = "A skill holds at most 8 MiB";
const PROFILE_TOO_LARGE: &str = "A system prompt profile holds at most 64 KiB";
const COMMAND_TOO_LARGE: &str = "A command holds at most 256 KiB";
const ONE_FILE: &str = "A profile or command is one file";
const NO_SKILL_FILE: &str = "A skill needs a SKILL.md with text after its frontmatter";
const EMPTY_COMMAND: &str = "A command needs text after its frontmatter";
const NOT_TEXT: &str = "This file must be UTF-8 text";
const EXISTS: &str = "An entry of this name already exists here";
const NOT_FOUND: &str = "This node has no entry of this name";
const SYMLINK: &str = "This entry is or holds a symbolic link, so it is changed only on the node";
const STALE: &str = "The entry changed since it was read. Read it again and make the change again";
const NO_DIRECTORY: &str =
    "This node cannot resolve its configuration directory, so it has nowhere to keep this entry";
const NO_STATE: &str =
    "This node cannot resolve its state directory, so it cannot hold off other writers";
const NAME_MISMATCH: &str =
    "The name in the frontmatter differs from the entry's name. Remove it or make the two match";
const LINKED_DIRECTORY: &str =
    "A directory of the library is a symbolic link, which is never followed";
const WRITE_FAILED: &str = "The node could not change its library";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Skill,
    Profile,
    Command,
}

impl Kind {
    pub(crate) const ALL: [Self; 3] = [Self::Skill, Self::Profile, Self::Command];

    /// The kind a route's `{kind}` segment names.
    pub(crate) fn from_segment(segment: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.segment() == segment)
    }

    /// The kind [`Self::manifest_kind`] names.
    pub(crate) fn from_manifest_kind(named: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.manifest_kind() == named)
    }

    pub(crate) fn segment(self) -> &'static str {
        match self {
            Self::Skill => SKILLS_SEGMENT,
            Self::Profile => PROFILES_SEGMENT,
            Self::Command => COMMANDS_SEGMENT,
        }
    }

    /// How the hub-managed manifest and the hub library name the kind.
    pub(crate) fn manifest_kind(self) -> &'static str {
        match self {
            Self::Skill => SKILL_KIND,
            Self::Profile => PROFILE_KIND,
            Self::Command => COMMAND_KIND,
        }
    }

    /// The kind that never shares a name with it: a session offers the skill
    /// `hub:<name>` in place of the command `/hub:<name>`.
    pub(crate) fn clashing(self) -> Option<Self> {
        match self {
            Self::Skill => Some(Self::Command),
            Self::Command => Some(Self::Skill),
            Self::Profile => None,
        }
    }

    pub(crate) fn hub_dir(self) -> &'static str {
        match self {
            Self::Skill => hub_managed::SKILLS_DIR,
            Self::Profile => hub_managed::SYSTEM_PROMPTS_DIR,
            Self::Command => hub_managed::COMMANDS_DIR,
        }
    }

    fn max_bytes(self) -> u64 {
        match self {
            Self::Skill => MAX_SKILL_BYTES,
            Self::Profile => MAX_PROFILE_BYTES as u64,
            Self::Command => MAX_COMMAND_BYTES,
        }
    }

    pub(crate) fn is_single_file(self) -> bool {
        self != Self::Skill
    }

    fn candidates(self, roots: &LibraryRoots) -> Vec<PathBuf> {
        match self {
            Self::Skill => roots.skill_dirs(),
            Self::Profile => roots.profile_dir().into_iter().collect(),
            Self::Command => roots.command_dirs(),
        }
    }
}

const fn longer(left: usize, right: usize) -> usize {
    if left > right { left } else { right }
}

fn too_large(kind: Kind) -> &'static str {
    match kind {
        Kind::Skill => SKILL_TOO_LARGE,
        Kind::Profile => PROFILE_TOO_LARGE,
        Kind::Command => COMMAND_TOO_LARGE,
    }
}

/// One of the hub's own entries as the hub library names it,
/// `own:<kind>:<name>`, which the file it reads from keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnId {
    pub kind: Kind,
    pub name: String,
}

impl OwnId {
    /// The own entry `id` names, `None` for an id of another form or a name
    /// that is no single file name.
    pub(crate) fn parse(id: &str) -> Option<Self> {
        let (kind, name) = id
            .strip_prefix(OWN_ID_PREFIX)?
            .split_once(OWN_ID_SEPARATOR)?;
        Some(Self {
            kind: Kind::from_manifest_kind(kind)?,
            name: is_entry_name(name).then(|| name.to_owned())?,
        })
    }
}

impl fmt::Display for OwnId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{OWN_ID_PREFIX}{}{OWN_ID_SEPARATOR}{}",
            self.kind.manifest_kind(),
            self.name
        )
    }
}

/// Whether `id` names a hub library entry: one the hub keeps, or one of its
/// own.
pub(crate) fn is_hub_entry_id(id: &str) -> bool {
    id.parse::<LibraryEntryId>().is_ok() || OwnId::parse(id).is_some()
}

#[derive(Debug, Error)]
pub(crate) enum LibraryError {
    #[error("{INVALID_NAME}")]
    InvalidName,
    #[error("{INVALID_PATH}")]
    InvalidPath,
    #[error("{ONE_FILE}")]
    OneFile,
    #[error("{TOO_MANY_FILES}")]
    TooManyFiles,
    #[error("{}", too_large(*.0))]
    TooLarge(Kind),
    #[error("{NO_SKILL_FILE}")]
    InvalidSkill,
    #[error("{EMPTY_COMMAND}")]
    EmptyCommand,
    #[error("{NOT_TEXT}")]
    NotText,
    #[error("The profile does not load: {0}")]
    InvalidProfile(PromptProfileError),
    #[error("{EXISTS}")]
    Exists,
    #[error("{NOT_FOUND}")]
    NotFound,
    #[error("{SYMLINK}")]
    Symlink,
    #[error("{STALE}")]
    Stale,
    #[error("{NO_DIRECTORY}")]
    NoDirectory,
    #[error("{NO_STATE}")]
    NoState,
    #[error("{NAME_MISMATCH}")]
    NameMismatch,
    #[error("{LINKED_DIRECTORY}")]
    LinkedDirectory,
    #[error("{WRITE_FAILED}")]
    Io(#[from] io::Error),
    #[error("{WRITE_FAILED}")]
    Storage(#[from] StorageError),
}

/// One file of an entry, its path relative to the entry: a skill's
/// directory, or `<name>.md` for a profile or command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EntryFile {
    pub path: String,
    pub executable: bool,
    pub bytes: Vec<u8>,
}

impl EntryFile {
    /// Whether the file is shown as base64 rather than as text.
    pub(crate) fn is_binary(&self) -> bool {
        self.bytes.contains(&0) || str::from_utf8(&self.bytes).is_err()
    }
}

/// One entry as it reads on disk, by the name its file or directory carries.
#[derive(Debug)]
pub(crate) struct Entry {
    pub kind: Kind,
    pub name: String,
    pub files: Vec<EntryFile>,
    /// The entry is a symbolic link, or a skill holds one, which is never
    /// followed.
    pub symlink: bool,
    /// Past the limits of its kind, so `files` holds only what fit.
    pub oversized: bool,
}

impl Entry {
    pub(crate) fn revision(&self) -> String {
        revision_of(self.kind, &self.name, &self.files)
    }

    /// What the entry's description says, and why it would not load, as the
    /// session's loaders read it.
    pub(super) fn summary(&self) -> (Option<String>, Option<String>) {
        if self.symlink {
            return (None, Some(SYMLINK.to_owned()));
        }
        if self.oversized {
            return (None, Some(too_large(self.kind).to_owned()));
        }
        match describe(self.kind, &self.name, &self.files) {
            Ok(description) => (description, None),
            Err(error) => (None, Some(error.to_string())),
        }
    }
}

/// Where the user's own entries of a kind live: the directory the loaders
/// select, else the Caudra one a write creates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Selection {
    pub path: Option<PathBuf>,
    pub exists: bool,
    /// The selected directory is a compatibility one, such as
    /// `~/.claude/skills`, which a Caudra directory would shut out.
    pub compatibility: bool,
}

impl Selection {
    fn existing(self) -> Option<PathBuf> {
        self.path.filter(|_| self.exists)
    }
}

pub(super) fn selection(kind: Kind, roots: &LibraryRoots) -> Selection {
    let candidates = kind.candidates(roots);
    let caudra = |path: &Path| {
        roots
            .config
            .as_deref()
            .is_some_and(|config| path.starts_with(config))
    };
    match candidates.iter().find(|dir| dir.is_dir()) {
        Some(dir) => Selection {
            path: Some(dir.clone()),
            exists: true,
            compatibility: !caudra(dir),
        },
        None => Selection {
            path: candidates.into_iter().find(|dir| caudra(dir)),
            exists: false,
            compatibility: false,
        },
    }
}

pub(crate) fn own_dir(kind: Kind, roots: &LibraryRoots) -> Option<PathBuf> {
    selection(kind, roots).existing()
}

/// [`own_dir`], refused while a directory the loaders try first does not
/// read, so a caller that drops what is gone never takes a passing error
/// for a deletion.
pub(crate) fn listed_own_dir(kind: Kind, roots: &LibraryRoots) -> io::Result<Option<PathBuf>> {
    for dir in kind.candidates(roots) {
        match fs::metadata(&dir) {
            Ok(metadata) if metadata.is_dir() => return Ok(Some(dir)),
            Ok(_) => {}
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

pub(super) fn hub_dir(kind: Kind, roots: &LibraryRoots) -> Option<PathBuf> {
    roots.hub.as_ref().map(|hub| hub.join(kind.hub_dir()))
}

/// Whether `name` is an entry name a write may use, and so one the audit
/// may name.
pub(crate) fn is_entry_name(name: &str) -> bool {
    name.len() <= MAX_NAME_BYTES
        && is_path_segment(name)
        && !name.starts_with(HIDDEN_PREFIX)
        && !name.ends_with(TRAILING_REFUSED)
}

pub(crate) fn checked_name(kind: Kind, name: &str) -> Result<(), LibraryError> {
    let valid = match kind {
        Kind::Profile => validate_profile_name(name).is_ok(),
        Kind::Skill | Kind::Command => is_entry_name(name),
    };
    valid.then_some(()).ok_or(LibraryError::InvalidName)
}

fn is_path_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != CURRENT_DIRECTORY
        && segment != PARENT_DIRECTORY
        && !segment
            .chars()
            .any(|character| character.is_control() || SEGMENT_REFUSED.contains(&character))
}

pub(crate) fn single_file_name(name: &str) -> String {
    format!("{name}{EXTENSION_SEPARATOR}{PROFILE_EXTENSION}")
}

pub(crate) fn entry_path(kind: Kind, dir: &Path, name: &str) -> PathBuf {
    match kind.is_single_file() {
        true => dir.join(single_file_name(name)),
        false => dir.join(name),
    }
}

/// Every entry of `kind` in `dir`, by name, none when `dir` does not list.
pub(super) fn list(kind: Kind, dir: &Path) -> Vec<Entry> {
    names(kind, dir)
        .inspect_err(|error| {
            tracing::warn!(%error, kind = kind.segment(), dir = %dir.display(), "a library directory did not list");
        })
        .unwrap_or_default()
        .into_iter()
        .filter_map(|name| {
            read(kind, dir, &name)
                .inspect_err(|error| {
                    tracing::warn!(%error, kind = kind.segment(), name, dir = %dir.display(), "a library entry did not read");
                })
                .ok()
                .flatten()
        })
        .collect()
}

/// The name of every entry of `kind` in `dir`, in order, read or not: none
/// for a missing `dir`, and an error for one that did not list whole.
pub(crate) fn names(kind: Kind, dir: &Path) -> io::Result<Vec<String>> {
    let children = match fs::read_dir(dir) {
        Ok(children) => children,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for child in children {
        let Some(file_name) = child?
            .file_name()
            .into_string()
            .ok()
            .filter(|file_name| !file_name.starts_with(HIDDEN_PREFIX))
        else {
            continue;
        };
        let name = match kind.is_single_file() {
            true => file_name
                .strip_suffix(PROFILE_EXTENSION)
                .and_then(|stem| stem.strip_suffix(EXTENSION_SEPARATOR))
                .map(str::to_owned),
            false => Some(file_name),
        };
        names.extend(name);
    }
    names.sort();
    Ok(names)
}

/// The entry `name` of `kind` in `dir`, `None` when there is none.
pub(crate) fn read(kind: Kind, dir: &Path, name: &str) -> io::Result<Option<Entry>> {
    let path = entry_path(kind, dir, name);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut entry = Entry {
        kind,
        name: name.to_owned(),
        files: Vec::new(),
        symlink: false,
        oversized: false,
    };
    if metadata.file_type().is_symlink() {
        entry.symlink = true;
        let leads_to_kind = match kind.is_single_file() {
            true => path.is_file(),
            false => path.is_dir(),
        };
        return Ok(leads_to_kind.then_some(entry));
    }
    match kind.is_single_file() {
        true if metadata.is_file() => {
            let (bytes, _) = read_bounded(&path, kind.max_bytes())?;
            entry.oversized = bytes.len() as u64 > kind.max_bytes();
            entry.files.push(EntryFile {
                path: single_file_name(name),
                executable: false,
                bytes,
            });
            Ok(Some(entry))
        }
        false if metadata.is_dir() => {
            read_skill(&path, &mut entry)?;
            Ok(Some(entry))
        }
        _ => Ok(None),
    }
}

/// What the metadata of an entry says, each part by its path in the entry,
/// the entry itself first: what moves whenever one of its files does, as
/// far as the file system tells, read without a byte of the files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stamp(Vec<(String, PartStamp)>);

/// One part's identity, mode, size, and modification and change times.
#[cfg(unix)]
type PartStamp = (u64, u64, u32, u64, i64, i64, i64, i64);

#[cfg(not(unix))]
type PartStamp = (u64, Option<SystemTime>);

#[cfg(unix)]
fn part_stamp(metadata: &Metadata) -> PartStamp {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.mode(),
        metadata.size(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    )
}

#[cfg(not(unix))]
fn part_stamp(metadata: &Metadata) -> PartStamp {
    (metadata.len(), metadata.modified().ok())
}

#[cfg(unix)]
fn changed_at(part: &PartStamp) -> Option<SystemTime> {
    let (.., seconds, nanoseconds) = *part;
    let since_epoch = Duration::new(
        u64::try_from(seconds).ok()?,
        u32::try_from(nanoseconds).ok()?,
    );
    UNIX_EPOCH.checked_add(since_epoch)
}

#[cfg(not(unix))]
fn changed_at(part: &PartStamp) -> Option<SystemTime> {
    part.1
}

impl Stamp {
    /// Whether every part last changed before `at`, so no change in the
    /// same tick of the file system's clock as the stamp can hide behind it.
    pub(crate) fn settled_before(&self, at: SystemTime) -> bool {
        self.0
            .iter()
            .all(|(_, part)| changed_at(part).is_some_and(|changed| changed < at))
    }
}

/// Which file or directory `metadata` describes: one deleted and made again
/// under its name, or put in its place, reads as another.
#[cfg(unix)]
pub(crate) fn generation(metadata: &Metadata) -> String {
    format!(
        "{}{GENERATION_SEPARATOR}{}{GENERATION_SEPARATOR}{}",
        metadata.dev(),
        metadata.ino(),
        born(metadata)
    )
}

#[cfg(not(unix))]
pub(crate) fn generation(metadata: &Metadata) -> String {
    born(metadata).to_string()
}

/// When the file system says `metadata`'s file was made, in nanoseconds
/// since the epoch, 0 when it does not say.
fn born(metadata: &Metadata) -> u128 {
    metadata
        .created()
        .ok()
        .and_then(|born| born.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |born| born.as_nanos())
}

/// The generation and stamp of the entry `name` of `kind` in `dir`, `None`
/// when there is none, walked as [`read`] reads it and as far.
pub(crate) fn stamp(kind: Kind, dir: &Path, name: &str) -> io::Result<Option<(String, Stamp)>> {
    let path = entry_path(kind, dir, name);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut parts = vec![(String::new(), part_stamp(&metadata))];
    if !kind.is_single_file() && metadata.is_dir() {
        let mut pending = vec![String::new()];
        let mut files = 0;
        while let Some(relative) = pending.pop() {
            let mut children =
                fs::read_dir(path.join(&relative))?.collect::<io::Result<Vec<_>>>()?;
            children.sort_by_key(fs::DirEntry::file_name);
            for child in children {
                let file_name = child.file_name().to_string_lossy().into_owned();
                let part = match relative.is_empty() {
                    true => file_name,
                    false => format!("{relative}{PATH_SEPARATOR}{file_name}"),
                };
                let child_metadata = child.metadata()?;
                if child_metadata.is_dir() {
                    pending.push(part.clone());
                } else if child_metadata.is_file() {
                    files += 1;
                }
                parts.push((part, part_stamp(&child_metadata)));
                if files > MAX_SKILL_FILES {
                    return Ok(Some((generation(&metadata), Stamp(parts))));
                }
            }
        }
    }
    Ok(Some((generation(&metadata), Stamp(parts))))
}

/// Reads the files of the skill at `root` into `entry`, in path order, up
/// to the limits of a skill, never following a symbolic link.
fn read_skill(root: &Path, entry: &mut Entry) -> io::Result<()> {
    let mut pending = vec![String::new()];
    let mut total = 0;
    while let Some(relative) = pending.pop() {
        let mut children = fs::read_dir(root.join(&relative))?.collect::<io::Result<Vec<_>>>()?;
        children.sort_by_key(fs::DirEntry::file_name);
        for child in children {
            let Ok(file_name) = child.file_name().into_string() else {
                continue;
            };
            let path = match relative.is_empty() {
                true => file_name,
                false => format!("{relative}{PATH_SEPARATOR}{file_name}"),
            };
            let file_type = child.file_type()?;
            if file_type.is_symlink() {
                entry.symlink = true;
            } else if file_type.is_dir() {
                pending.push(path);
            } else if file_type.is_file() {
                if entry.files.len() == MAX_SKILL_FILES {
                    entry.oversized = true;
                    return Ok(());
                }
                let remaining = MAX_SKILL_BYTES - total;
                let (bytes, executable) = read_bounded(&child.path(), remaining)?;
                if bytes.len() as u64 > remaining {
                    entry.oversized = true;
                    return Ok(());
                }
                total += bytes.len() as u64;
                entry.files.push(EntryFile {
                    path,
                    executable,
                    bytes,
                });
            }
        }
    }
    entry
        .files
        .sort_by(|left, right| left.path.cmp(&right.path));
    Ok(())
}

/// The first `limit + 1` bytes of the file at `path`, and whether it is
/// executable, refusing a symbolic link.
pub(crate) fn read_bounded(path: &Path, limit: u64) -> io::Result<(Vec<u8>, bool)> {
    let file = open_no_follow(path)?;
    let executable = is_executable(&file)?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    Ok((bytes, executable))
}

#[cfg(unix)]
fn open_no_follow(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(not(unix))]
fn open_no_follow(path: &Path) -> io::Result<File> {
    if fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(io::Error::new(ErrorKind::InvalidInput, SYMLINK));
    }
    File::open(path)
}

#[cfg(unix)]
fn is_executable(file: &File) -> io::Result<bool> {
    Ok(file.metadata()?.permissions().mode() & EXECUTABLE_BITS != 0)
}

#[cfg(not(unix))]
fn is_executable(_: &File) -> io::Result<bool> {
    Ok(false)
}

/// The digest of the entry `name` of `kind` that `files` make, in path
/// order: what an `If-Match` names, so a rename moves it too.
pub(crate) fn revision_of(kind: Kind, name: &str, files: &[EntryFile]) -> String {
    let mut sorted: Vec<&EntryFile> = files.iter().collect();
    sorted.sort_by(|left, right| left.path.cmp(&right.path));
    let mut digest = Sha256::new();
    digest.update(kind.manifest_kind().as_bytes());
    digest.update([0]);
    digest.update((name.len() as u64).to_le_bytes());
    digest.update(name.as_bytes());
    for file in sorted {
        digest.update(file.path.as_bytes());
        digest.update([0, u8::from(file.executable)]);
        digest.update((file.bytes.len() as u64).to_le_bytes());
        digest.update(&file.bytes);
    }
    hex(&digest.finalize())
}

/// The SHA-256 of one file's `bytes`, as a manifest lists it.
pub(crate) fn file_digest(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(digest: &[u8]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether `text` reads as a revision or a file digest does.
pub(crate) fn is_digest(text: &str) -> bool {
    text.len() == DIGEST_DIGITS && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Refuses a `name` in an entry's frontmatter other than the entry's own,
/// which the loaders would list it under instead.
fn same_name(frontmatter_name: Option<&str>, name: &str) -> Result<(), LibraryError> {
    match frontmatter_name.is_none_or(|named| named == name) {
        true => Ok(()),
        false => Err(LibraryError::NameMismatch),
    }
}

/// `files` of the entry `from` of `kind` saved as `to`: a frontmatter `name`
/// still `from`, in a skill's SKILL.md or a command's file, names `to`.
pub(crate) fn renamed_files(
    kind: Kind,
    from: &str,
    to: &str,
    mut files: Vec<EntryFile>,
) -> Vec<EntryFile> {
    if from == to {
        return files;
    }
    for file in &mut files {
        let named = match kind {
            Kind::Skill => file.path == SKILL_FILE,
            Kind::Command => true,
            Kind::Profile => false,
        };
        let renamed = named
            .then(|| str::from_utf8(&file.bytes).ok())
            .flatten()
            .and_then(|text| renamed_frontmatter(text, from, to));
        if let Some(text) = renamed {
            file.bytes = text.into_bytes();
        }
    }
    files
}

/// `text` with the `name` line of its frontmatter naming `to`, or `None`
/// when it has no frontmatter `name` that is `from`.
fn renamed_frontmatter(text: &str, from: &str, to: &str) -> Option<String> {
    let mut lines = text.split_inclusive('\n');
    let fence = lines.next()?;
    if fence.trim_end() != FRONTMATTER_FENCE {
        return None;
    }
    let mut start = fence.len();
    for line in lines {
        let content = line.trim_end();
        if content == FRONTMATTER_FENCE {
            return None;
        }
        let named = content
            .strip_prefix(NAME_FIELD)
            .and_then(|rest| rest.strip_prefix(':'))
            .map(|value| value.trim().trim_matches(NAME_QUOTES));
        if named == Some(from) {
            let (before, after) = (&text[..start], &text[start + content.len()..]);
            return Some(format!("{before}{NAME_FIELD}: {to}{after}"));
        }
        start += line.len();
    }
    None
}

/// The description of the entry `files` make, or why the session's loader
/// would skip or refuse it.
pub(crate) fn describe(
    kind: Kind,
    name: &str,
    files: &[EntryFile],
) -> Result<Option<String>, LibraryError> {
    match kind {
        Kind::Skill => {
            let skill_file = files
                .iter()
                .find(|file| file.path == SKILL_FILE)
                .ok_or(LibraryError::InvalidSkill)?;
            let text = str::from_utf8(&skill_file.bytes).map_err(|_| LibraryError::NotText)?;
            let (frontmatter, body) = parse_frontmatter(text);
            if body.is_empty() {
                return Err(LibraryError::InvalidSkill);
            }
            same_name(frontmatter.get(NAME_FIELD).map(String::as_str), name)?;
            Ok(frontmatter.get(DESCRIPTION_FIELD).cloned())
        }
        Kind::Profile => {
            let [file] = files else {
                return Err(LibraryError::OneFile);
            };
            let profile = parse_profile(Path::new(&file.path), name, file.bytes.clone()).map_err(
                |error| match error {
                    PromptProfileError::TooLarge => LibraryError::TooLarge(kind),
                    PromptProfileError::InvalidName | PromptProfileError::ReservedName => {
                        LibraryError::InvalidName
                    }
                    error => LibraryError::InvalidProfile(error),
                },
            )?;
            Ok(profile.description().map(str::to_owned))
        }
        Kind::Command => {
            let [file] = files else {
                return Err(LibraryError::OneFile);
            };
            let text = str::from_utf8(&file.bytes).map_err(|_| LibraryError::NotText)?;
            let summary = command_summary(text).ok_or(LibraryError::EmptyCommand)?;
            same_name(summary.name.as_deref(), name)?;
            Ok(Some(summary.description).filter(|text| !text.is_empty()))
        }
    }
}

/// `files` as the entry `name` of `kind` keeps them, or why they do not fit.
pub(crate) fn checked_files(
    kind: Kind,
    name: &str,
    mut files: Vec<EntryFile>,
) -> Result<Vec<EntryFile>, LibraryError> {
    if let [file] = files.as_mut_slice()
        && kind.is_single_file()
    {
        file.path = single_file_name(name);
        file.executable = false;
    }
    let layout: Vec<(&str, u64)> = files
        .iter()
        .map(|file| (file.path.as_str(), file.bytes.len() as u64))
        .collect();
    checked_layout(kind, &layout)?;
    describe(kind, name, &files)?;
    Ok(files)
}

#[cfg(unix)]
pub(super) use checked_files as checked_local_files;

/// Local copies have only the file system to keep their executable bits.
#[cfg(not(unix))]
pub(super) fn checked_local_files(
    kind: Kind,
    name: &str,
    mut files: Vec<EntryFile>,
) -> Result<Vec<EntryFile>, LibraryError> {
    for file in &mut files {
        file.executable = false;
    }
    checked_files(kind, name, files)
}

/// Refuses `files`, each a path and a size, unless they fit an entry of
/// `kind`: one file for a profile or command, at most [`MAX_SKILL_FILES`]
/// paths that stay inside a skill, and no more bytes than the kind holds.
pub(crate) fn checked_layout(kind: Kind, files: &[(&str, u64)]) -> Result<(), LibraryError> {
    if kind.is_single_file() && files.len() != 1 {
        return Err(LibraryError::OneFile);
    }
    if files.len() > MAX_SKILL_FILES {
        return Err(LibraryError::TooManyFiles);
    }
    let paths: BTreeSet<&str> = files.iter().map(|(path, _)| *path).collect();
    let valid = paths.len() == files.len()
        && paths.iter().all(|path| {
            path.len() <= MAX_PATH_BYTES
                && path.split(PATH_SEPARATOR).all(is_path_segment)
                && !ancestors(path).any(|ancestor| paths.contains(ancestor))
        });
    if !valid {
        return Err(LibraryError::InvalidPath);
    }
    files
        .iter()
        .try_fold(0_u64, |total, (_, size)| total.checked_add(*size))
        .filter(|total| *total <= kind.max_bytes())
        .map(drop)
        .ok_or(LibraryError::TooLarge(kind))
}

/// The directories above `path`, such as `a` and `a/b` for `a/b/c`.
fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices(PATH_SEPARATOR)
        .map(move |(index, _)| &path[..index])
}

/// What a write must find before it changes anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Precondition {
    /// No entry of the name exists.
    Absent,
    /// The entry exists at this revision.
    Revision(String),
}

pub(crate) struct SaveRequest {
    pub kind: Kind,
    pub name: String,
    /// The name the entry takes instead, on a replace.
    pub rename: Option<String>,
    pub files: Vec<EntryFile>,
    pub precondition: Precondition,
}

#[derive(Debug)]
pub(crate) struct Saved {
    pub name: String,
    pub revision: String,
}

/// Creates or replaces one of the user's own entries, as `request` says.
pub(crate) fn save(roots: &LibraryRoots, request: SaveRequest) -> Result<Saved, LibraryError> {
    let SaveRequest {
        kind,
        name,
        rename,
        files,
        precondition,
    } = request;
    let final_name = rename.unwrap_or_else(|| name.clone());
    checked_name(kind, &name)?;
    checked_name(kind, &final_name)?;
    let files = checked_local_files(
        kind,
        &final_name,
        renamed_files(kind, &name, &final_name, files),
    )?;
    let _writing = hold_writes(roots)?;
    let dir = match precondition {
        Precondition::Absent => writable_dir(kind, roots)?,
        Precondition::Revision(_) => own_dir(kind, roots).ok_or(LibraryError::NotFound)?,
    };
    unlinked_dir(&dir, roots)?;
    let target = entry_path(kind, &dir, &name);
    match &precondition {
        Precondition::Absent if exists(&target)? => return Err(LibraryError::Exists),
        Precondition::Absent => {}
        Precondition::Revision(expected) => current(kind, &dir, &name, expected)?,
    }
    let destination = entry_path(kind, &dir, &final_name);
    let renamed = destination != target;
    if renamed && exists(&destination)? {
        return Err(LibraryError::Exists);
    }
    let replacing = matches!(precondition, Precondition::Revision(_));
    match kind {
        Kind::Skill => commit_skill(&dir, &target, &destination, &files, replacing)?,
        Kind::Profile | Kind::Command => {
            let previous = replacing.then_some(target.as_path());
            let mode = file_mode(previous, false);
            atomic_write_permissions(&destination, &files[0].bytes, mode)?;
            if renamed {
                fs::remove_file(&target)?;
            }
        }
    }
    tracing::info!(
        kind = kind.segment(),
        %name,
        saved_as = %final_name,
        replacing,
        files = files.len(),
        dir = %dir.display(),
        "saved a library entry"
    );
    Ok(Saved {
        revision: revision_of(kind, &final_name, &files),
        name: final_name,
    })
}

/// Holds off every other process sharing this node's state while it
/// changes the user's own entries, until dropped.
fn hold_writes(roots: &LibraryRoots) -> Result<File, LibraryError> {
    let hub = roots.hub.as_deref().ok_or(LibraryError::NoState)?;
    Ok(lock_library_writes(hub)?)
}

/// Refuses `dir` as [`unlinked`] does with nothing missing, then deletes
/// what a write that never finished staged beside it.
fn unlinked_dir(dir: &Path, roots: &LibraryRoots) -> Result<(), LibraryError> {
    unlinked(dir, roots, false)?;
    clear_staged(dir.parent().unwrap_or(dir))?;
    Ok(())
}

/// Refuses `dir` while it, or a directory between it and the user's config
/// or home directory it lies in, is a symbolic link or no directory, each
/// looked at without following it. The first missing one passes when
/// `missing`, for a directory a write creates.
fn unlinked(dir: &Path, roots: &LibraryRoots, missing: bool) -> Result<(), LibraryError> {
    let root = [roots.config.as_deref(), roots.home.as_deref()]
        .into_iter()
        .flatten()
        .filter(|root| dir.starts_with(root))
        .max_by_key(|root| root.components().count());
    let parts: Vec<PathBuf> = match root.and_then(|root| Some((root, dir.strip_prefix(root).ok()?)))
    {
        Some((root, below)) => {
            if below
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
            {
                return Err(LibraryError::LinkedDirectory);
            }
            below
                .components()
                .scan(root.to_path_buf(), |path, part| {
                    path.push(part);
                    Some(path.clone())
                })
                .collect()
        }
        None => vec![dir.to_path_buf()],
    };
    for part in parts {
        match fs::symlink_metadata(&part) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                tracing::warn!(dir = %part.display(), "refused to write a library entry through a symbolic link");
                return Err(LibraryError::LinkedDirectory);
            }
            Err(error) if missing && error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Deletes each directory a write staged in `parent` and never placed. Only
/// a caller that holds off every writer that stages there may call it.
pub(crate) fn clear_staged(parent: &Path) -> io::Result<()> {
    let children = match fs::read_dir(parent) {
        Ok(children) => children,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for child in children.flatten() {
        if child
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(STAGING_PREFIX))
        {
            tracing::info!(path = %child.path().display(), "deleted a library entry an earlier write staged");
            remove_no_follow(&child.path())?;
        }
    }
    Ok(())
}

/// Deletes `path`, a directory with all it holds, never following a link.
/// One another process deleted first is gone all the same.
pub(crate) fn remove_no_follow(path: &Path) -> io::Result<()> {
    let removed = fs::symlink_metadata(path).and_then(|metadata| match metadata.is_dir() {
        true => fs::remove_dir_all(path),
        false => fs::remove_file(path),
    });
    match removed {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The mode a file a write makes takes: the one `previous`, the file it
/// replaces, had, else [`FILE_MODE`], with execute bits only where it may be
/// read and `executable`. Never more than either allows.
#[cfg(unix)]
fn file_mode(previous: Option<&Path>, executable: bool) -> u32 {
    let mode = previous
        .and_then(|path| fs::symlink_metadata(path).ok())
        .filter(fs::Metadata::is_file)
        .map_or(FILE_MODE, |metadata| {
            metadata.permissions().mode() & PERMISSION_BITS
        });
    match executable {
        true => mode | (mode & READ_BITS) >> READ_TO_EXECUTE,
        false => mode & !EXECUTABLE_BITS,
    }
}

#[cfg(not(unix))]
fn file_mode(_: Option<&Path>, _: bool) -> u32 {
    FILE_MODE
}

/// Creates `dir` and every missing parent, each only its owner may enter.
pub(crate) fn private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(DIRECTORY_MODE);
    builder.create(dir)
}

/// Deletes one of the user's own entries while it is at `expected`.
pub(crate) fn delete(
    roots: &LibraryRoots,
    kind: Kind,
    name: &str,
    expected: &str,
) -> Result<(), LibraryError> {
    checked_name(kind, name)?;
    let _writing = hold_writes(roots)?;
    let dir = own_dir(kind, roots).ok_or(LibraryError::NotFound)?;
    unlinked_dir(&dir, roots)?;
    current(kind, &dir, name, expected)?;
    let target = entry_path(kind, &dir, name);
    match kind {
        Kind::Skill => retire(&dir, &target)?,
        Kind::Profile | Kind::Command => fs::remove_file(&target)?,
    }
    tracing::info!(kind = kind.segment(), %name, dir = %dir.display(), "deleted a library entry");
    Ok(())
}

/// Refuses unless the entry `name` exists in `dir` at `expected`, as no
/// symbolic link.
fn current(kind: Kind, dir: &Path, name: &str, expected: &str) -> Result<(), LibraryError> {
    let entry = read(kind, dir, name)?.ok_or(LibraryError::NotFound)?;
    if entry.symlink {
        return Err(LibraryError::Symlink);
    }
    match entry.revision() == expected {
        true => Ok(()),
        false => Err(LibraryError::Stale),
    }
}

pub(crate) fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// The directory a new entry of `kind` goes into: the one the loaders
/// select, else the Caudra one, created now.
fn writable_dir(kind: Kind, roots: &LibraryRoots) -> Result<PathBuf, LibraryError> {
    let selection = selection(kind, roots);
    let path = selection.path.ok_or(LibraryError::NoDirectory)?;
    if !selection.exists {
        unlinked(&path, roots, true)?;
        private_dir(&path)?;
        tracing::info!(kind = kind.segment(), dir = %path.display(), "created a library directory");
    }
    Ok(path)
}

/// A fresh path beside `dir`, where no loader of `dir` looks.
pub(crate) fn staging_path(dir: &Path) -> io::Result<PathBuf> {
    let parent = dir.parent().unwrap_or(dir);
    let suffix = getrandom::u64().map_err(io::Error::other)?;
    Ok(parent.join(format!("{STAGING_PREFIX}{suffix:016x}")))
}

/// Writes `files` into a staged directory, then puts it at `destination`,
/// taking the skill at `target` away when `replacing`, each file it replaces
/// keeping its mode.
fn commit_skill(
    dir: &Path,
    target: &Path,
    destination: &Path,
    files: &[EntryFile],
    replacing: bool,
) -> io::Result<()> {
    let staging = staging_path(dir)?;
    let in_place = replacing && target == destination;
    let previous = replacing.then_some(target);
    let placed = write_tree(&staging, files, previous).and_then(|()| match in_place {
        true => swap(dir, &staging, target),
        false => fs::rename(&staging, destination),
    });
    if let Err(error) = placed {
        remove_quietly(&staging);
        return Err(error);
    }
    match (replacing, in_place) {
        (true, true) => remove_quietly(&staging),
        (true, false) => retire(dir, target)?,
        (false, _) => {}
    }
    Ok(())
}

/// Moves the skill at `target` out of `dir`'s view at once, then deletes it.
fn retire(dir: &Path, target: &Path) -> io::Result<()> {
    let retired = staging_path(dir)?;
    fs::rename(target, &retired)?;
    remove_quietly(&retired);
    Ok(())
}

pub(crate) fn remove_quietly(path: &Path) {
    if let Err(error) = fs::remove_dir_all(path)
        && error.kind() != ErrorKind::NotFound
    {
        tracing::warn!(%error, path = %path.display(), "a staged library directory was not removed");
    }
}

/// Exchanges the directories at `staged` and `target`, so `target` holds
/// the staged one and `staged` the old one, which no reader sees missing.
#[cfg(target_os = "linux")]
pub(crate) fn swap(dir: &Path, staged: &Path, target: &Path) -> io::Result<()> {
    match renameat_with(CWD, staged, CWD, target, RenameFlags::EXCHANGE) {
        Ok(()) => Ok(()),
        Err(error) if error == Errno::INVAL || error == Errno::NOSYS => {
            swap_by_renames(dir, staged, target)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn swap(dir: &Path, staged: &Path, target: &Path) -> io::Result<()> {
    swap_by_renames(dir, staged, target)
}

/// [`swap`] where the file system exchanges nothing: `target` is missing
/// between the two renames, never half written.
fn swap_by_renames(dir: &Path, staged: &Path, target: &Path) -> io::Result<()> {
    let old = staging_path(dir)?;
    fs::rename(target, &old)?;
    if let Err(error) = fs::rename(staged, target) {
        fs::rename(&old, target)?;
        return Err(error);
    }
    fs::rename(&old, staged)
}

/// Creates `root` and writes `files` under it, each a new file with the
/// mode its namesake in `previous` had, else one only its owner reads.
pub(crate) fn write_tree(
    root: &Path,
    files: &[EntryFile],
    previous: Option<&Path>,
) -> io::Result<()> {
    let builder = &mut DirBuilder::new();
    #[cfg(unix)]
    builder.mode(DIRECTORY_MODE);
    builder.create(root)?;
    for file in files {
        let path = root.join(&file.path);
        if let Some(parent) = path.parent() {
            private_dir(parent)?;
        }
        let namesake = previous.map(|previous| previous.join(&file.path));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(file_mode(namesake.as_deref(), file.executable));
        #[cfg(not(unix))]
        let _ = namesake;
        options.open(&path)?.write_all(&file.bytes)?;
    }
    Ok(())
}

/// The hub's id of each hub entry, by its kind and bare name: none until
/// the hub wrote a manifest.
pub(super) struct HubIds(BTreeMap<(Kind, String), String>);

impl HubIds {
    pub(super) fn read(roots: &LibraryRoots) -> Self {
        let manifest = roots
            .hub
            .as_deref()
            .and_then(|root| read_manifest(root).current());
        Self(
            manifest
                .into_iter()
                .flat_map(|manifest| manifest.entries)
                .map(|entry| ((entry.kind, entry.name), entry.id))
                .collect(),
        )
    }

    pub(super) fn get(&self, kind: Kind, name: &str) -> Option<String> {
        self.0.get(&(kind, name.to_owned())).cloned()
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs::{self, Permissions};
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[cfg(unix)]
    use caudra_agent::library::LibraryRoots;
    #[cfg(unix)]
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        EntryFile, Kind, LibraryError, MAX_ENTRY_ID_BYTES, MAX_NAME_BYTES, MAX_SKILL_BYTES, OwnId,
        checked_files, checked_layout, is_entry_name, is_hub_entry_id, renamed_files, revision_of,
    };
    #[cfg(unix)]
    use super::{file_mode, names, unlinked};

    const NAME: &str = "review";
    const RENAMED: &str = "audit";
    const NAME_BYTE: &str = "a";
    const SKILL_TEXT: &str = "---\ndescription: d\n---\nbody\n";
    const NAMED_SKILL_TEXT: &str = "---\nname: review\ndescription: d\n---\nbody\n";
    const OTHER_NAMED_SKILL_TEXT: &str = "---\nname: other\ndescription: d\n---\nbody\n";
    const NAMED_COMMAND_TEXT: &str = "---\nname: review\n---\nReview $ARGUMENTS\n";
    const OTHER_NAMED_COMMAND_TEXT: &str = "---\nname: other\n---\nReview $ARGUMENTS\n";
    const SKILL_FILE_NAME: &str = "SKILL.md";
    const COMMAND_FILE_NAME: &str = "review.md";
    const SCRIPT: &str = "run.sh";
    #[cfg(unix)]
    const SHARED_MODE: u32 = 0o644;
    #[cfg(unix)]
    const SHARED_EXECUTABLE_MODE: u32 = 0o755;
    #[cfg(unix)]
    const OWNER_MODE: u32 = 0o600;
    #[cfg(unix)]
    const OWNER_EXECUTABLE_MODE: u32 = 0o700;
    #[cfg(unix)]
    const CONFIG_DIR: &str = "config";
    #[cfg(unix)]
    const ELSEWHERE_DIR: &str = "elsewhere";
    #[cfg(unix)]
    const PLAIN_DIR: &str = "plain";
    #[cfg(unix)]
    const LINKED_DIR: &str = "linked";
    #[cfg(unix)]
    const MISSING_DIR: &str = "missing";
    #[cfg(unix)]
    const SKILLS_DIR: &str = "skills";
    #[cfg(unix)]
    const PARENT: &str = "..";

    fn file(path: &str, bytes: &[u8]) -> EntryFile {
        EntryFile {
            path: path.to_owned(),
            executable: false,
            bytes: bytes.to_vec(),
        }
    }

    #[test_case("review", true ; "plain")]
    #[test_case("my.skill_2", true ; "dots_and_underscores")]
    #[test_case("", false ; "empty")]
    #[test_case(".hidden", false ; "hidden")]
    #[test_case("..", false ; "parent")]
    #[test_case("a/b", false ; "nested")]
    #[test_case("a\\b", false ; "backslash")]
    #[test_case("hub:review", false ; "hub_scope")]
    #[test_case("trailing.", false ; "trailing_dot")]
    #[test_case("tab\tname", false ; "control_character")]
    fn an_entry_name_is_one_plain_segment(name: &str, expected: bool) {
        assert_eq!(is_entry_name(name), expected);
    }

    #[test_case("own:skill:review", Some((Kind::Skill, NAME)) ; "a_skill")]
    #[test_case("own:profile:review", Some((Kind::Profile, NAME)) ; "a_profile")]
    #[test_case("own:command:review", Some((Kind::Command, NAME)) ; "a_command")]
    #[test_case("own:widget:review", None ; "another_kind")]
    #[test_case("own:skill:..", None ; "a_parent_directory")]
    #[test_case("own:skill:", None ; "no_name")]
    #[test_case("own:skill", None ; "no_separator")]
    #[test_case("lib:skill:review", None ; "another_prefix")]
    fn an_own_id_names_a_kind_and_a_file_name(id: &str, expected: Option<(Kind, &str)>) {
        let parsed = OwnId::parse(id);

        assert_eq!(
            parsed.as_ref().map(|own| (own.kind, own.name.as_str())),
            expected
        );
        assert_eq!(is_hub_entry_id(id), expected.is_some());
        if let Some(own) = parsed {
            assert_eq!(own.to_string(), id);
        }
    }

    #[test]
    fn the_longest_own_id_fits_the_bound() {
        let longest = OwnId {
            kind: Kind::Command,
            name: NAME_BYTE.repeat(MAX_NAME_BYTES),
        };

        assert_eq!(longest.to_string().len(), MAX_ENTRY_ID_BYTES);
    }

    #[test_case(&["SKILL.md", "scripts/run.sh"], true ; "nested_file")]
    #[test_case(&["SKILL.md", "../escape"], false ; "parent_segment")]
    #[test_case(&["SKILL.md", "/etc/passwd"], false ; "absolute")]
    #[test_case(&["SKILL.md", "a//b"], false ; "empty_segment")]
    #[test_case(&["SKILL.md", "./a"], false ; "current_segment")]
    #[test_case(&["SKILL.md", "a", "a/b"], false ; "file_inside_a_file")]
    #[test_case(&["SKILL.md", "SKILL.md"], false ; "duplicate")]
    #[test_case(&["SKILL.md", "C:evil"], false ; "drive_or_stream")]
    fn a_skill_path_stays_inside_its_skill(paths: &[&str], valid: bool) {
        let files = paths
            .iter()
            .map(|path| file(path, SKILL_TEXT.as_bytes()))
            .collect();

        let checked = checked_files(Kind::Skill, NAME, files);

        assert_eq!(
            matches!(checked, Err(LibraryError::InvalidPath)),
            !valid,
            "{checked:?}"
        );
    }

    #[test]
    fn sizes_that_overflow_are_too_large() {
        let layout = [(SKILL_FILE_NAME, u64::MAX), (SCRIPT, MAX_SKILL_BYTES)];

        let checked = checked_layout(Kind::Skill, &layout);

        assert!(
            matches!(checked, Err(LibraryError::TooLarge(Kind::Skill))),
            "{checked:?}"
        );
    }

    #[test_case(Kind::Skill, SKILL_FILE_NAME, NAMED_SKILL_TEXT, true ; "skill_named_alike")]
    #[test_case(Kind::Skill, SKILL_FILE_NAME, OTHER_NAMED_SKILL_TEXT, false ; "skill_named_otherwise")]
    #[test_case(Kind::Command, COMMAND_FILE_NAME, NAMED_COMMAND_TEXT, true ; "command_named_alike")]
    #[test_case(Kind::Command, COMMAND_FILE_NAME, OTHER_NAMED_COMMAND_TEXT, false ; "command_named_otherwise")]
    fn a_frontmatter_name_matches_the_entry(kind: Kind, path: &str, text: &str, valid: bool) {
        let checked = checked_files(kind, NAME, vec![file(path, text.as_bytes())]);

        assert_eq!(
            matches!(checked, Err(LibraryError::NameMismatch)),
            !valid,
            "{checked:?}"
        );
    }

    #[test_case(Kind::Skill, SKILL_FILE_NAME, NAMED_SKILL_TEXT, "---\nname: audit\ndescription: d\n---\nbody\n" ; "skill_named_alike")]
    #[test_case(Kind::Skill, SKILL_FILE_NAME, "---\nname: \"review\"\r\n---\nbody\n", "---\nname: audit\r\n---\nbody\n" ; "skill_quoted_with_crlf")]
    #[test_case(Kind::Skill, SKILL_FILE_NAME, OTHER_NAMED_SKILL_TEXT, OTHER_NAMED_SKILL_TEXT ; "skill_named_otherwise")]
    #[test_case(Kind::Skill, SKILL_FILE_NAME, "---\ndescription: d\n---\nname: review\n", "---\ndescription: d\n---\nname: review\n" ; "name_after_the_frontmatter")]
    #[test_case(Kind::Skill, SCRIPT, NAMED_SKILL_TEXT, NAMED_SKILL_TEXT ; "skill_file_other_than_skill_md")]
    #[test_case(Kind::Command, COMMAND_FILE_NAME, NAMED_COMMAND_TEXT, "---\nname: audit\n---\nReview $ARGUMENTS\n" ; "command_named_alike")]
    #[test_case(Kind::Profile, COMMAND_FILE_NAME, NAMED_COMMAND_TEXT, NAMED_COMMAND_TEXT ; "profile")]
    fn a_rename_renames_the_frontmatter_name(kind: Kind, path: &str, text: &str, expected: &str) {
        let renamed = renamed_files(kind, NAME, RENAMED, vec![file(path, text.as_bytes())]);

        assert_eq!(renamed, [file(path, expected.as_bytes())]);
    }

    #[test]
    fn a_revision_ignores_the_order_files_arrive_in() {
        let first = file("a", b"1");
        let second = file("b", b"2");

        assert_eq!(
            revision_of(Kind::Skill, NAME, &[first.clone(), second.clone()]),
            revision_of(Kind::Skill, NAME, &[second, first])
        );
    }

    #[test]
    fn a_revision_changes_with_the_executable_bit() {
        let plain = file(SCRIPT, b"echo");
        let executable = EntryFile {
            executable: true,
            ..plain.clone()
        };

        assert_ne!(
            revision_of(Kind::Skill, NAME, &[plain]),
            revision_of(Kind::Skill, NAME, &[executable])
        );
    }

    #[test_case(Kind::Skill, RENAMED ; "a_rename")]
    #[test_case(Kind::Command, NAME ; "another_kind")]
    fn a_revision_changes_with_the_name_and_kind(kind: Kind, name: &str) {
        let files = [file(SKILL_FILE_NAME, SKILL_TEXT.as_bytes())];

        assert_ne!(
            revision_of(Kind::Skill, NAME, &files),
            revision_of(kind, name, &files)
        );
    }

    #[cfg(unix)]
    #[test_case(None, false, OWNER_MODE ; "a_new_file")]
    #[test_case(None, true, OWNER_EXECUTABLE_MODE ; "a_new_script")]
    #[test_case(Some(SHARED_MODE), false, SHARED_MODE ; "a_replaced_file")]
    #[test_case(Some(SHARED_MODE), true, SHARED_EXECUTABLE_MODE ; "a_file_made_a_script")]
    #[test_case(Some(SHARED_EXECUTABLE_MODE), false, SHARED_MODE ; "a_script_made_a_file")]
    #[test_case(Some(OWNER_MODE), true, OWNER_EXECUTABLE_MODE ; "a_private_file_made_a_script")]
    fn a_write_never_widens_a_mode(previous: Option<u32>, executable: bool, expected: u32) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(SCRIPT);
        if let Some(mode) = previous {
            fs::write(&path, SKILL_TEXT).unwrap();
            fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
        }

        assert_eq!(
            file_mode(previous.map(|_| path.as_path()), executable),
            expected
        );
    }

    #[cfg(unix)]
    #[test_case(&[PLAIN_DIR, SKILLS_DIR], false, true ; "a_plain_directory")]
    #[test_case(&[LINKED_DIR, SKILLS_DIR], false, false ; "through_a_link")]
    #[test_case(&[PLAIN_DIR, PARENT, LINKED_DIR, SKILLS_DIR], false, false ; "climbing_back_through_a_link")]
    #[test_case(&[MISSING_DIR, SKILLS_DIR], true, true ; "a_missing_directory_a_write_creates")]
    #[test_case(&[LINKED_DIR, MISSING_DIR], true, false ; "a_missing_directory_through_a_link")]
    fn a_personal_directory_is_refused_through_a_link(parts: &[&str], missing: bool, taken: bool) {
        let root = TempDir::new().unwrap();
        let config = root.path().join(CONFIG_DIR);
        let elsewhere = root.path().join(ELSEWHERE_DIR);
        for dir in [config.join(PLAIN_DIR), elsewhere.join(SKILLS_DIR)] {
            fs::create_dir_all(dir.join(SKILLS_DIR)).unwrap();
        }
        symlink(&elsewhere, config.join(LINKED_DIR)).unwrap();
        let roots = LibraryRoots {
            config: Some(config.clone()),
            home: None,
            hub: None,
        };
        let dir = parts.iter().fold(config, |dir, part| dir.join(part));

        let checked = unlinked(&dir, &roots, missing);

        assert_eq!(checked.is_ok(), taken, "{checked:?}");
        if !taken {
            assert!(
                matches!(checked, Err(LibraryError::LinkedDirectory)),
                "{checked:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_that_does_not_list_is_an_error_and_a_missing_one_lists_none() {
        let root = TempDir::new().unwrap();
        let file = root.path().join(SCRIPT);
        fs::write(&file, SKILL_TEXT).unwrap();

        assert_eq!(
            names(Kind::Skill, &root.path().join(MISSING_DIR)).unwrap(),
            Vec::<String>::new()
        );
        assert!(names(Kind::Skill, &file).is_err());
    }
}
