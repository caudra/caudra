//! The node's library on disk: its own skills, profiles and commands, and the
//! copies its hub assigned it. A write lands whole or not at all: a skill is
//! staged beside its directory and renamed into place, a profile or command
//! is written to a temporary file and renamed over its own. Nothing here
//! follows a symlink inside an entry or writes one.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use caudra_agent::command::command_description;
use caudra_agent::library::LibraryRoots;
use caudra_agent::prompt::profile::{
    MAX_PROFILE_BYTES, PROFILE_EXTENSION, PromptProfileError, parse_profile, validate_profile_name,
};
use caudra_agent::tools::native::skill::{SKILL_FILE, parse_frontmatter};
use caudra_storage::hub_managed::{self, MANIFEST_FILE};
use caudra_storage::{StorageError, atomic_write_permissions};
#[cfg(target_os = "linux")]
use rustix::fs::{CWD, RenameFlags, renameat_with};
#[cfg(target_os = "linux")]
use rustix::io::Errno;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

pub(super) const MAX_SKILL_FILES: usize = 256;
pub(super) const MAX_SKILL_BYTES: u64 = 8 * 1024 * 1024;
pub(super) const MAX_COMMAND_BYTES: u64 = 256 * 1024;
const MAX_NAME_BYTES: usize = 128;
const MAX_PATH_BYTES: usize = 1024;
const PATH_SEPARATOR: char = '/';
const CURRENT_DIRECTORY: &str = ".";
const PARENT_DIRECTORY: &str = "..";
const HIDDEN_PREFIX: char = '.';
const EXTENSION_SEPARATOR: char = '.';
/// What a Windows file name may not end in.
const TRAILING_REFUSED: [char; 2] = [' ', '.'];
const SEGMENT_REFUSED: [char; 3] = [PATH_SEPARATOR, '\\', ':'];
/// What a staged or retired skill directory is called, beside the directory
/// its kind lives in. Loaders and listings skip hidden names.
const STAGING_PREFIX: &str = ".caudra-library-";
const DESCRIPTION_FIELD: &str = "description";
#[cfg(unix)]
const FILE_MODE: u32 = 0o644;
#[cfg(unix)]
const EXECUTABLE_MODE: u32 = 0o755;
#[cfg(unix)]
const EXECUTABLE_BITS: u32 = 0o111;
#[cfg(not(unix))]
const FILE_MODE: u32 = 0;
const SKILL_KIND: &str = "skill";
const PROFILE_KIND: &str = "profile";
const COMMAND_KIND: &str = "command";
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
const WRITE_FAILED: &str = "The node could not change its library";
const UNREADABLE_MANIFEST: &str = "the hub-managed manifest does not parse";

/// Held by every write, so two of them never interleave in one process.
static WRITES: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Skill,
    Profile,
    Command,
}

impl Kind {
    pub(super) const ALL: [Self; 3] = [Self::Skill, Self::Profile, Self::Command];

    /// The kind a route's `{kind}` segment names.
    pub(super) fn from_segment(segment: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.segment() == segment)
    }

    pub(super) fn segment(self) -> &'static str {
        match self {
            Self::Skill => SKILLS_SEGMENT,
            Self::Profile => PROFILES_SEGMENT,
            Self::Command => COMMANDS_SEGMENT,
        }
    }

    /// How the hub-managed manifest names the kind.
    fn manifest_kind(self) -> &'static str {
        match self {
            Self::Skill => SKILL_KIND,
            Self::Profile => PROFILE_KIND,
            Self::Command => COMMAND_KIND,
        }
    }

    fn hub_dir(self) -> &'static str {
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

    fn is_single_file(self) -> bool {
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

fn too_large(kind: Kind) -> &'static str {
    match kind {
        Kind::Skill => SKILL_TOO_LARGE,
        Kind::Profile => PROFILE_TOO_LARGE,
        Kind::Command => COMMAND_TOO_LARGE,
    }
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
    pub(super) fn is_binary(&self) -> bool {
        self.bytes.contains(&0) || std::str::from_utf8(&self.bytes).is_err()
    }
}

/// One entry as it reads on disk, by the name its file or directory carries.
#[derive(Debug)]
pub(crate) struct Entry {
    pub name: String,
    pub files: Vec<EntryFile>,
    /// The entry is a symbolic link, or a skill holds one, which is never
    /// followed.
    pub symlink: bool,
    /// Past the limits of its kind, so `files` holds only what fit.
    pub oversized: bool,
}

impl Entry {
    pub(super) fn revision(&self) -> String {
        revision_of(&self.files)
    }

