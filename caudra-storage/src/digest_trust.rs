//! Exact-digest trust for the project automation sources Caudra runs. A
//! source is trusted only as the precise bytes the user approved under the
//! language and ABI they approved them for; any change to either makes it
//! untrusted again.

use std::collections::HashMap;
use std::fmt::Write;
use std::io;
use std::path::{Component, Path};

use sha2::{Digest, Sha256};

use crate::checkout::TrustSource;
use crate::state::{self, StateKey, StateStore, project_scope};
use crate::{StateClass, StateDir, StorageError};

const TRUST_KEY: StateKey = StateKey {
    name: "automation.trust",
    class: StateClass::Persistent,
};
const PREAMBLE: &str = "caudra-automation-source/v1\n";
const SHA256_HEX_LEN: usize = 64;
const INVALID_DIGEST: &str =
    "automation source digest must be a lowercase 64-character SHA-256 hex string";
const INVALID_SOURCE_PATH: &str =
    "automation source path must be a non-empty relative path without parent references";

/// SHA-256 over the version-tagged preamble and the exact source bytes.
/// Tagging the language and ABI in means the same file approved for one
/// interpreter is not silently trusted for another.
pub fn source_digest(bytes: &[u8], language_version: u32, abi_version: u32) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("{PREAMBLE}{language_version}\n{abi_version}\n").as_bytes());
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(SHA256_HEX_LEN), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

pub fn is_trusted(
    state_dir: &StateDir,
    project_root: &Path,
    source_rel_path: &str,
    digest: &str,
) -> Result<bool, StorageError> {
    Ok(trust_source(state_dir, project_root, source_rel_path, digest)?.is_some())
}

/// The project's own grant for the source, or else one for the identical
/// source at the same path in another verified checkout of its repository.
fn trust_source(
    state_dir: &StateDir,
    project_root: &Path,
    source_rel_path: &str,
    digest: &str,
) -> Result<Option<TrustSource>, StorageError> {
    validate_digest(digest)?;
    let source = normalize_source_path(source_rel_path)?;
    let store = StateStore::open(state_dir, TRUST_KEY.class)?;
    let found = TrustSource::find::<StorageError>(project_root, |candidate| {
        let trust = store
            .get::<HashMap<String, String>>(&scope(candidate)?, TRUST_KEY)?
            .unwrap_or_default();
        validate(&trust)?;
        Ok(trust.get(&source).is_some_and(|stored| stored == digest))
    })?;
    if let Some(TrustSource::Inherited(from)) = &found {
        tracing::debug!(
            project = %project_root.display(),
            from = %from.display(),
            source,
            "automation source trusted through a sibling checkout"
        );
    }
    Ok(found)
}

pub fn trust(
    state_dir: &StateDir,
    project_root: &Path,
    source_rel_path: &str,
    digest: &str,
) -> Result<(), StorageError> {
    validate_digest(digest)?;
    let source = normalize_source_path(source_rel_path)?;
    let scope = scope(project_root)?;
    state::try_update(
        state_dir,
        &scope,
        TRUST_KEY,
        |trust: &mut HashMap<String, String>| {
            validate(trust)?;
            trust.insert(source, digest.to_owned());
            Ok(())
        },
    )?
}

/// The key a source is trusted under: its normal components joined by `/`.
/// Anything that could escape the project or name it two ways is refused.
fn normalize_source_path(source_rel_path: &str) -> Result<String, StorageError> {
    let mut normalized = String::with_capacity(source_rel_path.len());
    for component in Path::new(source_rel_path).components() {
        match component {
            Component::Normal(part) => {
                let Some(part) = part.to_str() else {
                    return Err(invalid_data(INVALID_SOURCE_PATH));
                };
                if !normalized.is_empty() {
                    normalized.push('/');
                }
                normalized.push_str(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(invalid_data(INVALID_SOURCE_PATH));
            }
        }
    }
    if normalized.is_empty() {
        return Err(invalid_data(INVALID_SOURCE_PATH));
    }
    Ok(normalized)
}

fn validate(trust: &HashMap<String, String>) -> Result<(), StorageError> {
    trust
        .values()
        .try_for_each(|digest| validate_digest(digest))
}

fn validate_digest(digest: &str) -> Result<(), StorageError> {
    if digest.len() == SHA256_HEX_LEN
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(invalid_data(INVALID_DIGEST))
    }
}

