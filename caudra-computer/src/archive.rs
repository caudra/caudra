//! What an image archive on this machine holds, read from its metadata without loading it: a
//! `docker save` archive, or an OCI layout in a tar.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use thiserror::Error;

use crate::catalog::{TITLE_LABEL, recommended_memory_mib, repository_name};

const DOCKER_MANIFEST: &str = "manifest.json";
const OCI_INDEX: &str = "index.json";
const OCI_IMAGE_NAME: &str = "io.containerd.image.name";
const BLOBS: &str = "blobs";
/// Where this process finds a file it holds open, whatever its path names since.
#[cfg(target_os = "linux")]
const HELD_FILES: &str = "/proc/self/fd";
/// Far more than any manifest, index or image config holds.
const MAX_METADATA_BYTES: u64 = 4 * 1024 * 1024;
#[cfg(debug_assertions)]
const TEST_CONFIG_DIGEST: &str = "sha256:c0";
#[cfg(debug_assertions)]
const TEST_FILE_MODE: u32 = 0o644;

#[derive(Debug, Error)]
pub enum ArchiveError {
    #[error("{} is not an absolute path", .0.display())]
    Relative(PathBuf),
    #[error("no file at {}", .0.display())]
    Missing(PathBuf),
    #[error("{} is not a file", .0.display())]
    NotAFile(PathBuf),
    #[error("cannot read {}: {source}", path.display())]
    Unreadable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[cfg(target_os = "macos")]
    #[error("cannot stage a private copy of {}: {source}", path.display())]
    Stage { path: PathBuf, source: io::Error },
    #[error("not an image archive: {}", .0.display())]
    NotAnImage(PathBuf),
    #[error("{} holds no image named `{image}`", path.display())]
    NotHolding { path: PathBuf, image: String },
    #[error("{} holds more than one image named `{image}`", path.display())]
    Ambiguous { path: PathBuf, image: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveSummary {
    pub size_bytes: u64,
    /// The images the archive holds, in its order.
    pub images: Vec<ArchiveImage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveImage {
    /// The references the archive names the image by.
    pub references: Vec<String>,
    /// Its title label.
    pub title: Option<String>,
    /// What its memory label recommends, when well formed.
    pub recommended_memory_mib: Option<u32>,
}

#[derive(Deserialize)]
struct DockerEntry {
    #[serde(rename = "Config")]
    config: String,
    #[serde(rename = "RepoTags", default)]
    repo_tags: Vec<String>,
}

#[derive(Deserialize)]
struct OciIndex {
    manifests: Vec<OciDescriptor>,
}

#[derive(Deserialize)]
struct OciDescriptor {
    digest: String,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct OciManifest {
    config: OciDescriptor,
}

#[derive(Deserialize)]
struct ImageConfigFile {
    #[serde(default)]
    config: ImageConfig,
}

#[derive(Deserialize, Default)]
struct ImageConfig {
    #[serde(rename = "Labels", default)]
    labels: Option<BTreeMap<String, String>>,
}

/// The image of an archive that a create starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chosen {
    /// Where the archive has it, which a load names by its tags only when first.
    pub index: usize,
    /// The reference the archive names it by that matched.
    pub reference: String,
}

impl ArchiveSummary {
    /// Every reference the archive names, first image first.
    pub fn references(&self) -> Vec<String> {
        self.images
            .iter()
            .flat_map(|image| image.references.iter().cloned())
            .collect()
    }

    /// The one image of the archive at `path` that is `wanted`: the one named exactly so, else
    /// the only one of its repository name, whatever its registry and tag. A title names none.
    pub fn choose(&self, path: &Path, wanted: &str) -> Result<Chosen, ArchiveError> {
        let named = |matches: &dyn Fn(&str) -> bool| -> Vec<Chosen> {
            self.images
                .iter()
                .enumerate()
                .filter_map(|(index, image)| {
                    image
                        .references
                        .iter()
                        .find(|reference| matches(reference))
                        .map(|reference| Chosen {
                            index,
                            reference: reference.clone(),
                        })
                })
                .collect()
        };
        let mut exact = named(&|reference| reference == wanted);
        let mut same_repository =
            named(&|reference| repository_name(reference) == repository_name(wanted));
        let chosen = match (exact.len(), same_repository.len()) {
            (1, _) => exact.pop(),
            (0, 1) => same_repository.pop(),
            (0, 0) => None,
            _ => {
                return Err(ArchiveError::Ambiguous {
                    path: path.to_owned(),
                    image: wanted.to_owned(),
                });
            }
        };
        chosen.ok_or_else(|| ArchiveError::NotHolding {
            path: path.to_owned(),
            image: wanted.to_owned(),
        })
    }
}

/// An image archive this process holds open, so what it read stays what a load reads even when
/// its path names another file meanwhile.
#[derive(Debug)]
pub struct Archive {
    file: File,
    path: PathBuf,
    summary: ArchiveSummary,
}

impl Archive {
    /// Opens the regular file at `path`, refusing a device, pipe or directory before reading
    /// any of it, and reads what it holds. Blocks, reading only the tar headers and the metadata.
    pub fn open(path: &Path) -> Result<Self, ArchiveError> {
        if !path.is_absolute() {
            return Err(ArchiveError::Relative(path.to_owned()));
        }
        let unreadable = |source: io::Error| match source.kind() {
            ErrorKind::NotFound => ArchiveError::Missing(path.to_owned()),
            _ => ArchiveError::Unreadable {
                path: path.to_owned(),
                source,
            },
        };
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)
            .map_err(unreadable)?;
        let metadata = file.metadata().map_err(unreadable)?;
        if !metadata.is_file() {
            return Err(ArchiveError::NotAFile(path.to_owned()));
        }
        let images = images(&file).ok_or_else(|| ArchiveError::NotAnImage(path.to_owned()))?;
        Ok(Self {
            file,
            path: path.to_owned(),
            summary: ArchiveSummary {
                size_bytes: metadata.len(),
                images,
            },
        })
    }

    /// The path it was opened at.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn summary(&self) -> &ArchiveSummary {
        &self.summary
    }

    /// Keep the returned guard until the loader finishes opening and reopening the archive.
    pub async fn held_path(&self) -> Result<impl AsRef<Path> + '_, ArchiveError> {
        #[cfg(target_os = "linux")]
        {
            Ok(Path::new(HELD_FILES).join(self.file.as_raw_fd().to_string()))
        }

        // Darwin's /dev/fd duplicates the open description, sharing the inspector's offset.
        #[cfg(target_os = "macos")]
        staging::stage(&self.file, self.summary.size_bytes)
            .await
            .map_err(|source| ArchiveError::Stage {
                path: self.path.clone(),
                source,
            })
    }
}

