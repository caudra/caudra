use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File};
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use std::io::Write;
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use ignore::{DirEntry, WalkBuilder};
use serde::Serialize;
use tracing::warn;

use super::read::{self, SaveError};

pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// The largest Excalidraw drawing the workbench reads or writes. A drawing keeps its images inside
/// the file, so it may hold more than [`MAX_FILE_BYTES`].
pub const MAX_DRAWING_BYTES: u64 = 16 * 1024 * 1024;
/// The largest `.cgraph` graph read from a commit, the same cap the graph engine holds a file to.
pub const MAX_GRAPH_BYTES: u64 = 20_000_000;
pub const MAX_UPLOAD_BYTES: u64 = 1 << 30;
const DRAWING_EXTENSION: &str = "excalidraw";
pub const MAX_TREE_ENTRIES: usize = 10_000;
const INVALID_PATH: &str =
    "Use a relative path without dot components, .git entries, or names starting with .caudra-tmp-";
const TOO_LARGE: &str = "File exceeds the 8 MiB limit";
const DRAWING_TOO_LARGE: &str = "Drawing exceeds the 16 MiB limit";
const UPLOAD_TOO_LARGE: &str = "File exceeds the 1 GiB upload limit";
pub(crate) const NOT_A_FILE: &str =
    "A folder or special file is already there, and only files can be replaced";
const PARENT_IS_FILE: &str = "A file is already there where the path needs a folder";
pub(crate) const TEMPORARY_PREFIX: &str = ".caudra-tmp-";
const BINARY: &str = "Binary files cannot be edited as text";
const GIT_DIR: &str = ".git";
/// How many folders deep [`Root::delete_tree`] and [`Root::copy`] go, so a hostile tree cannot
/// run the recursion out of stack.
const MAX_TREE_DEPTH: usize = 256;
const TOO_DEEP: &str = "Folders nested more than 256 levels deep cannot be copied or deleted here";
const NOT_COPYABLE: &str = "Only files, folders and links can be copied";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{INVALID_PATH}")]
    Path,
    #[error("{BINARY}")]
    Binary,
    #[error("The symlink target is outside the worktree or inside .git")]
    Escape,
    #[error("The symlink target does not exist")]
    Dangling,
    #[error("An entry cannot go onto itself, into itself, or over a folder that holds it")]
    Contained,
    #[error("{TOO_LARGE}")]
    TooLarge,
    #[error("{DRAWING_TOO_LARGE}")]
    DrawingTooLarge,
    #[error("{UPLOAD_TOO_LARGE}")]
    UploadTooLarge,
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Save(#[from] SaveError),
}

/// The most bytes a file named `relative` may hold when the workbench reads or writes it whole:
/// [`MAX_DRAWING_BYTES`] for an `.excalidraw` drawing, else [`MAX_FILE_BYTES`]. [`Root`] holds a
/// link to the lower bound of its own name and its target's.
pub fn file_limit(relative: &str) -> u64 {
    Bound::named(Path::new(relative)).bytes()
}

/// The refusal of a file named `relative` past its [`file_limit`].
pub fn too_large(relative: &str) -> Error {
    Bound::named(Path::new(relative)).exceeded()
}

/// How many bytes a file the workbench reads or writes whole may hold, the lower first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Bound {
    File,
    Drawing,
}

impl Bound {
    fn named(path: &Path) -> Self {
        let drawing = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case(DRAWING_EXTENSION));
        if drawing { Self::Drawing } else { Self::File }
    }

    /// The bound of the file named `relative` that resolves to `target`: a drawing's only when both
    /// names are a drawing's, so a link never lends a drawing's bound to another file, nor takes one
    /// from the drawing it leads to.
    fn of(relative: &str, target: &Path) -> Self {
        Self::named(Path::new(relative)).min(Self::named(target))
    }

    fn bytes(self) -> u64 {
        match self {
            Self::File => MAX_FILE_BYTES,
            Self::Drawing => MAX_DRAWING_BYTES,
        }
    }

    fn exceeded(self) -> Error {
        match self {
            Self::File => Error::TooLarge,
            Self::Drawing => Error::DrawingTooLarge,
        }
    }
}

pub struct Root {
    path: PathBuf,
}

pub struct Entry {
    pub path: String,
    pub kind: EntryKind,
    pub symlink: bool,
    pub bytes: u64,
    /// When the entry, or the target of a link, last changed, in milliseconds
    /// since the Unix epoch, where the platform reports it.
    pub modified_ms: Option<u64>,
    pub ignored: bool,
}

/// An entry [`Root::walk`] found, by its path under the walked directory.
#[derive(Debug, PartialEq, Eq)]
pub struct Walked {
    pub path: String,
    pub kind: WalkedKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WalkedKind {
    Directory,
    File,
    Symlink,
}

/// What an upload to a path would meet there.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Free,
    /// A file, which the upload can replace.
    Exists,
    /// Something the upload can never write over, and why.
    Blocked(String),
}

#[derive(Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Directory,
    File,
    Unknown,
}

impl Root {
    pub fn new(path: &Path) -> Result<Self, Error> {
        let path = path.canonicalize()?;
        if !path.is_dir() {
            return Err(Error::Path);
        }
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The entries of the directory `relative`, ignored ones too, each saying
    /// whether the ignore rules leave it out. Everything below an ignored
    /// directory is ignored.
    pub fn tree(&self, relative: &str) -> Result<(Vec<Entry>, bool), Error> {
        let path = self.resolve(relative)?;
        if !path.is_dir() {
            return Err(io::Error::from(io::ErrorKind::NotADirectory).into());
        }
        let inherited = self.ignored(relative);
        let visible: HashSet<OsString> = match inherited {
            true => HashSet::new(),
            false => listed(&path).collect(),
        };
        let mut entries = Vec::new();
        let mut truncated = false;
        for entry in shown(&path, true).max_depth(Some(1)).build() {
            let entry = entry.map_err(io::Error::other)?;
            if entry.depth() == 0 {
                continue;
            }
            let Some(name) = entry.path().file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let child = if relative.is_empty() {
                name.to_owned()
            } else {
                format!("{relative}/{name}")
            };
            if validate(&child).is_err() {
                continue;
            }
            if entries.len() == MAX_TREE_ENTRIES {
                truncated = true;
                break;
            }
            let metadata = fs::symlink_metadata(entry.path())?;
            let symlink = metadata.file_type().is_symlink();
            let ignored = inherited
                || !visible.contains(entry.file_name())
                || (symlink && self.ignored(&child));
            let target = if symlink {
                self.resolve(&child)
                    .ok()
                    .and_then(|path| fs::metadata(path).ok())
            } else {
                Some(metadata)
            };
            let modified_ms = target.as_ref().and_then(modified_ms);
            let (kind, bytes) = match target {
                Some(meta) if meta.is_dir() => (EntryKind::Directory, meta.len()),
                Some(meta) if meta.is_file() => (EntryKind::File, meta.len()),
                _ => (EntryKind::Unknown, 0),
            };
            entries.push(Entry {
                path: child,
                kind,
                symlink,
                bytes,
                modified_ms,
                ignored,
            });
        }
        entries.sort_by(|a, b| a.kind.cmp(&b.kind).then(a.path.cmp(&b.path)));
        Ok((entries, truncated))
    }

    /// Every entry under the directory `relative`, ignored ones only with
    /// `include_ignored` and never `.git`, at any depth, parents before
    /// children, with paths relative to that directory. Links are listed,
    /// never followed, and other special files are left out.
    pub fn walk(
        &self,
        relative: &str,
        include_ignored: bool,
    ) -> Result<impl Iterator<Item = Result<Walked, Error>>, Error> {
        let start = self.resolve(relative)?;
        if !start.is_dir() {
            return Err(io::Error::from(io::ErrorKind::NotADirectory).into());
        }
        let base = relative.to_owned();
        let entries = shown(&start, include_ignored)
            .filter_entry(|entry| {
                let name = entry.file_name();
                !name.eq_ignore_ascii_case(GIT_DIR)
                    && !name
                        .to_str()
                        .is_some_and(|name| name.starts_with(TEMPORARY_PREFIX))
            })
            .build()
            .filter_map(move |entry| {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => return Some(Err(io::Error::other(error).into())),
                };
                let kind = match entry.file_type() {
                    Some(kind) if kind.is_symlink() => WalkedKind::Symlink,
                    Some(kind) if kind.is_dir() => WalkedKind::Directory,
                    Some(kind) if kind.is_file() => WalkedKind::File,
                    _ => return None,
                };
                let path = entry
                    .path()
                    .strip_prefix(&start)
                    .ok()?
                    .to_str()?
                    .replace('\\', "/");
                let full = if base.is_empty() {
                    path.clone()
                } else {
                    format!("{base}/{path}")
                };
                (!path.is_empty() && validate(&full).is_ok()).then_some(Ok(Walked { path, kind }))
            });
        Ok(entries)
    }

    pub fn resolve(&self, relative: &str) -> Result<PathBuf, Error> {
        let entry = self.entry_path(relative)?;
        self.canonical(&entry)
    }

    /// Whether the ignore rules leave out `relative` or a folder above it,
    /// as written or, for a link, where it leads.
    pub fn ignored(&self, relative: &str) -> bool {
        if self.ignored_as_written(relative) {
            return true;
        }
        let Ok(path) = self.resolve(relative) else {
            return false;
        };
        self.inside(&path)
            .is_some_and(|inside| inside != relative && self.ignored_as_written(&inside))
    }

    /// One walk down the folders on the way to `relative`, so each folder's
    /// ignore files are read once: an existing entry it never reaches is
    /// ignored.
    fn ignored_as_written(&self, relative: &str) -> bool {
        let target = self.path.join(relative);
        let along = target.clone();
        let reached: HashSet<PathBuf> = shown(&self.path, false)
            .follow_links(true)
            .filter_entry(move |entry| along.starts_with(entry.path()))
            .build()
            .filter_map(Result::ok)
            .map(DirEntry::into_path)
            .collect();
        target
            .ancestors()
            .take_while(|path| *path != self.path)
            .any(|path| fs::symlink_metadata(path).is_ok() && !reached.contains(path))
    }

