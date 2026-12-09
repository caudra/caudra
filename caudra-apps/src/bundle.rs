//! An app's files as a draft directory holds them: `app.ts`, `tests/*.json`, `skills/*.md` and
//! `ui/**`. Anything else, a symlink, a file over [`MAX_FILE_BYTES`] or more than [`MAX_FILES`]
//! files is refused, so a published revision is exactly what the app is made of.

use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::tree::{read_tree, write_tree};

pub const APP_SOURCE: &str = "app.ts";
pub const TESTS_DIR: &str = "tests";
pub const SKILLS_DIR: &str = "skills";
pub const UI_DIR: &str = "ui";
pub const MAX_FILE_BYTES: usize = 1024 * 1024;
pub const MAX_FILES: usize = 256;
/// Changes whenever a digest would mean something else, so no two layouts share one.
pub const DIGEST_ABI: &[u8] = b"caudra-app-revision/1";
const TEST_EXTENSION: &str = ".json";
const SKILL_EXTENSION: &str = ".md";
pub(crate) const SEPARATOR: char = '/';

/// A draft's files in path byte order, as `/`-separated relative paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle {
    files: Vec<(String, Vec<u8>)>,
}

#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    #[error("could not read {}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error(
        "{0} is not part of an app: a bundle holds app.ts, tests/*.json, skills/*.md and ui/**"
    )]
    NotAllowed(String),
    #[error("{0} is a symlink or special file; a bundle holds regular files only")]
    NotRegular(String),
    #[error("{path} is {bytes} bytes; the limit is {MAX_FILE_BYTES}")]
    FileTooLarge { path: String, bytes: u64 },
    #[error("the bundle holds more than {MAX_FILES} files")]
    TooManyFiles,
    #[error("the bundle has no {APP_SOURCE}")]
    MissingSource,
    #[error("{0} is not UTF-8")]
    NotUtf8(String),
}

impl Bundle {
    /// Reads the bundle under `dir`.
    pub fn read(dir: &Path) -> Result<Self, BundleError> {
        Self::new(read_tree(dir)?)
    }

    /// A bundle of `files`, checked as [`Self::read`] checks a directory.
    pub fn new(mut files: Vec<(String, Vec<u8>)>) -> Result<Self, BundleError> {
        if files.len() > MAX_FILES {
            return Err(BundleError::TooManyFiles);
        }
        for (path, content) in &files {
            if !allowed(path) {
                return Err(BundleError::NotAllowed(path.clone()));
            }
            if content.len() > MAX_FILE_BYTES {
                return Err(BundleError::FileTooLarge {
                    path: path.clone(),
                    bytes: content.len() as u64,
                });
            }
        }
        files.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
        if !files.iter().any(|(path, _)| path == APP_SOURCE) {
            return Err(BundleError::MissingSource);
        }
        Ok(Self { files })
    }

    pub fn files(&self) -> &[(String, Vec<u8>)] {
        &self.files
    }

    /// Writes the files into `dest`, which this call creates and which must not exist yet.
    pub fn write(&self, dest: &Path) -> io::Result<()> {
        write_tree(dest, &self.files)
    }

    pub fn file(&self, path: &str) -> Option<&[u8]> {
        self.files
            .iter()
            .find(|(name, _)| name == path)
            .map(|(_, content)| content.as_slice())
    }

    pub fn source(&self) -> Result<&str, BundleError> {
        let source = self.file(APP_SOURCE).ok_or(BundleError::MissingSource)?;
        std::str::from_utf8(source).map_err(|_| BundleError::NotUtf8(APP_SOURCE.to_owned()))
    }

    /// The fixture tests, by file name without its extension.
    pub fn tests(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.files.iter().filter_map(|(path, content)| {
            let name = path
                .strip_prefix(TESTS_DIR)?
                .strip_prefix(SEPARATOR)?
                .strip_suffix(TEST_EXTENSION)?;
            Some((name, content.as_slice()))
        })
    }

    /// The revision id: SHA-256 over [`DIGEST_ABI`] and each path and content, length-prefixed,
    /// so it depends only on what the bundle holds.
    pub fn digest(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(DIGEST_ABI);
        for (path, content) in &self.files {
            hasher.update((path.len() as u64).to_le_bytes());
            hasher.update(path.as_bytes());
            hasher.update((content.len() as u64).to_le_bytes());
            hasher.update(content);
        }
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

/// `app.ts`, a JSON test or a Markdown skill directly in its folder, or anything under `ui/`.
pub(crate) fn allowed(path: &str) -> bool {
    let components: Vec<&str> = path.split(SEPARATOR).collect();
    if components
        .iter()
        .any(|component| matches!(*component, "" | "." | "..") || component.contains(['\\', '\0']))
    {
        return false;
    }
    match components.as_slice() {
        [APP_SOURCE] => true,
        [TESTS_DIR, name] => name.len() > TEST_EXTENSION.len() && name.ends_with(TEST_EXTENSION),
        [SKILLS_DIR, name] => name.len() > SKILL_EXTENSION.len() && name.ends_with(SKILL_EXTENSION),
        [UI_DIR, _, ..] => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    use test_case::test_case;

    use super::*;

    const SOURCE: &[u8] = b"export const meta = {};";

    fn bundle(paths: &[&str]) -> Result<Bundle, BundleError> {
        Bundle::new(
            paths
                .iter()
                .map(|path| ((*path).to_owned(), SOURCE.to_vec()))
                .collect(),
        )
    }

    #[test_case("tests/add.json", true ; "a_test")]
    #[test_case("skills/when.md", true ; "a_skill")]
    #[test_case("ui/components/list.tsx", true ; "a_nested_ui_file")]
    #[test_case("tests/nested/add.json", false ; "a_nested_test")]
    #[test_case("tests/add.txt", false ; "a_test_of_another_kind")]
    #[test_case("notes.md", false ; "a_stray_file")]
    #[test_case("ui/../app.ts", false ; "a_parent_component")]
    #[test_case("ui", false ; "the_ui_directory_itself")]
    fn only_bundle_paths_are_allowed(path: &str, expected: bool) {
        assert_eq!(allowed(path), expected);
    }

    #[test]
    fn the_digest_ignores_input_order_and_follows_content() {
        let one = bundle(&[APP_SOURCE, "tests/a.json"]).unwrap();
        let two = bundle(&["tests/a.json", APP_SOURCE]).unwrap();
        assert_eq!(one.digest(), two.digest());
        let three = bundle(&[APP_SOURCE, "tests/b.json"]).unwrap();
        assert_ne!(one.digest(), three.digest());
    }

    #[test]
    fn a_bundle_needs_its_source() {
        assert!(matches!(
            bundle(&["tests/a.json"]),
            Err(BundleError::MissingSource)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(APP_SOURCE), SOURCE).unwrap();
        fs::create_dir(dir.path().join(TESTS_DIR)).unwrap();
        symlink(
            dir.path().join(APP_SOURCE),
            dir.path().join("tests/link.json"),
        )
        .unwrap();
        assert!(matches!(
            Bundle::read(dir.path()),
            Err(BundleError::NotRegular(_))
        ));
    }
}
