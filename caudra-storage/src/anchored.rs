//! A folder of notes below a trusted directory, reached without following a
//! symbolic link anywhere below it. On Unix every operation opens the trusted
//! directory, walks each folder below it with `O_NOFOLLOW | O_DIRECTORY`, and
//! acts on the last name relative to its parent's descriptor, so a link put
//! in place between a check and the write is never followed. Elsewhere each
//! part of the path is checked for a link before the operation.

use std::io;
use std::path::{Component, Path, PathBuf};

use crate::local_documents::MemoryFileStat;

const THROUGH_LINK: &str = "a symbolic link stands in the path";
const NOT_A_FILE: &str = "not a regular file";
const NOT_RELATIVE: &str = "the name must be a relative path without dot parts";
const HIDDEN_PREFIX: char = '.';

/// The folder `below` under the trusted directory `root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchoredDir {
    root: PathBuf,
    below: PathBuf,
}

impl AnchoredDir {
    pub fn new(root: PathBuf, below: PathBuf) -> Self {
        Self { root, below }
    }

    pub fn path(&self) -> PathBuf {
        self.root.join(&self.below)
    }

    /// The directory the folder is anchored at.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether the folder exists, reached through no link.
    pub fn exists(&self) -> io::Result<bool> {
        match imp::open_dir(self, false) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Every regular file below the folder that is not hidden, by its path
    /// joined with `/`; links are left out. `None` when the folder is gone.
    pub fn list(&self) -> io::Result<Option<Vec<MemoryFileStat>>> {
        self.list_while(|| true)
    }

    /// Like `list`, but stops before opening the next directory or inspecting
    /// its next entry when `visit` declines. Returns the files visited so far.
    pub fn list_while(
        &self,
        visit: impl FnMut() -> bool,
    ) -> io::Result<Option<Vec<MemoryFileStat>>> {
        let mut files = match imp::list(self, visit) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            listed => listed?,
        };
        files.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Some(files))
    }

    /// The text of file `name`, `None` when it has none. A file over `limit`
    /// bytes is refused as [`io::ErrorKind::FileTooLarge`] unread, and a
    /// link or anything but a regular file as [`io::ErrorKind::InvalidInput`].
    pub fn read(&self, name: &str, limit: u64) -> io::Result<Option<String>> {
        let parts = parts(name)?;
        match imp::read(self, &parts, limit) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            read => read.map(Some),
        }
    }

    /// Replaces file `name` whole with `contents`, creating the folders above
    /// it: a reader sees the old file or the new one, never a part.
    pub fn replace(&self, name: &str, contents: &[u8]) -> io::Result<()> {
        imp::replace(self, &parts(name)?, contents)
    }

    /// Removes file `name`, or a link in its place.
    pub fn unlink(&self, name: &str) -> io::Result<()> {
        imp::unlink(self, &parts(name)?)
    }

    /// Publish an independent file containing exactly the reviewed bytes. No rollback unlinks the destination
    /// or replaces a recreated source. A contested restore leaves both versions
    /// in the source collection, the captured one under its recovery name.
    pub fn move_exact(&self, name: &str, dest: &Self, image: &str) -> io::Result<()> {
        #[cfg(any(
            windows,
            target_os = "linux",
            target_os = "android",
            target_vendor = "apple"
        ))]
        {
            imp::move_exact(self, &parts(name)?, dest, image)
        }
        #[cfg(not(any(
            windows,
            target_os = "linux",
            target_os = "android",
            target_vendor = "apple"
        )))]
        {
            let _ = (name, dest, image);
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    /// Remove only directories, bottom-up. Unlike a listing followed by recursive
    /// deletion, the final rmdir cannot consume a file that arrived in between.
    pub fn remove_empty_tree(&self) -> io::Result<()> {
        if self.below.file_name().is_none()
            || !self
                .below
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, NOT_RELATIVE));
        }
        let mut pending = vec![(self.clone(), false)];
        while let Some((dir, visited)) = pending.pop() {
            let result =
                if visited {
                    imp::rmdir(&dir)
                } else {
                    pending.push((dir.clone(), true));
                    imp::subdirs(&dir).map(|children| {
                        pending.extend(children.into_iter().map(|name| {
                            (Self::new(dir.root.clone(), dir.below.join(name)), false)
                        }));
                    })
                };
            if let Err(error) = result
                && error.kind() != io::ErrorKind::NotFound
            {
                return Err(error);
            }
        }
        Ok(())
    }
}

