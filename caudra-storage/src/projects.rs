//! Where a project's own state lives.
//!
//! Every state directory here is a compatibility surface: the name is derived
//! from a hash of the project root, so any drift silently orphans notes and
//! plans a user already wrote. The scratch names are not. They point at a temp
//! root nothing outlives, which is what lets them be spelled for a reader
//! rather than for permanence.
//!
//! A verified linked worktree keeps its state with its main checkout, so every
//! checkout of a repository shares one set of notes and plans. Scratch stays
//! per checkout, so agents working side by side never share temp files.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use caudra_workspace::ProjectKey;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::checkout::{self, Checkout, RepositoryKey};
use crate::local_documents::MEMORIES_DIR;
use crate::paths::ensure_private_dir;
use crate::plans::PLANS_DIR;
use crate::sessions::SessionDatabase;
use crate::words::derived_phrase;
use crate::workspace_binding::{local_project_key, opaque_hash};
use crate::{StateClass, StateDir, StorageError, atomic_write, sync_parent_dir};

pub(crate) const GIT_MARKER: &str = ".git";
pub const PROJECTS_DIR: &str = "projects";
const GRAPHS_DIR: &str = "graphs";
const HIDDEN_PREFIX: char = '.';

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
const PROJECT_SCRATCH_DOMAIN: &str = "project-scratch-directory.v1";
const KEYED_DIRECTORY_DOMAIN: &str = "local-project-directory";
const KEYED_DIRECTORY_PREFIX: &str = "key-";
/// Left in a worktree's own state directory once it is imported, naming where
/// to. Importing twice would bring back notes deleted in between.
const ADOPTED_MARKER: &str = "adopted-into";
const IMPORTED_FROM: &str = ".from-";
/// How many `<name>.from-<branch>-<n>` spellings an import tries before it
/// leaves a file only where it was.
const MAX_IMPORT_RENAMES: usize = 10;

/// FNV-1a over the raw bytes, lowercase hex. The Lua original split the state
/// into 32-bit halves because `bit32` has no 64-bit ops; the arithmetic was
/// plain FNV-1a and this is the same function.
fn fnv1a_64(data: &str) -> String {
    let hash = data.bytes().fold(FNV_OFFSET_BASIS, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME)
    });
    format!("{hash:016x}")
}

fn root_basename(root: &Path) -> &str {
    root.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("root")
}

/// The name of the checkout `cwd` works in, as its directory spells it.
pub fn project_label(cwd: &Path) -> String {
    root_basename(&project_root(cwd)).to_owned()
}

/// Readable prefix plus a hash: two checkouts of the same repo need different
/// directories, and the user still wants to recognize theirs on disk.
///
/// This names the project's *state*, which holds memories and plans, so the
/// hash is pinned by [`fnv1a_64`] and cannot be restyled. Scratch parted ways
/// with it and is named by [`project_scratch_name`].
pub fn project_id(root: &Path) -> String {
    named_id(root_basename(root), root)
}

fn named_id(name: &str, root: &Path) -> String {
    format!("{name}-{}", fnv1a_64(&root.to_string_lossy()))
}

/// Names the store of change records kept for the directory `cwd` resolves
/// to: the SHA-256 of its canonical path, in lowercase hex. The store is found
/// by this name alone, so the digest is as pinned as [`fnv1a_64`].
pub fn workspace_key(cwd: &Path) -> io::Result<String> {
    let root = fs::canonicalize(cwd)?;
    if !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            root.display().to_string(),
        ));
    }
    let mut hasher = Sha256::new();
    #[cfg(unix)]
    hasher.update(root.as_os_str().as_bytes());
    #[cfg(windows)]
    for unit in root.as_os_str().encode_wide() {
        hasher.update(unit.to_le_bytes());
    }
    #[cfg(not(any(unix, windows)))]
    hasher.update(root.to_string_lossy().as_bytes());
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// The same readable prefix, then a phrase in place of the hash.
///
/// Scratch is the one project directory a model is told about and asked to
/// approve, so its name is paid for in tokens every time it comes up, and
/// sixteen hex characters buy nothing a reader can hold on to. Derived rather
/// than drawn at random: a project must land on one directory on every run, or
/// each launch strands the last one in the temp root.
pub fn project_scratch_name(root: &Path) -> String {
    format!(
        "{}-{}",
        root_basename(root),
        derived_phrase(PROJECT_SCRATCH_DOMAIN, root.to_string_lossy().as_bytes())
    )
}

