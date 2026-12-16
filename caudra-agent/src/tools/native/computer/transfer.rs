//! The project files an upload reads and a download writes, reached only as the user approved
//! them: through no link, and never a device or a pipe.

use std::io::{self, Read};
use std::path::Path;

use super::wire::MAX_FILE_BYTES;

pub(super) const TOO_LARGE: &str = "is larger than the 16 MiB a computer moves at once";
pub(super) const NOT_A_FILE: &str = "is not a regular file";
pub(super) const MOVED: &str =
    "changed after it was approved: a link or another file took its place";
const DOWNLOAD_PREFIX: &str = ".caudra-download-";

fn moved() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, MOVED)
}

/// At most [`MAX_FILE_BYTES`] of `file`, refused past that.
fn bounded(path: &Path, file: impl Read) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    match bytes.len() > MAX_FILE_BYTES {
        true => Err(format!("{} {TOO_LARGE}", path.display())),
        false => Ok(bytes),
    }
}

#[cfg(unix)]
pub(super) use self::unix::{read_approved, write_approved};

#[cfg(not(unix))]
pub(super) use self::portable::{read_approved, write_approved};

#[cfg(unix)]
mod unix {
    use std::ffi::{OsStr, OsString};
    use std::fs::File;
    use std::io::{self, Write};
    use std::path::{Component, Path};

    use rustix::fs::{
        AtFlags, FileType, Mode, OFlags, Stat, fchmod, fstat, mkdirat, open, openat, renameat,
        statat, unlinkat,
    };
    use rustix::io::Errno;

    use super::{DOWNLOAD_PREFIX, NOT_A_FILE, bounded, moved};

    const DIRECTORY: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    const READ: OFlags = OFlags::RDONLY
        .union(OFlags::NOFOLLOW)
        .union(OFlags::NONBLOCK)
        .union(OFlags::CLOEXEC);
    const STAGE: OFlags = OFlags::WRONLY
        .union(OFlags::CREATE)
        .union(OFlags::EXCL)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    /// Every permission bit, without the set-id and sticky ones: what a folder a download creates
    /// may be before the umask, and what a download keeps of the mode of the file it replaces.
    const PERMISSIONS: Mode = Mode::RWXU.union(Mode::RWXG).union(Mode::RWXO);
    /// What a file a download creates may be, before the umask.
    const NEW_FILE_MODE: Mode = Mode::RUSR
        .union(Mode::WUSR)
        .union(Mode::RGRP)
        .union(Mode::WGRP)
        .union(Mode::ROTH)
        .union(Mode::WOTH);
    /// What a staged file is while it is written: its owner's alone.
    const STAGE_MODE: Mode = Mode::RUSR.union(Mode::WUSR);
    const STAGE_ATTEMPTS: usize = 8;

    /// `ELOOP` and `ENOTDIR` are what `O_NOFOLLOW` answers for a link.
    fn opened(errno: Errno) -> io::Error {
        match errno {
            Errno::LOOP | Errno::NOTDIR | Errno::MLINK => moved(),
            errno => errno.into(),
        }
    }

    /// The folder holding `path`, opened one name at a time from the root through no link,
    /// creating each missing folder below the last one that exists when `create`, and the name of
    /// `path` in it.
    fn parent(path: &Path, create: bool) -> io::Result<(File, OsString)> {
        let name = path.file_name().ok_or_else(moved)?.to_owned();
        let folders = path.parent().ok_or_else(moved)?;
        let mut components = folders.components();
        if components.next() != Some(Component::RootDir) {
            return Err(moved());
        }
        let mut current = File::from(open(
            "/",
            DIRECTORY.difference(OFlags::NOFOLLOW),
            Mode::empty(),
        )?);
        for component in components {
            let Component::Normal(folder) = component else {
                return Err(moved());
            };
            current = child(&current, folder, create)?;
        }
        Ok((current, name))
    }

