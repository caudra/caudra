//! A draft's files read, and a checkout's files written, without following a symlink below the
//! directory named. On Unix every folder and file is opened relative to its parent with
//! `O_NOFOLLOW`, so a link swapped in between a check and a read is refused rather than followed.
//! A checkout writes only into a directory it creates itself, and only files it creates.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::bundle::{BundleError, MAX_FILE_BYTES, MAX_FILES, SEPARATOR, allowed};

pub(crate) const THROUGH_LINK: &str = "a symlink or special file sits where a folder or file was";

/// Every file under `dir`, as `/`-separated relative paths, each checked before it is read.
pub(crate) fn read_tree(dir: &Path) -> Result<Vec<(String, Vec<u8>)>, BundleError> {
    let mut files = Vec::new();
    imp::collect(dir, &mut files)?;
    Ok(files)
}

/// Creates `dest`, which must not exist yet, and writes `files` into it.
pub(crate) fn write_tree(dest: &Path, files: &[(String, Vec<u8>)]) -> io::Result<()> {
    fs::create_dir(dest)?;
    imp::fill(dest, files)
}

/// Refuses a file a bundle may not hold before it is read.
fn admit(relative: &str, bytes: u64, held: usize) -> Result<(), BundleError> {
    if !allowed(relative) {
        return Err(BundleError::NotAllowed(relative.to_owned()));
    }
    if bytes > MAX_FILE_BYTES as u64 {
        return Err(BundleError::FileTooLarge {
            path: relative.to_owned(),
            bytes,
        });
    }
    if held == MAX_FILES {
        return Err(BundleError::TooManyFiles);
    }
    Ok(())
}

/// Reads one byte past the limit, so a file that grew since it was admitted is still refused.
fn read_capped(file: File, relative: &str, path: PathBuf) -> Result<Vec<u8>, BundleError> {
    let mut content = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut content)
        .map_err(|source| BundleError::Io { path, source })?;
    if content.len() > MAX_FILE_BYTES {
        return Err(BundleError::FileTooLarge {
            path: relative.to_owned(),
            bytes: content.len() as u64,
        });
    }
    Ok(content)
}

fn through_link() -> io::Error {
    io::Error::other(THROUGH_LINK)
}

#[cfg(unix)]
mod imp {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::{self, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, mkdirat, open, openat, statat};
    use rustix::io::Errno;

    use super::{BundleError, SEPARATOR, admit, read_capped, through_link};

    const DIRECTORY: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    const READ: OFlags = OFlags::RDONLY
        .union(OFlags::NOFOLLOW)
        .union(OFlags::NONBLOCK)
        .union(OFlags::CLOEXEC);
    const CREATE: OFlags = OFlags::WRONLY
        .union(OFlags::CREATE)
        .union(OFlags::EXCL)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    const FILE_MODE: u32 = 0o600;
    const CURRENT: &[u8] = b".";
    const PARENT: &[u8] = b"..";

    /// `ELOOP`, `ENOTDIR` and `EMLINK` are what `O_NOFOLLOW` answers for a link.
    fn is_link(errno: Errno) -> bool {
        matches!(errno, Errno::LOOP | Errno::NOTDIR | Errno::MLINK)
    }

    pub(super) fn collect(
        dir: &Path,
        files: &mut Vec<(String, Vec<u8>)>,
    ) -> Result<(), BundleError> {
        let root =
            open(dir, DIRECTORY.difference(OFlags::NOFOLLOW), Mode::empty()).map_err(|errno| {
                BundleError::Io {
                    path: dir.to_path_buf(),
                    source: errno.into(),
                }
            })?;
        walk(dir, &File::from(root), "", files)
    }

    fn walk(
        root: &Path,
        folder: &File,
        prefix: &str,
        files: &mut Vec<(String, Vec<u8>)>,
    ) -> Result<(), BundleError> {
        let failed = |relative: &str, source: io::Error| BundleError::Io {
            path: root.join(relative),
            source,
        };
        let mut names = Vec::new();
        for entry in Dir::read_from(folder).map_err(|errno| failed(prefix, errno.into()))? {
            let entry = entry.map_err(|errno| failed(prefix, errno.into()))?;
            let name = entry.file_name().to_bytes();
            if name != CURRENT && name != PARENT {
                names.push(name.to_vec());
            }
        }
        names.sort();
        for bytes in names {
            let name = std::str::from_utf8(&bytes).map_err(|_| {
                BundleError::NotUtf8(format!("{prefix}{}", String::from_utf8_lossy(&bytes)))
            })?;
            let relative = format!("{prefix}{name}");
            let refused = |errno: Errno| match is_link(errno) {
                true => BundleError::NotRegular(relative.clone()),
                false => failed(&relative, errno.into()),
            };
            let stat = statat(folder, OsStr::from_bytes(&bytes), AtFlags::SYMLINK_NOFOLLOW)
                .map_err(refused)?;
            match FileType::from_raw_mode(stat.st_mode) {
                FileType::Directory => {
                    let child = openat(folder, name, DIRECTORY, Mode::empty()).map_err(refused)?;
                    walk(
                        root,
                        &File::from(child),
                        &format!("{relative}{SEPARATOR}"),
                        files,
                    )?;
                }
                FileType::RegularFile => {
                    admit(
                        &relative,
                        u64::try_from(stat.st_size).unwrap_or(u64::MAX),
                        files.len(),
                    )?;
                    let file =
                        File::from(openat(folder, name, READ, Mode::empty()).map_err(refused)?);
                    let metadata = file
                        .metadata()
                        .map_err(|source| failed(&relative, source))?;
                    if !metadata.is_file() {
                        return Err(BundleError::NotRegular(relative));
                    }
                    let content = read_capped(file, &relative, root.join(&relative))?;
                    files.push((relative, content));
                }
                _ => return Err(BundleError::NotRegular(relative)),
            }
        }
        Ok(())
    }

