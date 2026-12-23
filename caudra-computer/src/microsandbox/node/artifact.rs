use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs::{self, DirBuilder, File};
use std::io::{self, BufReader, ErrorKind, Read, Seek};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use caudra_link::WIRE_VERSION;
use flate2::bufread::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tar::Archive;
use tempfile::NamedTempFile;
use thiserror::Error;

use super::private;

const CACHE: &str = "caudra-node-builds";
const CACHE_MODE: u32 = 0o700;
const ARCHIVE_SUFFIX: &str = ".tar.gz";
/// How many of the newest archives the cache keeps.
const MAX_CACHED: usize = 4;
pub(super) const MAX_ARCHIVE: u64 = 256 << 20;
const MAX_EXPANDED: u64 = 512 << 20;
const MAX_BINARY: u64 = 384 << 20;
const MAX_MANIFEST: u64 = 8 << 20;
const MAX_ENTRIES: usize = 20_000;
const ELF_PREFIX: usize = 4096;
const ELF64_LE: &[u8] = b"\x7fELF\x02\x01\x01";
const ELF_PROGRAM_HEADER: usize = 56;
const PT_LOAD: u32 = 1;
const PT_INTERP: u32 = 3;
const CHUNK: usize = 64 << 10;
const VERSION: &str = env!("CARGO_PKG_VERSION");
const REVISION: Option<&str> = option_env!("CAUDRA_BUILD_REVISION");
const REVISION_LENGTHS: [usize; 2] = [40, 64];
const BINARY: &str = "caudra";
const LICENSES: &str = "licenses/";
const MANIFEST: &str = "licenses/manifest.json";
/// What each cached archive was found to be, so listing the builds reads a file only once.
static CHECKED: Mutex<BTreeMap<PathBuf, (Stamp, bool)>> = Mutex::new(BTreeMap::new());
const REQUIRED: [&str; 4] = [
    "licenses/LICENSE",
    "licenses/NOTICE",
    "licenses/ATTRIBUTION.txt",
    MANIFEST,
];

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    inode: u64,
    size: u64,
    changed: (i64, i64),
}

#[derive(Debug, Error)]
pub enum ArtifactError {
    #[error(
        "This Caudra build has no source revision. Use a release or rebuild with CAUDRA_BUILD_REVISION set to the full commit ID."
    )]
    Unstamped,
    #[error("This build does not match the hub or the computer's Linux architecture.")]
    WrongBuild,
    #[error("The Caudra archive does not match the expected SHA-256 digest.")]
    Digest,
    #[error(
        "The Caudra archive is too large or does not contain a standalone Linux binary and its licenses."
    )]
    Invalid,
    #[error("Cannot access the private Caudra build cache: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestTarget {
    Amd64,
    Arm64,
}

impl GuestTarget {
    pub fn native() -> Result<Self, ArtifactError> {
        match std::env::consts::ARCH {
            "x86_64" => Ok(Self::Amd64),
            "aarch64" => Ok(Self::Arm64),
            _ => Err(ArtifactError::WrongBuild),
        }
    }

