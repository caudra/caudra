#[cfg(any(unix, windows))]
use sha2::{Digest, Sha256};
#[cfg(all(test, any(unix, windows)))]
use std::cell::{Cell, RefCell};
use std::path::{Component, Path, PathBuf};
#[cfg(any(unix, windows))]
use std::time::{Duration, Instant};
use std::{fs::File, io};
use thiserror::Error;
#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

pub const MAX_PRIVATE_FILE_BYTES: usize = 16 * 1024 * 1024;
/// How long after a load starts an open may still try the name again when
/// it finds the file a writer replaced there. Past it, only a file replaced
/// at every open is left, and the load refuses it.
#[cfg(any(unix, windows))]
const REPLACED_SETTLE: Duration = Duration::from_millis(100);

#[cfg(all(test, any(unix, windows)))]
thread_local! {
    /// Runs between each open of a file and its check, where a writer
    /// replacing the file lands when it races a read.
    static AFTER_OPEN: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
    /// How far this thread's clock runs ahead of the real one, as it would
    /// for a reader that stalled that long.
    static STALLED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

#[cfg(any(unix, windows))]
fn now() -> Instant {
    let now = Instant::now();
    #[cfg(test)]
    let now = now + STALLED.get();
    now
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileRevision {
    Missing,
    Present([u8; 32]),
}

#[cfg(any(unix, windows))]
impl FileRevision {
    fn of(data: Option<&[u8]>) -> Self {
        data.map_or(Self::Missing, |data| {
            Self::Present(Sha256::digest(data).into())
        })
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PrivateFileError {
    #[error("private file path must be absolute and contain no traversal or symlinks")]
    UnsafePath,
    #[error("private file must be a regular, singly linked file")]
    NotRegular,
    #[error("private file {0} must be owner-only and owned by the current user (mode {1:o}); try: chmod 600 {0}", .path.display(), .mode)]
    Permissions { path: PathBuf, mode: u32 },
    #[error("private file directory {0} must be owner-only (mode {1:o}); try: chmod 700 {0}", .path.display(), .mode)]
    DirectoryPermissions { path: PathBuf, mode: u32 },
    #[error("another account owns private file {0} or has access to it; in the file's Properties, open Security, then Advanced, make your account the owner and remove every other account except SYSTEM and Administrators", .path.display())]
    Access { path: PathBuf },
    #[error("another account owns folder {0}, which holds a private file, or can change it; in the folder's Properties, open Security, then Advanced, make your account the owner and remove the entries that let other accounts change it", .path.display())]
    DirectoryAccess { path: PathBuf },
    #[error("private file exceeds its size limit")]
    TooLarge,
    #[error("private file changed since it was loaded; reload or save as a new name")]
    Conflict,
    #[error("another writer holds the private file lock; retry after it completes")]
    Busy,
    /// The filesystem refused the lock itself, as an NFS mount without a
    /// lock manager does. A write never goes ahead without it.
    #[error("the filesystem refused the private file lock ({0:?}), so nothing was written")]
    LockUnavailable(io::ErrorKind),
    #[error("private file I/O failed ({0:?})")]
    Io(io::ErrorKind),
    #[error(
        "private file was published but durability could not be confirmed; reload before retrying"
    )]
    DurabilityUnknown,
    #[error("secure private file storage is unavailable on this platform")]
    UnsupportedPlatform,
}

impl From<io::Error> for PrivateFileError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

/// An explicit client-owned path, never resolved relative to a project.
pub struct PrivateFile {
    path: PathBuf,
    max_bytes: usize,
    public_read: bool,
}

pub struct PrivateFileSnapshot {
    pub data: Option<Vec<u8>>,
    pub revision: FileRevision,
}

impl PrivateFile {
    pub fn new(path: PathBuf, max_bytes: usize) -> Result<Self, PrivateFileError> {
        if max_bytes > MAX_PRIVATE_FILE_BYTES {
            return Err(PrivateFileError::TooLarge);
        }
        if !path.is_absolute()
            || path.file_name().is_none()
            || path
                .components()
                .any(|part| matches!(part, Component::ParentDir))
        {
            return Err(PrivateFileError::UnsafePath);
        }
        #[cfg(windows)]
        windows::split(&path)?;
        Ok(Self {
            path,
            max_bytes,
            public_read: false,
        })
    }

    pub(crate) fn document(path: PathBuf, max_bytes: usize) -> Result<Self, PrivateFileError> {
        let mut file = Self::new(path, max_bytes)?;
        file.public_read = true;
        Ok(file)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn ensure_parent(&self) -> Result<(), PrivateFileError> {
        #[cfg(any(unix, windows))]
        {
            platform::Directory::open(&self.path, true, self.public_read)?;
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        Err(PrivateFileError::UnsupportedPlatform)
    }

    /// A stable, owner-only advisory lease, separate from the atomically replaced data.
    /// Holding a shared lease prevents cooperating lifecycle controllers from mutating
    /// the resource; closing the descriptor releases it without performing any I/O.
    pub fn try_lease(&self, exclusive: bool) -> Result<File, PrivateFileError> {
        #[cfg(any(unix, windows))]
        {
            platform::Directory::open(&self.path, true, self.public_read)?
                .ok_or(PrivateFileError::UnsafePath)?
                .lease(exclusive)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = exclusive;
            Err(PrivateFileError::UnsupportedPlatform)
        }
    }

    pub fn load(&self) -> Result<PrivateFileSnapshot, PrivateFileError> {
        #[cfg(any(unix, windows))]
        {
            let data = match platform::Directory::open(&self.path, false, self.public_read)? {
                Some(directory) => directory.read(self.max_bytes)?,
                None => None,
            };
            let revision = FileRevision::of(data.as_deref());
            Ok(PrivateFileSnapshot { data, revision })
        }
        #[cfg(not(any(unix, windows)))]
        Err(PrivateFileError::UnsupportedPlatform)
    }

    /// Cooperative writers serialize on a stable lock, then compare the exact loaded bytes.
    /// Editors which ignore this lock must still be quiescent during publication.
    pub fn compare_exchange(
        &self,
        expected: &FileRevision,
        contents: Option<&[u8]>,
    ) -> Result<FileRevision, PrivateFileError> {
        if contents.is_some_and(|data| data.len() > self.max_bytes) {
            return Err(PrivateFileError::TooLarge);
        }
        #[cfg(any(unix, windows))]
        {
            let directory = platform::Directory::open(&self.path, true, self.public_read)?
                .ok_or(PrivateFileError::UnsafePath)?;
            let _lock = directory.lock()?;
            let current = directory.read(self.max_bytes)?;
            if &FileRevision::of(current.as_deref()) != expected {
                return Err(PrivateFileError::Conflict);
            }
            if current.as_deref() != contents {
                directory.publish(contents)?;
            }
            Ok(FileRevision::of(contents))
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = expected;
            Err(PrivateFileError::UnsupportedPlatform)
        }
    }
}

#[cfg(unix)]
mod unix {
    #[cfg(test)]
    use super::AFTER_OPEN;
    use super::{PrivateFileError, REPLACED_SETTLE, now};
    use rustix::fs::{self, AtFlags, Mode, OFlags};
    use rustix::io::Errno;
    use rustix::process::geteuid;
    #[cfg(test)]
    use std::cell::Cell;
    use std::ffi::{OsStr, OsString};
    use std::fs::{File, Metadata, TryLockError};
    use std::io::{Read, Write};
    use std::os::unix::fs::MetadataExt;
    use std::path::{Component, Path, PathBuf};

    const FILE_MODE: Mode = Mode::RUSR.union(Mode::WUSR);
    const DIRECTORY_MODE: Mode = FILE_MODE.union(Mode::XUSR);
    const OTHER_ACCESS: u32 = 0o077;
    const OTHER_WRITE: u32 = 0o022;
    const STICKY: u32 = 0o1000;
    const MODE_MASK: u32 = 0o777;
    const DIRECTORY_FLAGS: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    const FILE_FLAGS: OFlags = OFlags::NOFOLLOW
        .union(OFlags::NONBLOCK)
        .union(OFlags::CLOEXEC);

    #[cfg(test)]
    thread_local! {
        /// How many times this thread read a file's directory to wait out a rename.
        pub(super) static DIRECTORY_READS: Cell<usize> = const { Cell::new(0) };
    }

    /// `path` is the validated parent directory, kept so a refusal can name the
    /// file it is about instead of leaving the caller to walk the tree by hand.
    pub(super) struct Directory {
        file: File,
        path: PathBuf,
        name: OsString,
        public_read: bool,
    }

    fn syscall(error: Errno) -> PrivateFileError {
        match error {
            Errno::LOOP | Errno::NOTDIR => PrivateFileError::UnsafePath,
            _ => PrivateFileError::from(std::io::Error::from(error)),
        }
    }

    fn validate_file(
        path: &Path,
        metadata: &Metadata,
        public_read: bool,
    ) -> Result<(), PrivateFileError> {
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err(PrivateFileError::NotRegular);
        }
        if public_read && metadata.uid() == geteuid().as_raw() && metadata.mode() & OTHER_WRITE == 0
        {
            return Ok(());
        }
        validate_file_owner(path, metadata.uid(), metadata.mode())
    }

    pub(super) fn validate_file_owner(
        path: &Path,
        owner: u32,
        mode: u32,
    ) -> Result<(), PrivateFileError> {
        if owner != geteuid().as_raw() || mode & OTHER_ACCESS != 0 {
            return Err(PrivateFileError::Permissions {
                path: path.to_path_buf(),
                mode: mode & MODE_MASK,
            });
        }
        Ok(())
    }

    fn validate_directory(file: &File, path: &Path, leaf: bool) -> Result<(), PrivateFileError> {
        let metadata = file.metadata()?;
        let owner = metadata.uid();
        let trusted_owner = owner == geteuid().as_raw() || (!leaf && owner == 0);
        let trusted_sticky = !leaf && owner == 0 && metadata.mode() & STICKY != 0;
        if !trusted_owner || (metadata.mode() & OTHER_WRITE != 0 && !trusted_sticky) {
            return Err(PrivateFileError::DirectoryPermissions {
                path: path.to_path_buf(),
                mode: metadata.mode() & MODE_MASK,
            });
        }
        Ok(())
    }

    impl Directory {
        pub(super) fn open(
            path: &Path,
            create: bool,
            public_read: bool,
        ) -> Result<Option<Self>, PrivateFileError> {
            let parent = path.parent().ok_or(PrivateFileError::UnsafePath)?;
            let mut directory =
                File::from(fs::open("/", DIRECTORY_FLAGS, Mode::empty()).map_err(syscall)?);
            let mut walked = PathBuf::from(Component::RootDir.as_os_str());
            for component in parent.components() {
                let name = match component {
                    Component::RootDir => continue,
                    Component::Normal(name) => name,
                    _ => return Err(PrivateFileError::UnsafePath),
                };
                validate_directory(&directory, &walked, false)?;
                let child = match fs::openat(&directory, name, DIRECTORY_FLAGS, Mode::empty()) {
                    Ok(child) => child,
                    Err(Errno::NOENT) if create => {
                        match fs::mkdirat(&directory, name, DIRECTORY_MODE) {
                            Ok(()) => directory.sync_all()?,
                            Err(Errno::EXIST) => {}
                            Err(error) => return Err(syscall(error)),
                        }
                        fs::openat(&directory, name, DIRECTORY_FLAGS, Mode::empty())
                            .map_err(syscall)?
                    }
                    Err(Errno::NOENT) => return Ok(None),
                    Err(error) => return Err(syscall(error)),
                };
                directory = File::from(child);
                walked.push(name);
            }
            validate_directory(&directory, &walked, true)?;
            Ok(Some(Self {
                file: directory,
                path: walked,
                name: path.file_name().ok_or(PrivateFileError::UnsafePath)?.into(),
                public_read,
            }))
        }

        fn open_file(&self, name: &OsStr, flags: OFlags) -> Result<Option<File>, PrivateFileError> {
            let settled_by = now() + REPLACED_SETTLE;
            loop {
                let opened_at = now();
                let file = match fs::openat(&self.file, name, flags | FILE_FLAGS, FILE_MODE) {
                    Ok(file) => File::from(file),
                    Err(Errno::NOENT) => return Ok(None),
                    Err(error) => return Err(syscall(error)),
                };
                #[cfg(test)]
                AFTER_OPEN.with_borrow_mut(|replace| replace.as_mut().map(|replace| replace()));
                let metadata = file.metadata()?;
                if metadata.nlink() == 0 && opened_at < settled_by {
                    self.await_rename()?;
                    continue;
                }
                validate_file(
                    &self.path.join(name),
                    &metadata,
                    self.public_read && name == self.name,
                )?;
                return Ok(Some(file));
            }
        }

        /// Waits for the rename that left an open holding the replaced file to
        /// finish. On Linux a rename holds its directory's inode lock until the
        /// new file is under the name, and reading the directory takes that
        /// lock shared, so the next open finds the new file. Overlay
        /// filesystems serve the replaced file for as long as the rename runs,
        /// which a busy machine can stretch past [`REPLACED_SETTLE`]. Elsewhere
        /// the read is one directory entry, and the deadline still bounds the
        /// wait.
        fn await_rename(&self) -> Result<(), PrivateFileError> {
            #[cfg(test)]
            DIRECTORY_READS.set(DIRECTORY_READS.get() + 1);
            fs::Dir::read_from(&self.file)
                .map_err(syscall)?
                .read()
                .transpose()
                .map_err(syscall)?;
            Ok(())
        }

        pub(super) fn read(&self, max_bytes: usize) -> Result<Option<Vec<u8>>, PrivateFileError> {
            let Some(file) = self.open_file(&self.name, OFlags::RDONLY)? else {
                return Ok(None);
            };
            if file.metadata()?.len() > max_bytes as u64 {
                return Err(PrivateFileError::TooLarge);
            }
            let mut data = Vec::new();
            file.take(max_bytes as u64 + 1).read_to_end(&mut data)?;
            if data.len() > max_bytes {
                return Err(PrivateFileError::TooLarge);
            }
            Ok(Some(data))
        }

        pub(super) fn lock(&self) -> Result<File, PrivateFileError> {
            self.lease(true)
        }

        pub(super) fn lease(&self, exclusive: bool) -> Result<File, PrivateFileError> {
            let mut name = self.name.clone();
            name.push(".lock");
            let file = self
                .open_file(&name, OFlags::RDWR | OFlags::CREATE)?
                .ok_or(PrivateFileError::UnsafePath)?;
            (if exclusive {
                file.try_lock()
            } else {
                file.try_lock_shared()
            })
            .map_err(|error| match error {
                TryLockError::WouldBlock => PrivateFileError::Busy,
                TryLockError::Error(error) => PrivateFileError::LockUnavailable(error.kind()),
            })?;
            Ok(file)
        }

        pub(super) fn publish(&self, contents: Option<&[u8]>) -> Result<(), PrivateFileError> {
            if let Some(contents) = contents {
                let mut random = [0; 16];
                getrandom::fill(&mut random)
                    .map_err(|_| PrivateFileError::Io(std::io::ErrorKind::Other))?;
                let temporary = format!(".private-{:032x}.tmp", u128::from_le_bytes(random));
                let mut file = self
                    .open_file(
                        OsStr::new(&temporary),
                        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
                    )?
                    .ok_or(PrivateFileError::UnsafePath)?;
                let result = (|| {
                    file.write_all(contents)?;
                    file.sync_all()?;
                    fs::renameat(&self.file, &temporary, &self.file, &self.name).map_err(syscall)
                })();
                if result.is_err() {
                    let _ = fs::unlinkat(&self.file, &temporary, AtFlags::empty());
                }
                result?;
            } else {
                fs::unlinkat(&self.file, &self.name, AtFlags::empty()).map_err(syscall)?;
            }
            self.file
                .sync_all()
                .map_err(|_| PrivateFileError::DurabilityUnknown)
        }
    }
}

#[cfg(windows)]
mod windows;

#[cfg(all(test, not(any(unix, windows))))]
mod unsupported_tests {
    use super::{FileRevision, PrivateFile, PrivateFileError};
    use std::fs;
    use test_case::test_case;

    const CONTENT: &[u8] = b"unchanged";
    const FILE_NAME: &str = "document.md";
    const LIMIT: usize = 128;

    #[test_case(false, false; "private_missing")]
    #[test_case(false, true; "private_existing")]
    #[test_case(true, false; "document_missing")]
    #[test_case(true, true; "document_existing")]
    fn unsupported_storage_refuses_without_io(document: bool, existing: bool) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(FILE_NAME);
        if existing {
            fs::write(&path, CONTENT).unwrap();
        }
        let file = if document {
            PrivateFile::document(path.clone(), LIMIT)
        } else {
            PrivateFile::new(path.clone(), LIMIT)
        }
        .unwrap();
        assert_eq!(
            file.ensure_parent(),
            Err(PrivateFileError::UnsupportedPlatform)
        );
        assert_eq!(
            file.try_lease(true).err(),
            Some(PrivateFileError::UnsupportedPlatform)
        );
        assert_eq!(
            file.load().err(),
            Some(PrivateFileError::UnsupportedPlatform)
        );
        assert_eq!(
            file.compare_exchange(&FileRevision::Missing, Some(CONTENT)),
            Err(PrivateFileError::UnsupportedPlatform)
        );
        assert_eq!(
            fs::read_dir(root.path()).unwrap().count(),
            usize::from(existing)
        );
        if existing {
            assert_eq!(fs::read(path).unwrap(), CONTENT);
        }
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    #[cfg(unix)]
    use super::unix;
    #[cfg(windows)]
    use super::windows;
    use super::{
        AFTER_OPEN, FileRevision, MAX_PRIVATE_FILE_BYTES, PrivateFile, PrivateFileError,
        REPLACED_SETTLE, STALLED,
    };
    #[cfg(all(unix, not(target_vendor = "apple")))]
    use rustix::fs::{CWD, Mode, mkfifoat};
    #[cfg(unix)]
    use rustix::process::geteuid;
    #[cfg(windows)]
    use std::ffi::CStr;
    #[cfg(unix)]
    use std::fs::Permissions;
    use std::fs::{self, File};
    use std::io::{self, Read};
    #[cfg(windows)]
    use std::iter;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    #[cfg(windows)]
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt};
    use std::path::Path;
    #[cfg(unix)]
    use std::path::PathBuf;
    #[cfg(windows)]
    use std::process::Command;
    use std::sync::Barrier;
    use std::thread;
    #[cfg(unix)]
    use tempfile::Builder;
    use tempfile::TempDir;
    use test_case::test_case;
    #[cfg(windows)]
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, SetFileSecurityW};
    #[cfg(windows)]
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, READ_CONTROL};
    #[cfg(windows)]
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    const FILE_NAME: &str = "providers.toml";
    const LIMIT: usize = 128;
    const ORIGINAL: &[u8] = b"original data";
    const UPDATED: &[u8] = b"updated data";
    #[cfg(unix)]
    const OWNER_MODE: u32 = 0o600;
    #[cfg(unix)]
    const MODE_MASK: u32 = 0o777;
    #[cfg(unix)]
    const DIRECTORY_MODE: u32 = 0o700;
    #[cfg(unix)]
    const WORLD_WRITABLE_MODE: u32 = 0o777;
    #[cfg(windows)]
    const EVERYONE_FULL: &str = "(A;;FA;;;WD)";
    #[cfg(windows)]
    const EVERYONE_READ: &str = "(A;;FR;;;WD)";
    #[cfg(windows)]
    const EVERYONE_WRITE: &str = "(A;;FW;;;WD)";
    #[cfg(windows)]
    const USERS_MODIFY: &str = "(A;;0x1301bf;;;BU)";
    #[cfg(windows)]
    const USERS_DELETE: &str = "(A;;SD;;;BU)";
    #[cfg(windows)]
    const USERS_READ: &str = "(A;;FR;;;BU)";
    /// Windows answers this when the account may not create symbolic links.
    #[cfg(windows)]
    const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
    #[cfg(windows)]
    const SUBST: &str = "subst";
    #[cfg(windows)]
    const SUBST_DELETE: &str = "/D";
    #[cfg(windows)]
    const SUBST_LETTERS: &str = "GHIJKLMNOPQRSTUVWXYZ";
    #[cfg(windows)]
    const EVERYONE: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];
    #[cfg(windows)]
    const LOCAL_SYSTEM: [u8; 12] = [1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
    #[cfg(windows)]
    const ACL_REVISION: u8 = 2;
    #[cfg(windows)]
    const ACE_PREFIX_BYTES: usize = 8;
    #[cfg(windows)]
    const ALLOWED: u8 = 0;
    #[cfg(windows)]
    const DENIED: u8 = 1;
    #[cfg(windows)]
    const ALLOWED_COMPOUND: u8 = 4;
    #[cfg(windows)]
    const ALLOWED_OBJECT: u8 = 5;
    #[cfg(windows)]
    const UNKNOWN_ACE: u8 = 0x30;
    #[cfg(windows)]
    const UNKNOWN_REVISION: u8 = 3;
    #[cfg(windows)]
    const ACL_HEADER_BYTES: usize = 8;
    #[cfg(windows)]
    const ACE_HEADER_BYTES: usize = 4;
    #[cfg(windows)]
    const ACL_SIZE_OFFSET: usize = 2;
    #[cfg(windows)]
    const ACE_COUNT_OFFSET: usize = 4;
    #[cfg(windows)]
    const FIRST_ACE_SIZE_OFFSET: usize = ACL_HEADER_BYTES + 2;
    #[cfg(windows)]
    const INHERIT_ONLY: u8 = 0x08;
    #[cfg(windows)]
    const FULL_ACCESS: u32 = 0x001f_01ff;

    #[cfg(windows)]
    const EVERYONE_ACE_SUFFIX: &str = ";;;WD)";
    #[cfg(windows)]
    const NTDLL: &str = "ntdll.dll";
    #[cfg(windows)]
    const WINE_VERSION_EXPORT: &CStr = c"wine_get_version";

    /// Wine, which runs these tests on Linux, keeps no DACL of its own: it
    /// derives one from the Unix mode, which drops entries for groups and
    /// turns write access into write and delete. Its NT layer has no reparse
    /// points, follows Unix symbolic links, and refuses to rename a file over
    /// one that is open.
    #[cfg(windows)]
    fn under_wine() -> bool {
        let ntdll: Vec<u16> = NTDLL.encode_utf16().chain(iter::once(0)).collect();
        // SAFETY: both names end in a zero, and ntdll is loaded in every process.
        unsafe {
            GetProcAddress(
                GetModuleHandleW(ntdll.as_ptr()),
                WINE_VERSION_EXPORT.as_ptr().cast(),
            )
        }
        .is_some()
    }

    /// Whether a reader holding a file open lets a writer rename another file over it.
    fn renames_over_open_files() -> bool {
        #[cfg(windows)]
        return !under_wine();
        #[cfg(unix)]
        true
    }

    /// Whether Wine would drop `aces`, as it drops every entry for a group.
    #[cfg(windows)]
    fn wine_drops(aces: &str) -> bool {
        under_wine() && !aces.ends_with(EVERYONE_ACE_SUFFIX)
    }

    #[cfg(unix)]
    fn tempdir() -> io::Result<TempDir> {
        Builder::new()
            .permissions(Permissions::from_mode(DIRECTORY_MODE))
            .tempdir()
    }

    #[cfg(windows)]
    fn tempdir() -> io::Result<TempDir> {
        tempfile::tempdir()
    }

    #[cfg(unix)]
    fn make_private(path: &Path) {
        fs::set_permissions(path, Permissions::from_mode(OWNER_MODE)).unwrap();
    }

    #[cfg(windows)]
    fn make_private(path: &Path) {
        set_dacl(path, "");
    }

    /// Replaces the DACL of `path` with one granting the current user full
    /// access, followed by `aces`.
    #[cfg(windows)]
    fn set_dacl(path: &Path, aces: &str) {
        let user = windows::sid_string(&windows::Identity::current().unwrap().user);
        let descriptor =
            windows::Descriptor::parse(&format!("D:P(A;OICI;FA;;;{user}){aces}")).unwrap();
        let path: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(iter::once(0))
            .collect();
        // SAFETY: the path ends in a zero and the descriptor lives until the call returns.
        let set = unsafe {
            SetFileSecurityW(
                path.as_ptr(),
                DACL_SECURITY_INFORMATION,
                descriptor.as_ptr(),
            )
        };
        assert_ne!(set, 0, "{}", io::Error::last_os_error());
    }

    #[cfg(unix)]
    fn assert_owner_only(path: &Path) {
        let metadata = fs::metadata(path).unwrap();
        let expected = if metadata.is_dir() {
            DIRECTORY_MODE
        } else {
            OWNER_MODE
        };
        assert_eq!(metadata.permissions().mode() & MODE_MASK, expected);
    }

    #[cfg(windows)]
    fn assert_owner_only(path: &Path) {
        let identity = windows::Identity::current().unwrap();
        let file = File::options()
            .access_mode(READ_CONTROL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .unwrap();
        let security = windows::Security::of(&file).unwrap();
        assert_eq!(security.owner(), identity.user);
        let dacl = security.dacl().unwrap();
        assert_eq!(
            windows::untrusted_access(dacl, |sid| identity.trusts(sid, false)),
            0
        );
        assert_ne!(windows::untrusted_access(dacl, |_| false), 0);
    }

    #[test]
    fn missing_load_is_inert_and_publication_is_atomic_owner_only() {
        let temp = tempdir().unwrap();
        let parent = temp.path().join("new");
        let file = PrivateFile::new(parent.join(FILE_NAME), LIMIT).unwrap();
        let missing = file.load().unwrap();
        assert_eq!(missing.revision, FileRevision::Missing);
        assert!(!parent.exists());
        let first = file
            .compare_exchange(&missing.revision, Some(ORIGINAL))
            .unwrap();
        let old_reader = renames_over_open_files().then(|| File::open(file.path()).unwrap());
        let second = file.compare_exchange(&first, Some(UPDATED)).unwrap();
        assert_ne!(first, second);
        if let Some(mut old_reader) = old_reader {
            let mut old_bytes = Vec::new();
            old_reader.read_to_end(&mut old_bytes).unwrap();
            assert_eq!(old_bytes, ORIGINAL);
        }
        assert_eq!(file.load().unwrap().data.as_deref(), Some(UPDATED));
        assert_owner_only(file.path());
        assert_owner_only(&parent);
        assert_owner_only(&parent.join(format!("{FILE_NAME}.lock")));
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 2);
        assert_eq!(
            file.compare_exchange(&first, Some(ORIGINAL)),
            Err(PrivateFileError::Conflict)
        );
        assert_eq!(
            file.compare_exchange(&second, None).unwrap(),
            FileRevision::Missing
        );
        assert!(!file.path().exists());
    }

    /// Publishes [`UPDATED`] over `path` as a writer's `replaced`th rename.
    fn replace(path: &Path, replaced: usize) {
        let next = path.with_extension(replaced.to_string());
        fs::write(&next, UPDATED).unwrap();
        make_private(&next);
        fs::rename(&next, path).unwrap();
    }

    /// Has a writer publish [`UPDATED`] over `path` right after each of the
    /// next `times` opens of a file, before the open checks it.
    fn replace_after_open(path: &Path, times: usize) {
        let path = path.to_path_buf();
        let mut replaced = 0;
        AFTER_OPEN.set(Some(Box::new(move || {
            if replaced == times {
                return;
            }
            replaced += 1;
            replace(&path, replaced);
        })));
    }

    fn private_file_holding_original() -> (TempDir, PrivateFile) {
        let temp = tempdir().unwrap();
        let file = PrivateFile::new(temp.path().join(FILE_NAME), LIMIT).unwrap();
        file.compare_exchange(&FileRevision::Missing, Some(ORIGINAL))
            .unwrap();
        (temp, file)
    }

    #[test]
    fn a_load_racing_a_writer_that_replaced_the_file_reads_the_new_contents() {
        if !renames_over_open_files() {
            return;
        }
        let (_temp, file) = private_file_holding_original();
        replace_after_open(file.path(), 1);

        assert_eq!(file.load().unwrap().data.as_deref(), Some(UPDATED));
    }

    /// The writer replaces the file right after the first open, and the
    /// reader stalls past the settle window before it checks what it opened.
    #[test]
    fn a_load_that_stalls_after_opening_a_replaced_file_reads_the_new_contents() {
        if !renames_over_open_files() {
            return;
        }
        let (_temp, file) = private_file_holding_original();
        let path = file.path().to_path_buf();
        let mut stalled = false;
        AFTER_OPEN.set(Some(Box::new(move || {
            if !stalled {
                stalled = true;
                replace(&path, 1);
                STALLED.set(REPLACED_SETTLE);
            }
        })));

        assert_eq!(file.load().unwrap().data.as_deref(), Some(UPDATED));
    }

    /// A rename still in flight keeps the name on the replaced file until it
    /// finishes, modelled as the file replaced at every open until the reader
    /// reads its directory.
    #[cfg(unix)]
    #[test]
    fn a_load_waits_out_a_rename_that_keeps_serving_the_replaced_file() {
        let (_temp, file) = private_file_holding_original();
        let path = file.path().to_path_buf();
        let mut replaced = 0;
        let mut replaced_after_reads = None;
        AFTER_OPEN.set(Some(Box::new(move || {
            let reads = unix::DIRECTORY_READS.get();
            if replaced_after_reads.is_none_or(|before| before == reads) {
                replaced += 1;
                replace(&path, replaced);
                replaced_after_reads = Some(reads);
            }
        })));

        assert_eq!(file.load().unwrap().data.as_deref(), Some(UPDATED));
    }

    #[test]
    fn a_load_whose_file_is_replaced_at_every_open_fails_rather_than_reading_nothing() {
        if !renames_over_open_files() {
            return;
        }
        let (_temp, file) = private_file_holding_original();
        replace_after_open(file.path(), usize::MAX);

        assert_eq!(file.load().err(), Some(PrivateFileError::NotRegular));
    }

    #[test]
    fn bounds_reads_and_writes() {
        let temp = tempdir().unwrap();
        assert!(matches!(
            PrivateFile::new(temp.path().join(FILE_NAME), MAX_PRIVATE_FILE_BYTES + 1),
            Err(PrivateFileError::TooLarge)
        ));
        let file = PrivateFile::new(temp.path().join(FILE_NAME), LIMIT).unwrap();
        let bytes = vec![b'x'; LIMIT + 1];
        assert_eq!(
            file.compare_exchange(&FileRevision::Missing, Some(&bytes)),
            Err(PrivateFileError::TooLarge)
        );
        assert!(!file.path().exists());
        fs::write(file.path(), bytes).unwrap();
        make_private(file.path());
        assert_eq!(file.load().err(), Some(PrivateFileError::TooLarge));
    }

    #[cfg(unix)]
    #[test_case(0o644)]
    #[test_case(0o640)]
    #[test_case(0o666)]
    fn rejects_nonprivate_files_on_load_and_save(mode: u32) {
        let temp = tempdir().unwrap();
        let file = PrivateFile::new(temp.path().join(FILE_NAME), LIMIT).unwrap();
        let revision = file
            .compare_exchange(&FileRevision::Missing, Some(ORIGINAL))
            .unwrap();
        fs::set_permissions(file.path(), Permissions::from_mode(mode)).unwrap();
        let refused = || PrivateFileError::Permissions {
            path: file.path().to_path_buf(),
            mode,
        };
        assert_eq!(file.load().err(), Some(refused()));
        assert_eq!(
            file.compare_exchange(&revision, Some(UPDATED)),
            Err(refused())
        );
        assert_eq!(fs::read(file.path()).unwrap(), ORIGINAL);
    }

    /// Documents may let other accounts read them; private files may not.
    #[cfg(windows)]
    #[test_case(false, EVERYONE_FULL, false; "private_everyone_full")]
    #[test_case(false, EVERYONE_READ, false; "private_everyone_read")]
    #[test_case(false, EVERYONE_WRITE, false; "private_everyone_write")]
    #[test_case(false, USERS_MODIFY, false; "private_users_modify")]
    #[test_case(false, USERS_READ, false; "private_users_read")]
    #[test_case(true, EVERYONE_READ, true; "document_everyone_read")]
    #[test_case(true, USERS_READ, true; "document_users_read")]
    #[test_case(true, EVERYONE_WRITE, false; "document_everyone_write")]
    #[test_case(true, USERS_DELETE, false; "document_users_delete")]
    fn file_acls_decide_whether_a_file_is_used(document: bool, aces: &str, accepted: bool) {
        if wine_drops(aces) {
            return;
        }
        let temp = tempdir().unwrap();
        let path = temp.path().join(FILE_NAME);
        let file = if document {
            PrivateFile::document(path, LIMIT)
        } else {
            PrivateFile::new(path, LIMIT)
        }
        .unwrap();
        let revision = file
            .compare_exchange(&FileRevision::Missing, Some(ORIGINAL))
            .unwrap();
        set_dacl(file.path(), aces);
        let loaded = file.load().map(|snapshot| snapshot.data);
        let saved = file.compare_exchange(&revision, Some(UPDATED)).map(|_| ());
        if accepted {
            assert_eq!(loaded, Ok(Some(ORIGINAL.to_vec())));
            assert_eq!(saved, Ok(()));
        } else {
            let refused = || PrivateFileError::Access {
                path: file.path().to_path_buf(),
            };
            assert_eq!(loaded, Err(refused()));
            assert_eq!(saved, Err(refused()));
            assert_eq!(fs::read(file.path()).unwrap(), ORIGINAL);
        }
    }

    /// Others may add entries to an ancestor, as to a sticky directory on
    /// Unix, and only read the directory holding the file.
    #[cfg(windows)]
    #[test_case(EVERYONE_WRITE, false, false; "everyone_write_leaf")]
    #[test_case(USERS_MODIFY, false, false; "users_modify_leaf")]
    #[test_case(EVERYONE_READ, false, true; "everyone_read_leaf")]
    #[test_case(USERS_READ, false, true; "users_read_leaf")]
    #[test_case(USERS_MODIFY, true, false; "users_modify_ancestor")]
    #[test_case(USERS_DELETE, true, false; "users_delete_ancestor")]
    #[test_case(EVERYONE_FULL, true, false; "everyone_full_ancestor")]
    #[test_case(EVERYONE_WRITE, true, true; "everyone_write_ancestor")]
    fn directory_acls_decide_whether_a_file_is_used(aces: &str, ancestor: bool, accepted: bool) {
        if wine_drops(aces) || (under_wine() && ancestor && accepted) {
            return;
        }
        let temp = tempdir().unwrap();
        let file = PrivateFile::new(
            temp.path().join("directory").join("inner").join(FILE_NAME),
            LIMIT,
        )
        .unwrap();
        file.compare_exchange(&FileRevision::Missing, Some(ORIGINAL))
            .unwrap();
        let leaf = file.path().parent().unwrap();
        let directory = if ancestor {
            leaf.parent().unwrap()
        } else {
            leaf
        };
        set_dacl(directory, aces);
        let loaded = file.load().map(|snapshot| snapshot.data);
        let saved = file.compare_exchange(&FileRevision::Missing, Some(UPDATED));
        if accepted {
            assert_eq!(loaded, Ok(Some(ORIGINAL.to_vec())));
            assert_eq!(saved, Err(PrivateFileError::Conflict));
        } else {
            let refused = || PrivateFileError::DirectoryAccess {
                path: directory.to_path_buf(),
            };
            assert_eq!(loaded, Err(refused()));
            assert_eq!(saved, Err(refused()));
        }
        assert_eq!(fs::read(file.path()).unwrap(), ORIGINAL);
    }

    /// Runs `subst` for the first free drive letter, and removes it on drop.
    #[cfg(windows)]
    struct Substituted(String);

    #[cfg(windows)]
    impl Substituted {
        fn new(target: &Path) -> Self {
            SUBST_LETTERS
                .chars()
                .rev()
                .map(|letter| format!("{letter}:"))
                .find(|drive| {
                    Command::new(SUBST)
                        .arg(drive)
                        .arg(target)
                        .output()
                        .unwrap()
                        .status
                        .success()
                })
                .map(Self)
                .unwrap()
        }
    }

    #[cfg(windows)]
    impl Drop for Substituted {
        fn drop(&mut self) {
            let _ = Command::new(SUBST).arg(&self.0).arg(SUBST_DELETE).output();
        }
    }

    #[cfg(windows)]
    #[test]
    fn checks_the_folders_above_a_substituted_drive() {
        if under_wine() {
            return;
        }
        let temp = tempdir().unwrap();
        let outer = temp.path().join("outer");
        let backing = outer.join("backing");
        fs::create_dir_all(&backing).unwrap();
        let drive = Substituted::new(&backing);
        let file = PrivateFile::new(
            Path::new(&format!("{}\\", drive.0))
                .join("inner")
                .join(FILE_NAME),
            LIMIT,
        )
        .unwrap();
        file.compare_exchange(&FileRevision::Missing, Some(ORIGINAL))
            .unwrap();
        assert_eq!(
            fs::read(backing.join("inner").join(FILE_NAME)).unwrap(),
            ORIGINAL
        );
        set_dacl(&outer, EVERYONE_FULL);
        assert!(matches!(
            file.load(),
            Err(PrivateFileError::DirectoryAccess { path }) if path.ends_with("outer")
        ));
    }

    #[cfg(unix)]
    #[test_case(false; "existing_target")]
    #[test_case(true; "dangling_target")]
    fn rejects_file_symlinks_without_following_or_replacing_them(dangling: bool) {
        let temp = tempdir().unwrap();
        let target = temp.path().join("target");
        if !dangling {
            fs::write(&target, ORIGINAL).unwrap();
        }
        let file = PrivateFile::new(temp.path().join(FILE_NAME), LIMIT).unwrap();
        symlink(&target, file.path()).unwrap();
        assert_eq!(file.load().err(), Some(PrivateFileError::UnsafePath));
        assert_eq!(
            file.compare_exchange(&FileRevision::Missing, Some(UPDATED)),
            Err(PrivateFileError::UnsafePath)
        );
        assert!(fs::symlink_metadata(file.path()).unwrap().is_symlink());
        if !dangling {
            assert_eq!(fs::read(target).unwrap(), ORIGINAL);
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_ancestor_and_lock_symlinks() {
        let temp = tempdir().unwrap();
        let directory = temp.path().join("directory");
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, Permissions::from_mode(DIRECTORY_MODE)).unwrap();
        let link = temp.path().join("link");
        symlink(&directory, &link).unwrap();
        let file = PrivateFile::new(link.join(FILE_NAME), LIMIT).unwrap();
        assert_eq!(file.load().err(), Some(PrivateFileError::UnsafePath));
        assert_eq!(
            file.compare_exchange(&FileRevision::Missing, Some(UPDATED)),
            Err(PrivateFileError::UnsafePath)
        );
        let file = PrivateFile::new(directory.join(FILE_NAME), LIMIT).unwrap();
        symlink(
            temp.path().join("absent"),
            directory.join(format!("{FILE_NAME}.lock")),
        )
        .unwrap();
        assert_eq!(
            file.compare_exchange(&FileRevision::Missing, Some(UPDATED)),
            Err(PrivateFileError::UnsafePath)
        );
        assert!(!file.path().exists());
    }

    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        let created = Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(created.status.success(), "{created:?}");
    }

    #[cfg(windows)]
    #[test]
    fn rejects_ancestor_and_lock_junctions() {
        if under_wine() {
            return;
        }
        let temp = tempdir().unwrap();
        let directory = temp.path().join("directory");
        fs::create_dir(&directory).unwrap();
        let link = temp.path().join("link");
        junction(&link, &directory);
        let file = PrivateFile::new(link.join(FILE_NAME), LIMIT).unwrap();
        assert_eq!(file.load().err(), Some(PrivateFileError::UnsafePath));
        assert_eq!(
            file.compare_exchange(&FileRevision::Missing, Some(UPDATED)),
            Err(PrivateFileError::UnsafePath)
        );
        let file = PrivateFile::new(directory.join(FILE_NAME), LIMIT).unwrap();
        junction(&directory.join(format!("{FILE_NAME}.lock")), temp.path());
        assert_eq!(
            file.compare_exchange(&FileRevision::Missing, Some(UPDATED)),
            Err(PrivateFileError::UnsafePath)
        );
        assert!(!file.path().exists());
        assert!(!directory.join(FILE_NAME).exists());
    }

    #[cfg(windows)]
    #[test_case(false; "existing_target")]
    #[test_case(true; "dangling_target")]
    fn rejects_file_symlinks_without_following_or_replacing_them(dangling: bool) {
        if under_wine() {
            return;
        }
        let temp = tempdir().unwrap();
        let target = temp.path().join("target");
        if !dangling {
            fs::write(&target, ORIGINAL).unwrap();
            make_private(&target);
        }
        let file = PrivateFile::new(temp.path().join(FILE_NAME), LIMIT).unwrap();
        match std::os::windows::fs::symlink_file(&target, file.path()) {
            Err(error) if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => return,
            created => created.unwrap(),
        }
        assert_eq!(file.load().err(), Some(PrivateFileError::UnsafePath));
        assert_eq!(
            file.compare_exchange(&FileRevision::Missing, Some(UPDATED)),
            Err(PrivateFileError::UnsafePath)
        );
        assert!(fs::symlink_metadata(file.path()).unwrap().is_symlink());
        if !dangling {
            assert_eq!(fs::read(target).unwrap(), ORIGINAL);
        }
    }

    #[cfg(windows)]
    #[test_case("CON"; "console")]
    #[test_case("nul.txt"; "null_device_with_extension")]
    #[test_case("aux .md"; "auxiliary_device_with_space")]
    #[test_case("COM1"; "serial_port")]
    #[test_case("lpt¹"; "superscript_printer_port")]
    #[test_case("CONOUT$"; "console_output")]
    #[test_case("trailing."; "trailing_dot")]
    #[test_case("trailing "; "trailing_space")]
    #[test_case("providers.toml:stream"; "alternate_data_stream")]
    fn refuses_names_windows_reads_as_something_else(name: &str) {
        let temp = tempdir().unwrap();
        for path in [
            temp.path().join(name),
            temp.path().join(name).join(FILE_NAME),
        ] {
            assert!(matches!(
                PrivateFile::new(path, LIMIT),
                Err(PrivateFileError::UnsafePath)
            ));
        }
    }

    #[cfg(windows)]
    #[test_case(r"\\.\C:\private\providers.toml"; "device_namespace")]
    #[test_case(r"\\?\GLOBALROOT\Device\HarddiskVolume1\providers.toml"; "verbatim_device")]
    #[test_case(r"\\?\C:\private\.\providers.toml"; "verbatim_current_directory")]
    #[test_case(r"\\server\share:stream\providers.toml"; "stream_in_share")]
    fn refuses_paths_outside_plain_drives_and_shares(path: &str) {
        assert!(matches!(
            PrivateFile::new(path.into(), LIMIT),
            Err(PrivateFileError::UnsafePath)
        ));
    }

    #[cfg(windows)]
    fn dacl(aces: &[(u8, u8, u32, &[u8])]) -> Vec<u8> {
        let mut dacl = vec![ACL_REVISION, 0, 0, 0, 0, 0, 0, 0];
        set_u16(&mut dacl, ACE_COUNT_OFFSET, aces.len());
        for &(kind, flags, mask, sid) in aces {
            dacl.extend([kind, flags]);
            dacl.extend(
                u16::try_from(ACE_PREFIX_BYTES + sid.len())
                    .unwrap()
                    .to_le_bytes(),
            );
            dacl.extend(mask.to_le_bytes());
            dacl.extend(sid);
        }
        let size = dacl.len();
        set_u16(&mut dacl, ACL_SIZE_OFFSET, size);
        dacl
    }

    #[cfg(windows)]
    fn set_u16(bytes: &mut [u8], offset: usize, value: usize) {
        bytes[offset..offset + 2].copy_from_slice(&u16::try_from(value).unwrap().to_le_bytes());
    }

    #[cfg(windows)]
    #[test_case(&[], 0; "empty")]
    #[test_case(&[(ALLOWED, 0, FULL_ACCESS, EVERYONE.as_slice())], FULL_ACCESS; "allowed_to_everyone")]
    #[test_case(&[(ALLOWED, INHERIT_ONLY, FULL_ACCESS, EVERYONE.as_slice())], 0; "inherit_only")]
    #[test_case(&[(DENIED, 0, FULL_ACCESS, EVERYONE.as_slice())], 0; "denied")]
    #[test_case(&[(ALLOWED, 0, FULL_ACCESS, LOCAL_SYSTEM.as_slice())], 0; "trusted")]
    #[test_case(&[(ALLOWED_OBJECT, 0, FULL_ACCESS, EVERYONE.as_slice())], u32::MAX; "object_ace")]
    #[test_case(&[(ALLOWED_COMPOUND, 0, FULL_ACCESS, EVERYONE.as_slice())], u32::MAX; "compound_ace")]
    #[test_case(&[(UNKNOWN_ACE, 0, FULL_ACCESS, EVERYONE.as_slice())], u32::MAX; "unknown_ace")]
    fn counts_only_what_untrusted_accounts_are_allowed(
        aces: &[(u8, u8, u32, &[u8])],
        expected: u32,
    ) {
        assert_eq!(
            windows::untrusted_access(&dacl(aces), |sid| sid == LOCAL_SYSTEM.as_slice()),
            expected
        );
    }

    /// Each starts from a DACL that grants untrusted accounts nothing.
    #[cfg(windows)]
    #[test_case(|dacl| dacl.truncate(ACL_HEADER_BYTES - 1); "truncated_header")]
    #[test_case(|dacl| dacl[0] = UNKNOWN_REVISION; "unknown_revision")]
    #[test_case(|dacl| set_u16(dacl, ACL_SIZE_OFFSET, ACL_HEADER_BYTES - 1); "acl_size_below_header")]
    #[test_case(|dacl| { dacl.pop(); }; "acl_size_past_the_bytes")]
    #[test_case(|dacl| set_u16(dacl, ACE_COUNT_OFFSET, 2); "count_past_the_entries")]
    #[test_case(|dacl| set_u16(dacl, FIRST_ACE_SIZE_OFFSET, ACE_HEADER_BYTES - 1); "entry_size_below_header")]
    #[test_case(|dacl| set_u16(dacl, FIRST_ACE_SIZE_OFFSET, usize::from(u16::MAX)); "entry_size_past_the_end")]
    #[test_case(|dacl| set_u16(dacl, FIRST_ACE_SIZE_OFFSET, ACE_PREFIX_BYTES); "entry_without_sid")]
    fn counts_a_dacl_it_cannot_read_as_granting_everything(corrupt: fn(&mut Vec<u8>)) {
        let mut dacl = dacl(&[(ALLOWED, 0, FULL_ACCESS, LOCAL_SYSTEM.as_slice())]);
        let trusted = |sid: &[u8]| sid == LOCAL_SYSTEM.as_slice();
        assert_eq!(windows::untrusted_access(&dacl, trusted), 0);
        corrupt(&mut dacl);
        assert_eq!(windows::untrusted_access(&dacl, trusted), u32::MAX);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_world_writable_directories() {
        let temp = tempdir().unwrap();
        let directory = temp.path().join("directory");
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, Permissions::from_mode(WORLD_WRITABLE_MODE)).unwrap();
        let file = PrivateFile::new(directory.join(FILE_NAME), LIMIT).unwrap();
        let refused = || PrivateFileError::DirectoryPermissions {
            path: directory.clone(),
            mode: WORLD_WRITABLE_MODE,
        };
        assert_eq!(file.load().err(), Some(refused()));
        assert_eq!(
            file.compare_exchange(&FileRevision::Missing, Some(UPDATED)),
            Err(refused())
        );
    }

    #[test]
    fn rejects_hardlinks_and_traversal() {
        let temp = tempdir().unwrap();
        let directory = temp.path().join("directory");
        let file = PrivateFile::new(directory.join(FILE_NAME), LIMIT).unwrap();
        let revision = file
            .compare_exchange(&FileRevision::Missing, Some(ORIGINAL))
            .unwrap();
        fs::hard_link(file.path(), directory.join("alias")).unwrap();
        assert_eq!(file.load().err(), Some(PrivateFileError::NotRegular));
        assert_eq!(
            file.compare_exchange(&revision, None),
            Err(PrivateFileError::NotRegular)
        );
        assert!(matches!(
            PrivateFile::new(temp.path().join("missing/../file"), LIMIT),
            Err(PrivateFileError::UnsafePath)
        ));
    }

    #[cfg(all(unix, not(target_vendor = "apple")))]
    #[test]
    fn refuses_nonregular_files_without_blocking() {
        let temp = tempdir().unwrap();
        let file = PrivateFile::new(temp.path().join(FILE_NAME), LIMIT).unwrap();
        mkfifoat(CWD, file.path(), Mode::RUSR | Mode::WUSR).unwrap();
        assert_eq!(file.load().err(), Some(PrivateFileError::NotRegular));
        assert_eq!(
            file.compare_exchange(&FileRevision::Missing, Some(UPDATED)),
            Err(PrivateFileError::NotRegular)
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_wrong_owner_even_with_private_mode() {
        assert_eq!(
            unix::validate_file_owner(
                Path::new(FILE_NAME),
                geteuid().as_raw().wrapping_add(1),
                OWNER_MODE
            ),
            Err(PrivateFileError::Permissions {
                path: PathBuf::from(FILE_NAME),
                mode: OWNER_MODE,
            })
        );
    }

    #[test]
    fn competing_writers_cannot_both_commit_the_loaded_revision() {
        let temp = tempdir().unwrap();
        let file = PrivateFile::new(temp.path().join(FILE_NAME), LIMIT).unwrap();
        let revision = file
            .compare_exchange(&FileRevision::Missing, Some(ORIGINAL))
            .unwrap();
        let barrier = Barrier::new(2);
        let results = thread::scope(|scope| {
            let left = scope.spawn(|| {
                barrier.wait();
                file.compare_exchange(&revision, Some(UPDATED))
            });
            let right = scope.spawn(|| {
                barrier.wait();
                file.compare_exchange(&revision, None)
            });
            [left.join().unwrap(), right.join().unwrap()]
        });
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert!(results.iter().any(|result| matches!(
            result,
            Err(PrivateFileError::Busy | PrivateFileError::Conflict)
        )));
    }
}