fn parts(name: &str) -> io::Result<Vec<&str>> {
    let parts: Vec<&str> = name.split('/').collect();
    let plain = !name.is_empty()
        && parts.iter().all(|part| {
            let mut components = Path::new(part).components();
            matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
        });
    match plain {
        true => Ok(parts),
        false => Err(io::Error::new(io::ErrorKind::InvalidInput, NOT_RELATIVE)),
    }
}

fn through_link() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, THROUGH_LINK)
}

fn not_a_file() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, NOT_A_FILE)
}

fn hidden(name: &str) -> bool {
    name.starts_with(HIDDEN_PREFIX)
}

fn read_text(mut file: std::fs::File, length: u64, limit: u64) -> io::Result<String> {
    use std::io::Read;
    if length > limit {
        return Err(io::Error::from(io::ErrorKind::FileTooLarge));
    }
    let mut text = String::new();
    file.by_ref().take(limit + 1).read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(io::Error::from(io::ErrorKind::FileTooLarge));
    }
    Ok(text)
}

#[cfg(unix)]
mod imp {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::{self, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;

    use rustix::fs::{
        AtFlags, Dir, FileType, Mode, OFlags, Stat, fstat, mkdirat, open, openat, renameat, statat,
        unlinkat,
    };
    use rustix::io::Errno;

    use super::{AnchoredDir, MemoryFileStat, hidden, not_a_file, read_text, through_link};
    use crate::id::OwnerId;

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
    const FOLDER_MODE: Mode = Mode::RWXU;
    const FILE_MODE: Mode = Mode::RUSR
        .union(Mode::WUSR)
        .union(Mode::RGRP)
        .union(Mode::WGRP)
        .union(Mode::ROTH)
        .union(Mode::WOTH);
    pub(super) const STAGE_PREFIX: &str = ".caudra-sync-";
    /// How long after its last write a staged file counts as left behind:
    /// far longer than a replace takes.
    const STALE_STAGE_MS: i64 = 60_000;
    const MILLIS_PER_SECOND: i64 = 1_000;
    const NANOS_PER_MILLI: i64 = 1_000_000;

    /// `ELOOP` and `ENOTDIR` are what `O_NOFOLLOW` answers for a link.
    fn opened(errno: Errno) -> io::Error {
        match errno {
            Errno::LOOP | Errno::NOTDIR | Errno::MLINK => through_link(),
            errno => errno.into(),
        }
    }

    fn child(parent: &File, name: &OsStr, create: bool) -> io::Result<File> {
        match openat(parent, name, DIRECTORY, Mode::empty()) {
            Err(Errno::NOENT) if create => {
                match mkdirat(parent, name, FOLDER_MODE) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(errno) => return Err(errno.into()),
                }
                openat(parent, name, DIRECTORY, Mode::empty())
                    .map(File::from)
                    .map_err(opened)
            }
            opened_dir => opened_dir.map(File::from).map_err(opened),
        }
    }

    pub(super) fn open_dir(dir: &AnchoredDir, create: bool) -> io::Result<File> {
        let mut current = File::from(open(
            &dir.root,
            DIRECTORY.difference(OFlags::NOFOLLOW),
            Mode::empty(),
        )?);
        for component in dir.below.components() {
            let Component::Normal(name) = component else {
                return Err(through_link());
            };
            current = child(&current, name, create)?;
        }
        Ok(current)
    }

