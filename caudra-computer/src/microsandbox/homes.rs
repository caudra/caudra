use std::fs::{self, DirBuilder, File, Metadata};
use std::io::{self, BufReader, ErrorKind};
use std::ops::Deref;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use microsandbox_image::ext4::{Ext4FormatOptions, format_ext4};
use microsandbox_utils::copy::copy_file_handles;
use rustix::fs::{CWD, RenameFlags, fstatvfs, renameat_with};
use rustix::process::geteuid;
use tokio::task::spawn_blocking;

use crate::backend::{BackendError, disk_id};
use crate::sparse;

const DIRECTORY: &str = "caudra-homes";
const OWNER_ONLY: u32 = 0o700;
const PRIVATE_FILE: u32 = 0o600;
const OTHER_ACCESS: u32 = 0o077;
const GIB: u64 = 1 << 30;
const STAT_BLOCK_BYTES: u64 = 512;
const PARTIAL: &str = "partial";
const UNSAFE_HOME: &str = "the home disk or its directory is not private";

#[derive(Clone)]
pub(super) struct Homes(PathBuf);

impl Homes {
    pub(super) fn new(home: &Path) -> Self {
        Self::under(home, DIRECTORY)
    }

    pub(super) fn under(home: &Path, directory: &str) -> Self {
        Self(home.join(directory))
    }

    pub(super) fn path(&self, id: &str) -> io::Result<PathBuf> {
        disk_id(id).map_err(io::Error::other)?;
        let directory = fs::symlink_metadata(&self.0)?;
        if !directory.is_dir() || !private(&directory) {
            return Err(io::Error::other(UNSAFE_HOME));
        }
        Ok(self.0.join(format!("{id}.raw")))
    }

    pub(super) fn existing(&self, id: &str) -> Result<PathBuf, BackendError> {
        self.checked_path(id).map_err(disk_error)
    }

    fn checked_path(&self, id: &str) -> io::Result<PathBuf> {
        let path = self.path(id)?;
        if private_disk(&path)?.len() == 0 {
            return Err(io::Error::other(UNSAFE_HOME));
        }
        Ok(path)
    }

    pub(super) async fn create(&self, id: &str, disk_gib: u32) -> Result<(), BackendError> {
        if disk_gib == 0 {
            return Err(BackendError::Invalid(
                "a home disk needs at least 1 GiB".into(),
            ));
        }
        self.install(id, move |path, _| {
            let options = Ext4FormatOptions {
                size_bytes: u64::from(disk_gib) * GIB,
                ..Ext4FormatOptions::default()
            };
            format_ext4(path, &options).map_err(io::Error::other)?;
            Ok(())
        })
        .await
    }

    pub(super) async fn copy(&self, source: &str, target: &str) -> Result<(), BackendError> {
        let source = self.existing(source)?;
        self.import(source, target).await
    }

    /// Writes only the blocks that hold data, so a mostly empty disk travels small.
    pub(super) async fn export(&self, source: &str, path: PathBuf) -> Result<(), BackendError> {
        let source = self.existing(source)?;
        spawn_blocking(move || {
            let source = lock_disk(&source)?;
            let output = File::options()
                .write(true)
                .create_new(true)
                .mode(PRIVATE_FILE)
                .open(path)?;
            sparse::encode(&source, &output)?;
            output.sync_all()
        })
        .await
        .map_err(|error| BackendError::Runtime(error.to_string()))?
        .map_err(disk_error)
    }

    pub(super) async fn import(&self, source: PathBuf, target: &str) -> Result<(), BackendError> {
        self.install(target, move |_, file| {
            let source = lock_disk(&source)?;
            room(
                file,
                source.metadata()?.blocks().saturating_mul(STAT_BLOCK_BYTES),
            )?;
            copy_file_handles(&source, file).map(drop)
        })
        .await
    }