#[cfg(target_os = "macos")]
mod staging {
    use std::fs::File;
    use std::io::{self, Write};
    use std::os::unix::fs::FileExt;

    use tempfile::{NamedTempFile, TempPath};
    use tokio::sync::oneshot;
    use tokio::task::spawn_blocking;

    const CHUNK_BYTES: usize = 1024 * 1024;

    pub(super) async fn stage(source: &File, size: u64) -> io::Result<TempPath> {
        let source = source.try_clone()?;
        let (reply, result) = oneshot::channel();
        spawn_blocking(move || {
            let staged = copy(&source, size, || reply.is_closed());
            let _ = reply.send(staged);
        });
        result.await.map_err(io::Error::other)?
    }

    fn copy(source: &File, size: u64, mut cancelled: impl FnMut() -> bool) -> io::Result<TempPath> {
        let mut staged = NamedTempFile::new()?;
        let mut buffer = vec![0; CHUNK_BYTES];
        let mut offset = 0;
        while offset < size {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let len = (size - offset).min(CHUNK_BYTES as u64) as usize;
            source.read_exact_at(&mut buffer[..len], offset)?;
            staged.write_all(&buffer[..len])?;
            offset += len as u64;
        }
        Ok(staged.into_temp_path())
    }

    #[test]
    fn cancellation_stops_staging_before_the_next_read() {
        let source = tempfile::tempfile().unwrap();
        source.set_len(CHUNK_BYTES as u64).unwrap();
        let mut first = true;
        let staged = copy(&source, CHUNK_BYTES as u64 + 1, || {
            !std::mem::take(&mut first)
        });
        assert_eq!(staged.unwrap_err().kind(), io::ErrorKind::Interrupted);
    }
}