    pub fn triple(&self) -> &'static str {
        match self {
            Self::Amd64 => "x86_64-unknown-linux-musl",
            Self::Arm64 => "aarch64-unknown-linux-musl",
        }
    }

    fn machine(&self) -> u16 {
        match self {
            Self::Amd64 => 62,
            Self::Arm64 => 183,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildPin {
    target: GuestTarget,
    digest: [u8; 32],
    revision: String,
}

impl BuildPin {
    pub fn for_local_hub(target: GuestTarget, digest: [u8; 32]) -> Result<Self, ArtifactError> {
        Self::for_hub(
            target,
            digest,
            REVISION.ok_or(ArtifactError::Unstamped)?,
            WIRE_VERSION,
        )
    }

    pub fn for_hub(
        target: GuestTarget,
        digest: [u8; 32],
        revision: &str,
        link_wire: u16,
    ) -> Result<Self, ArtifactError> {
        if target != GuestTarget::native()?
            || link_wire != WIRE_VERSION
            || !REVISION_LENGTHS.contains(&revision.len())
            || !revision
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(ArtifactError::WrongBuild);
        }
        Ok(Self {
            target,
            digest,
            revision: revision.to_owned(),
        })
    }

    pub(super) fn tag(&self) -> String {
        format!("v{VERSION}+{}", self.revision)
    }

    pub fn executable(&self) -> String {
        format!("/opt/caudra-node/versions/{}/bin/caudra", self.tag())
    }

    pub fn asset_name(&self) -> String {
        asset_name(&self.target)
    }

    fn path(&self, directory: &Path) -> PathBuf {
        directory.join(format!("{}{ARCHIVE_SUFFIX}", hex(&self.digest)))
    }

    pub fn stage_file(&self, home: &Path, path: &Path) -> Result<NodeArchive, ArtifactError> {
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_ARCHIVE {
            return Err(ArtifactError::Invalid);
        }
        self.stage(home, file)
    }

    pub fn stage(&self, home: &Path, source: impl Read) -> Result<NodeArchive, ArtifactError> {
        let directory = cache(home)?;
        let mut staged = NamedTempFile::new_in(&directory)?;
        let size = io::copy(&mut source.take(MAX_ARCHIVE + 1), &mut staged)?;
        if size > MAX_ARCHIVE {
            return Err(ArtifactError::Invalid);
        }
        let binary = self.verify(staged.as_file_mut())?;
        staged.as_file().sync_all()?;
        let file = staged
            .persist(self.path(&directory))
            .map_err(|error| error.error)?;
        for (old, _) in archives(&directory)?.into_iter().skip(MAX_CACHED) {
            fs::remove_file(old)?;
        }
        File::open(directory)?.sync_all()?;
        Ok(NodeArchive {
            file,
            pin: self.clone(),
            binary,
        })
    }

    pub fn cached(&self, home: &Path) -> Result<NodeArchive, ArtifactError> {
        let mut file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path(&cache(home)?))?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 || !private(&meta) || meta.len() > MAX_ARCHIVE {
            return Err(ArtifactError::Invalid);
        }
        let binary = self.verify(&mut file)?;
        Ok(NodeArchive {
            file,
            pin: self.clone(),
            binary,
        })
    }

    fn verify(&self, file: &mut File) -> Result<[u8; 32], ArtifactError> {
        file.rewind()?;
        if hash(file.take(MAX_ARCHIVE + 1), &[])? != self.digest {
            return Err(ArtifactError::Digest);
        }
        file.rewind()?;
        let binary = inspect(&mut *file, self)?;
        file.rewind()?;
        Ok(binary)
    }
}

pub struct NodeArchive {
    pub(super) file: File,
    pub(super) pin: BuildPin,
    binary: [u8; 32],
}

impl NodeArchive {
    pub(crate) fn local_digest(&self) -> Result<[u8; 32], ArtifactError> {
        let digest = self.pin.digest;
        if self.pin != BuildPin::for_local_hub(GuestTarget::native()?, digest)? {
            return Err(ArtifactError::WrongBuild);
        }
        Ok(digest)
    }

    pub fn target(&self) -> &GuestTarget {
        &self.pin.target
    }
    pub fn archive_sha256(&self) -> String {
        hex(&self.pin.digest)
    }
    pub fn binary_sha256(&self) -> String {
        hex(&self.binary)
    }
}

/// The Linux build this Caudra needs inside a computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequiredBuild {
    pub version: String,
    pub revision: String,
    pub asset: String,
}

impl RequiredBuild {
    pub fn for_local_hub() -> Result<Self, ArtifactError> {
        Ok(Self {
            version: VERSION.to_owned(),
            revision: REVISION.ok_or(ArtifactError::Unstamped)?.to_owned(),
            asset: asset_name(&GuestTarget::native()?),
        })
    }
}

/// The digests of the cached archives in `home` that hold exactly this hub's Linux build,
/// newest first. Blocks.
pub fn matching_builds(home: &Path) -> Result<Vec<[u8; 32]>, ArtifactError> {
    RequiredBuild::for_local_hub()?;
    let target = GuestTarget::native()?;
    builds(home, |digest| {
        BuildPin::for_local_hub(target.clone(), digest)
    })
}

fn builds(
    home: &Path,
    pin: impl Fn([u8; 32]) -> Result<BuildPin, ArtifactError>,
) -> Result<Vec<[u8; 32]>, ArtifactError> {
    let directory = cache(home)?;
    let mut checked = CHECKED.lock().unwrap_or_else(PoisonError::into_inner);
    let mut matching = Vec::new();
    let archives = archives(&directory)?;
    checked.retain(|path, _| !path.starts_with(&directory) || path.exists());
    for (path, digest) in archives {
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        let stamp = Stamp {
            inode: metadata.ino(),
            size: metadata.len(),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        };
        let matches = match checked.get(&path) {
            Some((known, matches)) if *known == stamp => *matches,
            _ => {
                let matches = pin(digest)?.cached(home).is_ok();
                checked.insert(path, (stamp, matches));
                matches
            }
        };
        if matches {
            matching.push(digest);
        }
    }
    Ok(matching)
}

