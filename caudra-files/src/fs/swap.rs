//! Replacing several entries of a [`Root`] together, all of them or none. Each replacement is
//! staged beside the entry it replaces first. Then each entry is moved aside, checked against
//! what the caller saw there, and only then does its replacement take its place. Until the
//! caller keeps what landed, every entry moved aside can be put back.

#[cfg(unix)]
use std::ffi::OsStr;
use std::fs::{self, File, TryLockError};
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tempfile::{Builder, TempPath};
use tracing::{debug, warn};

use super::confined::{Error, NOT_A_FILE, Root, TEMPORARY_PREFIX, open_no_follow};
use super::read::SaveError;

const CHUNK_BYTES: usize = 1 << 16;
#[cfg(unix)]
const NEW_FILE_MODE: u32 = 0o644;
#[cfg(unix)]
const EXECUTABLE_BITS: u32 = 0o111;
const ASIDE_RANDOM_BYTES: usize = 16;

/// What an entry holds on disk, which its replacement checks again once it moved it aside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Present {
    Missing,
    File {
        sha256: Vec<u8>,
        executable: bool,
    },
    Symlink(Vec<u8>),
    /// A folder, or anything else no replacement takes the place of.
    Other,
}

/// What a replacement leaves at an entry.
pub enum Replacement<'a> {
    File {
        contents: Box<dyn Read + 'a>,
        executable: bool,
    },
    Symlink(Vec<u8>),
    Missing,
}

/// One entry to replace, and what the caller saw there.
pub struct Swap<'a> {
    pub relative: String,
    pub expected: Present,
    pub replacement: Replacement<'a>,
}

/// Replacements that landed. Dropped unkept, it puts back every entry they moved aside.
pub struct Swapped {
    steps: Vec<Step>,
    created: Vec<PathBuf>,
}

struct Step {
    path: PathBuf,
    aside: Option<PathBuf>,
    installed: bool,
}

impl Root {
    /// What is at `relative`, following no link.
    pub fn present(&self, relative: &str) -> Result<Present, Error> {
        present_at(&self.entry_path(relative)?)
    }

    /// Replaces every entry `swaps` names, or none: an entry no longer what its swap expected is
    /// refused as [`SaveError::Stale`], and every one replaced before it is put back.
    pub fn swap(&self, swaps: Vec<Swap<'_>>) -> Result<Swapped, Error> {
        let mut swapped = Swapped {
            steps: Vec::with_capacity(swaps.len()),
            created: Vec::new(),
        };
        let mut staged = Vec::with_capacity(swaps.len());
        for swap in swaps {
            if swap.relative.is_empty() {
                return Err(Error::Path);
            }
            if swap.expected == Present::Other {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, NOT_A_FILE).into());
            }
            let path = self.entry_path(&swap.relative)?;
            if !matches!(swap.replacement, Replacement::Missing) {
                swapped
                    .created
                    .extend(self.created_parents(&swap.relative)?);
            }
            let temporary = match swap.replacement {
                Replacement::Missing => None,
                Replacement::File {
                    contents,
                    executable,
                } => Some(stage_file(&path, contents, executable, &swap.expected)?),
                Replacement::Symlink(target) => Some(stage_link(&path, &target)?),
            };
            staged.push((path, swap.expected, temporary));
        }
        let mut held = Vec::with_capacity(staged.len());
        for (path, expected, temporary) in staged {
            held.push(hold(&path)?);
            let aside = move_aside(&path)?;
            let found = match &aside {
                Some(aside) => present_at(aside)?,
                None => Present::Missing,
            };
            swapped.steps.push(Step {
                path: path.clone(),
                aside,
                installed: false,
            });
            if found != expected {
                return Err(Error::Save(SaveError::Stale(path)));
            }
            if let Some(temporary) = temporary {
                temporary
                    .persist_noclobber(&path)
                    .map_err(|_| Error::Save(SaveError::Stale(path)))?;
                if let Some(step) = swapped.steps.last_mut() {
                    step.installed = true;
                }
            }
        }
        Ok(swapped)
    }

    /// Creates the folders above `relative` that are missing, answering them outermost first.
    fn created_parents(&self, relative: &str) -> Result<Vec<PathBuf>, Error> {
        let mut missing = Vec::new();
        let mut parent = self.entry_path(relative)?;
        while parent.pop() && parent != self.path() {
            match fs::symlink_metadata(&parent) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    missing.push(parent.clone())
                }
                _ => break,
            }
        }
        self.create_parents(relative)?;
        missing.reverse();
        Ok(missing)
    }
}

impl Swapped {
    /// Keeps every replacement, removing what they moved aside.
    pub fn keep(mut self) {
        for step in self.steps.drain(..) {
            if let Some(aside) = step.aside
                && let Err(error) = fs::remove_file(&aside)
            {
                warn!(path = %aside.display(), %error, "could not remove a replaced entry");
            }
        }
        self.created.clear();
    }
}