/// How an archive reads in a create's progress and failure: its file name.
pub fn file_name(archive: &Path) -> String {
    archive.file_name().map_or_else(
        || archive.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// What the archive at `path` holds. Blocks, reading only the tar headers and the metadata.
pub fn inspect(path: &Path) -> Result<ArchiveSummary, ArchiveError> {
    Archive::open(path).map(|archive| archive.summary)
}

/// The images of the archive `file` holds, `None` when it is no image archive.
fn images(file: &File) -> Option<Vec<ArchiveImage>> {
    let mut found = entries(file, &[DOCKER_MANIFEST, OCI_INDEX]).ok()?;
    let named: Vec<(Vec<String>, Option<String>)> =
        match (found.remove(DOCKER_MANIFEST), found.remove(OCI_INDEX)) {
            (Some(manifest), _) => parse::<Vec<DockerEntry>>(&manifest)?
                .into_iter()
                .map(|image| (image.repo_tags, Some(image.config)))
                .collect(),
            (None, Some(index)) => {
                let index: OciIndex = parse(&index)?;
                let manifests: Vec<String> = index
                    .manifests
                    .iter()
                    .map(|image| blob(&image.digest))
                    .collect();
                let read = read_all(file, &manifests);
                index
                    .manifests
                    .into_iter()
                    .zip(&manifests)
                    .map(|(mut image, manifest)| {
                        let config = read
                            .get(manifest)
                            .and_then(|bytes| parse::<OciManifest>(bytes))
                            .map(|manifest| blob(&manifest.config.digest));
                        let references = image.annotations.remove(OCI_IMAGE_NAME);
                        (references.into_iter().collect(), config)
                    })
                    .collect()
            }
            (None, None) => return None,
        };
    if named.is_empty() {
        return None;
    }
    let configs: Vec<String> = named
        .iter()
        .filter_map(|(_, config)| config.clone())
        .collect();
    let read = read_all(file, &configs);
    Some(
        named
            .into_iter()
            .map(|(references, config)| {
                let mut labels = config
                    .and_then(|config| read.get(&config))
                    .and_then(|bytes| parse::<ImageConfigFile>(bytes))
                    .and_then(|file| file.config.labels)
                    .unwrap_or_default();
                ArchiveImage {
                    references,
                    recommended_memory_mib: recommended_memory_mib(&labels),
                    title: labels.remove(TITLE_LABEL),
                }
            })
            .collect(),
    )
}

/// Writes a `docker save` archive at `path` of one image without layers, named `reference` and
/// titled `title`, for tests.
#[cfg(debug_assertions)]
pub fn write_test_archive(path: &Path, reference: &str, title: &str) -> io::Result<()> {
    write_test_images(path, &[(reference, title)])
}

/// Writes a `docker save` archive at `path` of images without layers, each a reference and a
/// title, for tests.
#[cfg(debug_assertions)]
pub fn write_test_images(path: &Path, images: &[(&str, &str)]) -> io::Result<()> {
    write_images(
        path,
        images
            .iter()
            .map(|(reference, title)| (*reference, serde_json::json!({ TITLE_LABEL: title }))),
    )
}

/// Writes a `docker save` archive at `path` of one image without layers, named `reference` and
/// labeled `labels`, for tests.
#[cfg(debug_assertions)]
pub fn write_labeled_archive(
    path: &Path,
    reference: &str,
    labels: &[(&str, &str)],
) -> io::Result<()> {
    let labels: serde_json::Map<String, serde_json::Value> = labels
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).into()))
        .collect();
    write_images(path, [(reference, labels.into())])
}

#[cfg(debug_assertions)]
fn write_images<'a>(
    path: &Path,
    images: impl IntoIterator<Item = (&'a str, serde_json::Value)>,
) -> io::Result<()> {
    let mut files = Vec::new();
    let mut manifest = Vec::new();
    for (index, (reference, labels)) in images.into_iter().enumerate() {
        let config_path = blob(&format!("{TEST_CONFIG_DIGEST}{index}"));
        let config = serde_json::json!({ "config": { "Labels": labels } });
        manifest.push(
            serde_json::json!({ "Config": config_path, "RepoTags": [reference], "Layers": [] }),
        );
        files.push((config_path, config.to_string().into_bytes()));
    }
    files.push((
        DOCKER_MANIFEST.to_owned(),
        serde_json::Value::from(manifest).to_string().into_bytes(),
    ));
    let files: Vec<(&str, Vec<u8>)> = files
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.clone()))
        .collect();
    write_tar(path, &files)
}

#[cfg(debug_assertions)]
fn write_tar(path: &Path, files: &[(&str, Vec<u8>)]) -> io::Result<()> {
    let mut builder = tar::Builder::new(File::create(path)?);
    for (name, bytes) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(TEST_FILE_MODE);
        header.set_cksum();
        builder.append_data(&mut header, name, bytes.as_slice())?;
    }
    builder.finish()
}

/// Where an OCI layout keeps the blob of `digest`.
fn blob(digest: &str) -> String {
    format!("{BLOBS}/{}", digest.replacen(':', "/", 1))
}

fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    serde_json::from_slice(bytes).ok()
}