    pub fn entry_path(&self, relative: &str) -> Result<PathBuf, Error> {
        validate(relative)?;
        let mut path = self.path.clone();
        let mut parts = relative
            .split('/')
            .filter(|part| !part.is_empty())
            .peekable();
        while let Some(name) = parts.next() {
            path.push(name);
            if parts.peek().is_some() {
                path = self.canonical(&path)?;
            }
        }
        Ok(path)
    }

    fn canonical(&self, path: &Path) -> Result<PathBuf, Error> {
        match path.canonicalize() {
            Ok(resolved) => {
                let relative = resolved
                    .strip_prefix(&self.path)
                    .map_err(|_| Error::Escape)?;
                validate(&relative.to_str().ok_or(Error::Path)?.replace('\\', "/"))
                    .map_err(|_| Error::Escape)?;
                Ok(resolved)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && path != self.path => {
                if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
                    return Err(Error::Dangling);
                }
                let parent = self.canonical(path.parent().ok_or(Error::Path)?)?;
                Ok(parent.join(path.file_name().ok_or(Error::Path)?))
            }
            Err(error) => Err(error.into()),
        }
    }

    pub fn open(&self, relative: &str) -> Result<File, Error> {
        let path = self.resolve(relative)?;
        if relative.is_empty() {
            return Err(Error::Path);
        }
        open_no_follow(&path)
    }

    pub fn read(&self, relative: &str) -> Result<Vec<u8>, Error> {
        self.read_within(relative, |_| Bound::File)
    }

    /// [`Root::read`] up to the [`file_limit`] of `relative` and of the file it resolves to, so a
    /// drawing may hold more.
    pub fn read_whole(&self, relative: &str) -> Result<Vec<u8>, Error> {
        self.read_within(relative, |target| Bound::of(relative, target))
    }

    fn read_within(
        &self,
        relative: &str,
        bound: impl FnOnce(&Path) -> Bound,
    ) -> Result<Vec<u8>, Error> {
        let path = self.resolve(relative)?;
        if relative.is_empty() {
            return Err(Error::Path);
        }
        read_resolved(&path, bound(&path))
    }

    /// [`Root::read`] of the file `relative` resolves to, `None` unless
    /// `accept` takes that file's root-relative path. The file read is the one
    /// `accept` saw, never resolved again.
    pub fn read_accepted(
        &self,
        relative: &str,
        accept: impl FnOnce(&str) -> bool,
    ) -> Result<Option<Vec<u8>>, Error> {
        let path = self.resolve(relative)?;
        if relative.is_empty() {
            return Err(Error::Path);
        }
        if !self.inside(&path).is_some_and(|inside| accept(&inside)) {
            return Ok(None);
        }
        read_resolved(&path, Bound::File).map(Some)
    }

    fn inside(&self, path: &Path) -> Option<String> {
        path.strip_prefix(&self.path)
            .ok()
            .and_then(Path::to_str)
            .map(|inside| inside.replace('\\', "/"))
    }

    pub fn read_link(&self, relative: &str) -> Result<Vec<u8>, Error> {
        let path = self.entry_path(relative)?;
        #[cfg(unix)]
        {
            Ok(unix::read_link(&path)?)
        }
        #[cfg(not(unix))]
        {
            Ok(fs::read_link(path)?.as_os_str().as_encoded_bytes().to_vec())
        }
    }

    pub fn write(&self, relative: &str, contents: &str, expected: &str) -> Result<(), Error> {
        self.replace_bytes(relative, contents.as_bytes(), expected.as_bytes())
    }

    /// Writes `contents` over the file at `relative` only while it holds
    /// exactly `expected`, checked again right before the file is atomically
    /// replaced, so another write landing in between is refused as
    /// [`SaveError::Stale`] instead of lost. `contents` and the file are
    /// bounded as [`Root::read_whole`] bounds what it returns, so any file a
    /// caller could read can be compared whole.
    pub fn replace_bytes(
        &self,
        relative: &str,
        contents: &[u8],
        expected: &[u8],
    ) -> Result<(), Error> {
        let path = self.resolve(relative)?;
        if relative.is_empty() {
            return Err(Error::Path);
        }
        let bound = Bound::of(relative, &path);
        if contents.len() as u64 > bound.bytes() {
            return Err(bound.exceeded());
        }
        read::replace_snapshot(&path, contents, expected, bound.bytes(), None, || false)?;
        Ok(())
    }

    pub fn create(&self, relative: &str, directory: bool) -> Result<(), Error> {
        let path = self.entry_path(relative)?;
        if relative.is_empty() {
            return Err(Error::Path);
        }
        #[cfg(unix)]
        unix::create(&path, directory)?;
        #[cfg(not(unix))]
        if directory {
            fs::create_dir(path)?;
        } else {
            create_new(&path)?;
        }
        Ok(())
    }

    /// Creates `relative` holding `contents`, never replacing an entry already
    /// there, and bounded as [`Root::read_whole`] would read it. On Linux and macOS the file
    /// appears whole or not at all.
    pub fn create_file(&self, relative: &str, contents: &str) -> Result<(), Error> {
        let path = self.entry_path(relative)?;
        if relative.is_empty() {
            return Err(Error::Path);
        }
        let bound = Bound::of(relative, &path);
        if contents.len() as u64 > bound.bytes() {
            return Err(bound.exceeded());
        }
        if contents.contains('\0') {
            return Err(Error::Binary);
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        unix::create_file(&path, contents.as_bytes())?;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let mut file = create_new(&path)?;
            if let Err(error) = file
                .write_all(contents.as_bytes())
                .and_then(|()| file.sync_all())
            {
                let _ = fs::remove_file(&path);
                return Err(error.into());
            }
        }
        Ok(())
    }

    /// Writes what `reader` holds to `relative`, creating the folders above it,
    /// and answers how many bytes it wrote. The file appears whole or not at
    /// all. With `replace` it may take the place of a file, never of anything
    /// else. A reader past [`MAX_UPLOAD_BYTES`] leaves nothing behind.
    pub fn upload(&self, relative: &str, reader: impl Read, replace: bool) -> Result<u64, Error> {
        self.upload_within(relative, reader, replace, MAX_UPLOAD_BYTES)
    }

