//! Reading a file as a commit holds it, through one repository handle whose object stores are
//! loaded once and never refreshed, so every read comes from the stores the caller checked.

use std::path::{Path, PathBuf};

use gix::hash::{Kind as HashKind, Prefix};
use gix::object::Kind;
use gix::objs::{CommitRefIter, TagRefIter, TreeRefIter};
use gix::refs::{FullName, Reference, Target};
use gix::{ObjectId, Repository};

use super::{
    MAX_REVISION_BYTES, MAX_TAG_LINKS, OPTION_PREFIX, Repo, ScmError, blob_limit, checked_header,
    nested_repository, read_error,
};
use crate::fs::confined::MAX_FILE_BYTES;

const HEAD: &str = "HEAD";
/// Where a revision's short name may name a branch, a tag or a remote-tracking branch.
const REF_PREFIXES: [&str; 3] = ["refs/heads/", "refs/tags/", "refs/remotes/"];
/// How many symbolic references, such as `HEAD` to its branch, a name may lead through.
const MAX_SYMBOLIC_LINKS: usize = 4;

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
        self.read(&self.repo, revision, relative)
    }

    fn read(
        &self,
        objects: &impl Objects,
        revision: &str,
        relative: &str,
    ) -> Result<Option<Vec<u8>>, ScmError> {
        if let Some(workdir) = self.workdir() {
            nested_repository(workdir, relative)?;
        }
        let hash = self.repo.object_hash();
        let tree = commit_tree(objects, hash, revision, self.named(revision)?)?;
        file_in(objects, hash, tree, relative)
    }

    /// The object `revision` names exactly: `HEAD`, a branch, tag or remote-tracking branch by its
    /// full or short name, or an object id whole or by a prefix only one object has. No revision
    /// syntax is parsed, so `~`, `^`, `@{…}`, `:` and ranges name nothing, and no object is read.
    fn named(&self, revision: &str) -> Result<ObjectId, ScmError> {
        let unknown = || ScmError::UnknownCommit(revision.to_owned());
        if revision.is_empty()
            || revision.len() > MAX_REVISION_BYTES
            || revision.starts_with(OPTION_PREFIX)
        {
            return Err(unknown());
        }
        if revision.len() == self.repo.object_hash().len_in_hex()
            && let Ok(id) = ObjectId::from_hex(revision.as_bytes())
        {
            return Ok(id);
        }
        let candidates: Vec<String> = match revision {
            HEAD => vec![HEAD.to_owned()],
            _ if REF_PREFIXES
                .iter()
                .any(|prefix| revision.starts_with(prefix)) =>
            {
                vec![revision.to_owned()]
            }
            _ => REF_PREFIXES
                .iter()
                .map(|prefix| format!("{prefix}{revision}"))
                .collect(),
        };
        let mut found = Vec::new();
        for candidate in candidates {
            let Ok(name) = FullName::try_from(candidate) else {
                continue;
            };
            if let Some(reference) = self.exact_reference(&name)? {
                found.push(reference);
            }
        }
        match found.as_slice() {
            [] => self.by_prefix(revision).ok_or_else(unknown),
            [_] => self.followed(found.remove(0)),
            _ => Err(ScmError::InvalidRevision(revision.to_owned())),
        }
    }

    /// The reference named `name`. A full name is looked up as it is, never under another
    /// folder.
    fn exact_reference(&self, name: &FullName) -> Result<Option<Reference>, ScmError> {
        let found = self
            .repo
            .try_find_reference(name.as_ref())
            .map_err(read_error)?;
        Ok(found.map(gix::Reference::detach))
    }

    /// The object `reference` points to, following at most [`MAX_SYMBOLIC_LINKS`] symbolic
    /// references to it. Only references are read.
    fn followed(&self, mut reference: Reference) -> Result<ObjectId, ScmError> {
        for _ in 0..=MAX_SYMBOLIC_LINKS {
            match reference.target {
                Target::Object(id) => return Ok(id),
                Target::Symbolic(name) => {
                    let unknown = || ScmError::UnknownCommit(name.to_string());
                    reference = self.exact_reference(&name)?.ok_or_else(unknown)?;
                }
            }
        }
        Err(ScmError::UnknownCommit(reference.name.to_string()))
    }

    /// The one object whose id starts with `prefix`, found in the object indices and loose object
    /// names without reading any object.
    fn by_prefix(&self, prefix: &str) -> Option<ObjectId> {
        let prefix = Prefix::from_hex(prefix).ok()?;
        self.repo.objects.lookup_prefix(prefix, None).ok()??.ok()
    }
}

