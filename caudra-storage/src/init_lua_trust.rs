//! Exact-digest trust for a project's `.caudra/init.lua`. The digest covers
//! every project file that run can execute or that grants it permissions, so
//! a change to any byte of them makes the project untrusted again.

use std::fmt::Write;
use std::io;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::checkout::{self, TrustSource};
use crate::state::{self, StateKey, StateStore, project_scope};
use crate::{StateClass, StateDir, StorageError};

const TRUST: StateKey = StateKey {
    name: "lua.project_init_trust",
    class: StateClass::Persistent,
};
const PREAMBLE: &[u8] = b"caudra-project-init-lua/v1";
const SHA256_HEX_LEN: usize = 64;
const INVALID_DIGEST: &str =
    "project init.lua digest must be a lowercase 64-character SHA-256 hex string";

/// SHA-256 over every file as its path and exact bytes, each length-prefixed,
/// so moving bytes between files or renaming one changes the digest too.
/// `files` must come in a stable order.
pub fn digest<'a>(files: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> String {
    let mut hasher = Sha256::new();
    hash_field(&mut hasher, PREAMBLE);
    for (path, bytes) in files {
        hash_field(&mut hasher, path.as_bytes());
        hash_field(&mut hasher, bytes);
    }
    hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(SHA256_HEX_LEN), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

fn hash_field(hasher: &mut Sha256, value: &[u8]) {
    hasher.update((value.len() as u64).to_be_bytes());
    hasher.update(value);
}

pub fn is_trusted(
    state_dir: &StateDir,
    project: &Path,
    digest: &str,
) -> Result<bool, StorageError> {
    Ok(trust_source(state_dir, project, digest)?.is_some())
}

/// The project's own grant, or else one for the identical files at the same
/// place in another verified checkout of its repository.
pub fn trust_source(
    state_dir: &StateDir,
    project: &Path,
    digest: &str,
) -> Result<Option<TrustSource>, StorageError> {
    validate_digest(digest)?;
    let store = StateStore::open(state_dir, TRUST.class)?;
    let source = TrustSource::find::<StorageError>(project, |candidate| {
        let Some(stored) = store.get::<String>(&scope(candidate)?, TRUST)? else {
            return Ok(false);
        };
        validate_digest(&stored)?;
        Ok(stored == digest)
    })?;
    if let Some(TrustSource::Inherited(from)) = &source {
        tracing::debug!(
            project = %project.display(),
            from = %from.display(),
            "project init.lua trusted through a sibling checkout"
        );
    }
    Ok(source)
}

/// Replaces any earlier grant for `project`, so only one version is trusted.
pub fn trust(state_dir: &StateDir, project: &Path, digest: &str) -> Result<(), StorageError> {
    validate_digest(digest)?;
    state::set(state_dir, &scope(project)?, TRUST, &digest.to_owned())
}

/// Revokes the grant for `project` and for its counterpart in every sibling
/// checkout, any of which it could otherwise still inherit. Answers whether
/// there was one.
pub fn revoke(state_dir: &StateDir, project: &Path) -> Result<bool, StorageError> {
    let store = StateStore::open(state_dir, TRUST.class)?;
    let mut revoked = false;
    for path in checkout::with_siblings(project) {
        revoked |= store.delete(&scope(&path)?, TRUST)?;
    }
    Ok(revoked)
}

fn scope(project: &Path) -> Result<String, StorageError> {
    Ok(project_scope(&project.canonicalize()?))
}