    fn upload_within(
        &self,
        relative: &str,
        mut reader: impl Read,
        replace: bool,
        limit: u64,
    ) -> Result<u64, Error> {
        if relative.is_empty() {
            return Err(Error::Path);
        }
        self.create_parents(relative)?;
        let path = self.entry_path(relative)?;
        if replace && fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.is_file()) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, NOT_A_FILE).into());
        }
        let mut written = 0;
        let copy = |file: &mut File| {
            written = io::copy(&mut reader.by_ref().take(limit + 1), file)?;
            if written > limit {
                return Err(io::Error::from(io::ErrorKind::FileTooLarge));
            }
            Ok(())
        };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let installed = unix::upload(&path, copy, replace);
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let installed = (|| {
            let mut copy = copy;
            let mut temporary = tempfile::Builder::new()
                .prefix(TEMPORARY_PREFIX)
                .tempfile_in(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
            copy(temporary.as_file_mut())?;
            temporary.as_file().sync_all()?;
            let persisted = if replace {
                temporary.persist(&path)
            } else {
                temporary.persist_noclobber(&path)
            };
            persisted.map(drop).map_err(|error| error.error)
        })();
        installed.map_err(|error| match error.kind() {
            io::ErrorKind::FileTooLarge => Error::UploadTooLarge,
            _ => error.into(),
        })?;
        Ok(written)
    }

    /// What [`Root::upload`] would meet at `relative`, without writing.
    pub fn upload_target(&self, relative: &str) -> Target {
        if relative.is_empty() {
            return Target::Blocked(INVALID_PATH.to_owned());
        }
        let path = match self.entry_path(relative) {
            Ok(path) => path,
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotADirectory => {
                return Target::Blocked(PARENT_IS_FILE.to_owned());
            }
            Err(error) => return Target::Blocked(error.to_string()),
        };
        for ancestor in path.ancestors().skip(1) {
            match fs::metadata(ancestor) {
                Ok(metadata) if metadata.is_dir() => break,
                Ok(_) => return Target::Blocked(PARENT_IS_FILE.to_owned()),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) => {}
                Err(error) => return Target::Blocked(error.to_string()),
            }
        }
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => Target::Exists,
            Ok(_) => Target::Blocked(NOT_A_FILE.to_owned()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Target::Free,
            Err(error) => Target::Blocked(error.to_string()),
        }
    }

    /// Renames `from` to `to`, over an entry already there only with `replace`, which deletes that
    /// entry and everything in it once `from` has its place.
    pub fn rename(&self, from: &str, to: &str, replace: bool) -> Result<(), Error> {
        let (source, destination) = self.ends(from, to)?;
        install(&source, &destination, replace)?;
        Ok(())
    }

    /// Copies `from`, and everything in it when it is a folder, to `to`, over an entry already
    /// there as [`Root::rename`] goes over one. The copy appears whole or not at all, keeps
    /// permissions, and holds links as links. Special files inside a folder are left out.
    pub fn copy(&self, from: &str, to: &str, replace: bool) -> Result<(), Error> {
        let (source, destination) = self.ends(from, to)?;
        if !replace && fs::symlink_metadata(&destination).is_ok() {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
        }
        let staged = temporary_beside(&destination)?;
        #[cfg(unix)]
        let copied = unix::copy(&source, &staged);
        #[cfg(not(unix))]
        let copied = copy_entry(&source, &staged, 0);
        let result = copied
            .and_then(|copied| {
                copied.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, NOT_COPYABLE))
            })
            .and_then(|()| install(&staged, &destination, replace));
        if result.is_err()
            && let Err(error) = remove(&staged)
            && error.kind() != io::ErrorKind::NotFound
        {
            warn!(path = %staged.display(), %error, "an unfinished copy could not be removed");
        }
        Ok(result?)
    }

    /// The entries `from` and `to` name, when one can take the other's place: neither holds the
    /// other, and `to` is no name that holds a file the workbench reads whole now to a bound it is
    /// past. The file `to` holds is the one it leads to from its new folder: a link's relative
    /// target may lead to another file there, which the workbench reads whole now under its own
    /// name.
    fn ends(&self, from: &str, to: &str) -> Result<(PathBuf, PathBuf), Error> {
        let source = self.entry_path(from)?;
        let destination = self.entry_path(to)?;
        if source == self.path || destination == self.path {
            return Err(Error::Path);
        }
        if source.starts_with(&destination) || destination.starts_with(&source) {
            return Err(Error::Contained);
        }
        if let Some(landing) = self.moved(&source, &destination)
            && let Ok(metadata) = fs::metadata(&landing)
            && metadata.is_file()
        {
            let now = if self
                .canonical(&source)
                .is_ok_and(|target| target == landing)
            {
                Bound::of(from, &landing)
            } else {
                Bound::named(&landing)
            };
            let then = Bound::of(to, &landing);
            if metadata.len() <= now.bytes() && metadata.len() > then.bytes() {
                return Err(then.exceeded());
            }
        }
        Ok((source, destination))
    }

    /// What the entry `source` resolves to once it moves to `destination`: a link's relative
    /// target reads from the destination's folder.
    fn moved(&self, source: &Path, destination: &Path) -> Option<PathBuf> {
        match fs::read_link(source) {
            Ok(link) if link.is_relative() => {
                self.canonical(&destination.parent()?.join(link)).ok()
            }
            _ => self.canonical(source).ok(),
        }
    }

    pub fn delete(&self, relative: &str) -> Result<(), Error> {
        let path = self.entry_path(relative)?;
        if relative.is_empty() {
            return Err(Error::Path);
        }
        let directory = fs::symlink_metadata(&path)?.is_dir();
        #[cfg(unix)]
        unix::delete(&path, directory)?;
        #[cfg(not(unix))]
        if directory {
            fs::remove_dir(path)?;
        } else {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Removes `relative`, and everything under it when it is a folder,
    /// following no link on the way down.
    pub fn delete_tree(&self, relative: &str) -> Result<(), Error> {
        let path = self.entry_path(relative)?;
        if relative.is_empty() {
            return Err(Error::Path);
        }
        remove(&path)?;
        Ok(())
    }

    pub fn restore(&self, relative: &str, contents: &[u8]) -> Result<(), Error> {
        let path = self.entry_path(relative)?;
        if relative.is_empty() {
            return Err(Error::Path);
        }
        if contents.len() as u64 > MAX_FILE_BYTES {
            return Err(Error::TooLarge);
        }
        self.create_parents(relative)?;
        #[cfg(unix)]
        unix::replace(&path, contents)?;
        #[cfg(not(unix))]
        {
            let mut temporary = tempfile::NamedTempFile::new_in(path.parent().ok_or(Error::Path)?)?;
            temporary.write_all(contents)?;
            temporary.persist(path).map_err(|error| error.error)?;
        }
        Ok(())
    }

    pub fn restore_symlink(&self, relative: &str, target: &str) -> Result<(), Error> {
        let path = self.entry_path(relative)?;
        if relative.is_empty() {
            return Err(Error::Path);
        }
        self.create_parents(relative)?;
        #[cfg(unix)]
        {
            unix::replace_symlink(&path, target)?;
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = (path, target);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Restoring symlinks is unavailable on this platform",
            )
            .into())
        }
    }

    pub fn executable(&self, relative: &str, executable: bool) -> Result<(), Error> {
        #[cfg(unix)]
        {
            let file = self.open(relative)?;
            let mut permissions = file.metadata()?.permissions();
            let mode = permissions.mode() & !0o111;
            permissions.set_mode(if executable { mode | 0o111 } else { mode });
            file.set_permissions(permissions)?;
        }
        #[cfg(not(unix))]
        let _ = (relative, executable);
        Ok(())
    }

    /// Creates every missing folder above `relative`, confined as `create` is.
    pub fn create_parents(&self, relative: &str) -> Result<(), Error> {
        validate(relative)?;
        let mut parent = String::new();
        let mut parts = relative.split('/').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                break;
            }
            if !parent.is_empty() {
                parent.push('/');
            }
            parent.push_str(part);
            match self.create(&parent, true) {
                Ok(()) => (),
                Err(Error::Io(error)) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

/// Moves `source` to `destination`, over an entry already there only with `replace`. That entry
/// waits beside `destination` under a temporary name until `source` has its place, and returns
/// when `source` cannot take it.
fn install(source: &Path, destination: &Path, replace: bool) -> io::Result<()> {
    match rename_free(source, destination) {
        Err(error) if replace && error.kind() == io::ErrorKind::AlreadyExists => {}
        result => return result,
    }
    let replaced = temporary_beside(destination)?;
    rename_free(destination, &replaced)?;
    if let Err(error) = rename_free(source, destination) {
        return Err(match rename_free(&replaced, destination) {
            Ok(()) => error,
            Err(_) => io::Error::new(
                error.kind(),
                format!(
                    "{error}. The replaced entry is kept at {}",
                    replaced.display()
                ),
            ),
        });
    }
    if let Err(error) = remove(&replaced) {
        warn!(path = %replaced.display(), %error, "a replaced entry could not be deleted");
    }
    Ok(())
}

/// Moves `source` to `destination`, refusing an entry already there.
fn rename_free(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    return unix::rename(source, destination);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        if fs::symlink_metadata(destination).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(source, destination)
    }
}

/// Removes `path`, and everything under it when it is a folder, following no link.
fn remove(path: &Path) -> io::Result<()> {
    let directory = fs::symlink_metadata(path)?.is_dir();
    #[cfg(unix)]
    return match directory {
        true => unix::delete_tree(path),
        false => unix::delete(path, false),
    };
    #[cfg(not(unix))]
    match directory {
        true => fs::remove_dir_all(path),
        false => fs::remove_file(path),
    }
}

fn temporary_name() -> io::Result<String> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    Ok(format!(
        "{TEMPORARY_PREFIX}{:032x}",
        u128::from_le_bytes(random)
    ))
}

fn temporary_beside(path: &Path) -> io::Result<PathBuf> {
    Ok(path.with_file_name(temporary_name()?))
}

/// Copies the entry `from`, `depth` folders below the one being copied, to `to`, and answers
/// `None` for a special file, which it leaves out.
#[cfg(not(unix))]
fn copy_entry(from: &Path, to: &Path, depth: usize) -> io::Result<Option<()>> {
    let kind = fs::symlink_metadata(from)?.file_type();
    if kind.is_symlink() {
        copy_link(from, to, kind)?;
    } else if kind.is_file() {
        fs::copy(from, to)?;
    } else if kind.is_dir() {
        if depth > MAX_TREE_DEPTH {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, TOO_DEEP));
        }
        fs::create_dir(to)?;
        for entry in fs::read_dir(from)? {
            let name = entry?.file_name();
            if !name.to_string_lossy().starts_with(TEMPORARY_PREFIX) {
                copy_entry(&from.join(&name), &to.join(&name), depth + 1)?;
            }
        }
    } else {
        return Ok(None);
    }
    Ok(Some(()))
}

#[cfg(windows)]
fn copy_link(from: &Path, to: &Path, kind: fs::FileType) -> io::Result<()> {
    use std::os::windows::fs::{FileTypeExt, symlink_dir, symlink_file};
    let target = fs::read_link(from)?;
    match kind.is_symlink_dir() {
        true => symlink_dir(target, to),
        false => symlink_file(target, to),
    }
}

#[cfg(not(any(unix, windows)))]
fn copy_link(_from: &Path, _to: &Path, _kind: fs::FileType) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

pub fn validate(relative: &str) -> Result<(), Error> {
    if relative.contains(['\\', ':', '\0'])
        || (!relative.is_empty()
            && relative.split('/').any(|part| {
                part.is_empty()
                    || part == "."
                    || part == ".."
                    || part.eq_ignore_ascii_case(GIT_DIR)
                    || part.starts_with(TEMPORARY_PREFIX)
            }))
        || Path::new(relative)
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(Error::Path);
    }
    Ok(())
}

/// Opens the regular file at the absolute canonical `path` without following a
/// link in any of its components, and without waiting for a FIFO's writer. Off
/// Unix, only a link in the last component is refused.
pub fn open_no_follow(path: &Path) -> Result<File, Error> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(Error::Path);
    }
    #[cfg(unix)]
    let file = unix::read(path)?;
    #[cfg(not(unix))]
    let file = {
        if fs::symlink_metadata(path)?.is_symlink() {
            return Err(Error::Path);
        }
        File::open(path)?
    };
    if !file.metadata()?.is_file() {
        return Err(Error::Path);
    }
    Ok(file)
}

fn read_resolved(path: &Path, bound: Bound) -> Result<Vec<u8>, Error> {
    let file = open_no_follow(path)?;
    if file.metadata()?.len() > bound.bytes() {
        return Err(bound.exceeded());
    }
    let mut bytes = Vec::new();
    file.take(bound.bytes() + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > bound.bytes() {
        return Err(bound.exceeded());
    }
    Ok(bytes)
}

/// A walk of `path` with dotfiles, and with ignored entries only with
/// `include_ignored`, whether or not git is there.
fn shown(path: &Path, include_ignored: bool) -> WalkBuilder {
    let mut walk = WalkBuilder::new(path);
    walk.hidden(false)
        .ignore(!include_ignored)
        .git_ignore(!include_ignored)
        .git_global(!include_ignored)
        .git_exclude(!include_ignored)
        .require_git(false);
    walk
}

/// The names of the entries of `directory` the ignore rules keep.
fn listed(directory: &Path) -> impl Iterator<Item = OsString> {
    shown(directory, false)
        .max_depth(Some(1))
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.depth() == 1)
        .map(|entry| entry.file_name().to_owned())
}

