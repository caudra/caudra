use std::fs::{self, File};
#[cfg(not(unix))]
use std::io::Write;
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use ignore::WalkBuilder;
use serde::Serialize;

use super::read::{self, SaveError};

pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_TREE_ENTRIES: usize = 10_000;
const INVALID_PATH: &str = "Use a relative path without dot components or .git entries";
const TOO_LARGE: &str = "File exceeds the 8 MiB limit";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{INVALID_PATH}")]
    Path,
    #[error("The symlink target is outside the worktree or inside .git")]
    Escape,
    #[error("The symlink target does not exist")]
    Dangling,
    #[error("{TOO_LARGE}")]
    TooLarge,
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Save(#[from] SaveError),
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

    pub fn tree(&self, relative: &str, include_ignored: bool) -> Result<(Vec<Entry>, bool), Error> {
        let path = self.resolve(relative, include_ignored)?;
        if !path.is_dir() {
            return Err(io::Error::from(io::ErrorKind::NotADirectory).into());
        }
        let mut entries = Vec::new();
        let mut truncated = false;
        for entry in WalkBuilder::new(&path)
            .max_depth(Some(1))
            .hidden(!include_ignored)
            .ignore(!include_ignored)
            .git_ignore(!include_ignored)
            .git_global(!include_ignored)
            .git_exclude(!include_ignored)
            .require_git(false)
            .build()
        {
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
            let target = if symlink {
                self.resolve(&child, true)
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
            });
        }
        entries.sort_by(|a, b| a.kind.cmp(&b.kind).then(a.path.cmp(&b.path)));
        Ok((entries, truncated))
    }

    pub fn resolve(&self, relative: &str, include_ignored: bool) -> Result<PathBuf, Error> {
        let entry = self.entry_path(relative, include_ignored)?;
        let resolved = self.canonical(&entry)?;
        if !include_ignored && resolved != entry {
            let relative = resolved
                .strip_prefix(&self.path)
                .map_err(|_| Error::Escape)?
                .to_str()
                .ok_or(Error::Path)?;
            self.entry_path(&relative.replace('\\', "/"), false)?;
        }
        Ok(resolved)
    }

    pub fn entry_path(&self, relative: &str, include_ignored: bool) -> Result<PathBuf, Error> {
        validate(relative)?;
        let mut path = self.path.clone();
        let mut parts = relative
            .split('/')
            .filter(|part| !part.is_empty())
            .peekable();
        while let Some(name) = parts.next() {
            if !include_ignored && path.is_dir() {
                let visible = WalkBuilder::new(&path)
                    .max_depth(Some(1))
                    .require_git(false)
                    .build()
                    .filter_map(Result::ok)
                    .any(|entry| entry.depth() == 1 && entry.file_name() == name);
                if !visible && path.join(name).exists() {
                    return Err(io::Error::from(io::ErrorKind::NotFound).into());
                }
            }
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
        let path = self.resolve(relative, true)?;
        if relative.is_empty() {
            return Err(Error::Path);
        }
        #[cfg(unix)]
        let file = unix::read(&path)?;
        #[cfg(not(unix))]
        let file = File::open(&path)?;
        if !file.metadata()?.is_file() {
            return Err(Error::Path);
        }
        Ok(file)
    }

    pub fn read(&self, relative: &str) -> Result<Vec<u8>, Error> {
        let file = self.open(relative)?;
        if file.metadata()?.len() > MAX_FILE_BYTES {
            return Err(Error::TooLarge);
        }
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(Error::TooLarge);
        }
        Ok(bytes)
    }

    pub fn read_link(&self, relative: &str) -> Result<Vec<u8>, Error> {
        let path = self.entry_path(relative, true)?;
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
        let path = self.resolve(relative, true)?;
        if relative.is_empty() || contents.len() as u64 > MAX_FILE_BYTES {
            return Err(Error::TooLarge);
        }
        read::save_snapshot(&path, contents, expected, None)?;
        Ok(())
    }

    pub fn create(&self, relative: &str, directory: bool) -> Result<(), Error> {
        let path = self.entry_path(relative, true)?;
        if relative.is_empty() {
            return Err(Error::Path);
        }
        #[cfg(unix)]
        unix::create(&path, directory)?;
        #[cfg(not(unix))]
        if directory {
            fs::create_dir(path)?;
        } else {
            File::create_new(path)?;
        }
        Ok(())
    }

    pub fn rename(&self, from: &str, to: &str) -> Result<(), Error> {
        let from = self.entry_path(from, true)?;
        let to = self.entry_path(to, true)?;
        if from == self.path || to == self.path {
            return Err(Error::Path);
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        unix::rename(&from, &to)?;
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            if to.try_exists()? {
                return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
            }
            fs::rename(from, to)?;
        }
        Ok(())
    }

    pub fn delete(&self, relative: &str) -> Result<(), Error> {
        let path = self.entry_path(relative, true)?;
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

    pub fn restore(&self, relative: &str, contents: &[u8]) -> Result<(), Error> {
        let path = self.entry_path(relative, true)?;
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
        let path = self.entry_path(relative, true)?;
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

    fn create_parents(&self, relative: &str) -> Result<(), Error> {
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

pub fn validate(relative: &str) -> Result<(), Error> {
    if relative.contains(['\\', ':', '\0'])
        || (!relative.is_empty()
            && relative.split('/').any(|part| {
                part.is_empty() || part == "." || part == ".." || part.eq_ignore_ascii_case(".git")
            }))
        || Path::new(relative)
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(Error::Path);
    }
    Ok(())
}

fn modified_ms(metadata: &fs::Metadata) -> Option<u64> {
    let since_epoch = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    u64::try_from(since_epoch.as_millis()).ok()
}

#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io::{self, Write};
    use std::path::{Component, Path};

    use rustix::fs::{
        AtFlags, Mode, OFlags, mkdirat, open, openat, readlinkat, renameat, symlinkat, unlinkat,
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use rustix::fs::{RenameFlags, renameat_with};

    const DIRECTORY: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    const FILE: OFlags = OFlags::RDONLY
        .union(OFlags::NOFOLLOW)
        .union(OFlags::NONBLOCK)
        .union(OFlags::CLOEXEC);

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

    pub(super) fn replace(path: &Path, contents: &[u8]) -> io::Result<()> {
        let parent = parent(path)?;
        let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(io::Error::other)?;
        let temporary = format!(".caudra-tmp-{:032x}", u128::from_le_bytes(random));
        let mut file = File::from(openat(
            &parent,
            &temporary,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        let result = (|| {
            if let Ok(original) = read(path) {
                file.set_permissions(original.metadata()?.permissions())?;
            }
            file.write_all(contents)?;
            file.sync_all()?;
            renameat(&parent, &temporary, &parent, name)?;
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
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(io::Error::other)?;
        let temporary = format!(".caudra-tmp-{:032x}", u128::from_le_bytes(random));
        symlinkat(target, &parent, &temporary)?;
        let result = renameat(&parent, &temporary, &parent, name).map_err(io::Error::from);
        if result.is_err() {
            let _ = unlinkat(&parent, &temporary, AtFlags::empty());
        }
        result
    }
}