/// The project root is the enclosing repository, so state follows the checkout
/// rather than whichever subdirectory the session started in.
pub fn project_root(cwd: &Path) -> PathBuf {
    let mut dir = cwd;
    loop {
        if dir.join(GIT_MARKER).exists() {
            return dir.to_path_buf();
        }
        match dir.parent() {
            Some(parent) => dir = parent,
            None => return cwd.to_path_buf(),
        }
    }
}

/// The root `cwd`'s project state is keyed on: a verified linked worktree
/// shares its main checkout's, and anything else keeps its [`project_root`].
pub fn state_root(cwd: &Path) -> PathBuf {
    linked_checkout(cwd).map_or_else(|| project_root(cwd), |checkout| checkout.main_root)
}

/// The state-directory-relative home for everything scoped to `cwd`'s project.
pub fn project_subdir(cwd: &Path) -> PathBuf {
    Path::new(PROJECTS_DIR).join(local_project_id(cwd))
}

/// The directories holding `cwd`'s plans and notes, where the plan file and
/// the memory tool write them.
pub fn project_document_dirs(state_dir: &StateDir, cwd: &Path) -> [PathBuf; 2] {
    let project = state_dir.persistent_path().join(project_subdir(cwd));
    [project.join(PLANS_DIR), project.join(MEMORIES_DIR)]
}

/// The directory holding `cwd`'s private graph files, created when missing. It sits beside the
/// project's plans and notes, outside the project, so its graphs never reach the repository.
pub fn project_graphs_dir(state_dir: &StateDir, cwd: &Path) -> Result<PathBuf, StorageError> {
    state_dir
        .for_class(StateClass::Persistent)
        .ensure_subdir(project_subdir(cwd).join(GRAPHS_DIR))
}

/// Whether notes or private graphs are kept for `cwd`'s project. Its plans do
/// not count.
pub fn keeps_documents(state_dir: &StateDir, cwd: &Path) -> bool {
    let project = state_dir.persistent_path().join(project_subdir(cwd));
    [MEMORIES_DIR, GRAPHS_DIR]
        .iter()
        .any(|kind| holds_files(&project.join(kind)))
}

/// Whether a file that is not hidden is somewhere in `directory`.
fn holds_files(directory: &Path) -> bool {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            !entry
                .file_name()
                .to_string_lossy()
                .starts_with(HIDDEN_PREFIX)
        })
        .any(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => holds_files(&entry.path()),
            _ => true,
        })
}

/// This machine's path-keyed id for `cwd`'s checkout, which names its state
/// directory: a verified linked worktree shares its main checkout's.
pub fn local_project_id(cwd: &Path) -> String {
    linked_checkout(cwd).map_or_else(
        || project_id(&project_root(cwd)),
        |checkout| repository_project_id(checkout.repository.as_path()),
    )
}

fn linked_checkout(cwd: &Path) -> Option<Checkout> {
    checkout::discover(cwd).filter(Checkout::is_linked)
}

/// The id of the main checkout of the repository whose canonical git common
/// directory is `common`. A bare repository is named for the repository plus
/// `.git`, which names nothing a reader looks for, so its id drops the suffix.
pub fn repository_project_id(common: &Path) -> String {
    let main_root = RepositoryKey::recorded(common.to_path_buf()).main_root();
    let name = root_basename(&main_root);
    let name = match name.strip_suffix(GIT_MARKER) {
        Some(repository) if main_root == common => repository,
        _ => name,
    };
    named_id(name, &main_root)
}