/// What a revision read loads: each object's header, then the body its header allowed.
trait Objects {
    fn header(&self, id: ObjectId) -> Result<(Kind, u64), ScmError>;
    fn body(&self, id: ObjectId) -> Result<Vec<u8>, ScmError>;
}

impl Objects for Repository {
    fn header(&self, id: ObjectId) -> Result<(Kind, u64), ScmError> {
        let header = checked_header(self, id)?;
        Ok((header.kind(), header.size()))
    }

    fn body(&self, id: ObjectId) -> Result<Vec<u8>, ScmError> {
        Ok(self.find_object(id).map_err(read_error)?.detach().data)
    }
}

/// The body of `id` once its header says it is of `kind` and at most `limit` bytes.
fn checked_body(
    objects: &impl Objects,
    id: ObjectId,
    kind: Kind,
    limit: u64,
) -> Result<Vec<u8>, ScmError> {
    let (found, size) = objects.header(id)?;
    if found != kind {
        return Err(ScmError::Read(format!("{id} is a {found}, not a {kind}")));
    }
    if size > limit {
        return Err(ScmError::TooLarge);
    }
    objects.body(id)
}

/// The tree of the commit `id` is or, through at most [`MAX_TAG_LINKS`] annotated tags, points
/// to. Each object's header is checked before its body is read, so a blob, a tree or an object over
/// the size limit is refused unread.
fn commit_tree(
    objects: &impl Objects,
    hash: HashKind,
    revision: &str,
    mut id: ObjectId,
) -> Result<ObjectId, ScmError> {
    let unknown = || ScmError::UnknownCommit(revision.to_owned());
    for _ in 0..=MAX_TAG_LINKS {
        let (kind, size) = objects.header(id)?;
        if matches!(kind, Kind::Blob | Kind::Tree) {
            return Err(unknown());
        }
        if size > MAX_FILE_BYTES {
            return Err(ScmError::TooLarge);
        }
        let body = objects.body(id)?;
        match kind {
            Kind::Commit => {
                return CommitRefIter::from_bytes(&body, hash)
                    .tree_id()
                    .map_err(read_error);
            }
            _ => {
                id = TagRefIter::from_bytes(&body, hash)
                    .target_id()
                    .map_err(read_error)?;
            }
        }
    }
    Err(unknown())
}