    fn child(parent: &File, name: &OsStr, create: bool) -> io::Result<File> {
        match openat(parent, name, DIRECTORY, Mode::empty()) {
            Err(Errno::NOENT) if create => {
                match mkdirat(parent, name, PERMISSIONS) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(errno) => return Err(errno.into()),
                }
                openat(parent, name, DIRECTORY, Mode::empty())
                    .map(File::from)
                    .map_err(opened)
            }
            folder => folder.map(File::from).map_err(opened),
        }
    }

    fn regular(stat: &Stat) -> bool {
        FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
    }

    /// The regular file at `path`, the one the user approved: refused when a link, a directory, a
    /// device or a pipe is there now, when another file took its place between the look and the
    /// open, or when it holds more than [`MAX_FILE_BYTES`](super::MAX_FILE_BYTES).
    pub(in super::super) fn read_approved(path: &Path) -> Result<Vec<u8>, String> {
        let failed = |error: io::Error| format!("{}: {error}", path.display());
        let (folder, name) = parent(path, false).map_err(failed)?;
        let looked = statat(&folder, &name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|errno| failed(errno.into()))?;
        match FileType::from_raw_mode(looked.st_mode) {
            FileType::RegularFile => {}
            FileType::Symlink => return Err(failed(moved())),
            _ => return Err(format!("{} {NOT_A_FILE}", path.display())),
        }
        let file = File::from(
            openat(&folder, &name, READ, Mode::empty()).map_err(|errno| failed(opened(errno)))?,
        );
        let held = fstat(&file).map_err(|errno| failed(errno.into()))?;
        if !regular(&held) || held.st_dev != looked.st_dev || held.st_ino != looked.st_ino {
            return Err(failed(moved()));
        }
        bounded(path, file)
    }

    /// Writes `bytes` to the approved `path` whole or not at all: into a file of its owner's alone
    /// beside it, synced, given the mode of the file it replaces or a new file's, and renamed over
    /// it, so a link at `path` is replaced rather than followed. Every folder on the way is opened
    /// through no link, and the staged file is removed on any failure.
    pub(in super::super) fn write_approved(path: &Path, bytes: &[u8]) -> io::Result<()> {
        let (folder, name) = parent(path, true)?;
        let replaced = match statat(&folder, &name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(existing) if regular(&existing) => Some(permissions(&existing)),
            Ok(_) | Err(Errno::NOENT) => None,
            Err(errno) => return Err(errno.into()),
        };
        let mode = match replaced {
            Some(mode) => mode,
            None => new_file_mode(&folder)?,
        };
        let (mut staged, stage) = fresh(&folder, STAGE_MODE)?;
        let written = staged
            .write_all(bytes)
            .and_then(|()| staged.sync_all())
            .and_then(|()| fchmod(&staged, mode).map_err(io::Error::from))
            .and_then(|()| renameat(&folder, &stage, &folder, &name).map_err(io::Error::from));
        if let Err(error) = written {
            let _ = unlinkat(&folder, &stage, AtFlags::empty());
            return Err(error);
        }
        Ok(())
    }

    fn permissions(stat: &Stat) -> Mode {
        Mode::from_raw_mode(stat.st_mode).intersection(PERMISSIONS)
    }

    /// The mode a new file in `folder` gets, umask and default ACL applied, read off an empty file
    /// made and removed for it, so the file that takes the bytes is never readable by others.
    fn new_file_mode(folder: &File) -> io::Result<Mode> {
        let (probe, name) = fresh(folder, NEW_FILE_MODE)?;
        let mode = fstat(&probe).map(|stat| permissions(&stat));
        unlinkat(folder, name.as_str(), AtFlags::empty())?;
        Ok(mode?)
    }

    /// A new file in `folder` created with `mode` under a name no other file has, and that name.
    fn fresh(folder: &File, mode: Mode) -> io::Result<(File, String)> {
        for _ in 0..STAGE_ATTEMPTS {
            let name = format!("{DOWNLOAD_PREFIX}{:016x}", fastrand::u64(..));
            match openat(folder, name.as_str(), STAGE, mode) {
                Ok(file) => return Ok((File::from(file), name)),
                Err(Errno::EXIST) => {}
                Err(errno) => return Err(errno.into()),
            }
        }
        Err(Errno::EXIST.into())
    }
}

#[cfg(not(unix))]
mod portable {
    use std::fs::{self, File, Metadata};
    use std::io::{self, Write};
    use std::path::Path;

    use caudra_storage::paths::incremental_canonicalize;
    use tempfile::Builder;

    use super::{DOWNLOAD_PREFIX, MOVED, NOT_A_FILE, bounded, moved};

    /// Whether `path` still resolves to itself, through no link on the way.
    fn unmoved(path: &Path) -> bool {
        incremental_canonicalize(path).as_deref() == Some(path)
    }

    fn same_file(path: &Path, opened: &Metadata) -> io::Result<bool> {
        let now = fs::metadata(path)?;
        Ok(now.len() == opened.len() && now.modified().ok() == opened.modified().ok())
    }

    pub(in super::super) fn read_approved(path: &Path) -> Result<Vec<u8>, String> {
        let failed = |error: io::Error| format!("{}: {error}", path.display());
        if fs::symlink_metadata(path)
            .map_err(failed)?
            .file_type()
            .is_symlink()
        {
            return Err(failed(moved()));
        }
        let file = File::open(path).map_err(failed)?;
        let opened = file.metadata().map_err(failed)?;
        if !opened.is_file() {
            return Err(format!("{} {NOT_A_FILE}", path.display()));
        }
        if !unmoved(path) || !same_file(path, &opened).map_err(failed)? {
            return Err(format!("{} {MOVED}", path.display()));
        }
        bounded(path, file)
    }

    pub(in super::super) fn write_approved(path: &Path, bytes: &[u8]) -> io::Result<()> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, NOT_A_FILE))?;
        if !unmoved(parent) {
            return Err(moved());
        }
        fs::create_dir_all(parent)?;
        let mut staged = Builder::new().prefix(DOWNLOAD_PREFIX).tempfile_in(parent)?;
        if !unmoved(parent) {
            return Err(moved());
        }
        staged.write_all(bytes)?;
        staged.as_file().sync_data()?;
        staged.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
}