    /// Installs a disk [`Self::export`] wrote, as large as `limit` at most, with holes where
    /// it holds no data.
    pub(super) async fn receive(
        &self,
        source: PathBuf,
        target: &str,
        limit: u64,
    ) -> Result<(), BackendError> {
        self.install(target, move |_, file| {
            let source = File::open(source)?;
            room(file, source.metadata()?.len())?;
            sparse::decode(BufReader::new(source), file, limit)
        })
        .await
    }

    async fn install(
        &self,
        id: &str,
        write: impl FnOnce(&Path, &File) -> io::Result<()> + Send + 'static,
    ) -> Result<(), BackendError> {
        disk_id(id)?;
        let homes = self.clone();
        let id = id.to_owned();
        spawn_blocking(move || {
            if let Err(error) = DirBuilder::new().mode(OWNER_ONLY).create(&homes.0)
                && error.kind() != ErrorKind::AlreadyExists
            {
                return Err(error);
            }
            let path = homes.path(&id)?;
            let partial = path.with_extension(PARTIAL);
            let directory = homes.lock_directory()?;
            remove_partial(&directory, &partial)?;
            let file = File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(PRIVATE_FILE)
                .open(&partial)?;
            let file = DiskLock::take(file)?;
            check_locked(&partial, &file)?;
            drop(directory);
            let result = write(&partial, &file).and_then(|()| file.sync_all());
            let directory = homes.lock_directory()?;
            check_locked(&partial, &file)?;
            let publish = result.and_then(|()| {
                renameat_with(CWD, &partial, CWD, path, RenameFlags::NOREPLACE)?;
                Ok(())
            });
            if publish.is_err() {
                fs::remove_file(partial)?;
            }
            directory.sync_all()?;
            publish
        })
        .await
        .map_err(|_| BackendError::Runtime("home disk creation was interrupted".into()))?
        .map_err(disk_error)
    }

    pub(super) fn remove(&self, id: &str) -> Result<(), BackendError> {
        let remove = || {
            let partial = self.path(id)?.with_extension(PARTIAL);
            let directory = self.lock_directory()?;
            remove_partial(&directory, &partial)?;
            let path = self.checked_path(id)?;
            let _lock = lock_disk(&path)?;
            fs::remove_file(path)?;
            directory.sync_all()
        };
        match remove() {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(disk_error(error)),
        }
    }

    fn lock_directory(&self) -> io::Result<File> {
        let directory = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(&self.0)?;
        directory.lock()?;
        if !private(&directory.metadata()?) {
            return Err(io::Error::other(UNSAFE_HOME));
        }
        Ok(directory)
    }
}

fn room(file: &File, needed: u64) -> io::Result<()> {
    let space = fstatvfs(file)?;
    let available = space.f_bavail.saturating_mul(space.f_frsize);
    if available < needed {
        return Err(io::Error::new(
            ErrorKind::StorageFull,
            format!(
                "copying the home disk needs {needed} bytes but only {available} are available"
            ),
        ));
    }
    Ok(())
}