    /// The folder holding the last of `parts`, and that last name.
    fn parent<'a>(
        dir: &AnchoredDir,
        parts: &[&'a str],
        create: bool,
    ) -> io::Result<(File, &'a str)> {
        let (last, folders) = parts.split_last().ok_or_else(not_a_file)?;
        let mut current = open_dir(dir, create)?;
        for folder in folders {
            current = child(&current, OsStr::new(folder), create)?;
        }
        Ok((current, last))
    }

    pub(super) fn subdirs(dir: &AnchoredDir) -> io::Result<Vec<std::ffi::OsString>> {
        let folder = open_dir(dir, false)?;
        let mut children = Vec::new();
        for entry in Dir::read_from(&folder)? {
            let entry = entry?;
            let bytes = entry.file_name().to_bytes();
            if matches!(bytes, b"." | b"..") {
                continue;
            }
            let name = OsStr::from_bytes(bytes);
            let stat = statat(&folder, name, AtFlags::SYMLINK_NOFOLLOW)?;
            if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
                return Err(io::ErrorKind::DirectoryNotEmpty.into());
            }
            children.push(name.to_owned());
        }
        Ok(children)
    }

    pub(super) fn rmdir(dir: &AnchoredDir) -> io::Result<()> {
        let name = dir.below.file_name().ok_or_else(through_link)?;
        let parent = AnchoredDir::new(
            dir.root.clone(),
            dir.below.parent().ok_or_else(through_link)?.to_owned(),
        );
        Ok(unlinkat(
            open_dir(&parent, false)?,
            name,
            AtFlags::REMOVEDIR,
        )?)
    }

    pub(super) fn read(dir: &AnchoredDir, parts: &[&str], limit: u64) -> io::Result<String> {
        let (parent, name) = parent(dir, parts, false)?;
        let file = File::from(openat(&parent, name, READ, Mode::empty()).map_err(opened)?);
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(not_a_file());
        }
        read_text(file, metadata.len(), limit)
    }

    pub(super) fn replace(dir: &AnchoredDir, parts: &[&str], contents: &[u8]) -> io::Result<()> {
        let (parent, name) = parent(dir, parts, true)?;
        let stage = format!("{STAGE_PREFIX}{}", OwnerId::generate());
        let mut file = File::from(openat(&parent, stage.as_str(), STAGE, FILE_MODE)?);
        let written = file
            .lock()
            .and_then(|()| file.write_all(contents))
            .and_then(|()| file.sync_all())
            .and_then(|()| {
                renameat(&parent, stage.as_str(), &parent, name).map_err(io::Error::from)
            });
        if let Err(error) = written {
            let _ = unlinkat(&parent, stage.as_str(), AtFlags::empty());
            return Err(error);
        }
        parent.sync_all()
    }

    pub(super) fn unlink(dir: &AnchoredDir, parts: &[&str]) -> io::Result<()> {
        let (parent, name) = parent(dir, parts, false)?;
        unlinkat(&parent, name, AtFlags::empty())?;
        parent.sync_all()
    }

    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    pub(super) fn move_exact(
        dir: &AnchoredDir,
        parts: &[&str],
        dest: &AnchoredDir,
        image: &str,
    ) -> io::Result<()> {
        use crate::fault::{self, Fault};
        use rustix::fs::{RenameFlags, renameat_with};

        let (source, name) = parent(dir, parts, false)?;
        let (target, _) = parent(dest, parts, true)?;
        let recovered = format!("recovered-move-{}.md", OwnerId::generate());
        let exclusive = RenameFlags::NOREPLACE;
        renameat_with(&source, name, &source, recovered.as_str(), exclusive)?;
        let unchanged = || -> io::Result<()> {
            let file = File::from(
                openat(&source, recovered.as_str(), READ, Mode::empty()).map_err(opened)?,
            );
            let stat = file.metadata()?;
            if !stat.is_file()
                || stat.len() != image.len() as u64
                || read_text(file, stat.len(), stat.len())? != image
            {
                return Err(io::Error::other("the source changed before the move"));
            }
            Ok(())
        };
        let publish = || -> io::Result<()> {
            fault::reached(Fault::MoveCaptured)?;
            unchanged()?;
            match statat(&source, name, AtFlags::SYMLINK_NOFOLLOW) {
                Err(Errno::NOENT) => (),
                Err(error) => return Err(error.into()),
                Ok(_) => return Err(io::Error::other("the source was recreated during the move")),
            }
            let stage = format!("{STAGE_PREFIX}{}", OwnerId::generate());
            let mut file = File::from(openat(&target, stage.as_str(), STAGE, FILE_MODE)?);
            let written = file
                .lock()
                .and_then(|()| file.write_all(image.as_bytes()))
                .and_then(|()| file.sync_all())
                .and_then(|()| {
                    renameat_with(&target, stage.as_str(), &target, name, exclusive)
                        .map_err(io::Error::from)
                });
            if written.is_err() {
                let _ = unlinkat(&target, stage.as_str(), AtFlags::empty());
            }
            written?;
            target.sync_all()?;
            fault::reached(Fault::MovePublished)?;
            unchanged()?;
            Ok(unlinkat(&source, recovered.as_str(), AtFlags::empty())?)
        };
        if let Err(error) = publish() {
            if let Err(restore) =
                renameat_with(&source, recovered.as_str(), &source, name, exclusive)
            {
                return Err(io::Error::other(format!(
                    "{error}; restore refused ({restore}); retained {recovered}"
                )));
            }
            return Err(error);
        }
        source.sync_all()
    }

    /// Folder `path` below the notes folder, `""` for the notes folder.
    fn folder(dir: &AnchoredDir, path: &str) -> io::Result<File> {
        let mut current = open_dir(dir, false)?;
        for name in path.split('/').filter(|name| !name.is_empty()) {
            current = child(&current, OsStr::new(name), false)?;
        }
        Ok(current)
    }

    fn modified_ms(stat: &Stat) -> i64 {
        stat.st_mtime
            .saturating_mul(MILLIS_PER_SECOND)
            .saturating_add(stat.st_mtime_nsec as i64 / NANOS_PER_MILLI)
    }

    /// Whether `name` is one a replace stages under: the prefix, then an id
    /// exactly as [`OwnerId`] writes it.
    fn staged_name(name: &str) -> bool {
        name.strip_prefix(STAGE_PREFIX).is_some_and(|id| {
            id.parse::<OwnerId>()
                .is_ok_and(|parsed| parsed.to_string() == id)
        })
    }

    /// Removes stage `name` from `folder` when a replace left it behind as
    /// its process died: untouched for a while, and no longer locked by the
    /// replace that wrote it.
    fn sweep_stage(folder: &File, name: &OsStr, path: &str) {
        let Ok(file) = openat(folder, name, READ, Mode::empty()).map(File::from) else {
            return;
        };
        let Ok(stat) = fstat(&file) else {
            return;
        };
        let stale = FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
            && modified_ms(&stat).saturating_add(STALE_STAGE_MS)
                < jiff::Timestamp::now().as_millisecond();
        if !stale || file.try_lock().is_err() {
            return;
        }
        if let Err(error) = unlinkat(folder, name, AtFlags::empty()) {
            tracing::warn!(file = %path, %error, "a staged memory note left behind stays");
        }
    }

    pub(super) fn list(
        dir: &AnchoredDir,
        mut visit: impl FnMut() -> bool,
    ) -> io::Result<Vec<MemoryFileStat>> {
        let mut files = Vec::new();
        let mut pending = vec![String::new()];
        while let Some(prefix) = pending.pop() {
            if !visit() {
                break;
            }
            let folder = match folder(dir, &prefix) {
                Ok(folder) => folder,
                Err(error) if prefix.is_empty() => return Err(error),
                Err(error) => {
                    tracing::warn!(directory = %prefix, %error, "memory notes directory skipped");
                    continue;
                }
            };
            for entry in Dir::read_from(&folder)? {
                if !visit() {
                    return Ok(files);
                }
                let entry = entry?;
                let bytes = entry.file_name().to_bytes();
                let Ok(name) = std::str::from_utf8(bytes) else {
                    continue;
                };
                if hidden(name) {
                    if staged_name(name) {
                        sweep_stage(&folder, OsStr::from_bytes(bytes), name);
                    }
                    continue;
                }
                let path = match prefix.is_empty() {
                    true => name.to_owned(),
                    false => format!("{prefix}/{name}"),
                };
                let stat =
                    match statat(&folder, OsStr::from_bytes(bytes), AtFlags::SYMLINK_NOFOLLOW) {
                        Ok(stat) => stat,
                        Err(Errno::NOENT) => continue,
                        Err(errno) => return Err(errno.into()),
                    };
                match FileType::from_raw_mode(stat.st_mode) {
                    FileType::Directory => pending.push(path),
                    FileType::RegularFile => files.push(MemoryFileStat {
                        name: path,
                        size: u64::try_from(stat.st_size).unwrap_or(u64::MAX),
                        modified_ms: modified_ms(&stat),
                    }),
                    _ => {}
                }
            }
        }
        Ok(files)
    }
}