/// A project's own corner of the scratch root, keyed on its checkout rather
/// than on the root its state is shared under, so two checkouts writing the
/// same filename do not collide, linked worktrees of one repository included.
///
/// The scratch root holds nothing but these, so they sit directly inside it
/// rather than under a `projects` level. Keying on the repository rather than
/// `cwd` means a session started in a subdirectory shares the repository's
/// scratch, which is the same reason [`project_root`] exists.
pub fn project_scratch_dir(cwd: &Path) -> Result<PathBuf, std::io::Error> {
    crate::paths::scratch_root()?;
    ensure_private_dir(&project_scratch_path(cwd)?)
}

/// Where [`project_scratch_dir`] keeps `cwd`'s scratch, resolved without
/// creating anything, for a reader that only lists what is already there.
pub fn project_scratch_path(cwd: &Path) -> Result<PathBuf, std::io::Error> {
    Ok(crate::paths::scratch_root_path()?.join(project_scratch_name(&project_root(cwd))))
}

fn keyed_project_subdir(project_key: &ProjectKey) -> PathBuf {
    Path::new(PROJECTS_DIR).join(format!(
        "{KEYED_DIRECTORY_PREFIX}{}",
        opaque_hash(KEYED_DIRECTORY_DOMAIN, project_key.as_str().as_bytes())
    ))
}

/// What a linked worktree's one-time import brought into its repository's
/// shared state.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AdoptReport {
    pub copied: usize,
    /// Copied as `<name>.from-<branch>` beside a different file of their name.
    pub renamed: usize,
    /// Already there with the same content.
    pub identical: usize,
}

/// Copies the notes and plans a verified linked worktree kept on its own,
/// before it shared its main checkout's state, into that shared directory.
///
/// Nothing is overwritten or removed, so plan paths old sessions recorded stay
/// valid: a name already taken by different content is kept beside it as
/// `<name>.from-<branch>`. A marker left in each imported directory makes this
/// happen once. What belongs to another space than the repository stays where it
/// is: an agent can write the files that link a folder to its own repository.
pub fn adopt_checkout_state(state_dir: &StateDir, cwd: &Path) -> Result<AdoptReport, StorageError> {
    let Some(checkout) = linked_checkout(cwd) else {
        return Ok(AdoptReport::default());
    };
    let shared_id = repository_project_id(checkout.repository.as_path());
    let shared = Path::new(PROJECTS_DIR).join(&shared_id);
    let own_root = project_root(cwd);
    let own_id = project_id(&own_root);
    let mut import = Import {
        persistent: state_dir.persistent_path(),
        label: import_label(
            checkout
                .branch
                .as_deref()
                .or(checkout.linked.as_deref())
                .unwrap_or_default(),
        ),
        report: AdoptReport::default(),
    };
    let mut imported = Vec::new();
    for own in [
        Path::new(PROJECTS_DIR).join(&own_id),
        keyed_project_subdir(&local_project_key(&own_root.to_string_lossy())),
    ] {
        let source = import.persistent.join(&own);
        if own == shared
            || !source.is_dir()
            || source.join(ADOPTED_MARKER).exists()
            || !have_one_keeper(state_dir, &own_id, &shared_id)?
        {
            continue;
        }
        for kind in [MEMORIES_DIR, PLANS_DIR] {
            import.tree(&source.join(kind), &shared.join(kind))?;
        }
        atomic_write(
            &source.join(ADOPTED_MARKER),
            shared.to_string_lossy().as_bytes(),
        )?;
        imported.push(source);
    }
    if !imported.is_empty() {
        tracing::info!(
            cwd = %cwd.display(),
            shared = %import.persistent.join(&shared).display(),
            sources = ?imported,
            copied = import.report.copied,
            renamed = import.report.renamed,
            identical = import.report.identical,
            "imported a linked worktree's own notes and plans into its repository's shared state"
        );
    }
    Ok(import.report)
}