    fn opened(errno: Errno) -> io::Error {
        match is_link(errno) {
            true => through_link(),
            false => errno.into(),
        }
    }

    /// The folder `name` under `parent`, created when missing, never through a link.
    fn child(parent: &File, name: &str) -> io::Result<File> {
        match openat(parent, name, DIRECTORY, Mode::empty()) {
            Err(Errno::NOENT) => {
                mkdirat(parent, name, Mode::RWXU)?;
                openat(parent, name, DIRECTORY, Mode::empty())
                    .map(File::from)
                    .map_err(opened)
            }
            opened_dir => opened_dir.map(File::from).map_err(opened),
        }
    }

    pub(super) fn fill(dest: &Path, files: &[(String, Vec<u8>)]) -> io::Result<()> {
        let root = File::from(open(dest, DIRECTORY, Mode::empty()).map_err(opened)?);
        for (path, content) in files {
            let mut parts: Vec<&str> = path.split(SEPARATOR).collect();
            let name = parts.pop().ok_or_else(through_link)?;
            let mut folder = root.try_clone()?;
            for part in parts {
                folder = child(&folder, part)?;
            }
            let mut file = File::from(
                openat(&folder, name, CREATE, Mode::from_raw_mode(FILE_MODE)).map_err(opened)?,
            );
            file.write_all(content)?;
        }
        Ok(())
    }
}

#[cfg(not(unix))]
mod imp {
    use std::fs::{self, OpenOptions};
    use std::io::{self, Write};
    use std::path::Path;

    use super::{BundleError, SEPARATOR, admit, read_capped, through_link};

    pub(super) fn collect(
        dir: &Path,
        files: &mut Vec<(String, Vec<u8>)>,
    ) -> Result<(), BundleError> {
        walk(dir, dir, "", files)
    }

    fn walk(
        root: &Path,
        dir: &Path,
        prefix: &str,
        files: &mut Vec<(String, Vec<u8>)>,
    ) -> Result<(), BundleError> {
        let failed = |path: &Path, source| BundleError::Io {
            path: path.to_path_buf(),
            source,
        };
        let mut entries = fs::read_dir(dir)
            .and_then(|entries| entries.collect::<Result<Vec<_>, _>>())
            .map_err(|source| failed(dir, source))?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let name = entry.file_name();
            let name = name.to_str().ok_or_else(|| {
                BundleError::NotUtf8(format!("{prefix}{}", name.to_string_lossy()))
            })?;
            let relative = format!("{prefix}{name}");
            let path = entry.path();
            let kind = fs::symlink_metadata(&path).map_err(|source| failed(&path, source))?;
            if kind.is_dir() {
                walk(root, &path, &format!("{relative}{SEPARATOR}"), files)?;
                continue;
            }
            if !kind.is_file() {
                return Err(BundleError::NotRegular(relative));
            }
            admit(&relative, kind.len(), files.len())?;
            let file = fs::File::open(&path).map_err(|source| failed(&path, source))?;
            let content = read_capped(file, &relative, root.join(&relative))?;
            files.push((relative, content));
        }
        Ok(())
    }

    pub(super) fn fill(dest: &Path, files: &[(String, Vec<u8>)]) -> io::Result<()> {
        for (path, content) in files {
            let mut target = dest.to_path_buf();
            let mut parts: Vec<&str> = path.split(SEPARATOR).collect();
            let name = parts.pop().ok_or_else(through_link)?;
            for part in parts {
                target.push(part);
                match fs::symlink_metadata(&target) {
                    Ok(kind) if kind.is_dir() => {}
                    Ok(_) => return Err(through_link()),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        fs::create_dir(&target)?;
                    }
                    Err(error) => return Err(error),
                }
            }
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(target.join(name))?
                .write_all(content)?;
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;

    use super::*;
    use crate::bundle::APP_SOURCE;

    const SOURCE: &[u8] = b"export const meta = {};";
    const UI_DIR: &str = "ui";
    const UI_FILE: &str = "ui/list.tsx";

    #[test]
    fn a_symlinked_folder_in_a_draft_is_refused() {
        let draft = TempDir::new().unwrap();
        let elsewhere = TempDir::new().unwrap();
        fs::write(draft.path().join(APP_SOURCE), SOURCE).unwrap();
        fs::write(elsewhere.path().join("list.tsx"), SOURCE).unwrap();
        symlink(elsewhere.path(), draft.path().join(UI_DIR)).unwrap();
        assert!(matches!(
            read_tree(draft.path()),
            Err(BundleError::NotRegular(path)) if path == UI_DIR
        ));
    }

    #[test]
    fn a_checkout_never_writes_through_a_link_inside_it() {
        let dest = TempDir::new().unwrap();
        let elsewhere = TempDir::new().unwrap();
        symlink(elsewhere.path(), dest.path().join(UI_DIR)).unwrap();
        let files = vec![(UI_FILE.to_owned(), SOURCE.to_vec())];
        let error = imp::fill(dest.path(), &files).unwrap_err();
        assert_eq!(error.to_string(), THROUGH_LINK);
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_checkout_into_an_existing_directory_is_refused() {
        let dest = TempDir::new().unwrap();
        let files = vec![(APP_SOURCE.to_owned(), SOURCE.to_vec())];
        let error = write_tree(dest.path(), &files).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);
    }
}