#[cfg(not(unix))]
mod imp {
    use std::fs::{self, File};
    use std::io;
    use std::path::{Path, PathBuf};

    use super::{AnchoredDir, MemoryFileStat, hidden, not_a_file, read_text, through_link};
    use crate::atomic_write;

    fn modified_ms(metadata: &fs::Metadata) -> i64 {
        metadata
            .modified()
            .ok()
            .and_then(|modified| jiff::Timestamp::try_from(modified).ok())
            .map_or(0, |modified| modified.as_millisecond())
    }

    /// `path`, refused when a link stands at it or at any part below the
    /// trusted directory.
    fn checked(dir: &AnchoredDir, below: &Path) -> io::Result<PathBuf> {
        let mut path = dir.root.clone();
        for part in below.components() {
            path.push(part);
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_symlink() => return Err(through_link()),
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(path)
    }

    fn note(dir: &AnchoredDir, parts: &[&str]) -> io::Result<PathBuf> {
        checked(
            dir,
            &parts
                .iter()
                .fold(dir.below.clone(), |path, part| path.join(part)),
        )
    }

    pub(super) fn open_dir(dir: &AnchoredDir, _create: bool) -> io::Result<PathBuf> {
        let path = checked(dir, &dir.below)?;
        match fs::metadata(&path)?.is_dir() {
            true => Ok(path),
            false => Err(io::Error::from(io::ErrorKind::NotFound)),
        }
    }

    pub(super) fn read(dir: &AnchoredDir, parts: &[&str], limit: u64) -> io::Result<String> {
        let path = note(dir, parts)?;
        let metadata = fs::metadata(&path)?;
        if !metadata.is_file() {
            return Err(not_a_file());
        }
        read_text(File::open(path)?, metadata.len(), limit)
    }

    pub(super) fn replace(dir: &AnchoredDir, parts: &[&str], contents: &[u8]) -> io::Result<()> {
        let path = note(dir, parts)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        atomic_write(&note(dir, parts)?, contents).map_err(io::Error::other)
    }

    pub(super) fn unlink(dir: &AnchoredDir, parts: &[&str]) -> io::Result<()> {
        fs::remove_file(note(dir, parts)?)
    }

    #[cfg(windows)]
    pub(super) fn move_exact(
        dir: &AnchoredDir,
        parts: &[&str],
        dest: &AnchoredDir,
        image: &str,
    ) -> io::Result<()> {
        use crate::fault::{self, Fault};
        use crate::{id::OwnerId, move_file_write_through};
        use std::io::Write;
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_READ, FILE_SHARE_WRITE,
        };

        // Pin every parent against rename/delete and refuse junctions as well as symlinks.
        let mut pinned = Vec::new();
        for (root, create) in [(dir, false), (dest, true)] {
            let mut parent = root.root.clone();
            for component in root
                .below
                .iter()
                .chain(parts[..parts.len() - 1].iter().map(std::ffi::OsStr::new))
            {
                parent.push(component);
                if create
                    && let Err(e) = fs::create_dir(&parent)
                    && e.kind() != io::ErrorKind::AlreadyExists
                {
                    return Err(e);
                }
                let f = fs::OpenOptions::new()
                    .read(true)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(&parent)?;
                let meta = f.metadata()?;
                if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(through_link());
                }
                pinned.push(f);
            }
        }
        let src = note(dir, parts)?;
        let dst = note(dest, parts)?;
        let recovered = src.with_file_name(format!("recovered-move-{}.md", OwnerId::generate()));
        move_file_write_through(&src, &recovered, false)?;
        let unchanged = || {
            let f = fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&recovered)?;
            let meta = f.metadata()?;
            if !meta.is_file()
                || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
                || meta.len() != image.len() as u64
                || read_text(f, meta.len(), meta.len())? != image
            {
                return Err(io::Error::other("the source changed before the move"));
            }
            Ok(())
        };
        let publish = || {
            fault::reached(Fault::MoveCaptured)?;
            unchanged()?;
            if src.try_exists()? {
                return Err(io::Error::other("the source was recreated during the move"));
            }
            let mut staged =
                tempfile::NamedTempFile::new_in(dst.parent().ok_or_else(through_link)?)?;
            staged.write_all(image.as_bytes())?;
            staged.as_file().sync_all()?;
            staged.persist_noclobber(&dst).map_err(|e| e.error)?;
            fault::reached(Fault::MovePublished)?;
            unchanged()?;
            fs::remove_file(&recovered)
        };
        if let Err(error) = publish() {
            if let Err(restore) = move_file_write_through(&recovered, &src, false) {
                return Err(io::Error::other(format!(
                    "{error}; restore refused ({restore}); retained {}",
                    recovered.display()
                )));
            }
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn subdirs(dir: &AnchoredDir) -> io::Result<Vec<std::ffi::OsString>> {
        fs::read_dir(open_dir(dir, false)?)?
            .map(|entry| {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    return Err(io::ErrorKind::DirectoryNotEmpty.into());
                }
                Ok(entry.file_name())
            })
            .collect()
    }

    pub(super) fn rmdir(dir: &AnchoredDir) -> io::Result<()> {
        fs::remove_dir(checked(dir, &dir.below)?)
    }

    pub(super) fn list(
        dir: &AnchoredDir,
        mut visit: impl FnMut() -> bool,
    ) -> io::Result<Vec<MemoryFileStat>> {
        let root = open_dir(dir, false)?;
        let mut files = Vec::new();
        let mut pending = vec![(root, String::new())];
        while let Some((folder, prefix)) = pending.pop() {
            if !visit() {
                break;
            }
            for entry in fs::read_dir(&folder)? {
                if !visit() {
                    return Ok(files);
                }
                let entry = entry?;
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if hidden(&name) {
                    continue;
                }
                let path = match prefix.is_empty() {
                    true => name.clone(),
                    false => format!("{prefix}/{name}"),
                };
                let metadata = entry.metadata()?;
                if metadata.is_dir() && !metadata.file_type().is_symlink() {
                    pending.push((entry.path(), path));
                } else if metadata.is_file() {
                    files.push(MemoryFileStat {
                        name: path,
                        size: metadata.len(),
                        modified_ms: modified_ms(&metadata),
                    });
                }
            }
        }
        Ok(files)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs::{self, File};
    use std::io::ErrorKind;
    use std::os::unix::fs::symlink;
    use std::time::{Duration, SystemTime};

    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::AnchoredDir;
    use super::imp::STAGE_PREFIX;
    use crate::id::OwnerId;

    const BELOW: &str = "global/team/memories";
    const NAME: &str = "deploy.md";
    const NESTED: &str = "ops/deploy.md";
    const BODY: &str = "# Deploy\nFrom main.";
    const SECRET: &str = "secret";
    const LIMIT: u64 = 1024;
    const FOREIGN_STAGE: &str = ".caudra-sync-foo";
    const LONG_AGO: Duration = Duration::from_secs(3_600);

    fn anchored() -> (TempDir, AnchoredDir) {
        let root = tempdir().expect("root");
        let dir = AnchoredDir::new(root.path().to_path_buf(), BELOW.into());
        (root, dir)
    }

    #[test_case(NAME ; "at_the_top")]
    #[test_case(NESTED ; "in_a_folder")]
    fn a_replaced_note_reads_back_and_lists(name: &str) {
        let (_root, dir) = anchored();
        dir.replace(name, BODY.as_bytes()).expect("replace");
        assert_eq!(dir.read(name, LIMIT).expect("read").as_deref(), Some(BODY));
        let listed: Vec<String> = dir
            .list()
            .expect("list")
            .expect("folder")
            .into_iter()
            .map(|stat| stat.name)
            .collect();
        assert_eq!(listed, [name]);
        dir.unlink(name).expect("unlink");
        assert_eq!(
            dir.unlink(name).expect_err("gone").kind(),
            ErrorKind::NotFound
        );
        assert_eq!(dir.read(name, LIMIT).expect("read"), None);
    }

    #[test]
    fn empty_only_cleanup_keeps_new_files_and_removes_empty_subdirectories() {
        let (_root, dir) = anchored();
        dir.replace(NESTED, BODY.as_bytes()).unwrap();
        assert_eq!(
            dir.remove_empty_tree().unwrap_err().kind(),
            ErrorKind::DirectoryNotEmpty
        );
        assert_eq!(dir.read(NESTED, LIMIT).unwrap().as_deref(), Some(BODY));
        dir.unlink(NESTED).unwrap();
        dir.remove_empty_tree().unwrap();
        assert!(!dir.exists().unwrap());
    }

    #[test]
    fn a_link_to_a_file_is_never_read_listed_or_written_through() {
        let (root, dir) = anchored();
        let outside = root.path().join(SECRET);
        fs::write(&outside, SECRET).expect("outside");
        fs::create_dir_all(dir.path()).expect("folder");
        symlink(&outside, dir.path().join(NAME)).expect("link");
        assert_eq!(
            dir.read(NAME, LIMIT).expect_err("refused").kind(),
            ErrorKind::InvalidInput
        );
        assert!(dir.list().expect("list").expect("folder").is_empty());
        dir.replace(NAME, BODY.as_bytes())
            .expect("replace the link itself");
        assert_eq!(fs::read_to_string(&outside).expect("outside"), SECRET);
    }

    #[test]
    fn a_link_in_place_of_a_folder_is_refused() {
        let (root, dir) = anchored();
        let outside = root.path().join(SECRET);
        fs::create_dir_all(&outside).expect("outside");
        fs::create_dir_all(dir.path()).expect("folder");
        symlink(&outside, dir.path().join("ops")).expect("link");
        assert_eq!(
            dir.replace(NESTED, BODY.as_bytes())
                .expect_err("refused")
                .kind(),
            ErrorKind::InvalidInput
        );
        assert!(fs::read_dir(&outside).expect("outside").next().is_none());
        assert!(dir.list().expect("list").expect("folder").is_empty());
    }

    #[test]
    fn a_link_in_place_of_the_collection_is_refused() {
        let (root, dir) = anchored();
        let outside = root.path().join(SECRET);
        fs::create_dir_all(&outside).expect("outside");
        fs::create_dir_all(root.path().join("global")).expect("global");
        symlink(&outside, root.path().join("global/team")).expect("link");
        assert_eq!(
            dir.exists().expect_err("refused").kind(),
            ErrorKind::InvalidInput
        );
        assert!(dir.replace(NAME, BODY.as_bytes()).is_err());
    }

    #[test]
    fn a_file_over_the_limit_is_refused_unread() {
        let (_root, dir) = anchored();
        dir.replace(NAME, &vec![b'a'; LIMIT as usize + 1])
            .expect("replace");
        assert_eq!(
            dir.read(NAME, LIMIT).expect_err("refused").kind(),
            ErrorKind::FileTooLarge
        );
    }

    #[test]
    fn a_missing_folder_lists_as_none() {
        let (_root, dir) = anchored();
        assert!(dir.list().expect("list").is_none());
        assert!(!dir.exists().expect("exists"));
    }

    #[derive(Debug, Clone, Copy)]
    enum Stage {
        LeftBehind,
        BeingWritten,
        StillLocked,
        Foreign,
    }

    #[test_case(Stage::LeftBehind, false ; "a_stage_left_behind_goes")]
    #[test_case(Stage::BeingWritten, true ; "a_stage_being_written_stays")]
    #[test_case(Stage::StillLocked, true ; "a_stage_its_writer_still_locks_stays")]
    #[test_case(Stage::Foreign, true ; "a_file_caudra_never_staged_stays")]
    fn a_listing_sweeps_only_a_stage_left_behind(stage: Stage, kept: bool) {
        let (_root, dir) = anchored();
        dir.replace(NAME, BODY.as_bytes()).expect("replace");
        let name = match stage {
            Stage::Foreign => FOREIGN_STAGE.to_owned(),
            _ => format!("{STAGE_PREFIX}{}", OwnerId::generate()),
        };
        let age = match stage {
            Stage::BeingWritten => Duration::ZERO,
            _ => LONG_AGO,
        };
        let path = dir.path().join(name);
        let file = File::create(&path).expect("stage");
        file.set_modified(SystemTime::now() - age).expect("age");
        let writer = File::open(&path).expect("writer");
        if let Stage::StillLocked = stage {
            writer.lock().expect("lock");
        }

        let listed = dir.list().expect("list").expect("folder");

        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(path.exists(), kept);
    }
}