fn scope(project_root: &Path) -> Result<String, StorageError> {
    Ok(project_scope(&project_root.canonicalize()?))
}

fn invalid_data(message: &'static str) -> StorageError {
    StorageError::Io(io::Error::new(io::ErrorKind::InvalidData, message))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::checkout::fixture::linked_pair_with_state;

    const SOURCE: &[u8] = b"let meta = #{ name: \"review\" };";
    const OTHER_SOURCE: &[u8] = b"let meta = #{ name: \"review\" }; ";
    const SOURCE_PATH: &str = ".caudra/automations/review.ts";
    const OTHER_SOURCE_PATH: &str = ".caudra/automations/deploy.ts";
    const LANGUAGE_VERSION: u32 = 1;
    const ABI_VERSION: u32 = 1;
    const SOURCE_DIGEST: &str = "05a982e7e55921a467692e835c49d6f956c2f016fffcdf0b9fbf511de08c782d";
    const KEY_NAME: &str = "automation.trust";
    const DIGESTS_ARE_PINNED: &str = "a digest must never change for the same bytes";
    const BYTES_ARE_EXACT: &str = "a changed byte must make the source untrusted";
    const VERSIONS_ARE_EXACT: &str = "a changed interpreter version must make the source untrusted";
    const PROJECTS_ARE_SEPARATE: &str = "trust in one project must not reach another";
    const PATHS_NORMALIZE: &str = "the same file spelled differently must share one trust entry";

    fn setup() -> (TempDir, StateDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = StateDir::from_path(temp.path().join("state"));
        let project = temp.path().join("project");
        fs::create_dir(&project).unwrap();
        (temp, state_dir, project)
    }

    #[test]
    fn digests_are_pinned() {
        let digest = source_digest(SOURCE, LANGUAGE_VERSION, ABI_VERSION);

        assert_eq!(digest, SOURCE_DIGEST, "{DIGESTS_ARE_PINNED}");
        assert!(validate_digest(&digest).is_ok());
    }

    #[test]
    fn grants_persist_under_the_automation_key() {
        let (_temp, state_dir, project) = setup();
        let digest = source_digest(SOURCE, LANGUAGE_VERSION, ABI_VERSION);
        let key = StateKey {
            name: KEY_NAME,
            class: StateClass::Persistent,
        };

        trust(&state_dir, &project, SOURCE_PATH, &digest).unwrap();

        let stored =
            state::get::<HashMap<String, String>>(&state_dir, &scope(&project).unwrap(), key)
                .unwrap()
                .unwrap();
        assert_eq!(stored.get(SOURCE_PATH), Some(&digest));
    }

    #[test]
    fn a_byte_change_flips_trust() {
        let (_temp, state_dir, project) = setup();
        let digest = source_digest(SOURCE, LANGUAGE_VERSION, ABI_VERSION);
        let changed = source_digest(OTHER_SOURCE, LANGUAGE_VERSION, ABI_VERSION);

        trust(&state_dir, &project, SOURCE_PATH, &digest).unwrap();

        assert!(is_trusted(&state_dir, &project, SOURCE_PATH, &digest).unwrap());
        assert!(
            !is_trusted(&state_dir, &project, SOURCE_PATH, &changed).unwrap(),
            "{BYTES_ARE_EXACT}"
        );
    }

    #[test_case(LANGUAGE_VERSION + 1, ABI_VERSION; "language")]
    #[test_case(LANGUAGE_VERSION, ABI_VERSION + 1; "abi")]
    fn a_version_change_flips_trust(language_version: u32, abi_version: u32) {
        let (_temp, state_dir, project) = setup();
        let digest = source_digest(SOURCE, LANGUAGE_VERSION, ABI_VERSION);
        let changed = source_digest(SOURCE, language_version, abi_version);
        trust(&state_dir, &project, SOURCE_PATH, &digest).unwrap();

        assert_ne!(digest, changed, "{VERSIONS_ARE_EXACT}");
        assert!(
            !is_trusted(&state_dir, &project, SOURCE_PATH, &changed).unwrap(),
            "{VERSIONS_ARE_EXACT}"
        );
    }

    #[test]
    fn trust_is_scoped_to_the_canonical_project_root() {
        let (temp, state_dir, project) = setup();
        let other_project = temp.path().join("other");
        fs::create_dir(&other_project).unwrap();
        let digest = source_digest(SOURCE, LANGUAGE_VERSION, ABI_VERSION);

        trust(&state_dir, &project.join("."), SOURCE_PATH, &digest).unwrap();

        assert!(is_trusted(&state_dir, &project, SOURCE_PATH, &digest).unwrap());
        assert!(
            !is_trusted(&state_dir, &other_project, SOURCE_PATH, &digest).unwrap(),
            "{PROJECTS_ARE_SEPARATE}"
        );
    }

    #[test_case("./.caudra/automations/review.ts"; "leading_dot")]
    #[test_case(".caudra//automations/review.ts"; "double_separator")]
    #[test_case(".caudra/./automations/review.ts/"; "inner_dot_and_trailing_separator")]
    fn equivalent_paths_share_one_entry(spelling: &str) {
        let (_temp, state_dir, project) = setup();
        let digest = source_digest(SOURCE, LANGUAGE_VERSION, ABI_VERSION);

        trust(&state_dir, &project, spelling, &digest).unwrap();

        assert_eq!(normalize_source_path(spelling).unwrap(), SOURCE_PATH);
        assert!(
            is_trusted(&state_dir, &project, SOURCE_PATH, &digest).unwrap(),
            "{PATHS_NORMALIZE}"
        );
    }

    #[test_case(""; "empty")]
    #[test_case("."; "only_dot")]
    #[test_case("/etc/automation.ts"; "absolute")]
    #[test_case("../review.ts"; "parent")]
    #[test_case("automations/../../review.ts"; "inner_parent")]
    fn escaping_paths_are_refused(spelling: &str) {
        let (_temp, state_dir, project) = setup();
        let digest = source_digest(SOURCE, LANGUAGE_VERSION, ABI_VERSION);

        let error = trust(&state_dir, &project, spelling, &digest).unwrap_err();

        assert!(matches!(
            error,
            StorageError::Io(error) if error.kind() == io::ErrorKind::InvalidData
                && error.to_string() == INVALID_SOURCE_PATH
        ));
        assert!(is_trusted(&state_dir, &project, spelling, &digest).is_err());
    }

    #[test_case(SOURCE_PATH, SOURCE, true ; "identical_source")]
    #[test_case("./.caudra/automations/review.ts", SOURCE, true ; "equivalent_spelling")]
    #[test_case(OTHER_SOURCE_PATH, SOURCE, false ; "other_path")]
    #[test_case(SOURCE_PATH, OTHER_SOURCE, false ; "changed_bytes")]
    fn a_worktree_inherits_only_the_identical_source(path: &str, bytes: &[u8], inherited: bool) {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let digest = source_digest(SOURCE, LANGUAGE_VERSION, ABI_VERSION);
        trust(&state_dir, &main, SOURCE_PATH, &digest).unwrap();

        let checked = source_digest(bytes, LANGUAGE_VERSION, ABI_VERSION);

        assert_eq!(
            trust_source(&state_dir, &worktree, path, &checked).unwrap(),
            inherited.then_some(TrustSource::Inherited(main))
        );
    }

    #[test]
    fn invalid_digests_are_refused() {
        let (_temp, state_dir, project) = setup();

        let error = trust(&state_dir, &project, SOURCE_PATH, "not-a-digest").unwrap_err();

        assert!(matches!(
            error,
            StorageError::Io(error) if error.kind() == io::ErrorKind::InvalidData
                && error.to_string() == INVALID_DIGEST
        ));
    }

    #[test]
    fn ephemeral_access_uses_the_persistent_root() {
        let temp = tempfile::tempdir().unwrap();
        let persistent = StateDir::from_path(temp.path().join("persistent"));
        let state_dir = StateDir::split(temp.path().join("volatile"), persistent.path().into());
        let project = temp.path().join("project");
        fs::create_dir(&project).unwrap();
        let digest = source_digest(SOURCE, LANGUAGE_VERSION, ABI_VERSION);

        trust(&state_dir, &project, SOURCE_PATH, &digest).unwrap();

        assert!(is_trusted(&persistent, &project, SOURCE_PATH, &digest).unwrap());
        assert!(!state_dir.path().exists());
    }
}