/// The entries of archive `file` named in `wanted`, none when it cannot be read.
fn read_all(file: &File, wanted: &[String]) -> HashMap<String, Vec<u8>> {
    let wanted: Vec<&str> = wanted.iter().map(String::as_str).collect();
    entries(file, &wanted).unwrap_or_default()
}

/// The entries of archive `file` named in `wanted`, reading it from its start, skipping over
/// every other one and any larger than [`MAX_METADATA_BYTES`].
fn entries(mut file: &File, wanted: &[&str]) -> io::Result<HashMap<String, Vec<u8>>> {
    file.seek(SeekFrom::Start(0))?;
    let mut archive = tar::Archive::new(file);
    let mut found = HashMap::new();
    for entry in archive.entries_with_seek()? {
        let mut entry = entry?;
        let name = entry
            .path()?
            .to_string_lossy()
            .trim_start_matches("./")
            .to_owned();
        if !wanted.contains(&name.as_str()) || entry.size() > MAX_METADATA_BYTES {
            continue;
        }
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes)?;
        found.insert(name, bytes);
        if found.len() == wanted.len() {
            break;
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(target_os = "macos")]
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        Archive, ArchiveError, ArchiveImage, ArchiveSummary, Chosen, OCI_IMAGE_NAME, OCI_INDEX,
        TEST_CONFIG_DIGEST, TITLE_LABEL, blob, inspect, write_labeled_archive, write_tar,
        write_test_archive, write_test_images,
    };
    use crate::catalog::MEMORY_LABEL;

    const REFERENCE: &str = "caudra/computer-desktop-ubuntu:local";
    const OTHER_TAG: &str = "caudra/computer-desktop-ubuntu:other";
    const CATALOG_REFERENCE: &str = "ghcr.io/caudra/computer-desktop-ubuntu:latest";
    const DEV_REFERENCE: &str = "caudra/computer-dev-ubuntu:local";
    const TITLE: &str = "Ubuntu desktop";
    const FIFO: &str = "image.fifo";
    const REPLACEMENT: &[u8] = b"another file now";
    const MANIFEST_DIGEST: &str = "sha256:a0";
    const ARCHIVE: &str = "image.tar";
    #[cfg(target_os = "macos")]
    const OTHER_ACCESS: u32 = 0o077;
    const LABELED_MEMORY_MIB: u32 = 3072;

    /// An archive of one image, as `docker save` writes it or as an OCI layout.
    enum Layout {
        Docker,
        Oci,
    }

    fn written(dir: &TempDir, layout: Layout) -> PathBuf {
        let path = dir.path().join(ARCHIVE);
        match layout {
            Layout::Docker => write_test_archive(&path, REFERENCE, TITLE).unwrap(),
            Layout::Oci => {
                let config = json!({ "config": { "Labels": { TITLE_LABEL: TITLE } } });
                let manifest = json!({ "config": { "digest": TEST_CONFIG_DIGEST } });
                let index = json!({ "manifests": [{
                    "digest": MANIFEST_DIGEST,
                    "annotations": { OCI_IMAGE_NAME: REFERENCE },
                }] });
                let files = [
                    (blob(TEST_CONFIG_DIGEST), config.to_string().into_bytes()),
                    (blob(MANIFEST_DIGEST), manifest.to_string().into_bytes()),
                    (OCI_INDEX.to_owned(), index.to_string().into_bytes()),
                ];
                let files: Vec<(&str, Vec<u8>)> = files
                    .iter()
                    .map(|(name, bytes)| (name.as_str(), bytes.clone()))
                    .collect();
                write_tar(&path, &files).unwrap();
            }
        }
        path
    }

    #[test_case(Layout::Docker; "a_docker_save_archive")]
    #[test_case(Layout::Oci; "an_oci_layout")]
    fn an_archive_tells_its_references_and_title(layout: Layout) {
        let dir = TempDir::new().unwrap();
        let path = written(&dir, layout);

        let summary = inspect(&path).unwrap();

        assert_eq!(
            summary,
            ArchiveSummary {
                size_bytes: fs::metadata(&path).unwrap().len(),
                images: vec![ArchiveImage {
                    references: vec![REFERENCE.to_owned()],
                    title: Some(TITLE.to_owned()),
                    recommended_memory_mib: None,
                }],
            }
        );
    }

    #[test_case(&LABELED_MEMORY_MIB.to_string(), Some(LABELED_MEMORY_MIB); "a_whole_number")]
    #[test_case("2GiB", None; "a_malformed_one")]
    fn an_archive_tells_the_memory_its_label_recommends(label: &str, expected: Option<u32>) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(ARCHIVE);
        write_labeled_archive(&path, REFERENCE, &[(MEMORY_LABEL, label)]).unwrap();

        let summary = inspect(&path).unwrap();

        assert_eq!(summary.images[0].recommended_memory_mib, expected);
    }

    /// An archive of the desktop image under [`REFERENCE`], then the dev image, then the
    /// desktop image again under [`OTHER_TAG`], chooses for each wanted image the one it holds.
    #[test_case(REFERENCE, Ok(Chosen { index: 0, reference: REFERENCE.to_owned() }); "the_one_named_exactly")]
    #[test_case(CATALOG_REFERENCE, Err("more than one"); "two_of_the_same_repository")]
    #[test_case("ghcr.io/caudra/computer-dev-ubuntu", Ok(Chosen { index: 1, reference: DEV_REFERENCE.to_owned() }); "the_only_one_of_its_repository")]
    #[test_case("ghcr.io/caudra/computer-other", Err("no image"); "none_of_its_repository")]
    fn an_archive_chooses_the_one_image_wanted(wanted: &str, expected: Result<Chosen, &str>) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(ARCHIVE);
        write_test_images(
            &path,
            &[
                (REFERENCE, TITLE),
                (DEV_REFERENCE, TITLE),
                (OTHER_TAG, TITLE),
            ],
        )
        .unwrap();

        let chosen = inspect(&path).unwrap().choose(&path, wanted);

        match (chosen, expected) {
            (Ok(chosen), Ok(expected)) => assert_eq!(chosen, expected),
            (Err(error), Err(said)) => assert!(error.to_string().contains(said), "{error}"),
            (chosen, expected) => panic!("chose {chosen:?}, expected {expected:?}"),
        }
    }

    #[test]
    fn a_pipe_is_refused_without_waiting_for_a_writer() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(FIFO);
        assert!(
            Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );

        assert!(matches!(inspect(&path), Err(ArchiveError::NotAFile(_))));
    }

    #[tokio::test]
    async fn a_held_archive_reads_as_opened_after_its_path_names_another_file() {
        let dir = TempDir::new().unwrap();
        let path = written(&dir, Layout::Docker);
        let opened = fs::read(&path).unwrap();
        let archive = Archive::open(&path).unwrap();

        let replacement = dir.path().join(FIFO);
        fs::write(&replacement, REPLACEMENT).unwrap();
        fs::rename(&replacement, &path).unwrap();

        let held = archive.held_path().await.unwrap();
        assert_eq!(inspect(held.as_ref()).unwrap(), *archive.summary());
        assert_eq!(fs::read(held.as_ref()).unwrap(), opened);
        assert_eq!(
            fs::read(archive.held_path().await.unwrap()).unwrap(),
            opened
        );
        assert_eq!(fs::read(archive.path()).unwrap(), REPLACEMENT);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn a_staged_archive_is_private_and_removed_when_the_load_ends() {
        let dir = TempDir::new().unwrap();
        let archive = Archive::open(&written(&dir, Layout::Oci)).unwrap();
        let held = archive.held_path().await.unwrap();
        let staged = held.as_ref().to_owned();
        assert_eq!(
            fs::metadata(&staged).unwrap().permissions().mode() & OTHER_ACCESS,
            0
        );
        drop(held);
        assert!(!staged.try_exists().unwrap());
        assert!(archive.path().is_file());
    }

    #[test]
    fn a_tar_without_an_image_is_not_an_image_archive() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(ARCHIVE);
        write_tar(&path, &[("notes.txt", b"hello".to_vec())]).unwrap();

        assert!(matches!(inspect(&path), Err(ArchiveError::NotAnImage(_))));
    }

    #[test]
    fn a_file_that_is_no_tar_is_not_an_image_archive() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(ARCHIVE);
        fs::write(&path, b"not a tar at all, just some text").unwrap();

        assert!(matches!(inspect(&path), Err(ArchiveError::NotAnImage(_))));
    }

    #[test]
    fn a_path_with_no_archive_file_is_refused() {
        let dir = TempDir::new().unwrap();

        assert!(matches!(
            inspect(&dir.path().join(ARCHIVE)),
            Err(ArchiveError::Missing(_))
        ));
        assert!(matches!(
            inspect(dir.path()),
            Err(ArchiveError::NotAFile(_))
        ));
        assert!(matches!(
            inspect(Path::new(ARCHIVE)),
            Err(ArchiveError::Relative(_))
        ));
    }
}