/// The archives in the cache `directory` with the digest each is named after, newest first.
fn archives(directory: &Path) -> io::Result<Vec<(PathBuf, [u8; 32])>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(digest) = name
            .to_str()
            .and_then(|name| name.strip_suffix(ARCHIVE_SUFFIX))
            .and_then(unhex)
        else {
            continue;
        };
        let metadata = entry.metadata()?;
        found.push((
            (metadata.mtime(), metadata.mtime_nsec()),
            entry.path(),
            digest,
        ));
    }
    found.sort_by(|a, b| b.cmp(a));
    Ok(found
        .into_iter()
        .map(|(_, path, digest)| (path, digest))
        .collect())
}

fn asset_name(target: &GuestTarget) -> String {
    format!("caudra-v{VERSION}-{}{ARCHIVE_SUFFIX}", target.triple())
}

fn unhex(text: &str) -> Option<[u8; 32]> {
    let mut digest = [0; 32];
    if text.len() != 2 * digest.len() || !text.is_ascii() {
        return None;
    }
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * index..2 * index + 2], 16).ok()?;
    }
    Some(digest)
}

pub(super) fn cache(home: &Path) -> io::Result<PathBuf> {
    let path = home.join(CACHE);
    if let Err(error) = DirBuilder::new().mode(CACHE_MODE).create(&path)
        && error.kind() != ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_dir() || !private(&metadata) {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(path)
}

fn hash(mut reader: impl Read, prefix: &[u8]) -> io::Result<[u8; 32]> {
    let mut digest = Sha256::new();
    digest.update(prefix);
    let mut buffer = vec![0; CHUNK];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok(digest.finalize().into());
        }
        digest.update(&buffer[..read]);
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[derive(Deserialize)]
struct Manifest {
    target: String,
    graphs: Vec<Graph>,
    caudra_build: Option<Build>,
}

#[derive(Deserialize)]
struct Build {
    revision: String,
    link_wire: u16,
}

#[derive(Deserialize)]
struct Graph {
    package: String,
    version: String,
}

fn inspect(reader: impl Read, pin: &BuildPin) -> Result<[u8; 32], ArtifactError> {
    let mut compressed = BufReader::new(reader);
    let mut expanded = GzDecoder::new(&mut compressed).take(MAX_EXPANDED + 1);
    let mut archive = Archive::new(&mut expanded);
    let mut seen = BTreeSet::new();
    let mut binary = None;
    for entry in archive.entries()?.raw(true) {
        let mut entry = entry?;
        let name = String::from_utf8(entry.path_bytes().into_owned())
            .map_err(|_| ArtifactError::Invalid)?;
        let kind = entry.header().entry_type();
        let path = name.trim_end_matches('/');
        if seen.len() >= MAX_ENTRIES
            || !seen.insert(path.to_owned())
            || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            || name.contains(['\\', '\n', '\r'])
            || name != BINARY && !name.starts_with(LICENSES)
        {
            return Err(ArtifactError::Invalid);
        }
        if REQUIRED.contains(&path) && entry.size() == 0 {
            return Err(ArtifactError::Invalid);
        }
        if kind.is_dir() && entry.size() == 0 {
            continue;
        }
        if !kind.is_file() || name != path || entry.size() > MAX_EXPANDED {
            return Err(ArtifactError::Invalid);
        }
        if name == BINARY {
            if entry.size() > MAX_BINARY {
                return Err(ArtifactError::Invalid);
            }
            let mut prefix = [0; ELF_PREFIX];
            entry.read_exact(&mut prefix)?;
            check_elf(&prefix, &pin.target)?;
            binary = Some(hash(entry, &prefix)?);
        } else if name == MANIFEST {
            if entry.size() > MAX_MANIFEST {
                return Err(ArtifactError::Invalid);
            }
            let manifest: Manifest =
                serde_json::from_reader(entry).map_err(|_| ArtifactError::Invalid)?;
            let build = manifest.caudra_build.ok_or(ArtifactError::WrongBuild)?;
            if manifest.target != pin.target.triple()
                || build.revision != pin.revision
                || build.link_wire != WIRE_VERSION
                || !manifest
                    .graphs
                    .iter()
                    .any(|g| g.package == BINARY && g.version == VERSION)
            {
                return Err(ArtifactError::WrongBuild);
            }
        }
    }
    let mut tail = [0; 8192];
    loop {
        let n = expanded.read(&mut tail)?;
        if n == 0 {
            break;
        }
        if tail[..n].iter().any(|&b| b != 0) {
            return Err(ArtifactError::Invalid);
        }
    }
    if expanded.limit() == 0
        || compressed.read(&mut tail)? != 0
        || REQUIRED.iter().any(|path| !seen.contains(*path))
    {
        return Err(ArtifactError::Invalid);
    }
    binary.ok_or(ArtifactError::Invalid)
}

fn check_elf(prefix: &[u8; ELF_PREFIX], target: &GuestTarget) -> Result<(), ArtifactError> {
    let word = |i: usize| u16::from_le_bytes([prefix[i], prefix[i + 1]]);
    if !prefix.starts_with(ELF64_LE)
        || !matches!(word(16), 2 | 3)
        || word(18) != target.machine()
        || usize::from(word(54)) != ELF_PROGRAM_HEADER
    {
        return Err(ArtifactError::WrongBuild);
    }
    let offset = u64::from_le_bytes(
        prefix[32..40]
            .try_into()
            .map_err(|_| ArtifactError::Invalid)?,
    );
    let headers = prefix
        .get(offset as usize..)
        .and_then(|bytes| bytes.get(..usize::from(word(56)) * ELF_PROGRAM_HEADER))
        .ok_or(ArtifactError::Invalid)?;
    let mut load = false;
    for header in headers.as_chunks::<ELF_PROGRAM_HEADER>().0 {
        match u32::from_le_bytes(header[..4].try_into().map_err(|_| ArtifactError::Invalid)?) {
            PT_LOAD => load = true,
            PT_INTERP => return Err(ArtifactError::WrongBuild),
            _ => {}
        }
    }
    if !load {
        return Err(ArtifactError::Invalid);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::time::{Duration, UNIX_EPOCH};

    use caudra_link::WIRE_VERSION;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use serde_json::json;
    use tar::{Builder, Header};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        ArtifactError, BINARY, BuildPin, CACHE, ELF_PREFIX, ELF_PROGRAM_HEADER, ELF64_LE,
        GuestTarget, MANIFEST, MAX_CACHED, PT_INTERP, PT_LOAD, REQUIRED, VERSION, archives, builds,
        hash, hex,
    };

    const OFFSET: usize = 64;
    const SOURCE: &str = "0123456789abcdef0123456789abcdef01234567";
    const DAMAGED: &[u8] = b"damaged";

    fn archive(fault: &str) -> (BuildPin, Vec<u8>, String) {
        let target = GuestTarget::native().unwrap();
        let mut elf = [0; ELF_PREFIX];
        elf[..ELF64_LE.len()].copy_from_slice(ELF64_LE);
        elf[16] = 3;
        if fault != "cpu" {
            elf[18..20].copy_from_slice(&target.machine().to_le_bytes());
        }
        elf[32] = OFFSET as u8;
        elf[54] = ELF_PROGRAM_HEADER as u8;
        elf[56] = 2;
        elf[OFFSET..OFFSET + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
        if fault == "interpreter" {
            let start = OFFSET + ELF_PROGRAM_HEADER;
            elf[start..start + 4].copy_from_slice(&PT_INTERP.to_le_bytes());
        }
        let mut tar = Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut append = |name: &str, data: &[u8]| {
            let mut header = Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, data).unwrap();
        };
        append(BINARY, &elf);
        if fault == "duplicate" {
            append(BINARY, &elf);
        }
        let version = if fault == "version" { "0.0.0" } else { VERSION };
        let mut manifest =
            json!({"target":target.triple(), "graphs":[{"package":BINARY, "version":version}]});
        if fault != "unstamped" {
            let revision = if fault == "revision" {
                "a".repeat(SOURCE.len())
            } else {
                SOURCE.to_owned()
            };
            let link_wire = WIRE_VERSION - u16::from(fault == "wire");
            manifest["caudra_build"] = json!({"revision":revision, "link_wire":link_wire});
        }
        let manifest = manifest.to_string();
        for path in REQUIRED {
            if path == MANIFEST {
                append(path, manifest.as_bytes());
            } else if fault != "licenses" {
                append(path, path.as_bytes());
            }
        }
        let mut data = tar.into_inner().unwrap().finish().unwrap();
        if fault == "suffix" {
            data.extend_from_slice(DAMAGED);
        }
        let pin = BuildPin::for_hub(
            target,
            hash(data.as_slice(), &[]).unwrap(),
            SOURCE,
            WIRE_VERSION,
        )
        .unwrap();
        (pin, data, hex(&hash(elf.as_slice(), &[]).unwrap()))
    }

    #[test_case("version")]
    #[test_case("unstamped")]
    #[test_case("revision")]
    #[test_case("wire")]
    #[test_case("duplicate")]
    #[test_case("cpu")]
    #[test_case("interpreter")]
    #[test_case("licenses")]
    #[test_case("suffix")]
    fn never_publishes_invalid_input(fault: &str) {
        let root = TempDir::new().unwrap();
        let (pin, data, _) = archive(fault);
        assert!(pin.stage(root.path(), data.as_slice()).is_err());
        assert_eq!(fs::read_dir(root.path().join(CACHE)).unwrap().count(), 0);
    }

    #[test]
    fn lists_only_the_builds_that_still_match() {
        let root = TempDir::new().unwrap();
        let home = root.path();
        let (pin, data, _) = archive("");
        let found = |revision: &str| {
            builds(home, |digest| {
                BuildPin::for_hub(pin.target.clone(), digest, revision, WIRE_VERSION)
            })
            .unwrap()
        };
        assert!(found(SOURCE).is_empty());
        pin.stage(home, data.as_slice()).unwrap();
        assert_eq!(found(SOURCE), [pin.digest]);
        fs::write(pin.path(&home.join(CACHE)), DAMAGED).unwrap();
        assert!(found(SOURCE).is_empty());
        pin.stage(home, data.as_slice()).unwrap();
        assert_eq!(found(SOURCE), [pin.digest]);
    }

    #[test]
    fn another_revision_is_not_a_matching_build() {
        let root = TempDir::new().unwrap();
        let (pin, data, _) = archive("");
        pin.stage(root.path(), data.as_slice()).unwrap();
        let other = "f".repeat(SOURCE.len());
        let found = builds(root.path(), |digest| {
            BuildPin::for_hub(pin.target.clone(), digest, &other, WIRE_VERSION)
        });
        assert!(found.unwrap().is_empty());
    }

    #[test]
    fn staging_keeps_the_newest_archives_only() {
        let root = TempDir::new().unwrap();
        let (pin, data, _) = archive("");
        let directory = super::cache(root.path()).unwrap();
        for index in 0..MAX_CACHED {
            let old = directory.join(format!("{}.tar.gz", hex(&[index as u8; 32])));
            fs::write(&old, DAMAGED).unwrap();
            let file = fs::File::options().write(true).open(old).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(index as u64))
                .unwrap();
        }
        pin.stage(root.path(), data.as_slice()).unwrap();
        let kept = archives(&directory).unwrap();
        assert_eq!(kept.len(), MAX_CACHED);
        assert_eq!(kept[0].1, pin.digest);
        assert!(kept.iter().all(|(_, digest)| *digest != [0; 32]));
    }

    #[test_case(true; "redirected_cache_entry")]
    #[test_case(false; "corrupt_cache_entry")]
    fn verifies_before_publish_and_on_reopen(redirect: bool) {
        let root = TempDir::new().unwrap();
        let home = root.path();
        let (pin, data, expected) = archive("");
        let source = home.join(pin.asset_name());
        fs::write(&source, &data).unwrap();
        let redirected = home.join("redirect");
        symlink(&source, &redirected).unwrap();
        assert!(pin.stage_file(home, &redirected).is_err());
        assert!(pin.stage_file(home, home).is_err());
        let archive = pin.stage_file(home, &source).unwrap();
        assert_eq!(archive.binary_sha256(), expected);
        assert!(matches!(
            pin.stage(home, DAMAGED),
            Err(ArtifactError::Digest)
        ));
        assert_eq!(pin.cached(home).unwrap().binary_sha256(), expected);
        let path = pin.path(&home.join(CACHE));
        if redirect {
            let moved = home.join(BINARY);
            fs::rename(&path, &moved).unwrap();
            symlink(moved, path).unwrap();
        } else {
            fs::write(path, DAMAGED).unwrap();
        }
        assert!(pin.cached(home).is_err());
    }
}