impl Drop for Swapped {
    fn drop(&mut self) {
        for step in self.steps.drain(..).rev() {
            if step.installed
                && let Err(error) = fs::remove_file(&step.path)
            {
                warn!(path = %step.path.display(), %error, "could not take back a replacement");
                continue;
            }
            if let Some(aside) = step.aside
                && let Err(error) = fs::rename(&aside, &step.path)
            {
                warn!(
                    path = %step.path.display(),
                    aside = %aside.display(),
                    %error,
                    "could not put back an entry moved aside"
                );
            }
        }
        for folder in self.created.drain(..).rev() {
            let _ = fs::remove_dir(folder);
        }
    }
}

fn present_at(path: &Path) -> Result<Present, Error> {
    let metadata = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Present::Missing),
        Err(error) => return Err(error.into()),
        Ok(metadata) => metadata,
    };
    if metadata.is_symlink() {
        return Ok(Present::Symlink(link_target(path)?));
    }
    if !metadata.is_file() {
        return Ok(Present::Other);
    }
    let mut file = open_no_follow(path)?;
    let mut hasher = Sha256::new();
    let mut chunk = vec![0; CHUNK_BYTES];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => hasher.update(&chunk[..read]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
    #[cfg(unix)]
    let executable = metadata.permissions().mode() & EXECUTABLE_BITS != 0;
    #[cfg(not(unix))]
    let executable = false;
    Ok(Present::File {
        sha256: hasher.finalize().to_vec(),
        executable,
    })
}

fn link_target(path: &Path) -> io::Result<Vec<u8>> {
    Ok(fs::read_link(path)?.as_os_str().as_encoded_bytes().to_vec())
}

/// `contents` written beside `path`, ready to take its place with the permissions of the file
/// there, or a new file's, its executable bits as `executable` says.
fn stage_file(
    path: &Path,
    mut contents: Box<dyn Read + '_>,
    executable: bool,
    expected: &Present,
) -> Result<TempPath, Error> {
    let parent = path.parent().ok_or(Error::Path)?;
    let mut file = Builder::new()
        .prefix(TEMPORARY_PREFIX)
        .tempfile_in(parent)?;
    io::copy(&mut contents, file.as_file_mut())?;
    #[cfg(unix)]
    {
        let mode = match expected {
            Present::File { .. } => fs::symlink_metadata(path)?.permissions().mode(),
            _ => NEW_FILE_MODE,
        };
        let mode = match executable {
            true => mode | EXECUTABLE_BITS,
            false => mode & !EXECUTABLE_BITS,
        };
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (expected, executable);
    file.as_file().sync_all()?;
    Ok(file.into_temp_path())
}

/// A link to `target` beside `path`, ready to take its place.
#[cfg(unix)]
fn stage_link(path: &Path, target: &[u8]) -> Result<TempPath, Error> {
    let staged = path.parent().ok_or(Error::Path)?.join(aside_name()?);
    symlink(OsStr::from_bytes(target), &staged)?;
    Ok(TempPath::try_from_path(staged)?)
}

#[cfg(not(unix))]
fn stage_link(_: &Path, _: &[u8]) -> Result<TempPath, Error> {
    Err(io::Error::from(io::ErrorKind::Unsupported).into())
}

/// The file at `path`, locked against an editor's save, so neither replaces it while the other
/// does. The lock is shared: on Windows a lock binds every other handle, and the swap reads the
/// file back through one. `None` when no regular file is there or the file system refuses the
/// lock, and [`SaveError::Busy`] while another save or program holds it.
fn hold(path: &Path) -> Result<Option<File>, Error> {
    let Ok(file) = open_no_follow(path) else {
        return Ok(None);
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(file)),
        #[cfg(unix)]
        Err(TryLockError::WouldBlock) => Err(Error::Save(SaveError::Busy(path.to_path_buf()))),
        #[cfg(not(unix))]
        Err(TryLockError::WouldBlock) => Err(io::Error::from(io::ErrorKind::WouldBlock).into()),
        Err(TryLockError::Error(error)) => {
            debug!(path = %path.display(), %error, "replacing without the lock the file system refused");
            Ok(None)
        }
    }
}

/// Moves the entry at `path` aside in its own folder, answering where, `None` when there was none.
fn move_aside(path: &Path) -> Result<Option<PathBuf>, Error> {
    let aside = path.parent().ok_or(Error::Path)?.join(aside_name()?);
    match fs::rename(path, &aside) {
        Ok(()) => Ok(Some(aside)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn aside_name() -> io::Result<String> {
    let mut random = [0; ASIDE_RANDOM_BYTES];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    Ok(format!(
        "{TEMPORARY_PREFIX}{:032x}",
        u128::from_le_bytes(random)
    ))
}