fn validate_digest(digest: &str) -> Result<(), StorageError> {
    if digest.len() == SHA256_HEX_LEN
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(StorageError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            INVALID_DIGEST,
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::checkout::fixture::linked_pair_with_state;

    const INIT: &str = "init.lua";
    const MODULE: &str = "lua/tools.lua";
    const SOURCE: &[u8] = b"require(\"tools\")";
    const CHANGED_SOURCE: &[u8] = b"require(\"tools\") ";
    const MODULE_SOURCE: &[u8] = b"return {}";
    const PINNED_DIGEST: &str = "7d3b9e9a834efd2fba12d19b1841311a0b12270a83298fd0962d067a697679e3";
    const DIGESTS_ARE_PINNED: &str = "a digest must never change for the same files";
    const BYTES_ARE_EXACT: &str = "a changed byte must make the project init.lua untrusted";
    const LAYOUT_IS_EXACT: &str = "moving bytes between files must change the digest";
    const REVOKED: &str = "a revoked grant must stop trusting the project init.lua";

    fn setup() -> (TempDir, StateDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = StateDir::from_path(temp.path().join("state"));
        let project = temp.path().join("project");
        fs::create_dir(&project).unwrap();
        (temp, state_dir, project)
    }

    fn files_digest(init: &[u8]) -> String {
        digest([(INIT, init), (MODULE, MODULE_SOURCE)])
    }

    #[test]
    fn digests_are_pinned() {
        let digest = files_digest(SOURCE);

        assert_eq!(digest, PINNED_DIGEST, "{DIGESTS_ARE_PINNED}");
        assert!(validate_digest(&digest).is_ok());
    }

    #[test_case(&[(INIT, b"ab"), (MODULE, b"c")], &[(INIT, b"a"), (MODULE, b"bc")]; "bytes_moved_between_files")]
    #[test_case(&[(INIT, b"a")], &[("init.luaa", b"")]; "bytes_moved_into_the_path")]
    #[test_case(&[(INIT, b"a"), (MODULE, b"")], &[(INIT, b"a")]; "an_empty_module_added")]
    fn the_digest_covers_the_layout(left: &[(&str, &[u8])], right: &[(&str, &[u8])]) {
        assert_ne!(
            digest(left.iter().copied()),
            digest(right.iter().copied()),
            "{LAYOUT_IS_EXACT}"
        );
    }

    #[test_case(SOURCE, true; "trusted_bytes")]
    #[test_case(CHANGED_SOURCE, false; "one_byte_changed")]
    fn only_the_trusted_bytes_are_trusted(checked: &[u8], trusted: bool) {
        let (_temp, state_dir, project) = setup();
        trust(&state_dir, &project, &files_digest(SOURCE)).unwrap();

        assert_eq!(
            is_trusted(&state_dir, &project, &files_digest(checked)).unwrap(),
            trusted,
            "{BYTES_ARE_EXACT}"
        );
    }

    #[test]
    fn nothing_is_trusted_until_granted() {
        let (_temp, state_dir, project) = setup();

        assert!(!is_trusted(&state_dir, &project, &files_digest(SOURCE)).unwrap());
    }

    #[test]
    fn a_new_grant_replaces_the_old_one() {
        let (_temp, state_dir, project) = setup();
        trust(&state_dir, &project, &files_digest(SOURCE)).unwrap();
        trust(&state_dir, &project, &files_digest(CHANGED_SOURCE)).unwrap();

        assert!(!is_trusted(&state_dir, &project, &files_digest(SOURCE)).unwrap());
        assert!(is_trusted(&state_dir, &project, &files_digest(CHANGED_SOURCE)).unwrap());
    }

    #[test]
    fn revoking_ends_trust() {
        let (_temp, state_dir, project) = setup();
        let digest = files_digest(SOURCE);
        trust(&state_dir, &project, &digest).unwrap();

        assert!(revoke(&state_dir, &project).unwrap());
        assert!(
            !is_trusted(&state_dir, &project, &digest).unwrap(),
            "{REVOKED}"
        );
        assert!(!revoke(&state_dir, &project).unwrap());
    }

    #[test]
    fn trust_is_scoped_to_the_canonical_project() {
        let (temp, state_dir, project) = setup();
        let other = temp.path().join("other");
        fs::create_dir(&other).unwrap();
        let digest = files_digest(SOURCE);

        trust(&state_dir, &project.join("."), &digest).unwrap();

        assert!(is_trusted(&state_dir, &project, &digest).unwrap());
        assert!(!is_trusted(&state_dir, &other, &digest).unwrap());
    }

    #[test_case(SOURCE, true; "identical_files")]
    #[test_case(CHANGED_SOURCE, false; "changed_files")]
    fn a_worktree_inherits_only_identical_files(checked: &[u8], inherited: bool) {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        trust(&state_dir, &main, &files_digest(SOURCE)).unwrap();

        assert_eq!(
            trust_source(&state_dir, &worktree, &files_digest(checked)).unwrap(),
            inherited.then_some(TrustSource::Inherited(main))
        );
    }

    #[test]
    fn revoking_in_a_worktree_clears_the_grant_it_inherited() {
        let (_temp, state_dir, main, worktree) = linked_pair_with_state();
        let digest = files_digest(SOURCE);
        trust(&state_dir, &main, &digest).unwrap();

        assert!(revoke(&state_dir, &worktree).unwrap());

        assert!(!is_trusted(&state_dir, &main, &digest).unwrap());
        assert!(!is_trusted(&state_dir, &worktree, &digest).unwrap());
    }

    #[test_case(""; "empty")]
    #[test_case("0123456789abcdef"; "short")]
    #[test_case("0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef"; "uppercase")]
    fn invalid_digests_are_refused(digest: &str) {
        let (_temp, state_dir, project) = setup();

        let error = trust(&state_dir, &project, digest).unwrap_err();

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
        let digest = files_digest(SOURCE);

        trust(&state_dir, &project, &digest).unwrap();

        assert!(is_trusted(&persistent, &project, &digest).unwrap());
    }
}
