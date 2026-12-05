use std::{
    fs::File,
    os::fd::AsRawFd,
    path::{Component, Path},
};

use rustix::fs::{AtFlags, Mode, OFlags, open, openat, unlinkat};
#[cfg(target_os = "linux")]
use rustix::fs::{ResolveFlags, openat2};
use rustix::io::Errno;

const READ_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);
pub(super) const DIRECTORY_FLAGS: OFlags = READ_FLAGS.union(OFlags::DIRECTORY);

const REPOSITORY_MARKERS: &[&str] = &[".git", ".hg", ".svn"];

pub(super) fn open_root(root: &Path) -> Result<File, Errno> {
    if !root.is_absolute() {
        return Err(Errno::INVAL);
    }
    let mut directory = File::from(open("/", DIRECTORY_FLAGS, Mode::empty())?);
    for component in root.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => {
                directory = File::from(openat(&directory, name, DIRECTORY_FLAGS, Mode::empty())?);
            }
            _ => return Err(Errno::INVAL),
        }
    }
    Ok(directory)
}

/// NO_XDEV rejects bind mounts too. Unsupported kernels fail closed, never fall back to st_dev.
pub(super) fn open_child(parent: &File, name: &str, flags: OFlags) -> Result<File, Errno> {
    #[cfg(target_os = "linux")]
    {
        openat2(
            parent,
            name,
            flags,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
        )
        .map(File::from)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (parent, name, flags);
        Err(Errno::NOSYS)
    }
}

/// Whether `directory` may hold a repository: any marker that cannot be shown absent counts.
pub(super) fn may_hold_repository(directory: &File) -> bool {
    REPOSITORY_MARKERS.iter().any(|marker| {
        !matches!(
            rustix::fs::statat(directory, *marker, AtFlags::SYMLINK_NOFOLLOW),
            Err(Errno::NOENT)
        )
    })
}

pub(super) struct PublicationTemporary<'a> {
    pub(super) parent: &'a File,
    pub(super) name: &'a str,
}

impl PublicationTemporary<'_> {
    pub(super) fn remove(&self) -> Result<(), Errno> {
        match unlinkat(self.parent, self.name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

impl Drop for PublicationTemporary<'_> {
    fn drop(&mut self) {
        let _ = unlinkat(self.parent, self.name, AtFlags::empty());
    }
}

fn metadata_flags() -> Result<OFlags, Errno> {
    #[cfg(target_os = "linux")]
    {
        Ok(OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(Errno::NOSYS)
    }
}

pub(super) fn open_metadata(parent: &File, name: &str) -> Result<File, Errno> {
    open_child(parent, name, metadata_flags()?)
}

/// Reopens the regular inode an `O_PATH` descriptor names, never its replaceable directory entry.
pub(super) fn reopen_regular(descriptor: &File) -> Result<File, Errno> {
    if !descriptor.metadata().map_err(|_| Errno::BADF)?.is_file() {
        return Err(Errno::INVAL);
    }
    let file = File::from(open(
        format!("/proc/self/fd/{}", descriptor.as_raw_fd()),
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    if !file.metadata().map_err(|_| Errno::BADF)?.is_file() {
        return Err(Errno::INVAL);
    }
    Ok(file)
}

#[cfg(all(test, not(target_os = "linux")))]
mod tests {
    use std::{fs, os::unix::fs::symlink};

    use rustix::io::Errno;

    use super::open_metadata;

    const PAYLOAD: &[u8] = b"\xff\0binary payload";

    #[test]
    fn metadata_descriptors_refuse_unsupported_platforms() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("file"), PAYLOAD).unwrap();
        symlink("file", root.path().join("link")).unwrap();
        let parent = fs::File::open(root.path()).unwrap();

        for name in ["file", "link", "missing"] {
            assert_eq!(open_metadata(&parent, name).unwrap_err(), Errno::NOSYS);
        }
        assert_eq!(fs::read(root.path().join("file")).unwrap(), PAYLOAD);
        assert!(
            fs::symlink_metadata(root.path().join("link"))
                .unwrap()
                .is_symlink()
        );
        assert!(!root.path().join("missing").exists());
    }
}