fn remove_partial(directory: &File, partial: &Path) -> io::Result<()> {
    match private_disk(partial) {
        Ok(_) => {
            let _lock = lock_disk(partial)?;
            fs::remove_file(partial)?;
            directory.sync_all()
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(super) fn private_disk(path: &Path) -> io::Result<Metadata> {
    let file = fs::symlink_metadata(path)?;
    if !file.is_file() || !private(&file) || file.nlink() != 1 {
        return Err(io::Error::other(UNSAFE_HOME));
    }
    // On case-insensitive APFS, another disk ID can resolve to the same directory entry.
    #[cfg(target_os = "macos")]
    if path.canonicalize()?.file_name() != path.file_name() {
        return Err(io::Error::other(UNSAFE_HOME));
    }
    Ok(file)
}

/// A locked disk. A child process forked meanwhile shares the lock until it runs its own
/// program, so closing the file alone would leave the disk locked.
struct DiskLock(File);

impl DiskLock {
    fn take(file: File) -> io::Result<Self> {
        file.try_lock()?;
        Ok(Self(file))
    }
}

impl Deref for DiskLock {
    type Target = File;

    fn deref(&self) -> &File {
        &self.0
    }
}

impl Drop for DiskLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn lock_disk(path: &Path) -> io::Result<DiskLock> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let file = DiskLock::take(file)?;
    check_locked(path, &file)?;
    Ok(file)
}

pub(super) fn check_locked(path: &Path, file: &File) -> io::Result<()> {
    let locked = file.metadata()?;
    let entry = private_disk(path)?;
    if entry.dev() != locked.dev() || entry.ino() != locked.ino() {
        return Err(io::Error::other(UNSAFE_HOME));
    }
    Ok(())
}

fn private(metadata: &Metadata) -> bool {
    metadata.uid() == geteuid().as_raw() && metadata.mode() & OTHER_ACCESS == 0
}

fn disk_error(error: io::Error) -> BackendError {
    BackendError::Runtime(format!("cannot access the private home disk: {error}"))
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File, Permissions};
    use std::io::{self, ErrorKind};
    use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt, symlink};
    use std::sync::mpsc;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        GIB, Homes, OTHER_ACCESS, OWNER_ONLY, PARTIAL, PRIVATE_FILE, STAT_BLOCK_BYTES, lock_disk,
    };

    const SOURCE: &str = "source-04";
    const TARGET: &str = "target-15";
    const OTHER: &str = "other-27";
    const MAGIC_OFFSET: u64 = 1024 + 56;
    const EXT4_MAGIC: [u8; 2] = [0x53, 0xef];
    const HOME_GIB: u32 = 2;
    const DATA: u8 = 0x5a;
    const DATA_BYTES: usize = 1 << 20;
    const DATA_AT: u64 = 3 << 29;
    const STAGED: &str = "home.sparse";
    /// What sets a sent or stored size apart from the disk's capacity.
    const SMALL: u64 = 16;
    const CHUNK: usize = 8 << 20;

    #[test_case(true; "retry_directly")]
    #[test_case(false; "remove_before_retry")]
    #[tokio::test]
    async fn a_full_disk_or_interrupted_copy_never_publishes_a_partial_home(retry: bool) {
        let root = TempDir::new().unwrap();
        let homes = Homes::new(root.path());
        let failed = homes
            .install(TARGET, |_, file| {
                file.write_all_at(&EXT4_MAGIC, MAGIC_OFFSET)?;
                Err(io::Error::from(ErrorKind::StorageFull))
            })
            .await;
        assert!(failed.is_err());
        assert!(fs::read_dir(&homes.0).unwrap().next().is_none());
        let partial = homes.path(TARGET).unwrap().with_extension(PARTIAL);
        let writer = File::create_new(&partial).unwrap();
        writer
            .set_permissions(Permissions::from_mode(PRIVATE_FILE))
            .unwrap();
        writer.try_lock().unwrap();
        assert!(homes.create(TARGET, 1).await.is_err());
        assert!(homes.remove(TARGET).is_err());
        assert_eq!(writer.metadata().unwrap().nlink(), 1);
        assert!(homes.existing(TARGET).is_err());
        drop(writer);
        if !retry {
            homes.remove(TARGET).unwrap();
            assert!(!partial.exists());
        }
        homes.create(TARGET, 1).await.unwrap();
        assert!(!partial.exists());
        assert!(homes.existing(TARGET).is_ok());
    }

    #[test_case(true; "symlink")]
    #[test_case(false; "hard_link")]
    #[tokio::test]
    async fn neither_retry_nor_cleanup_unlinks_an_unsafe_partial(symbolic: bool) {
        let root = TempDir::new().unwrap();
        let homes = Homes::new(root.path());
        homes
            .install(SOURCE, |_, file| file.write_all_at(&EXT4_MAGIC, 0))
            .await
            .unwrap();
        let source = homes.existing(SOURCE).unwrap();
        let partial = homes.path(TARGET).unwrap().with_extension(PARTIAL);
        if symbolic {
            symlink(&source, &partial).unwrap();
        } else {
            fs::hard_link(&source, &partial).unwrap();
        }
        assert!(homes.create(TARGET, 1).await.is_err());
        assert!(homes.remove(TARGET).is_err());
        assert_eq!(fs::read(partial).unwrap(), EXT4_MAGIC);
    }

    #[test_case(true; "failed_write")]
    #[test_case(false; "publish")]
    #[tokio::test]
    async fn finishing_an_install_does_not_touch_a_replacement_partial(fail: bool) {
        let root = TempDir::new().unwrap();
        let homes = Homes::new(root.path());
        let result = homes
            .install(TARGET, move |path, _| {
                fs::remove_file(path)?;
                let replacement = File::create_new(path)?;
                replacement.set_permissions(Permissions::from_mode(PRIVATE_FILE))?;
                replacement.write_all_at(&EXT4_MAGIC, 0)?;
                if fail {
                    return Err(io::Error::from(ErrorKind::StorageFull));
                }
                Ok(())
            })
            .await;
        assert!(result.is_err());
        let target = homes.path(TARGET).unwrap();
        assert!(!target.exists());
        assert_eq!(
            fs::read(target.with_extension(PARTIAL)).unwrap(),
            EXT4_MAGIC
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn another_spelling_of_an_id_cannot_mount_or_remove_its_disk_or_partial() {
        let root = TempDir::new().unwrap();
        let homes = Homes::new(root.path());
        homes
            .install(SOURCE, |_, file| file.write_all_at(&EXT4_MAGIC, 0))
            .await
            .unwrap();
        let disk = homes.existing(SOURCE).unwrap();
        let alias = SOURCE.to_ascii_uppercase();
        let aliases = homes.path(&alias).unwrap().try_exists().unwrap();
        assert!(homes.existing(&alias).is_err());
        assert_eq!(homes.remove(&alias).is_err(), aliases);
        assert_eq!(fs::read(&disk).unwrap(), EXT4_MAGIC);

        let partial = disk.with_extension(PARTIAL);
        fs::rename(disk, &partial).unwrap();
        assert_eq!(homes.remove(&alias).is_err(), aliases);
        assert_eq!(fs::read(partial).unwrap(), EXT4_MAGIC);
    }

    #[tokio::test]
    async fn private_ext4_copies_are_sparse_exclusive_and_independent() {
        let root = TempDir::new().unwrap();
        let homes = Homes::new(root.path());
        homes.remove(SOURCE).unwrap();
        homes.create(SOURCE, 1).await.unwrap();
        let disk = File::options()
            .read(true)
            .write(true)
            .open(homes.existing(SOURCE).unwrap())
            .unwrap();
        disk.try_lock().unwrap();
        assert!(homes.copy(SOURCE, TARGET).await.is_err());
        assert!(homes.remove(SOURCE).is_err());
        disk.unlock().unwrap();
        homes.copy(SOURCE, TARGET).await.unwrap();
        disk.write_all_at(&[0; 2], MAGIC_OFFSET).unwrap();
        assert!(homes.copy(SOURCE, TARGET).await.is_err());
        assert!(homes.create(SOURCE, 1).await.is_err());
        homes.remove(SOURCE).unwrap();
        homes.remove(SOURCE).unwrap();
        let copy = File::open(homes.existing(TARGET).unwrap()).unwrap();
        let metadata = copy.metadata().unwrap();
        assert_eq!(metadata.mode() & (OWNER_ONLY | OTHER_ACCESS), PRIVATE_FILE);
        assert_eq!(metadata.len(), GIB);
        assert!(metadata.blocks() * STAT_BLOCK_BYTES < GIB);
        let mut bytes = [0; 2];
        copy.read_exact_at(&mut bytes, MAGIC_OFFSET).unwrap();
        assert_eq!(bytes, EXT4_MAGIC);
    }

    #[tokio::test]
    async fn a_released_disk_is_free_while_a_child_still_has_its_file() {
        let root = TempDir::new().unwrap();
        let homes = Homes::new(root.path());
        let (inherit, inherited) = mpsc::channel();
        homes
            .install(SOURCE, move |_, file| {
                inherit.send(file.try_clone()?).map_err(io::Error::other)?;
                file.write_all_at(&EXT4_MAGIC, 0)
            })
            .await
            .unwrap();
        let _installed = inherited.recv().unwrap();

        let lock = lock_disk(&homes.existing(SOURCE).unwrap()).unwrap();
        let _locked = lock.try_clone().unwrap();
        drop(lock);

        homes.remove(SOURCE).unwrap();
    }

    #[tokio::test]
    async fn a_mostly_empty_home_is_sent_small_and_lands_sparse() {
        let root = TempDir::new().unwrap();
        let homes = Homes::new(root.path());
        homes.create(SOURCE, HOME_GIB).await.unwrap();
        let disk = homes.existing(SOURCE).unwrap();
        File::options()
            .write(true)
            .open(&disk)
            .unwrap()
            .write_all_at(&[DATA; DATA_BYTES], DATA_AT)
            .unwrap();
        let staged = root.path().join(STAGED);
        homes.export(SOURCE, staged.clone()).await.unwrap();
        let sent = fs::metadata(&staged).unwrap().len();
        assert!(sent < GIB / SMALL, "{sent}");
        homes
            .receive(staged.clone(), TARGET, u64::from(HOME_GIB) * GIB)
            .await
            .unwrap();
        let landed = homes.existing(TARGET).unwrap();
        let metadata = fs::metadata(&landed).unwrap();
        assert_eq!(metadata.len(), u64::from(HOME_GIB) * GIB);
        assert!(metadata.blocks() * STAT_BLOCK_BYTES < GIB / SMALL);
        let (source, target) = (File::open(disk).unwrap(), File::open(landed).unwrap());
        let mut chunks = [vec![0; CHUNK], vec![0; CHUNK]];
        for offset in (0..metadata.len()).step_by(CHUNK) {
            source.read_exact_at(&mut chunks[0], offset).unwrap();
            target.read_exact_at(&mut chunks[1], offset).unwrap();
            assert!(chunks[0] == chunks[1], "differs at {offset}");
        }
        assert!(homes.receive(staged, OTHER, GIB).await.is_err());
        assert!(homes.existing(OTHER).is_err());
    }

    #[test_case("../escape"; "parent")]
    #[test_case("/absolute"; "absolute")]
    #[test_case("sub/dir"; "nested")]
    #[test_case("."; "current")]
    #[test_case(""; "empty")]
    #[tokio::test]
    async fn private_disks_reject_paths(id: &str) {
        let root = TempDir::new().unwrap();
        let homes = Homes::new(root.path());
        assert!(homes.create(id, 1).await.is_err());
        assert!(homes.remove(id).is_err());
        assert!(!homes.0.exists());
    }

    #[tokio::test]
    async fn private_disks_refuse_links_and_shared_directories() {
        let root = TempDir::new().unwrap();
        let homes = Homes::new(root.path());
        let outside = TempDir::new().unwrap();
        symlink(outside.path(), &homes.0).unwrap();
        assert!(homes.create(SOURCE, 1).await.is_err());
        fs::remove_file(&homes.0).unwrap();
        homes.create(SOURCE, 1).await.unwrap();
        let source = homes.existing(SOURCE).unwrap();
        let target = homes.path(TARGET).unwrap();
        symlink(&source, &target).unwrap();
        assert!(homes.existing(TARGET).is_err());
        assert!(homes.remove(TARGET).is_err());
        fs::remove_file(&target).unwrap();
        fs::hard_link(&source, &target).unwrap();
        assert!(homes.existing(SOURCE).is_err());
        fs::remove_file(&target).unwrap();
        fs::set_permissions(&homes.0, Permissions::from_mode(0o755)).unwrap();
        assert!(homes.existing(SOURCE).is_err());
        assert!(homes.remove(SOURCE).is_err());
    }
}