#[cfg(all(test, windows))]
mod windows_move_tests {
    use super::AnchoredDir;
    use std::{fs, io::Write};

    #[test]
    fn windows_move_refuses_collisions_and_isolates_the_published_file() {
        let root = tempfile::tempdir().unwrap();
        let from = AnchoredDir::new(root.path().to_owned(), "source".into());
        let to = AnchoredDir::new(root.path().to_owned(), "destination".into());
        const NAME: &str = "folder/note.md";
        const REVIEWED: &str = "reviewed bytes";
        from.replace(NAME, REVIEWED.as_bytes()).unwrap();
        to.replace(NAME, b"other").unwrap();
        assert!(from.move_exact(NAME, &to, REVIEWED).is_err());
        assert_eq!(fs::read(to.path().join(NAME)).unwrap(), b"other");
        to.unlink(NAME).unwrap();
        let mut writer = fs::OpenOptions::new()
            .write(true)
            .open(from.path().join(NAME))
            .unwrap();
        from.move_exact(NAME, &to, REVIEWED).unwrap();
        writer.write_all(b"changed after success").unwrap();
        drop(writer);
        assert!(!from.path().join(NAME).exists());
        assert_eq!(fs::read(to.path().join(NAME)).unwrap(), REVIEWED.as_bytes());
    }
}