/// Whether what is kept for the folders `one` and `other` belongs to one space.
fn have_one_keeper(state_dir: &StateDir, one: &str, other: &str) -> Result<bool, StorageError> {
    let database = SessionDatabase::open_state(&state_dir.for_class(StateClass::Persistent))?;
    let registry = database.project_registry();
    let keeper = |id| registry.keeper(id).map_err(io::Error::other);
    Ok(keeper(one)? == keeper(other)?)
}

struct Import<'a> {
    persistent: &'a Path,
    /// Names where a renamed copy came from: `<name>.from-<label>`.
    label: String,
    report: AdoptReport,
}

impl Import<'_> {
    /// Every regular file under `source` to the same place under `target`,
    /// which is relative to the persistent root. Links are skipped, not
    /// followed.
    fn tree(&mut self, source: &Path, target: &Path) -> Result<(), StorageError> {
        if !fs::symlink_metadata(source).is_ok_and(|metadata| metadata.is_dir()) {
            return Ok(());
        }
        let mut pending = vec![PathBuf::new()];
        while let Some(relative) = pending.pop() {
            for entry in fs::read_dir(source.join(&relative))? {
                let entry = entry?;
                let file_type = entry.file_type()?;
                if file_type.is_dir() {
                    pending.push(relative.join(entry.file_name()));
                } else if file_type.is_file() {
                    self.file(&entry.path(), &target.join(&relative), &entry.file_name())?;
                }
            }
        }
        Ok(())
    }

    /// Takes `name` without clobbering it, and when it holds something else
    /// moves on to the next `.from-<label>` spelling.
    fn file(&mut self, source: &Path, target: &Path, name: &OsStr) -> Result<(), StorageError> {
        let content = fs::read(source)?;
        let directory = ensure_private_tree(self.persistent, target)?;
        for attempt in 0..=MAX_IMPORT_RENAMES {
            let path = directory.join(import_name(name, &self.label, attempt));
            match write_new(&directory, &path, &content) {
                Ok(()) if attempt == 0 => {
                    self.report.copied += 1;
                    return Ok(());
                }
                Ok(()) => {
                    self.report.renamed += 1;
                    return Ok(());
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    if fs::read(&path).is_ok_and(|existing| existing == content) {
                        self.report.identical += 1;
                        return Ok(());
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        tracing::warn!(
            source = %source.display(),
            directory = %directory.display(),
            attempts = MAX_IMPORT_RENAMES,
            "every import name is taken; the file stays only where it was"
        );
        Ok(())
    }
}

/// A branch such as `feature/login` spelled for a file name: `feature-login`.
fn import_label(branch: &str) -> String {
    branch
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '-'
            }
        })
        .collect()
}

/// `name` itself first, then `<stem>.from-<label>.<ext>`, then numbered.
fn import_name(name: &OsStr, label: &str, attempt: usize) -> OsString {
    if attempt == 0 {
        return name.to_os_string();
    }
    let path = Path::new(name);
    let mut renamed = path.file_stem().unwrap_or(name).to_os_string();
    renamed.push(IMPORTED_FROM);
    renamed.push(label);
    if attempt > 1 {
        renamed.push(format!("-{attempt}"));
    }
    if let Some(extension) = path.extension() {
        renamed.push(".");
        renamed.push(extension);
    }
    renamed
}

/// Owner-only, one directory at a time, refusing any that is a link.
fn ensure_private_tree(base: &Path, relative: &Path) -> io::Result<PathBuf> {
    relative
        .components()
        .try_fold(base.to_path_buf(), |directory, component| {
            ensure_private_dir(&directory.join(component))
        })
}