/// The bytes of the file or link at `relative` under `tree`, `None` when nothing, a folder or a
/// submodule stands there. Each tree on the way, and the file past its [`blob_limit`], is refused
/// unread when its header is over the size limit.
fn file_in(
    objects: &impl Objects,
    hash: HashKind,
    mut tree: ObjectId,
    relative: &str,
) -> Result<Option<Vec<u8>>, ScmError> {
    let mut parts = relative.split('/').peekable();
    while let Some(part) = parts.next() {
        let body = checked_body(objects, tree, Kind::Tree, MAX_FILE_BYTES)?;
        let entry = TreeRefIter::from_bytes(&body, hash)
            .map(|entry| entry.map_err(read_error))
            .find(|entry| {
                entry
                    .as_ref()
                    .is_ok_and(|entry| entry.filename == part.as_bytes())
            })
            .transpose()?;
        let Some(entry) = entry else {
            return Ok(None);
        };
        match parts.peek() {
            Some(_) if entry.mode.is_tree() => tree = entry.oid.to_owned(),
            None if entry.mode.is_blob_or_symlink() => {
                let limit = blob_limit(relative);
                return checked_body(objects, entry.oid.to_owned(), Kind::Blob, limit).map(Some);
            }
            _ => return Ok(None),
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::io::Write;
    use std::path::Path;
    use std::process::Command;

    use gix::objs::Write as _;
    use gix::zlib::Compression;
    use gix::zlib::stream::deflate;
    use tempfile::TempDir;
    use test_case::test_case;
    use workcell_git::testing::{Link, write_pack};
    use workcell_git::{MAX_DELTA_CHAIN, MAX_OBJECT_ALLOCATION_BYTES};

    use super::*;
    use crate::fs::confined::MAX_GRAPH_BYTES;

    const FILE: &str = "tracked.txt";
    const GRAPH: &str = "people.CGRAPH";
    const CONTENT: &[u8] = b"one\n";
    const MAIN: &str = "main";
    const LIGHT_TAG: &str = "v1";
    const ANNOTATED: &str = "annotated";
    const TAG_OF_TAG: &str = "tag-of-tag";
    const ORIGIN_MAIN: &str = "origin/main";
    const TWICE: &str = "twice";
    /// Ids of objects whose loose files hold a header and no body.
    const FORGED_TREE: &str = "0123456789abcdef0123456789abcdef01234567";
    const FORGED_COMMIT: &str = "76543210fedcba9876543210fedcba9876543210";
    const SHORT_ID: usize = 7;

    /// What a read loaded, by id: each header, then each body.
    struct Counting<'a> {
        repo: &'a Repository,
        headers: RefCell<Vec<ObjectId>>,
        bodies: RefCell<Vec<ObjectId>>,
    }

    impl<'a> Counting<'a> {
        fn new(repo: &'a Repository) -> Self {
            Self {
                repo,
                headers: RefCell::default(),
                bodies: RefCell::default(),
            }
        }
    }

    impl Objects for Counting<'_> {
        fn header(&self, id: ObjectId) -> Result<(Kind, u64), ScmError> {
            self.headers.borrow_mut().push(id);
            self.repo.header(id)
        }

        fn body(&self, id: ObjectId) -> Result<Vec<u8>, ScmError> {
            self.bodies.borrow_mut().push(id);
            self.repo.body(id)
        }
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", dir.join("no-global-config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Caudra Test")
            .env("GIT_AUTHOR_EMAIL", "test@caudra.invalid")
            .env("GIT_COMMITTER_NAME", "Caudra Test")
            .env("GIT_COMMITTER_EMAIL", "test@caudra.invalid")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// A repository on [`MAIN`] whose one commit holds [`FILE`], named every way a revision may
    /// name it.
    fn repository() -> (TempDir, RevisionReader) {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-q", "-b", MAIN]);
        fs::write(dir.join(FILE), CONTENT).unwrap();
        git(dir, &["add", FILE]);
        git(dir, &["commit", "-q", "-m", "initial"]);
        git(dir, &["tag", LIGHT_TAG]);
        git(dir, &["tag", "-a", "-m", "release", ANNOTATED]);
        git(dir, &["tag", "-a", "-m", "again", TAG_OF_TAG, ANNOTATED]);
        git(dir, &["update-ref", "refs/remotes/origin/main", MAIN]);
        git(dir, &["branch", TWICE]);
        git(dir, &["tag", TWICE]);
        let reader = Repo::discover(dir).unwrap().revision_reader().unwrap();
        (tmp, reader)
    }

    /// Writes a loose object `id` that holds only a header claiming `kind` and a size past the
    /// limit, so reading its body fails where its header alone would refuse it.
    fn forge(dir: &Path, id: &str, kind: &str) {
        let (folder, name) = id.split_at(2);
        let objects = dir.join(".git/objects").join(folder);
        fs::create_dir_all(&objects).unwrap();
        let mut object = deflate::Write::new(Vec::new(), Compression::BEST_SPEED);
        write!(object, "{kind} {}\0", MAX_FILE_BYTES * 1024).unwrap();
        object.flush().unwrap();
        fs::write(objects.join(name), object.into_inner()).unwrap();
    }

    #[test_case("HEAD~1" ; "ancestry_by_tilde")]
    #[test_case("HEAD^" ; "ancestry_by_caret")]
    #[test_case("v1^{tree}" ; "peeling")]
    #[test_case("main@{1}" ; "a_reflog_entry")]
    #[test_case("HEAD@{0}" ; "a_reflog_of_head")]
    #[test_case("@{-1}" ; "a_previous_checkout")]
    #[test_case("main..HEAD" ; "a_range")]
    #[test_case("main...HEAD" ; "a_symmetric_range")]
    #[test_case("HEAD^!" ; "a_commit_without_its_parents")]
    #[test_case(":/initial" ; "a_message_search")]
    #[test_case("HEAD:tracked.txt" ; "a_path_in_a_commit")]
    #[test_case("@" ; "an_at_sign")]
    fn revision_syntax_names_nothing_and_reads_no_object(revision: &str) {
        let (_tmp, reader) = repository();
        let counting = Counting::new(&reader.repo);

        let read = reader.read(&counting, revision, FILE);

        assert!(matches!(read, Err(ScmError::UnknownCommit(_))), "{read:?}");
        assert!(counting.headers.borrow().is_empty());
        assert!(counting.bodies.borrow().is_empty());
    }

    #[test_case(|_| HEAD.to_owned() ; "head")]
    #[test_case(|_| MAIN.to_owned() ; "a_branch")]
    #[test_case(|_| format!("refs/heads/{MAIN}") ; "a_branch_by_full_name")]
    #[test_case(|_| LIGHT_TAG.to_owned() ; "a_tag")]
    #[test_case(|_| format!("refs/tags/{LIGHT_TAG}") ; "a_tag_by_full_name")]
    #[test_case(|_| ANNOTATED.to_owned() ; "an_annotated_tag")]
    #[test_case(|_| TAG_OF_TAG.to_owned() ; "a_tag_of_an_annotated_tag")]
    #[test_case(|_| ORIGIN_MAIN.to_owned() ; "a_remote_tracking_branch")]
    #[test_case(|id| id.to_owned() ; "a_commit_id")]
    #[test_case(|id| id[..SHORT_ID].to_owned() ; "a_commit_id_prefix")]
    fn an_exact_name_reads_the_commit_it_names(name: fn(&str) -> String) {
        let (tmp, reader) = repository();
        let id = git(tmp.path(), &["rev-parse", HEAD]);

        assert_eq!(
            reader.bytes(&name(&id), FILE).unwrap(),
            Some(CONTENT.to_vec())
        );
    }

    #[test]
    fn a_short_name_two_kinds_of_reference_share_is_refused() {
        let (_tmp, reader) = repository();

        let read = reader.bytes(TWICE, FILE);

        assert!(
            matches!(read, Err(ScmError::InvalidRevision(_))),
            "{read:?}"
        );
    }

    /// A full name reads only the reference it names, not one git would find by putting a
    /// folder such as `refs/tags/` before it.
    #[test]
    fn a_full_name_reads_only_that_reference() {
        const GONE: &str = "refs/heads/gone";
        let (tmp, reader) = repository();
        git(
            tmp.path(),
            &["update-ref", &format!("refs/tags/{GONE}"), MAIN],
        );

        let read = reader.bytes(GONE, FILE);

        assert!(matches!(read, Err(ScmError::UnknownCommit(_))), "{read:?}");
    }

    #[test]
    fn a_tree_over_the_limit_is_refused_by_its_header_unread() {
        let (tmp, reader) = repository();
        forge(tmp.path(), FORGED_TREE, "tree");
        let commit = format!(
            "tree {FORGED_TREE}\nauthor A <a@caudra.invalid> 0 +0000\ncommitter A <a@caudra.invalid> 0 +0000\n\nforged\n"
        );
        let commit = reader
            .repo
            .objects
            .write_buf(Kind::Commit, commit.as_bytes())
            .unwrap();
        let counting = Counting::new(&reader.repo);

        let read = reader.read(&counting, &commit.to_string(), FILE);

        assert!(matches!(read, Err(ScmError::TooLarge)), "{read:?}");
        assert_eq!(*counting.bodies.borrow(), [commit]);
    }

    #[test]
    fn a_commit_over_the_limit_is_refused_by_its_header_unread() {
        let (tmp, reader) = repository();
        forge(tmp.path(), FORGED_COMMIT, "commit");
        let counting = Counting::new(&reader.repo);

        let read = reader.read(&counting, FORGED_COMMIT, FILE);

        assert!(matches!(read, Err(ScmError::TooLarge)), "{read:?}");
        assert!(counting.bodies.borrow().is_empty());
    }

    #[test_case(GRAPH, MAX_GRAPH_BYTES => true ; "a_graph_at_its_limit")]
    #[test_case(GRAPH, MAX_GRAPH_BYTES + 1 => false ; "a_graph_past_its_limit")]
    #[test_case(FILE, MAX_FILE_BYTES => true ; "a_file_at_its_limit")]
    #[test_case(FILE, MAX_FILE_BYTES + 1 => false ; "a_file_past_its_limit")]
    fn a_file_reads_up_to_the_limit_of_its_kind(relative: &str, size: u64) -> bool {
        let (tmp, reader) = repository();
        fs::write(tmp.path().join(relative), vec![b'a'; size as usize]).unwrap();
        git(tmp.path(), &["add", relative]);
        git(tmp.path(), &["commit", "-q", "-m", "large"]);

        match reader.bytes(HEAD, relative) {
            Ok(bytes) => bytes.map(|bytes| bytes.len() as u64) == Some(size),
            Err(ScmError::TooLarge) => false,
            Err(error) => panic!("{error:?}"),
        }
    }

    /// A small file whose blob rebuilds from a delta over a base past the git object limit, or
    /// through a chain past the delta limit. Its header passes the file limit, and the read is
    /// refused before it allocates the base or follows the chain.
    #[test_case(
        MAX_OBJECT_ALLOCATION_BYTES as u64 + 1,
        1,
        |error| matches!(error, ScmError::ObjectTooLarge) ;
        "a_delta_of_a_huge_base"
    )]
    #[test_case(
        1,
        MAX_DELTA_CHAIN as usize + 1,
        |error| matches!(error, ScmError::DeltaChainTooLong) ;
        "a_chain_too_long"
    )]
    fn a_small_file_too_costly_to_rebuild_is_refused(
        base: u64,
        links: usize,
        refused: fn(&ScmError) -> bool,
    ) {
        const TIP: &[u8] = b"tip";
        let (tmp, reader) = repository();
        let chain = vec![Link::Insert(TIP); links];
        let blob = write_pack(&tmp.path().join(".git/objects"), base, &chain);
        let mut tree = format!("100644 {FILE}\0").into_bytes();
        tree.extend(blob.as_bytes());
        let tree = reader.repo.objects.write_buf(Kind::Tree, &tree).unwrap();
        let commit = format!(
            "tree {tree}\nauthor A <a@caudra.invalid> 0 +0000\ncommitter A <a@caudra.invalid> 0 +0000\n\ndelta\n"
        );
        let commit = reader
            .repo
            .objects
            .write_buf(Kind::Commit, commit.as_bytes())
            .unwrap();
        git(tmp.path(), &["update-ref", HEAD, &commit.to_string()]);
        let repo = Repo::discover(tmp.path()).unwrap();

        let at_revision = repo.revision_reader().unwrap().bytes(HEAD, FILE);
        let at_head = repo.head_bytes(FILE);

        assert!(at_revision.as_ref().is_err_and(refused), "{at_revision:?}");
        assert!(at_head.as_ref().is_err_and(refused), "{at_head:?}");
    }
}
