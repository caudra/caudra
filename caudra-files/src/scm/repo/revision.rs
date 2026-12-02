//! Reading a file as a commit holds it, through one repository handle whose object stores are
//! loaded once and never refreshed, so every read comes from the stores the caller checked.

use std::path::{Path, PathBuf};

use gix::Repository;
use gix::object::Kind;

use super::{
    MAX_REVISION_BYTES, MAX_TAG_LINKS, OPTION_PREFIX, REVISION_MARKS, Repo, ScmError, entry_id,
    nested_repository, optional_blob, read_error,
};
use crate::fs::confined::MAX_FILE_BYTES;

/// A repository opened once to read files at revisions. Its object stores, the git directory's
/// own and every alternate, are loaded when it opens and never looked up again, so
/// [`Self::object_sources`] names every place a read takes objects from.
pub struct RevisionReader {
    repo: Repository,
    sources: Vec<PathBuf>,
}

impl Repo {
    pub fn revision_reader(&self) -> Result<RevisionReader, ScmError> {
        let mut repo = self.open()?;
        repo.objects.refresh_never();
        let store = repo.objects.store_ref();
        let alternates = store.alternate_db_paths().map_err(read_error)?;
        let sources = [repo.common_dir(), store.path()]
            .into_iter()
            .chain(alternates.iter().map(PathBuf::as_path))
            .map(source)
            .collect::<Result<_, _>>()?;
        Ok(RevisionReader { repo, sources })
    }
}

/// `path` canonical, refused when it is not UTF-8: a permission check names a folder by its text,
/// so a name that text cannot spell exactly could stand for another folder.
fn source(path: &Path) -> Result<PathBuf, ScmError> {
    let canonical = path.canonicalize().map_err(read_error)?;
    match canonical.to_str() {
        Some(_) => Ok(canonical),
        None => Err(ScmError::NotUtf8(canonical)),
    }
}

impl RevisionReader {
    /// Where every read takes objects from, each canonical: the git directory every worktree
    /// shares, its own object directory, then every alternate object directory it borrows from.
    pub fn object_sources(&self) -> &[PathBuf] {
        &self.sources
    }

    pub fn workdir(&self) -> Option<&Path> {
        self.repo.workdir()
    }

    /// The path's bytes in the commit `revision` names, `None` when that commit has no such file.
    pub fn bytes(&self, revision: &str, relative: &str) -> Result<Option<Vec<u8>>, ScmError> {
        if let Some(workdir) = self.workdir() {
            nested_repository(workdir, relative)?;
        }
        let mut tree = named_commit(&self.repo, revision)?
            .tree()
            .map_err(read_error)?;
        optional_blob(&self.repo, entry_id(&mut tree, relative)?)
    }
}

/// The commit `revision` names: a branch, tag, commit id, or one of those with `~`, `^` or `@{…}`
/// after it. Each object on the way is checked by its header, so one of another kind or over the
/// size limit is refused before it is read.
fn named_commit<'repo>(
    repo: &'repo Repository,
    revision: &str,
) -> Result<gix::Commit<'repo>, ScmError> {
    let unknown = || ScmError::UnknownCommit(revision.to_owned());
    let selects_commit = revision.len() <= MAX_REVISION_BYTES
        && !revision.is_empty()
        && !revision.starts_with(OPTION_PREFIX)
        && revision
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || REVISION_MARKS.contains(&byte));
    if !selects_commit {
        return Err(unknown());
    }
    let mut id = repo
        .rev_parse_single(revision)
        .map_err(|_| unknown())?
        .detach();
    for _ in 0..=MAX_TAG_LINKS {
        let header = repo.find_header(id).map_err(read_error)?;
        match header.kind() {
            Kind::Blob | Kind::Tree => return Err(unknown()),
            _ if header.size() > MAX_FILE_BYTES => return Err(ScmError::TooLarge),
            Kind::Commit => return repo.find_commit(id).map_err(read_error),
            Kind::Tag => {
                id = repo
                    .find_tag(id)
                    .map_err(read_error)?
                    .target_id()
                    .map_err(read_error)?
                    .detach();
            }
        }
    }
    Err(unknown())
}