/// Publishes `content` at `path` atomically, failing with `AlreadyExists`
/// rather than replacing what is there.
fn write_new(directory: &Path, path: &Path, content: &[u8]) -> io::Result<()> {
    let mut staged = NamedTempFile::new_in(directory)?;
    staged.write_all(content)?;
    staged.as_file().sync_data()?;
    staged.persist_noclobber(path)?;
    sync_parent_dir(path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkout::fixture::{
        ADMIN, BRANCH, Links, MAIN_BRANCH, canonical_tempdir, git_dir, linked_pair,
        linked_worktree, main_checkout,
    };
    use crate::memory_collections::GLOBAL_DIR;
    use crate::project_registry::{
        Binding, BindingState, DecidedBy, Decision, LOCAL_NODE, ProjectKind,
    };
    use crate::spaces::limits::Limits;
    use crate::spaces::{ALL_SPACES, GENERAL, NewSpace};
    use test_case::test_case;

    const BARE_REPOSITORY: &str = "app.git";
    const BARE_NAME: &str = "app";
    const NEW_NOTE: &str = "new.md";
    const NESTED_NOTE: &str = "nested/deep.md";
    const SAME_NOTE: &str = "same.md";
    const CLASHING_NOTE: &str = "clash.md";
    const RENAMED_NOTE: &str = "clash.from-feature-login.md";
    const PLAN: &str = "quiet-river.md";
    const NEW_CONTENT: &str = "only in the worktree";
    const SAME_CONTENT: &str = "written in both";
    const OWN_CONTENT: &str = "the worktree's version";
    const SHARED_CONTENT: &str = "the main checkout's version";
    const ACTOR: &str = "test";

    /// Pinned, not computed: this is the on-disk directory name for an existing
    /// user's state. If it changes, their memories and plans disappear.
    #[test_case("", "cbf29ce484222325" ; "empty is the offset basis")]
    #[test_case("a", "af63dc4c8601ec8c" ; "single byte")]
    #[test_case("foobar", "85944171f73967e8" ; "known fnv vector")]
    fn fnv1a_matches_the_reference_vectors(input: &str, expected: &str) {
        assert_eq!(fnv1a_64(input), expected);
    }

    #[test]
    fn a_project_id_is_the_directory_name_and_a_hash() {
        let id = project_id(Path::new("/home/user/app"));
        assert!(id.starts_with("app-"), "{id}");
        assert_eq!(id.len(), "app-".len() + 16);
    }

    /// Two checkouts of one repo must not share a state directory.
    #[test]
    fn same_named_directories_in_different_places_differ() {
        assert_ne!(
            project_id(Path::new("/a/app")),
            project_id(Path::new("/b/app"))
        );
    }

    #[test]
    fn a_rootless_path_still_produces_an_id() {
        assert!(project_id(Path::new("/")).starts_with("root-"));
    }

    /// Pinned, not computed: the name of an existing store of change records.
    #[cfg(unix)]
    #[test]
    fn a_workspace_key_is_the_digest_of_the_canonical_root() {
        const ROOT_DIGEST: &str =
            "8a5edab282632443219e051e4ade2d1d5bbc671c781051bf1437897cbdfea0f1";
        assert_eq!(workspace_key(Path::new("/")).unwrap(), ROOT_DIGEST);
    }

    #[test]
    fn workspace_keys_are_canonical_and_distinguish_roots() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let other = temp.path().join("other");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        assert_eq!(
            workspace_key(&root).unwrap(),
            workspace_key(&root.join(".")).unwrap()
        );
        assert_ne!(
            workspace_key(&root).unwrap(),
            workspace_key(&other).unwrap()
        );
    }

    #[test]
    fn a_file_has_no_workspace_key() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join(NEW_NOTE);
        std::fs::write(&file, NEW_CONTENT).unwrap();

        assert_eq!(
            workspace_key(&file).unwrap_err().kind(),
            io::ErrorKind::NotADirectory
        );
    }

    #[test]
    fn the_repository_root_wins_over_the_working_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let nested = root.join("crates/inner");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(root.join(GIT_MARKER)).unwrap();
        assert_eq!(project_root(&nested), root);
    }

    #[test]
    fn without_a_repository_the_working_directory_is_the_root() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(project_root(temp.path()), temp.path());
    }

    #[test]
    fn a_subdirectory_shares_the_repositorys_state_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let nested = root.join("crates/inner");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(root.join(GIT_MARKER)).unwrap();
        assert_eq!(project_subdir(&nested), project_subdir(&root));
    }

    #[test]
    fn document_dirs_hold_the_plan_file_under_the_persistent_root() {
        let temp = crate::plans::tests::tempdir();
        let persistent = temp.path().join("persistent");
        let state = StateDir::split(temp.path().join("volatile"), persistent.clone());
        let cwd = temp.path().join("workspace");

        let [plans, memories] = project_document_dirs(&state, &cwd);
        let plan = crate::plans::new_plan_path(&state, &cwd).unwrap();

        assert_eq!(plan.parent(), Some(plans.as_path()));
        assert_eq!(memories.parent(), plans.parent());
        assert!(memories.starts_with(&persistent));
    }

    #[test_case("memories/nested/note.md" => true; "a_note")]
    #[test_case("graphs/plan.cgraph" => true; "a_private_graph")]
    #[test_case("plans/quiet-river.md" => false; "a_plan")]
    #[test_case("memories/.hidden" => false; "a_hidden_file")]
    #[test_case("memories/nested/" => false; "an_empty_directory")]
    fn notes_and_graphs_are_kept_for_a_project(entry: &str) -> bool {
        let (_temp, base) = canonical_tempdir();
        let state_dir = StateDir::from_path(base.join("state"));
        let entry = own_state(&state_dir, &base).join(entry);
        fs::create_dir_all(entry.parent().unwrap()).unwrap();
        match entry.to_string_lossy().ends_with('/') {
            true => fs::create_dir_all(&entry).unwrap(),
            false => fs::write(&entry, NEW_CONTENT).unwrap(),
        }
        keeps_documents(&state_dir, &base)
    }

    #[test]
    fn a_subdirectory_shares_the_repositorys_scratch_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        let nested = root.join("crates/inner");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(root.join(GIT_MARKER)).unwrap();

        let scratch = project_scratch_dir(&nested).unwrap();

        assert_eq!(scratch, project_scratch_dir(&root).unwrap());
        assert_eq!(
            scratch.parent(),
            Some(crate::paths::scratch_root().unwrap().as_path())
        );
    }

    #[test]
    fn the_scratch_path_names_the_scratch_directory_without_making_it() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().join("unvisited");
        std::fs::create_dir_all(&cwd).unwrap();

        let path = project_scratch_path(&cwd).unwrap();

        assert!(!path.exists());
        assert_eq!(project_scratch_dir(&cwd).unwrap(), path);
        std::fs::remove_dir(&path).unwrap();
    }

    /// Scratch keeps the readable prefix and drops the hash, so it names the
    /// checkout without costing what sixteen hex characters cost to quote.
    #[test]
    fn a_scratch_name_is_the_directory_name_and_a_phrase() {
        let root = Path::new("/home/user/app");
        let name = project_scratch_name(root);

        assert!(name.starts_with("app-"), "{name}");
        assert_eq!(name.split('-').count(), 4, "{name}");
        assert_ne!(name, project_id(root));
    }

    /// Two checkouts named the same are the case the hash in `project_id`
    /// exists for, and the case a flat scratch directory got wrong.
    #[test]
    fn checkouts_sharing_a_name_get_different_scratch_directories() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("a/caudra");
        let second = temp.path().join("b/caudra");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();

        assert_ne!(
            project_scratch_dir(&first).unwrap(),
            project_scratch_dir(&second).unwrap()
        );
    }

    /// Global collections live under `global/` beside `projects/`, so no
    /// project's notes can ever share a collection's directory or scope.
    #[test]
    fn every_project_subdir_is_under_the_projects_directory() {
        let (_temp, base) = canonical_tempdir();
        let (main, worktree) = linked_pair(&base);
        let plain = base.join("plain");
        fs::create_dir_all(&plain).unwrap();

        let subdirs = [
            project_subdir(&plain),
            project_subdir(&main),
            project_subdir(&worktree),
            keyed_project_subdir(&ProjectKey::new("global/work").unwrap()),
        ];

        for subdir in subdirs {
            assert!(subdir.starts_with(PROJECTS_DIR), "{}", subdir.display());
            assert!(!subdir.starts_with(GLOBAL_DIR), "{}", subdir.display());
        }
    }

    fn own_state(state_dir: &StateDir, checkout: &Path) -> PathBuf {
        state_dir
            .persistent_path()
            .join(PROJECTS_DIR)
            .join(project_id(checkout))
    }

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    #[test]
    fn a_linked_worktree_shares_its_main_checkouts_state_directory() {
        let (_temp, base) = canonical_tempdir();
        let (main, worktree) = linked_pair(&base);
        let nested = worktree.join("src");
        fs::create_dir_all(&nested).unwrap();

        assert_eq!(state_root(&nested), main);
        assert_eq!(project_subdir(&nested), project_subdir(&main));
        assert_eq!(
            project_subdir(&main),
            Path::new(PROJECTS_DIR).join(project_id(&main))
        );
    }

    #[test]
    fn scratch_stays_with_each_checkout() {
        let (_temp, base) = canonical_tempdir();
        let (main, worktree) = linked_pair(&base);

        let scratch = [&main, &worktree].map(|cwd| project_scratch_dir(cwd).unwrap());

        assert_ne!(scratch[0], scratch[1]);
        for dir in scratch {
            fs::remove_dir(dir).unwrap();
        }
    }

    #[test]
    fn a_bare_repository_names_shared_state_without_its_git_suffix() {
        let (_temp, base) = canonical_tempdir();
        let common = base.join(BARE_REPOSITORY);
        git_dir(&common, MAIN_BRANCH);
        let worktree = base.join(ADMIN);
        linked_worktree(&common, ADMIN, &worktree, BRANCH, Links::Absolute);

        assert_eq!(
            project_subdir(&worktree),
            Path::new(PROJECTS_DIR).join(format!(
                "{BARE_NAME}-{}",
                fnv1a_64(&common.to_string_lossy())
            ))
        );
    }

    /// Only a bare repository drops the suffix: a checkout that happens to be
    /// named like one keeps the id its state already lives under.
    #[test]
    fn a_checkout_named_like_a_bare_repository_keeps_its_id() {
        let (_temp, base) = canonical_tempdir();
        let root = base.join(BARE_REPOSITORY);
        main_checkout(&root);

        assert!(project_id(&root).starts_with(BARE_REPOSITORY));
        assert_eq!(
            project_subdir(&root),
            Path::new(PROJECTS_DIR).join(project_id(&root))
        );
    }

    #[test]
    fn adoption_copies_keeps_both_on_a_clash_and_leaves_the_source() {
        let (_temp, base) = canonical_tempdir();
        let (main, worktree) = linked_pair(&base);
        let state_dir = StateDir::from_path(base.join("state"));
        let own = own_state(&state_dir, &worktree);
        let shared = state_dir.persistent_path().join(project_subdir(&main));
        let memories = Path::new(MEMORIES_DIR);
        let plan = Path::new(PLANS_DIR).join(PLAN);
        for (name, content) in [
            (memories.join(NEW_NOTE), NEW_CONTENT),
            (memories.join(NESTED_NOTE), NEW_CONTENT),
            (memories.join(SAME_NOTE), SAME_CONTENT),
            (memories.join(CLASHING_NOTE), OWN_CONTENT),
            (plan.clone(), NEW_CONTENT),
        ] {
            write(&own.join(name), content);
        }
        write(&shared.join(memories).join(SAME_NOTE), SAME_CONTENT);
        write(&shared.join(memories).join(CLASHING_NOTE), SHARED_CONTENT);

        let report = adopt_checkout_state(&state_dir, &worktree).unwrap();

        assert_eq!(
            report,
            AdoptReport {
                copied: 3,
                renamed: 1,
                identical: 1,
            }
        );
        for name in [memories.join(NEW_NOTE), memories.join(NESTED_NOTE), plan] {
            assert_eq!(read(&shared.join(name)), NEW_CONTENT);
        }
        assert_eq!(
            read(&shared.join(memories).join(CLASHING_NOTE)),
            SHARED_CONTENT
        );
        assert_eq!(read(&shared.join(memories).join(RENAMED_NOTE)), OWN_CONTENT);
        assert_eq!(read(&own.join(memories).join(CLASHING_NOTE)), OWN_CONTENT);
        assert_eq!(
            read(&own.join(ADOPTED_MARKER)),
            project_subdir(&main).to_string_lossy()
        );
    }

    #[test]
    fn adoption_happens_once_so_deleted_notes_stay_deleted() {
        let (_temp, base) = canonical_tempdir();
        let (main, worktree) = linked_pair(&base);
        let state_dir = StateDir::from_path(base.join("state"));
        let note = Path::new(MEMORIES_DIR).join(NEW_NOTE);
        write(&own_state(&state_dir, &worktree).join(&note), NEW_CONTENT);
        let shared = state_dir
            .persistent_path()
            .join(project_subdir(&main))
            .join(&note);

        assert_eq!(
            adopt_checkout_state(&state_dir, &worktree).unwrap().copied,
            1
        );
        fs::remove_file(&shared).unwrap();

        assert_eq!(
            adopt_checkout_state(&state_dir, &worktree).unwrap(),
            AdoptReport::default()
        );
        assert!(!shared.exists());
    }

    #[test]
    fn adoption_takes_nothing_into_another_space() {
        let (_temp, base) = canonical_tempdir();
        let (main, worktree) = linked_pair(&base);
        let state_dir = StateDir::from_path(base.join("state"));
        let note = Path::new(MEMORIES_DIR).join(NEW_NOTE);
        write(&own_state(&state_dir, &worktree).join(&note), NEW_CONTENT);
        let database = SessionDatabase::open_state(&state_dir).unwrap();
        let space = NewSpace {
            name: ADMIN.to_owned(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        };
        let space = database.spaces().create(space, ACTOR).unwrap().id;
        let registry = database.project_registry();
        let project = registry
            .create(ADMIN, ProjectKind::Git, LOCAL_NODE, false)
            .unwrap()
            .id;
        let binding = Binding {
            local_id: local_project_id(&main),
            decision: Decision {
                state: BindingState::Bound,
                project: Some(project),
                decided_by: Some(DecidedBy::Operator),
                candidates: Vec::new(),
            },
            fingerprint: String::new(),
            root: main.to_string_lossy().into_owned(),
            fingerprinted_ms: 0,
            bound_ms: None,
            last_seen_ms: 0,
        };
        registry.upsert_binding(&binding).unwrap();

        registry.place(project, space).unwrap();
        assert_eq!(
            adopt_checkout_state(&state_dir, &worktree).unwrap(),
            AdoptReport::default()
        );

        registry.place(project, GENERAL).unwrap();
        assert_eq!(
            adopt_checkout_state(&state_dir, &worktree).unwrap().copied,
            1
        );
    }

    #[test]
    fn adoption_leaves_a_main_checkout_alone() {
        let (_temp, base) = canonical_tempdir();
        let (main, _) = linked_pair(&base);
        let state_dir = StateDir::from_path(base.join("state"));
        let own = own_state(&state_dir, &main);
        write(&own.join(MEMORIES_DIR).join(NEW_NOTE), NEW_CONTENT);

        assert_eq!(
            adopt_checkout_state(&state_dir, &main).unwrap(),
            AdoptReport::default()
        );
        assert!(!own.join(ADOPTED_MARKER).exists());
    }
}