fn modified_ms(metadata: &fs::Metadata) -> Option<u64> {
    let since_epoch = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    u64::try_from(since_epoch.as_millis()).ok()
}

/// [`File::create_new`], refusing an entry already there as [`io::ErrorKind::AlreadyExists`]
/// even where Windows refuses a folder as access denied.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn create_new(path: &Path) -> io::Result<File> {
    File::create_new(path).map_err(|error| {
        let taken = fs::symlink_metadata(path).is_ok();
        match error.kind() == io::ErrorKind::PermissionDenied && taken {
            true => io::ErrorKind::AlreadyExists.into(),
            false => error,
        }
    })
}

#[cfg(unix)]
mod unix {
    use std::ffi::{CString, OsStr};
    use std::fs::{File, Permissions};
    use std::io::{self, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Component, Path};

    use rustix::fs::{
        AtFlags, Dir, FileType, Mode, OFlags, mkdirat, open, openat, readlinkat, renameat, statat,
        symlinkat, unlinkat,
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use rustix::fs::{RenameFlags, renameat_with};
    use rustix::io::Errno;
    use rustix::path::Arg;

    use super::{MAX_TREE_DEPTH, TEMPORARY_PREFIX, TOO_DEEP, temporary_name};

    const DIRECTORY: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    const FILE: OFlags = OFlags::RDONLY
        .union(OFlags::NOFOLLOW)
        .union(OFlags::NONBLOCK)
        .union(OFlags::CLOEXEC);
    const NEW_FILE: OFlags = OFlags::WRONLY
        .union(OFlags::CREATE)
        .union(OFlags::EXCL)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    /// The permission bits a copy keeps, which leave out set-user-ID and the like.
    const PERMISSIONS: u32 = 0o777;

    fn parent(path: &Path) -> io::Result<File> {
        let mut directory = File::from(open("/", DIRECTORY, Mode::empty())?);
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        for component in parent.components() {
            if let Component::Normal(name) = component {
                directory = File::from(openat(&directory, name, DIRECTORY, Mode::empty())?);
            }
        }
        Ok(directory)
    }

    pub(super) fn read(path: &Path) -> io::Result<File> {
        Ok(File::from(openat(
            parent(path)?,
            path.file_name().ok_or(io::ErrorKind::InvalidInput)?,
            FILE,
            Mode::empty(),
        )?))
    }

    pub(super) fn read_link(path: &Path) -> io::Result<Vec<u8>> {
        Ok(readlinkat(
            parent(path)?,
            path.file_name().ok_or(io::ErrorKind::InvalidInput)?,
            Vec::new(),
        )?
        .into_bytes())
    }

    pub(super) fn create(path: &Path, directory: bool) -> io::Result<()> {
        let parent = parent(path)?;
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        if directory {
            mkdirat(parent, name, Mode::RWXU)?;
        } else {
            openat(
                parent,
                name,
                FILE | OFlags::CREATE | OFlags::EXCL,
                Mode::RUSR | Mode::WUSR,
            )?;
        }
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) fn rename(from: &Path, to: &Path) -> io::Result<()> {
        renameat_with(
            parent(from)?,
            from.file_name().ok_or(io::ErrorKind::InvalidInput)?,
            parent(to)?,
            to.file_name().ok_or(io::ErrorKind::InvalidInput)?,
            RenameFlags::NOREPLACE,
        )?;
        Ok(())
    }

    pub(super) fn delete(path: &Path, directory: bool) -> io::Result<()> {
        unlinkat(
            parent(path)?,
            path.file_name().ok_or(io::ErrorKind::InvalidInput)?,
            if directory {
                AtFlags::REMOVEDIR
            } else {
                AtFlags::empty()
            },
        )?;
        Ok(())
    }

    pub(super) fn delete_tree(path: &Path) -> io::Result<()> {
        let parent = parent(path)?;
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        empty(&open_directory(&parent, name)?, 0)?;
        unlinkat(&parent, name, AtFlags::REMOVEDIR)?;
        Ok(())
    }

    fn open_directory(parent: &File, name: impl Arg) -> io::Result<File> {
        Ok(File::from(openat(parent, name, DIRECTORY, Mode::empty())?))
    }

    /// The entries of `directory`, read whole, since a listing that changes under its reader may
    /// skip some.
    fn entries(directory: &File) -> io::Result<Vec<(CString, FileType)>> {
        let mut entries = Vec::new();
        for entry in Dir::read_from(directory)? {
            let entry = entry?;
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            let kind = match entry.file_type() {
                FileType::Unknown => kind_of(directory, name)?,
                kind => kind,
            };
            entries.push((name.to_owned(), kind));
        }
        Ok(entries)
    }

    fn kind_of(directory: &File, name: impl Arg) -> io::Result<FileType> {
        let stat = statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)?;
        Ok(FileType::from_raw_mode(stat.st_mode))
    }

    /// Copies `from` to `to`, which must be free, and answers `None` for a special file.
    pub(super) fn copy(from: &Path, to: &Path) -> io::Result<Option<()>> {
        let source = parent(from)?;
        let name = from.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let kind = kind_of(&source, name)?;
        let copied = to.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        copy_entry((&source, name), (&parent(to)?, copied), kind, 0)
    }