    /// What the entry's description says, and why it would not load, as the
    /// session's loaders read it.
    pub(super) fn summary(&self, kind: Kind) -> (Option<String>, Option<String>) {
        if self.symlink {
            return (None, Some(SYMLINK.to_owned()));
        }
        if self.oversized {
            return (None, Some(too_large(kind).to_owned()));
        }
        match describe(kind, &self.name, &self.files) {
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

pub(super) fn own_dir(kind: Kind, roots: &LibraryRoots) -> Option<PathBuf> {
    selection(kind, roots).existing()
}

pub(super) fn hub_dir(kind: Kind, roots: &LibraryRoots) -> Option<PathBuf> {
    roots.hub.as_ref().map(|hub| hub.join(kind.hub_dir()))
}

/// Whether `name` is an entry name a write may use, and so one the audit
/// may name.
pub(super) fn is_entry_name(name: &str) -> bool {
    name.len() <= MAX_NAME_BYTES
        && is_path_segment(name)
        && !name.starts_with(HIDDEN_PREFIX)
        && !name.ends_with(TRAILING_REFUSED)
}

fn checked_name(kind: Kind, name: &str) -> Result<(), LibraryError> {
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

fn single_file_name(name: &str) -> String {
    format!("{name}{EXTENSION_SEPARATOR}{PROFILE_EXTENSION}")
}

fn entry_path(kind: Kind, dir: &Path, name: &str) -> PathBuf {
    match kind.is_single_file() {
        true => dir.join(single_file_name(name)),
        false => dir.join(name),
    }
}

/// Every entry of `kind` in `dir`, by name.
pub(super) fn list(kind: Kind, dir: &Path) -> Vec<Entry> {
    let Ok(children) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<Entry> = children
        .flatten()
        .filter_map(|child| {
            let file_name = child
                .file_name()
                .into_string()
                .ok()
                .filter(|file_name| !file_name.starts_with(HIDDEN_PREFIX))?;
            let name = match kind.is_single_file() {
                true => file_name
                    .strip_suffix(PROFILE_EXTENSION)?
                    .strip_suffix(EXTENSION_SEPARATOR)?
                    .to_owned(),
                false => file_name,
            };
            read(kind, dir, &name)
                .inspect_err(|error| {
                    tracing::warn!(%error, kind = kind.segment(), name, dir = %dir.display(), "a library entry did not read");
                })
                .ok()
                .flatten()
        })
        .collect();
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    entries
}

/// The entry `name` of `kind` in `dir`, `None` when there is none.
pub(super) fn read(kind: Kind, dir: &Path, name: &str) -> io::Result<Option<Entry>> {
    let path = entry_path(kind, dir, name);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut entry = Entry {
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
fn read_bounded(path: &Path, limit: u64) -> io::Result<(Vec<u8>, bool)> {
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

/// The digest of `files`, in path order: what an `If-Match` names.
pub(crate) fn revision_of(files: &[EntryFile]) -> String {
    let mut sorted: Vec<&EntryFile> = files.iter().collect();
    sorted.sort_by(|left, right| left.path.cmp(&right.path));
    let mut digest = Sha256::new();
    for file in sorted {
        digest.update(file.path.as_bytes());
        digest.update([0, u8::from(file.executable)]);
        digest.update((file.bytes.len() as u64).to_le_bytes());
        digest.update(&file.bytes);
    }
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The description of the entry `files` make, or why the session's loader
/// would skip or refuse it.
fn describe(kind: Kind, name: &str, files: &[EntryFile]) -> Result<Option<String>, LibraryError> {
    match kind {
        Kind::Skill => {
            let skill_file = files
                .iter()
                .find(|file| file.path == SKILL_FILE)
                .ok_or(LibraryError::InvalidSkill)?;
            let text = std::str::from_utf8(&skill_file.bytes).map_err(|_| LibraryError::NotText)?;
            let (frontmatter, body) = parse_frontmatter(text);
            if body.is_empty() {
                return Err(LibraryError::InvalidSkill);
            }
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
            let text = std::str::from_utf8(&file.bytes).map_err(|_| LibraryError::NotText)?;
            command_description(text)
                .map(|description| Some(description).filter(|text| !text.is_empty()))
                .ok_or(LibraryError::EmptyCommand)
        }
    }
}

/// `files` as the entry `name` of `kind` keeps them, or why they do not fit.
fn checked_files(
    kind: Kind,
    name: &str,
    mut files: Vec<EntryFile>,
) -> Result<Vec<EntryFile>, LibraryError> {
    if kind.is_single_file() {
        let [file] = files.as_mut_slice() else {
            return Err(LibraryError::OneFile);
        };
        file.path = single_file_name(name);
        file.executable = false;
    } else {
        if files.len() > MAX_SKILL_FILES {
            return Err(LibraryError::TooManyFiles);
        }
        let paths: BTreeSet<&str> = files.iter().map(|file| file.path.as_str()).collect();
        let valid = paths.len() == files.len()
            && paths.iter().all(|path| {
                path.len() <= MAX_PATH_BYTES
                    && path.split(PATH_SEPARATOR).all(is_path_segment)
                    && !ancestors(path).any(|ancestor| paths.contains(ancestor))
            });
        if !valid {
            return Err(LibraryError::InvalidPath);
        }
    }
    let total: u64 = files.iter().map(|file| file.bytes.len() as u64).sum();
    if total > kind.max_bytes() {
        return Err(LibraryError::TooLarge(kind));
    }
    describe(kind, name, &files)?;
    Ok(files)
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
    let files = checked_files(kind, &final_name, files)?;
    let _writing = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = match precondition {
        Precondition::Absent => writable_dir(kind, roots)?,
        Precondition::Revision(_) => own_dir(kind, roots).ok_or(LibraryError::NotFound)?,
    };
    let dir = fs::canonicalize(&dir)?;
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
            atomic_write_permissions(&destination, &files[0].bytes, FILE_MODE)?;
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
        name: final_name,
        revision: revision_of(&files),
    })
}

/// Deletes one of the user's own entries while it is at `expected`.
pub(crate) fn delete(
    roots: &LibraryRoots,
    kind: Kind,
    name: &str,
    expected: &str,
) -> Result<(), LibraryError> {
    checked_name(kind, name)?;
    let _writing = WRITES.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = fs::canonicalize(own_dir(kind, roots).ok_or(LibraryError::NotFound)?)?;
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

fn exists(path: &Path) -> io::Result<bool> {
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
        fs::create_dir_all(&path)?;
        tracing::info!(kind = kind.segment(), dir = %path.display(), "created a library directory");
    }
    Ok(path)
}

/// A fresh path beside `dir`, where no loader of `dir` looks.
fn staging_path(dir: &Path) -> io::Result<PathBuf> {
    let parent = dir.parent().unwrap_or(dir);
    let suffix = getrandom::u64().map_err(io::Error::other)?;
    Ok(parent.join(format!("{STAGING_PREFIX}{suffix:016x}")))
}

/// Writes `files` into a staged directory, then puts it at `destination`,
/// taking the skill at `target` away when `replacing`.
fn commit_skill(
    dir: &Path,
    target: &Path,
    destination: &Path,
    files: &[EntryFile],
    replacing: bool,
) -> io::Result<()> {
    let staging = staging_path(dir)?;
    let in_place = replacing && target == destination;
    let placed = write_tree(&staging, files).and_then(|()| match in_place {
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

fn remove_quietly(path: &Path) {
    if let Err(error) = fs::remove_dir_all(path)
        && error.kind() != ErrorKind::NotFound
    {
        tracing::warn!(%error, path = %path.display(), "a staged library directory was not removed");
    }
}

/// Exchanges the directories at `staged` and `target`, so `target` holds
/// the staged one and `staged` the old one, which no reader sees missing.
#[cfg(target_os = "linux")]
fn swap(dir: &Path, staged: &Path, target: &Path) -> io::Result<()> {
    match renameat_with(CWD, staged, CWD, target, RenameFlags::EXCHANGE) {
        Ok(()) => Ok(()),
        Err(error) if error == Errno::INVAL || error == Errno::NOSYS => {
            swap_by_renames(dir, staged, target)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(target_os = "linux"))]
fn swap(dir: &Path, staged: &Path, target: &Path) -> io::Result<()> {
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

/// Creates `root` and writes `files` under it, each a new file.
fn write_tree(root: &Path, files: &[EntryFile]) -> io::Result<()> {
    fs::create_dir(root)?;
    for file in files {
        let path = root.join(&file.path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(match file.executable {
            true => EXECUTABLE_MODE,
            false => FILE_MODE,
        });
        options.open(&path)?.write_all(&file.bytes)?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Manifest {
    #[serde(default)]
    entries: Vec<ManifestEntry>,
}

#[derive(Deserialize)]
struct ManifestEntry {
    id: String,
    kind: String,
    name: String,
}

/// The hub's id of each hub entry, by its manifest kind and bare name: none
/// until the hub wrote a manifest.
pub(super) struct HubIds(BTreeMap<(String, String), String>);

impl HubIds {
    pub(super) fn read(roots: &LibraryRoots) -> Self {
        let Some(path) = roots.hub.as_ref().map(|hub| hub.join(MANIFEST_FILE)) else {
            return Self(BTreeMap::new());
        };
        let manifest = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Manifest>(&bytes)
                .inspect_err(|error| {
                    tracing::warn!(%error, path = %path.display(), "{UNREADABLE_MANIFEST}");
                })
                .ok(),
            Err(_) => None,
        };
        Self(
            manifest
                .into_iter()
                .flat_map(|manifest| manifest.entries)
                .map(|entry| ((entry.kind, entry.name), entry.id))
                .collect(),
        )
    }

    pub(super) fn get(&self, kind: Kind, name: &str) -> Option<String> {
        self.0
            .get(&(kind.manifest_kind().to_owned(), name.to_owned()))
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const SKILL_TEXT: &str = "---\ndescription: d\n---\nbody\n";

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

        let checked = checked_files(Kind::Skill, "review", files);

        assert_eq!(
            matches!(checked, Err(LibraryError::InvalidPath)),
            !valid,
            "{checked:?}"
        );
    }

    #[test]
    fn a_revision_ignores_the_order_files_arrive_in() {
        let first = file("a", b"1");
        let second = file("b", b"2");

        assert_eq!(
            revision_of(&[first.clone(), second.clone()]),
            revision_of(&[second, first])
        );
    }

    #[test]
    fn a_revision_changes_with_the_executable_bit() {
        let plain = file("run.sh", b"echo");
        let executable = EntryFile {
            executable: true,
            ..plain.clone()
        };

        assert_ne!(revision_of(&[plain]), revision_of(&[executable]));
    }
}
