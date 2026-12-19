use std::fs::{self, DirBuilder, File, Metadata};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use microsandbox_image::ext4::{Ext4FormatOptions, format_ext4};
use microsandbox_utils::copy::copy_file_handles;
use rustix::process::geteuid;
use tempfile::NamedTempFile;
use tokio::task::spawn_blocking;

use crate::backend::{BackendError, disk_id};

const DIRECTORY: &str = "caudra-homes";
const OWNER_ONLY: u32 = 0o700;
const OTHER_ACCESS: u32 = 0o077;
const GIB: u64 = 1 << 30;
const UNSAFE_HOME: &str = "the home disk or its directory is not private";

#[derive(Clone)]
pub(super) struct Homes(PathBuf);

impl Homes {
    pub(super) fn new(home: &Path) -> Self {
        Self(home.join(DIRECTORY))
    }

    fn path(&self, id: &str) -> io::Result<PathBuf> {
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
        let file = fs::symlink_metadata(&path)?;
        if !file.is_file() || !private(&file) || file.nlink() != 1 || file.len() == 0 {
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
        self.install(id, move |file| {
            let options = Ext4FormatOptions {
                size_bytes: u64::from(disk_gib) * GIB,
                ..Ext4FormatOptions::default()
            };
            format_ext4(file.path(), &options).map_err(io::Error::other)?;
            file.as_file().sync_all()
        })
        .await
    }

    pub(super) async fn copy(&self, source: &str, target: &str) -> Result<(), BackendError> {
        let source = self.existing(source)?;
        self.install(target, move |file| {
            let source = lock_disk(&source)?;
            copy_file_handles(&source, file.as_file()).map(drop)
        })
        .await
    }

    async fn install(
        &self,
        id: &str,
        write: impl FnOnce(&NamedTempFile) -> io::Result<()> + Send + 'static,
    ) -> Result<(), BackendError> {
        disk_id(id)?;
        let homes = self.clone();
        let id = id.to_owned();
        spawn_blocking(move || {
            if let Err(error) = DirBuilder::new().mode(OWNER_ONLY).create(&homes.0)
                && error.kind() != ErrorKind::AlreadyExists
            {
                return Err(disk_error(error));
            }
            let path = homes.path(&id).map_err(disk_error)?;
            let temporary = NamedTempFile::new_in(&homes.0).map_err(disk_error)?;
            write(&temporary).map_err(disk_error)?;
            temporary
                .persist_noclobber(path)
                .map_err(|error| disk_error(error.error))?;
            homes.sync()
        })
        .await
        .map_err(|_| BackendError::Runtime("home disk creation was interrupted".into()))?
    }

    pub(super) fn remove(&self, id: &str) -> Result<(), BackendError> {
        let remove = || {
            let path = self.checked_path(id)?;
            let _lock = lock_disk(&path)?;
            fs::remove_file(path)
        };
        match remove() {
            Ok(()) => self.sync(),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(disk_error(error)),
        }
    }

    fn sync(&self) -> Result<(), BackendError> {
        File::open(&self.0)
            .and_then(|directory| directory.sync_all())
            .map_err(disk_error)
    }
}

fn lock_disk(path: &Path) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    file.try_lock()?;
    Ok(file)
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
    use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt, symlink};

    use tempfile::TempDir;
    use test_case::test_case;

    use super::{GIB, Homes};

    const SOURCE: &str = "source-04";
    const TARGET: &str = "target-15";
    const MAGIC_OFFSET: u64 = 1024 + 56;
    const EXT4_MAGIC: [u8; 2] = [0x53, 0xef];
    const STAT_BLOCK_BYTES: u64 = 512;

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
        assert_eq!(metadata.len(), GIB);
        assert!(metadata.blocks() * STAT_BLOCK_BYTES < GIB);
        let mut bytes = [0; 2];
        copy.read_exact_at(&mut bytes, MAGIC_OFFSET).unwrap();
        assert_eq!(bytes, EXT4_MAGIC);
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