    /// Copies the entry named `name` in `source`, `depth` folders below the one being copied, to
    /// `copied` in `target`. A folder takes its permissions last, as they may refuse writes.
    fn copy_entry(
        (source, name): (&File, &OsStr),
        (target, copied): (&File, &OsStr),
        kind: FileType,
        depth: usize,
    ) -> io::Result<Option<()>> {
        match kind {
            FileType::Symlink => {
                symlinkat(readlinkat(source, name, Vec::new())?, target, copied)?;
            }
            FileType::RegularFile => {
                let mut original = File::from(openat(source, name, FILE, Mode::empty())?);
                if !original.metadata()?.is_file() {
                    return Ok(None);
                }
                let mut copy =
                    File::from(openat(target, copied, NEW_FILE, Mode::RUSR | Mode::WUSR)?);
                io::copy(&mut original, &mut copy)?;
                keep_permissions(&original, &copy)?;
            }
            FileType::Directory => {
                if depth > MAX_TREE_DEPTH {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, TOO_DEEP));
                }
                let original = open_directory(source, name)?;
                mkdirat(target, copied, Mode::RWXU)?;
                let copy = open_directory(target, copied)?;
                for (name, kind) in entries(&original)? {
                    if !name.as_bytes().starts_with(TEMPORARY_PREFIX.as_bytes()) {
                        let name = OsStr::from_bytes(name.as_bytes());
                        copy_entry((&original, name), (&copy, name), kind, depth + 1)?;
                    }
                }
                keep_permissions(&original, &copy)?;
            }
            _ => return Ok(None),
        }
        Ok(Some(()))
    }

    fn keep_permissions(original: &File, copy: &File) -> io::Result<()> {
        let mode = original.metadata()?.permissions().mode() & PERMISSIONS;
        copy.set_permissions(Permissions::from_mode(mode))
    }

    /// Removes everything in `directory`, `depth` folders below the one being
    /// deleted.
    fn empty(directory: &File, depth: usize) -> io::Result<()> {
        for (name, kind) in entries(directory)? {
            if kind != FileType::Directory {
                unlinkat(directory, &name, AtFlags::empty())?;
                continue;
            }
            if depth == MAX_TREE_DEPTH {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, TOO_DEEP));
            }
            empty(&open_directory(directory, &name)?, depth + 1)?;
            unlinkat(directory, &name, AtFlags::REMOVEDIR)?;
        }
        Ok(())
    }

    pub(super) fn replace(path: &Path, contents: &[u8]) -> io::Result<()> {
        write_through_temporary(
            path,
            |file| file.write_all(contents),
            |parent, temporary, name| renameat(parent, temporary, parent, name),
        )
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) fn create_file(path: &Path, contents: &[u8]) -> io::Result<()> {
        upload(path, |file| file.write_all(contents), false)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) fn upload(
        path: &Path,
        write: impl FnOnce(&mut File) -> io::Result<()>,
        replace: bool,
    ) -> io::Result<()> {
        write_through_temporary(path, write, |parent, temporary, name| {
            if replace {
                renameat(parent, temporary, parent, name)
            } else {
                renameat_with(parent, temporary, parent, name, RenameFlags::NOREPLACE)
            }
        })
    }

    fn write_through_temporary(
        path: &Path,
        write: impl FnOnce(&mut File) -> io::Result<()>,
        install: impl FnOnce(&File, &str, &OsStr) -> Result<(), Errno>,
    ) -> io::Result<()> {
        let parent = parent(path)?;
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let temporary = temporary_name()?;
        let mut file = File::from(openat(
            &parent,
            &temporary,
            NEW_FILE,
            Mode::RUSR | Mode::WUSR,
        )?);
        let result = (|| {
            if let Ok(original) = read(path) {
                file.set_permissions(original.metadata()?.permissions())?;
            }
            write(&mut file)?;
            file.sync_all()?;
            install(&parent, &temporary, name)?;
            parent.sync_all()
        })();
        if result.is_err() {
            let _ = unlinkat(&parent, &temporary, AtFlags::empty());
        }
        result
    }

    pub(super) fn replace_symlink(path: &Path, target: &str) -> io::Result<()> {
        let parent = parent(path)?;
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let temporary = temporary_name()?;
        symlinkat(target, &parent, &temporary)?;
        let result = renameat(&parent, &temporary, &parent, name).map_err(io::Error::from);
        if result.is_err() {
            let _ = unlinkat(&parent, &temporary, AtFlags::empty());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::{self, ErrorKind, Read};
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;

    #[cfg(all(unix, not(target_vendor = "apple")))]
    use rustix::fs::{CWD, Mode, mkfifoat};
    use tempfile::TempDir;
    use test_case::test_case;

    #[cfg(all(unix, not(target_vendor = "apple")))]
    use super::NOT_COPYABLE;
    use super::{
        Error, MAX_DRAWING_BYTES, MAX_FILE_BYTES, NOT_A_FILE, PARENT_IS_FILE, Root, SaveError,
        TEMPORARY_PREFIX, Target, install, open_no_follow,
    };
    #[cfg(unix)]
    use super::{MAX_TREE_DEPTH, TOO_DEEP, WalkedKind};

    /// [`Root::rename`] or [`Root::copy`].
    type Transfer = fn(&Root, &str, &str, bool) -> Result<(), Error>;

    const FILE: &str = "new.txt";
    const FOLDER: &str = "folder";
    #[cfg(unix)]
    const LINKED_FILE: &str = "linked.txt";
    #[cfg(unix)]
    const LINKED_FOLDER: &str = "linked";
    const MISSING: &str = "missing.png";
    const DRAWING: &str = "flow.excalidraw";
    const SHOUTED_DRAWING: &str = "flow.EXCALIDRAW";
    const OTHER_DRAWING: &str = "renamed.excalidraw";
    #[cfg(unix)]
    const LINKED_DRAWING: &str = "linked.excalidraw";
    #[cfg(unix)]
    const NESTED_LINKED_DRAWING: &str = "folder/linked.excalidraw";
    #[cfg(unix)]
    const UP_TO_DRAWING: &str = "../flow.excalidraw";
    #[cfg(unix)]
    const LINK_FOLDER: &str = "a";
    #[cfg(unix)]
    const LANDING_FOLDER: &str = "b";
    #[cfg(unix)]
    const PHOTO_DRAWING: &str = "photo.excalidraw";
    #[cfg(unix)]
    const PHOTO_LINK: &str = "a/link.excalidraw";
    #[cfg(unix)]
    const MOVED_PHOTO_LINK: &str = "b/link.txt";
    #[cfg(unix)]
    const NINE_MIB: u64 = 9 * 1024 * 1024;
    const PICTURE: &[u8] = b"\x89PNG\0\xff";
    const EARLIER: &[u8] = b"what the file held earlier";
    const NESTED: &str = "a/b/new.txt";
    const CONTENTS: &str = "fresh\n";
    const ORIGINAL: &str = "original\n";
    #[cfg(unix)]
    const LINK: &str = "outside";
    #[cfg(unix)]
    const IGNORE_FILE: &str = ".gitignore";
    #[cfg(unix)]
    const IGNORED: &str = "build.log";
    #[cfg(unix)]
    const HIDDEN: &str = ".hidden";
    #[cfg(unix)]
    const GIT_CONFIG: &str = ".git/config";
    #[cfg(unix)]
    const IGNORE_RULES: &str = "*.log\ndist/\n";
    #[cfg(unix)]
    const DIST: &str = "dist";
    #[cfg(unix)]
    const DIST_LINK: &str = "linked";
    #[cfg(unix)]
    const ALIAS: &str = "alias";
    #[cfg(unix)]
    const DIST_FILE: &str = "dist/out.js";
    #[cfg(unix)]
    const DIST_NESTED: &str = "dist/sub/deep.js";
    const UPLOAD_LIMIT: u64 = 16;
    const ORIGINAL_FILE: &str = "original.txt";
    #[cfg(unix)]
    const EXECUTABLE: u32 = 0o755;
    const BROKEN_PIPE: &str = "the browser went away";

    /// A reader that hands out `CONTENTS` once, then fails.
    struct Failing(bool);

    impl Read for Failing {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.0 {
                return Err(io::Error::new(ErrorKind::BrokenPipe, BROKEN_PIPE));
            }
            self.0 = true;
            buffer[..CONTENTS.len()].copy_from_slice(CONTENTS.as_bytes());
            Ok(CONTENTS.len())
        }
    }

    fn upload(root: &Root, relative: &str, contents: &str, replace: bool) -> Result<u64, Error> {
        root.upload_within(relative, contents.as_bytes(), replace, UPLOAD_LIMIT)
    }

    fn names(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn create(root: &Root, relative: &str, contents: &str) -> Result<(), Error> {
        root.create_parents(relative)?;
        root.create_file(relative, contents)
    }

    #[test]
    fn create_file_writes_a_drawing_up_to_its_bound() {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        let contents = "x".repeat(MAX_DRAWING_BYTES as usize);
        create(&root, DRAWING, &contents).unwrap();
        assert_eq!(
            fs::read_to_string(directory.path().join(DRAWING)).unwrap(),
            contents
        );
    }

    #[test_case(FILE; "top_level")]
    #[test_case(NESTED; "missing_parents")]
    fn create_file_writes_the_contents(relative: &str) {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        create(&root, relative, CONTENTS).unwrap();
        let path = directory.path().join(relative);
        assert_eq!(fs::read_to_string(&path).unwrap(), CONTENTS);
        assert_eq!(names(path.parent().unwrap()), [FILE]);
    }

    #[test_case(false; "existing_file")]
    #[test_case(true; "existing_directory")]
    fn create_file_never_replaces_an_entry(directory_target: bool) {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        let path = directory.path().join(FILE);
        if directory_target {
            fs::create_dir(&path).unwrap();
        } else {
            fs::write(&path, ORIGINAL).unwrap();
        }
        let error = create(&root, FILE, CONTENTS).unwrap_err();
        assert!(
            matches!(&error, Error::Io(error) if error.kind() == ErrorKind::AlreadyExists),
            "{error:?}"
        );
        if !directory_target {
            assert_eq!(fs::read_to_string(&path).unwrap(), ORIGINAL);
        }
        assert_eq!(names(directory.path()), [FILE]);
    }

    #[test_case(FILE, &"x".repeat(MAX_FILE_BYTES as usize + 1) => matches Err(Error::TooLarge); "too_large")]
    #[test_case(DRAWING, &"x".repeat(MAX_DRAWING_BYTES as usize + 1) => matches Err(Error::DrawingTooLarge); "drawing_too_large")]
    #[test_case(FILE, "a\0b" => matches Err(Error::Binary); "nul_byte")]
    #[test_case("../new.txt", CONTENTS => matches Err(Error::Path); "parent")]
    #[test_case("/tmp/new.txt", CONTENTS => matches Err(Error::Path); "absolute")]
    #[test_case("a/../new.txt", CONTENTS => matches Err(Error::Path); "interior_parent")]
    #[test_case(".git/new.txt", CONTENTS => matches Err(Error::Path); "git")]
    #[test_case("", CONTENTS => matches Err(Error::Path); "empty")]
    fn create_file_refuses_and_leaves_nothing(relative: &str, contents: &str) -> Result<(), Error> {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        let result = create(&root, relative, contents);
        assert!(names(directory.path()).is_empty());
        result
    }

    #[cfg(unix)]
    #[test_case("outside/new.txt"; "through_the_link")]
    #[test_case("outside/deeper/new.txt"; "below_the_link")]
    fn create_file_refuses_a_link_out_of_the_root(relative: &str) {
        let directory = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        symlink(outside.path(), directory.path().join(LINK)).unwrap();
        let root = Root::new(directory.path()).unwrap();
        assert!(matches!(
            create(&root, relative, CONTENTS),
            Err(Error::Escape)
        ));
        assert!(names(outside.path()).is_empty());
    }

    /// A root ignoring `*.log` and `dist/`, holding a dotfile, `.git`, a link
    /// to `dist`, and a link to the listed folder `a`.
    #[cfg(unix)]
    fn ignoring() -> (TempDir, Root) {
        let directory = TempDir::new().unwrap();
        for path in [
            IGNORE_FILE,
            IGNORED,
            HIDDEN,
            NESTED,
            DIST_FILE,
            DIST_NESTED,
            GIT_CONFIG,
        ] {
            let path = directory.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, IGNORE_RULES).unwrap();
        }
        symlink(DIST, directory.path().join(DIST_LINK)).unwrap();
        symlink("a", directory.path().join(ALIAS)).unwrap();
        let root = Root::new(directory.path()).unwrap();
        (directory, root)
    }

    #[cfg(unix)]
    #[test_case("", &[("a", false), (ALIAS, false), (DIST, true), (DIST_LINK, true), (IGNORE_FILE, false), (HIDDEN, false), (IGNORED, true)]; "root")]
    #[test_case("a", &[("a/b", false)]; "listed_folder")]
    #[test_case(DIST, &[("dist/sub", true), (DIST_FILE, true)]; "ignored_folder")]
    #[test_case(DIST_LINK, &[("linked/sub", true), ("linked/out.js", true)]; "link_to_an_ignored_folder")]
    #[test_case(ALIAS, &[("alias/b", false)]; "link_to_a_listed_folder")]
    fn tree_lists_ignored_entries_and_marks_them(relative: &str, expected: &[(&str, bool)]) {
        let (_directory, root) = ignoring();
        let (entries, truncated) = root.tree(relative).unwrap();
        let listed: Vec<(&str, bool)> = entries
            .iter()
            .map(|entry| (entry.path.as_str(), entry.ignored))
            .collect();
        assert_eq!(listed, expected);
        assert!(!truncated);
    }

    #[cfg(unix)]
    #[test_case(IGNORED => true; "ignored_file")]
    #[test_case(DIST => true; "ignored_folder")]
    #[test_case(DIST_NESTED => true; "below_an_ignored_folder")]
    #[test_case("dist/missing.js" => true; "missing_below_an_ignored_folder")]
    #[test_case("linked/out.js" => true; "through_a_link_to_an_ignored_folder")]
    #[test_case("alias/b/new.txt" => false; "through_a_link_to_a_listed_folder")]
    #[test_case(HIDDEN => false; "dotfile")]
    #[test_case(NESTED => false; "listed_file")]
    #[test_case("missing/build" => false; "missing")]
    #[test_case("" => false; "root")]
    fn ignored_follows_the_rules_and_links(relative: &str) -> bool {
        let (_directory, root) = ignoring();
        root.ignored(relative)
    }

    #[cfg(unix)]
    #[test_case(IGNORED; "ignored_file")]
    #[test_case(DIST_NESTED; "below_an_ignored_folder")]
    fn ignored_files_read_and_write(relative: &str) {
        let (directory, root) = ignoring();
        assert_eq!(root.read(relative).unwrap(), IGNORE_RULES.as_bytes());
        root.write(relative, CONTENTS, IGNORE_RULES).unwrap();
        assert_eq!(
            fs::read_to_string(directory.path().join(relative)).unwrap(),
            CONTENTS
        );
    }

    #[cfg(unix)]
    #[test_case(false, &[(IGNORE_FILE, WalkedKind::File), (HIDDEN, WalkedKind::File), ("a", WalkedKind::Directory), ("a/b", WalkedKind::Directory), (NESTED, WalkedKind::File), (LINK, WalkedKind::Symlink)]; "without_ignored_entries")]
    #[test_case(true, &[(IGNORE_FILE, WalkedKind::File), (HIDDEN, WalkedKind::File), ("a", WalkedKind::Directory), ("a/b", WalkedKind::Directory), (NESTED, WalkedKind::File), (IGNORED, WalkedKind::File), (LINK, WalkedKind::Symlink)]; "with_ignored_entries")]
    fn walk_lists_entries_but_never_git(include_ignored: bool, expected: &[(&str, WalkedKind)]) {
        let directory = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        for (path, contents) in [
            (NESTED, CONTENTS),
            (IGNORE_FILE, "*.log\n"),
            (IGNORED, CONTENTS),
            (HIDDEN, CONTENTS),
            (GIT_CONFIG, CONTENTS),
        ] {
            let path = directory.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        symlink(outside.path(), directory.path().join(LINK)).unwrap();
        let root = Root::new(directory.path()).unwrap();

        let mut walked: Vec<(String, WalkedKind)> = root
            .walk("", include_ignored)
            .unwrap()
            .map(|entry| entry.map(|entry| (entry.path, entry.kind)).unwrap())
            .collect();
        walked.sort();

        let expected: Vec<(String, WalkedKind)> = expected
            .iter()
            .map(|(path, kind)| ((*path).to_owned(), *kind))
            .collect();
        assert_eq!(walked, expected);
    }

    #[test]
    fn walk_of_a_folder_names_entries_under_it() {
        let directory = TempDir::new().unwrap();
        fs::create_dir_all(directory.path().join("a/b")).unwrap();
        fs::write(directory.path().join(NESTED), CONTENTS).unwrap();
        let root = Root::new(directory.path()).unwrap();

        let walked: Vec<String> = root
            .walk("a", false)
            .unwrap()
            .map(|entry| entry.unwrap().path)
            .collect();

        assert_eq!(walked, ["b", "b/new.txt"]);
        assert!(
            matches!(root.walk(NESTED, false), Err(Error::Io(error)) if error.kind() == ErrorKind::NotADirectory)
        );
    }

    #[test_case(FILE; "top_level")]
    #[test_case(NESTED; "missing_parents")]
    fn upload_writes_the_file_whole(relative: &str) {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        assert_eq!(
            upload(&root, relative, CONTENTS, false).unwrap(),
            CONTENTS.len() as u64
        );
        let path = directory.path().join(relative);
        assert_eq!(fs::read_to_string(&path).unwrap(), CONTENTS);
        assert_eq!(names(path.parent().unwrap()), [FILE]);
    }

    #[test_case(false => matches Err(Error::Io(error)) if error.kind() == ErrorKind::AlreadyExists; "kept")]
    #[test_case(true => matches Ok(_); "replaced")]
    fn upload_replaces_a_file_only_when_asked(replace: bool) -> Result<u64, Error> {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        let path = directory.path().join(FILE);
        fs::write(&path, ORIGINAL).unwrap();
        let result = upload(&root, FILE, CONTENTS, replace);
        let expected = if replace { CONTENTS } else { ORIGINAL };
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(names(directory.path()), [FILE]);
        result
    }

    #[cfg(unix)]
    #[test]
    fn upload_keeps_the_mode_of_the_file_it_replaces() {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        let path = directory.path().join(FILE);
        fs::write(&path, ORIGINAL).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(EXECUTABLE)).unwrap();
        upload(&root, FILE, CONTENTS, true).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            EXECUTABLE
        );
    }

    #[test_case(false; "kept")]
    #[test_case(true; "replacing")]
    fn upload_never_writes_over_a_folder(replace: bool) {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        fs::create_dir(directory.path().join(FILE)).unwrap();
        let error = upload(&root, FILE, CONTENTS, replace).unwrap_err();
        assert!(
            matches!(&error, Error::Io(error) if error.kind() == ErrorKind::AlreadyExists),
            "{error:?}"
        );
        assert!(directory.path().join(FILE).is_dir());
        assert_eq!(names(directory.path()), [FILE]);
    }

    #[test]
    fn upload_past_the_limit_leaves_nothing() {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        let contents = "x".repeat(UPLOAD_LIMIT as usize + 1);
        assert!(matches!(
            upload(&root, FILE, &contents, false),
            Err(Error::UploadTooLarge)
        ));
        assert!(names(directory.path()).is_empty());
    }

    #[test]
    fn upload_from_a_failing_reader_leaves_nothing() {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        let error = root.upload(FILE, Failing(false), false).unwrap_err();
        assert_eq!(error.to_string(), BROKEN_PIPE);
        assert!(names(directory.path()).is_empty());
    }

    #[test_case(DRAWING, MAX_DRAWING_BYTES => matches Ok(()); "drawing_at_its_limit")]
    #[test_case(SHOUTED_DRAWING, MAX_FILE_BYTES + 1 => matches Ok(()); "drawing_in_capitals")]
    #[test_case(DRAWING, MAX_DRAWING_BYTES + 1 => matches Err(Error::DrawingTooLarge); "drawing_past_its_limit")]
    #[test_case(FILE, MAX_FILE_BYTES + 1 => matches Err(Error::TooLarge); "other_file_past_the_file_limit")]
    fn read_whole_reads_up_to_the_file_limit(relative: &str, size: u64) -> Result<(), Error> {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        File::create(directory.path().join(relative))
            .unwrap()
            .set_len(size)
            .unwrap();
        let bytes = root.read_whole(relative)?;
        assert_eq!(bytes.len() as u64, size);
        Ok(())
    }

    #[cfg(unix)]
    #[test_case(true; "accepted")]
    #[test_case(false; "refused")]
    fn read_accepted_judges_the_file_a_link_resolves_to(accepted: bool) {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        fs::create_dir(directory.path().join(FOLDER)).unwrap();
        fs::write(directory.path().join(FOLDER).join(FILE), FILE).unwrap();
        symlink(
            Path::new(FOLDER).join(FILE),
            directory.path().join(LINKED_FILE),
        )
        .unwrap();
        let mut judged = String::new();
        let read = root
            .read_accepted(LINKED_FILE, |inside| {
                judged = inside.to_owned();
                accepted
            })
            .unwrap();
        assert_eq!(judged, format!("{FOLDER}/{FILE}"));
        assert_eq!(read, accepted.then(|| FILE.as_bytes().to_vec()));
    }

    #[test]
    fn replace_bytes_writes_a_drawing_past_the_file_limit() {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        let path = directory.path().join(DRAWING);
        let original = vec![b'a'; MAX_FILE_BYTES as usize + 1];
        let contents = vec![b'b'; MAX_DRAWING_BYTES as usize];
        fs::write(&path, &original).unwrap();

        root.replace_bytes(DRAWING, &contents, &original).unwrap();

        assert_eq!(fs::read(&path).unwrap(), contents);
    }

    #[cfg(unix)]
    #[test_case(LINKED_DRAWING, FILE => matches Err(Error::TooLarge); "drawing_link_to_another_file")]
    #[test_case(LINKED_FILE, DRAWING => matches Err(Error::TooLarge); "other_link_to_a_drawing")]
    #[test_case(LINKED_DRAWING, DRAWING => matches Ok(()); "drawing_link_to_a_drawing")]
    fn a_link_reads_and_writes_whole_to_the_lower_bound_of_its_names(
        link: &str,
        target: &str,
    ) -> Result<(), Error> {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        let original = "a".repeat(MAX_FILE_BYTES as usize + 1);
        fs::write(directory.path().join(target), &original).unwrap();
        symlink(target, directory.path().join(link)).unwrap();
        let read = root.read_whole(link).map(drop);
        let replaced = root.replace_bytes(
            link,
            original.to_uppercase().as_bytes(),
            original.as_bytes(),
        );
        let held = fs::read_to_string(directory.path().join(target)).unwrap();
        let written = root.write(link, &original, &held);
        assert_eq!(read.is_ok(), replaced.is_ok());
        assert_eq!(read.is_ok(), written.is_ok());
        assert_eq!(
            held != original,
            read.is_ok(),
            "a refused write leaves the file"
        );
        read
    }

    #[test_case(DRAWING, OTHER_DRAWING, MAX_FILE_BYTES + 1 => matches Ok(()); "drawing_to_a_drawing")]
    #[test_case(DRAWING, FILE, MAX_FILE_BYTES + 1 => matches Err(Error::TooLarge); "drawing_past_the_bound_of_its_new_name")]
    #[test_case(DRAWING, FILE, MAX_FILE_BYTES => matches Ok(()); "drawing_within_the_bound_of_its_new_name")]
    #[test_case(FILE, OTHER_DRAWING, MAX_DRAWING_BYTES + 1 => matches Ok(()); "file_past_every_bound")]
    fn rename_never_holds_a_file_to_a_bound_it_is_past(
        from: &str,
        to: &str,
        size: u64,
    ) -> Result<(), Error> {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        File::create(directory.path().join(from))
            .unwrap()
            .set_len(size)
            .unwrap();
        let result = root.rename(from, to, false);
        let kept = if result.is_ok() { to } else { from };
        assert_eq!(names(directory.path()), [kept]);
        result
    }

    #[cfg(unix)]
    #[test_case(LINKED_DRAWING, DRAWING => matches Err(Error::TooLarge); "beside_the_drawing_it_still_leads_to")]
    #[test_case(NESTED_LINKED_DRAWING, UP_TO_DRAWING => matches Ok(()); "out_of_the_folder_its_relative_target_reads_from")]
    fn rename_prices_a_link_by_the_file_it_leads_to_from_its_new_name(
        from: &str,
        target: &str,
    ) -> Result<(), Error> {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        File::create(directory.path().join(DRAWING))
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        let link = directory.path().join(from);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(target, &link).unwrap();
        let result = root.rename(from, FILE, false);
        assert_eq!(
            fs::symlink_metadata(&link).is_ok(),
            result.is_err(),
            "a refused rename leaves the link"
        );
        result
    }

    /// What a link's target names in the folder it moves to.
    #[cfg(unix)]
    #[derive(Clone, Copy)]
    enum Landing {
        File(u64),
        Nothing,
        Itself,
    }

    #[cfg(unix)]
    #[test_case(false, Landing::File(NINE_MIB) => matches Err(Error::TooLarge); "relative_to_another_drawing_past_the_bound_of_its_new_name")]
    #[test_case(false, Landing::File(MAX_FILE_BYTES) => matches Ok(()); "relative_to_another_drawing_within_the_bound_of_its_new_name")]
    #[test_case(false, Landing::File(MAX_DRAWING_BYTES + 1) => matches Ok(()); "relative_to_another_drawing_past_every_bound")]
    #[test_case(false, Landing::Nothing => matches Ok(()); "relative_and_dangling_from_its_new_folder")]
    #[test_case(false, Landing::Itself => matches Ok(()); "relative_into_a_loop_from_its_new_folder")]
    #[test_case(true, Landing::File(NINE_MIB) => matches Err(Error::TooLarge); "absolute_to_the_drawing_it_leads_to_from_anywhere")]
    fn rename_prices_the_file_a_moved_link_lands_on(
        absolute: bool,
        landing: Landing,
    ) -> Result<(), Error> {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        for folder in [LINK_FOLDER, LANDING_FOLDER] {
            fs::create_dir(directory.path().join(folder)).unwrap();
        }
        fs::write(
            directory.path().join(LINK_FOLDER).join(PHOTO_DRAWING),
            ORIGINAL,
        )
        .unwrap();
        let landed = directory.path().join(LANDING_FOLDER).join(PHOTO_DRAWING);
        match landing {
            Landing::File(size) => File::create(&landed).unwrap().set_len(size).unwrap(),
            Landing::Nothing => {}
            Landing::Itself => symlink(PHOTO_DRAWING, &landed).unwrap(),
        }
        let link = directory.path().join(PHOTO_LINK);
        let target = if absolute {
            landed.as_path()
        } else {
            Path::new(PHOTO_DRAWING)
        };
        symlink(target, &link).unwrap();
        let result = root.rename(PHOTO_LINK, MOVED_PHOTO_LINK, false);
        assert_eq!(
            fs::symlink_metadata(&link).is_ok(),
            result.is_err(),
            "a refused rename leaves the link"
        );
        result
    }

    #[test]
    fn replace_bytes_writes_over_the_file_it_expects() {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        let path = directory.path().join(FILE);
        fs::write(&path, ORIGINAL).unwrap();
        #[cfg(unix)]
        fs::set_permissions(&path, fs::Permissions::from_mode(EXECUTABLE)).unwrap();

        root.replace_bytes(FILE, PICTURE, ORIGINAL.as_bytes())
            .unwrap();

        assert_eq!(fs::read(&path).unwrap(), PICTURE);
        assert_eq!(names(directory.path()), [FILE]);
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            EXECUTABLE
        );
    }

    #[test_case(FILE, PICTURE, EARLIER => matches Err(Error::Save(SaveError::Stale(_))); "stale")]
    #[test_case(MISSING, PICTURE, ORIGINAL.as_bytes() => matches Err(Error::Save(SaveError::Stale(_))); "missing")]
    #[test_case(FILE, &vec![0; MAX_FILE_BYTES as usize + 1], ORIGINAL.as_bytes() => matches Err(Error::TooLarge); "too_large")]
    #[test_case(DRAWING, &vec![0; MAX_DRAWING_BYTES as usize + 1], ORIGINAL.as_bytes() => matches Err(Error::DrawingTooLarge); "drawing_too_large")]
    #[test_case("", PICTURE, ORIGINAL.as_bytes() => matches Err(Error::Path); "empty")]
    #[test_case("../new.txt", PICTURE, ORIGINAL.as_bytes() => matches Err(Error::Path); "parent")]
    fn replace_bytes_refuses_and_leaves_the_file(
        relative: &str,
        contents: &[u8],
        expected: &[u8],
    ) -> Result<(), Error> {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        fs::write(directory.path().join(FILE), ORIGINAL).unwrap();
        let result = root.replace_bytes(relative, contents, expected);
        assert_eq!(
            fs::read_to_string(directory.path().join(FILE)).unwrap(),
            ORIGINAL
        );
        assert_eq!(names(directory.path()), [FILE]);
        result
    }

    #[test_case(FILE => Target::Free; "free")]
    #[test_case(NESTED => Target::Free; "free_below_missing_folders")]
    #[test_case(ORIGINAL_FILE => Target::Exists; "existing_file")]
    #[test_case("a" => Target::Blocked(NOT_A_FILE.to_owned()); "folder")]
    #[test_case("original.txt/new.txt" => Target::Blocked(PARENT_IS_FILE.to_owned()); "below_a_file")]
    #[test_case("original.txt/deeper/new.txt" => Target::Blocked(PARENT_IS_FILE.to_owned()); "far_below_a_file")]
    #[test_case("../new.txt" => matches Target::Blocked(_); "parent")]
    #[test_case("" => matches Target::Blocked(_); "empty")]
    fn upload_target_says_what_an_upload_would_meet(relative: &str) -> Target {
        let directory = TempDir::new().unwrap();
        fs::create_dir(directory.path().join("a")).unwrap();
        fs::write(directory.path().join(ORIGINAL_FILE), ORIGINAL).unwrap();
        Root::new(directory.path()).unwrap().upload_target(relative)
    }

    #[test]
    fn tree_hides_files_an_upload_is_writing() {
        let directory = TempDir::new().unwrap();
        fs::write(
            directory.path().join(format!("{TEMPORARY_PREFIX}upload")),
            CONTENTS,
        )
        .unwrap();
        fs::write(directory.path().join(FILE), CONTENTS).unwrap();
        let root = Root::new(directory.path()).unwrap();
        let (entries, _) = root.tree("").unwrap();
        let listed: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(listed, [FILE]);
    }

    #[cfg(unix)]
    #[test_case("folder/new.txt" => matches Ok(_); "a_file")]
    #[test_case("linked.txt" => matches Err(Error::Io(_)); "a_link_to_a_file")]
    #[test_case("linked/new.txt" => matches Err(Error::Io(_)); "a_file_in_a_linked_folder")]
    #[test_case("folder" => matches Err(Error::Path); "a_folder")]
    #[test_case("folder/../folder/new.txt" => matches Err(Error::Path); "a_parent_component")]
    fn open_no_follow_opens_only_a_file_reached_without_links(
        relative: &str,
    ) -> Result<fs::File, Error> {
        let directory = TempDir::new().unwrap();
        let base = directory.path().canonicalize().unwrap();
        fs::create_dir(base.join(FOLDER)).unwrap();
        fs::write(base.join(FOLDER).join(FILE), CONTENTS).unwrap();
        symlink(base.join(FOLDER).join(FILE), base.join(LINKED_FILE)).unwrap();
        symlink(base.join(FOLDER), base.join(LINKED_FOLDER)).unwrap();
        open_no_follow(&base.join(relative))
    }

    #[test]
    fn open_no_follow_refuses_a_relative_path() {
        assert!(matches!(open_no_follow(Path::new(FILE)), Err(Error::Path)));
    }

    #[cfg(all(unix, not(target_vendor = "apple")))]
    #[test]
    fn open_no_follow_refuses_a_fifo_without_waiting_for_a_writer() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().canonicalize().unwrap().join(FILE);
        mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();
        assert!(matches!(open_no_follow(&path), Err(Error::Path)));
    }

    #[cfg(unix)]
    #[test_case(""; "directly")]
    #[test_case("linked"; "through_a_link")]
    fn a_file_an_upload_is_writing_is_refused(link: &str) {
        let directory = TempDir::new().unwrap();
        let temporary = format!("{TEMPORARY_PREFIX}upload");
        fs::write(directory.path().join(&temporary), CONTENTS).unwrap();
        let path = match link {
            "" => temporary,
            link => {
                symlink(&temporary, directory.path().join(link)).unwrap();
                link.to_owned()
            }
        };
        let root = Root::new(directory.path()).unwrap();
        assert!(root.resolve(&path).is_err());
        assert!(root.read(&path).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn delete_tree_removes_a_folder_without_following_its_links() {
        let directory = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let kept = outside.path().join(FILE);
        fs::write(&kept, CONTENTS).unwrap();
        let folder = directory.path().join(FOLDER);
        fs::create_dir_all(folder.join("a/b")).unwrap();
        fs::write(folder.join(NESTED), CONTENTS).unwrap();
        fs::write(folder.join(FILE), CONTENTS).unwrap();
        symlink(outside.path(), folder.join(LINK)).unwrap();
        symlink(&kept, folder.join(LINKED_FILE)).unwrap();

        Root::new(directory.path())
            .unwrap()
            .delete_tree(FOLDER)
            .unwrap();

        assert!(names(directory.path()).is_empty());
        assert_eq!(fs::read_to_string(kept).unwrap(), CONTENTS);
    }

    #[cfg(unix)]
    #[test]
    fn delete_tree_on_a_link_to_a_folder_removes_only_the_link() {
        let directory = TempDir::new().unwrap();
        fs::create_dir(directory.path().join(FOLDER)).unwrap();
        fs::write(directory.path().join(FOLDER).join(FILE), CONTENTS).unwrap();
        symlink(FOLDER, directory.path().join(LINKED_FOLDER)).unwrap();

        Root::new(directory.path())
            .unwrap()
            .delete_tree(LINKED_FOLDER)
            .unwrap();

        assert_eq!(names(directory.path()), [FOLDER]);
        assert_eq!(names(&directory.path().join(FOLDER)), [FILE]);
    }

    #[test]
    fn delete_tree_refuses_the_root() {
        let directory = TempDir::new().unwrap();
        fs::write(directory.path().join(FILE), CONTENTS).unwrap();
        let root = Root::new(directory.path()).unwrap();
        assert!(matches!(root.delete_tree(""), Err(Error::Path)));
        assert_eq!(names(directory.path()), [FILE]);
    }

    #[cfg(unix)]
    #[test_case(MAX_TREE_DEPTH, false; "as_deep_as_it_deletes")]
    #[test_case(MAX_TREE_DEPTH + 1, true; "deeper_than_it_deletes")]
    fn delete_tree_stops_at_its_depth(levels: usize, kept: bool) {
        let directory = TempDir::new().unwrap();
        let mut deepest = directory.path().join(FOLDER);
        for _ in 0..levels {
            deepest.push("d");
        }
        fs::create_dir_all(&deepest).unwrap();
        let result = Root::new(directory.path()).unwrap().delete_tree(FOLDER);
        match kept {
            true => assert_eq!(result.unwrap_err().to_string(), TOO_DEEP),
            false => result.unwrap(),
        }
        assert_eq!(directory.path().join(FOLDER).exists(), kept);
    }

    /// Lays an entry named `name` out in `root`: a folder that holds `contents` in [`FILE`], or a
    /// file that is `contents`.
    fn lay_out(root: &Path, name: &str, folder: bool, contents: &str) {
        let path = root.join(name);
        if folder {
            fs::create_dir(&path).unwrap();
        }
        fs::write(if folder { path.join(FILE) } else { path }, contents).unwrap();
    }

    fn held(root: &Path, name: &str, folder: bool) -> String {
        let path = root.join(name);
        fs::read_to_string(if folder { path.join(FILE) } else { path }).unwrap()
    }

    #[test_case(Root::rename, false, false, &[FOLDER]; "a_file_moves_over_a_file")]
    #[test_case(Root::rename, true, true, &[FOLDER]; "a_folder_moves_over_a_folder")]
    #[test_case(Root::rename, false, true, &[FOLDER]; "a_file_moves_over_a_folder")]
    #[test_case(Root::rename, true, false, &[FOLDER]; "a_folder_moves_over_a_file")]
    #[test_case(Root::copy, false, false, &[FOLDER, ORIGINAL_FILE]; "a_file_is_copied_over_a_file")]
    #[test_case(Root::copy, true, true, &[FOLDER, ORIGINAL_FILE]; "a_folder_is_copied_over_a_folder")]
    #[test_case(Root::copy, false, true, &[FOLDER, ORIGINAL_FILE]; "a_file_is_copied_over_a_folder")]
    #[test_case(Root::copy, true, false, &[FOLDER, ORIGINAL_FILE]; "a_folder_is_copied_over_a_file")]
    fn a_transfer_takes_the_place_of_an_entry_only_when_asked(
        transfer: Transfer,
        folder: bool,
        over_folder: bool,
        left: &[&str],
    ) {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        lay_out(directory.path(), ORIGINAL_FILE, folder, CONTENTS);
        lay_out(directory.path(), FOLDER, over_folder, ORIGINAL);

        let refused = transfer(&root, ORIGINAL_FILE, FOLDER, false).unwrap_err();
        assert!(
            matches!(&refused, Error::Io(error) if error.kind() == ErrorKind::AlreadyExists),
            "{refused}"
        );
        assert_eq!(held(directory.path(), FOLDER, over_folder), ORIGINAL);
        assert_eq!(names(directory.path()), [FOLDER, ORIGINAL_FILE]);

        transfer(&root, ORIGINAL_FILE, FOLDER, true).unwrap();
        assert_eq!(held(directory.path(), FOLDER, folder), CONTENTS);
        assert_eq!(names(directory.path()), left);
    }

    #[test]
    fn a_replaced_entry_returns_when_nothing_can_take_its_place() {
        let directory = TempDir::new().unwrap();
        let folder = directory.path().join(FOLDER);
        lay_out(directory.path(), FOLDER, true, ORIGINAL);

        install(&folder, &folder.join(FILE), true).unwrap_err();

        assert_eq!(held(directory.path(), FOLDER, true), ORIGINAL);
        assert_eq!(names(&folder), [FILE]);
    }

    #[test_case(Root::rename, "a", "a"; "moved_onto_itself")]
    #[test_case(Root::rename, "a", "a/b"; "moved_into_itself")]
    #[test_case(Root::rename, "a/b", "a"; "moved_over_the_folder_that_holds_it")]
    #[test_case(Root::copy, "a", "a"; "copied_onto_itself")]
    #[test_case(Root::copy, "a", "a/new"; "copied_into_itself")]
    #[test_case(Root::copy, "a/b", "a"; "copied_over_the_folder_that_holds_it")]
    fn a_transfer_refuses_ends_that_hold_each_other(transfer: Transfer, from: &str, to: &str) {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        create(&root, NESTED, CONTENTS).unwrap();

        assert!(matches!(
            transfer(&root, from, to, true),
            Err(Error::Contained)
        ));
        assert_eq!(names(&directory.path().join("a")), ["b"]);
        assert_eq!(held(directory.path(), "a/b", true), CONTENTS);
    }

    #[cfg(unix)]
    #[test]
    fn copy_keeps_links_and_permissions_and_leaves_unfinished_files_out() {
        const READ_ONLY: u32 = 0o555;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let directory = TempDir::new().unwrap();
        let folder = directory.path().join(FOLDER);
        let sealed = folder.join(DIST);
        lay_out(directory.path(), FOLDER, true, CONTENTS);
        lay_out(&folder, DIST, true, ORIGINAL);
        fs::write(folder.join(format!("{TEMPORARY_PREFIX}upload")), CONTENTS).unwrap();
        symlink(FILE, folder.join(LINKED_FILE)).unwrap();
        symlink(MISSING, folder.join(LINK)).unwrap();
        fs::set_permissions(folder.join(FILE), fs::Permissions::from_mode(EXECUTABLE)).unwrap();
        fs::set_permissions(&sealed, fs::Permissions::from_mode(READ_ONLY)).unwrap();

        let copied = Root::new(directory.path())
            .unwrap()
            .copy(FOLDER, ALIAS, false);

        let copy = directory.path().join(ALIAS);
        let sealed_copy = copy.join(DIST);
        let modes = [
            mode(&copy.join(FILE)),
            fs::metadata(&sealed_copy).map_or(0, |_| mode(&sealed_copy)),
        ];
        for path in [&sealed, &sealed_copy] {
            fs::set_permissions(path, fs::Permissions::from_mode(EXECUTABLE)).unwrap();
        }
        copied.unwrap();
        assert_eq!(modes, [EXECUTABLE, READ_ONLY]);
        assert_eq!(names(directory.path()), [ALIAS, FOLDER]);
        assert_eq!(names(&copy), [DIST, LINKED_FILE, FILE, LINK]);
        assert_eq!(held(&copy, DIST, true), ORIGINAL);
        assert_eq!(
            fs::read_link(copy.join(LINKED_FILE)).unwrap(),
            Path::new(FILE)
        );
        assert_eq!(fs::read_link(copy.join(LINK)).unwrap(), Path::new(MISSING));
    }

    #[cfg(all(unix, not(target_vendor = "apple")))]
    #[test]
    fn copy_skips_a_fifo_in_a_folder_and_refuses_one_by_itself() {
        let directory = TempDir::new().unwrap();
        let root = Root::new(directory.path()).unwrap();
        lay_out(directory.path(), FOLDER, true, CONTENTS);
        lay_out(directory.path(), ALIAS, false, ORIGINAL);
        let fifo = format!("{FOLDER}/{LINK}");
        mkfifoat(CWD, directory.path().join(&fifo), Mode::RUSR | Mode::WUSR).unwrap();

        let refused = root.copy(&fifo, ALIAS, true).unwrap_err();
        assert_eq!(refused.to_string(), NOT_COPYABLE);
        assert_eq!(held(directory.path(), ALIAS, false), ORIGINAL);
        assert_eq!(names(directory.path()), [ALIAS, FOLDER]);

        root.copy(FOLDER, DIST, false).unwrap();
        assert_eq!(names(&directory.path().join(DIST)), [FILE]);
    }

    #[cfg(unix)]
    #[test]
    fn copy_past_its_depth_leaves_nothing() {
        let directory = TempDir::new().unwrap();
        let mut deepest = directory.path().join(FOLDER);
        for _ in 0..=MAX_TREE_DEPTH {
            deepest.push("d");
        }
        fs::create_dir_all(&deepest).unwrap();

        let result = Root::new(directory.path())
            .unwrap()
            .copy(FOLDER, ALIAS, false);

        assert_eq!(result.unwrap_err().to_string(), TOO_DEEP);
        assert_eq!(names(directory.path()), [FOLDER]);
    }
}
