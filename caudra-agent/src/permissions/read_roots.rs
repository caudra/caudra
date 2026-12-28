//! The directories a session reads as freely as its own project: the project,
//! the other checkouts of its repository, the scratch root, and the project's
//! plans and notes.

use std::path::{Path, PathBuf};

use caudra_storage::StateDir;
use caudra_storage::checkout;
use caudra_storage::paths::{canonicalize_clean, incremental_canonicalize};
use caudra_storage::projects::project_document_dirs;

use super::{
    PermissionResourceAccess, PermissionResourceKind, entered_process,
    filesystem_permission_resource, physical_boundary_check,
};

/// Every root is held canonical, so a path is judged by where it resolves
/// rather than by how it was spelled.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadRoots {
    project: PathBuf,
    checkouts: Vec<PathBuf>,
    scratch: Option<PathBuf>,
    documents: Vec<PathBuf>,
}

impl ReadRoots {
    /// Reads the filesystem: git's records of the repository's checkouts, and
    /// where the scratch root and the project's documents are.
    pub fn discover(cwd: &Path, state_dir: Option<&StateDir>) -> Self {
        let project = canonicalize_clean(cwd);
        let checkouts = checkout::discover(&project)
            .map(|found| {
                checkout::members(&found.repository)
                    .into_iter()
                    .filter(|member| !member.prunable)
                    .map(|member| canonicalize_clean(&member.root))
                    .chain([canonicalize_clean(&found.root)])
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut checkouts: Vec<PathBuf> = checkouts
            .into_iter()
            .filter(|root| *root != project)
            .collect();
        checkouts.sort();
        checkouts.dedup();
        Self {
            scratch: crate::scratch::permission_root().map(PathBuf::from),
            documents: state_dir
                .into_iter()
                .flat_map(|state_dir| project_document_dirs(state_dir, cwd))
                .filter_map(|dir| incremental_canonicalize(&dir))
                .collect(),
            checkouts,
            project,
        }
    }

    /// The project and nothing beside it.
    pub fn project(project: impl Into<PathBuf>) -> Self {
        Self {
            project: project.into(),
            ..Self::default()
        }
    }

    pub fn with_checkouts(mut self, checkouts: Vec<PathBuf>) -> Self {
        self.checkouts = checkouts;
        self
    }

    pub fn with_documents(mut self, documents: Vec<PathBuf>) -> Self {
        self.documents = documents;
        self
    }

    pub fn project_root(&self) -> &Path {
        &self.project
    }

    /// The repository's other checkouts and the project's documents: the
    /// roots only reads are allowed in, where the project and the scratch
    /// root take writes too.
    pub fn read_only_roots(&self) -> impl Iterator<Item = &Path> {
        self.checkouts
            .iter()
            .chain(&self.documents)
            .map(PathBuf::as_path)
    }

    fn all(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.project.as_path())
            .chain(self.scratch.as_deref())
            .chain(self.read_only_roots())
    }

    /// Whether reading `path` needs no approval: it resolves, links followed,
    /// inside a root, and no part of it is protected there.
    pub fn admits(&self, path: &Path) -> bool {
        holds(self.all(), path)
    }

    /// Whether git may run in `directory` without approval. Only the
    /// repository's own checkouts qualify: a repository anywhere else brings
    /// a config of its own, which can name programs for git to run.
    pub fn admits_git(&self, directory: &Path) -> bool {
        let checkouts = self.checkouts.iter().map(PathBuf::as_path);
        holds(
            std::iter::once(self.project.as_path()).chain(checkouts),
            directory,
        )
    }
}

/// Whether `path` resolves inside one of `roots`, for a command as for Caudra.
/// Behind a process each of them finds something else.
fn holds<'a>(mut roots: impl Iterator<Item = &'a Path>, path: &Path) -> bool {
    // `inside` judges a name that is not UTF-8 as another, also behind a link.
    entered_process(path).is_none()
        && incremental_canonicalize(path)
            .is_some_and(|path| path.to_str().is_some() && roots.any(|root| inside(root, &path)))
}

fn inside(root: &Path, path: &Path) -> bool {
    physical_boundary_check(root, path) == Some(true)
        && !filesystem_permission_resource(
            PermissionResourceKind::File,
            path,
            PermissionResourceAccess::Read,
            root,
        )
        .requires_prompt
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use std::ffi::OsStr;
    use std::fs;
    #[cfg(target_os = "linux")]
    use std::os::unix::ffi::OsStrExt;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::process::Command;

    use caudra_config::{PermissionsConfig, ToolKey};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::permissions::tests::{allows_without_prompt, legacy_request, mgr_with};

    const NOTE: &str = "notes.md";
    const GIT: &str = "git";
    const COMMIT: &str = "init";
    const WORKTREE: &str = "linked";
    const READ_TOOL: &str = "read";
    const WRITE_TOOL: &str = "write";

    struct Tree {
        _temp: TempDir,
        roots: ReadRoots,
        project: PathBuf,
        worktree: PathBuf,
        documents: PathBuf,
        outside: PathBuf,
    }

    fn tree() -> Tree {
        let temp = TempDir::new().unwrap();
        let [project, worktree, documents, outside] = ["project", "worktree", "plans", "outside"]
            .map(|name| {
                let dir = temp.path().join(name);
                fs::create_dir(&dir).unwrap();
                fs::write(dir.join(NOTE), NOTE).unwrap();
                canonicalize_clean(&dir)
            });
        #[cfg(unix)]
        symlink(&outside, worktree.join("escape")).unwrap();
        Tree {
            roots: ReadRoots::project(&project)
                .with_checkouts(vec![worktree.clone()])
                .with_documents(vec![documents.clone()]),
            _temp: temp,
            project,
            worktree,
            documents,
            outside,
        }
    }

    #[test_case(|tree: &Tree| tree.project.join(NOTE) => true ; "the_project")]
    #[test_case(|tree: &Tree| tree.worktree.join(NOTE) => true ; "another_checkout")]
    #[test_case(|tree: &Tree| tree.documents.join(NOTE) => true ; "the_projects_documents")]
    #[test_case(|tree: &Tree| tree.outside.join(NOTE) => false ; "anywhere_else")]
    #[test_case(|tree: &Tree| tree.worktree.join(".env") => false ; "a_protected_file_in_a_checkout")]
    #[cfg_attr(unix, test_case(|tree: &Tree| tree.worktree.join("escape").join(NOTE) => false ; "a_link_out_of_a_checkout"))]
    fn a_read_is_admitted_inside_a_root(path: fn(&Tree) -> PathBuf) -> bool {
        let tree = tree();
        tree.roots.admits(&path(&tree))
    }

    /// A command finds the folder it runs in there, not Caudra's.
    #[cfg(target_os = "linux")]
    #[test]
    fn nothing_behind_a_process_is_admitted() {
        let own = Path::new("/proc/self/cwd");
        let roots = ReadRoots::project(own.canonicalize().unwrap());
        assert!(!roots.admits(own));
        assert!(!roots.admits_git(own));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_link_in_a_folder_whose_name_is_not_utf8_is_followed() {
        let tree = tree();
        let link = tree.project.join(OsStr::from_bytes(b"odd\xff/link"));
        fs::create_dir(link.parent().unwrap()).unwrap();
        symlink(tree.project.join(".env"), &link).unwrap();
        assert!(!tree.roots.admits(&link));
    }

    /// Its text is the name of the folder beside it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_link_into_a_folder_whose_name_is_not_utf8_is_not_admitted() {
        let tree = tree();
        let odd = tree.project.join(OsStr::from_bytes(b"odd\xff"));
        let beside = PathBuf::from(odd.to_string_lossy().into_owned());
        for folder in [&odd, &beside] {
            fs::create_dir(folder).unwrap();
        }
        fs::write(odd.join(".env"), "").unwrap();
        symlink(tree.project.join(NOTE), beside.join(".env")).unwrap();
        let link = tree.project.join("link");
        symlink(odd.join(".env"), &link).unwrap();
        assert!(!tree.roots.admits(&link));
    }

    struct Repository {
        _main: TempDir,
        _linked: TempDir,
        main: PathBuf,
        worktree: PathBuf,
    }

    fn repository() -> Repository {
        let main = TempDir::new().unwrap();
        let linked = TempDir::new().unwrap();
        let git = |args: &[&str]| {
            let output = Command::new(GIT)
                .arg("-C")
                .arg(main.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.test",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            COMMIT,
        ]);
        let worktree = linked.path().join(WORKTREE);
        git(&[
            "worktree",
            "add",
            "-q",
            "--detach",
            worktree.to_str().unwrap(),
        ]);
        Repository {
            main: canonicalize_clean(main.path()),
            worktree: canonicalize_clean(&worktree),
            _main: main,
            _linked: linked,
        }
    }

    #[test]
    fn each_checkout_reads_the_others() {
        let repository = repository();
        for (from, other) in [
            (&repository.main, &repository.worktree),
            (&repository.worktree, &repository.main),
        ] {
            let roots = ReadRoots::discover(from, None);
            assert_eq!(
                roots.read_only_roots().collect::<Vec<_>>(),
                [other.as_path()]
            );
            assert!(roots.admits(&other.join(NOTE)));
            assert!(roots.admits_git(other));
        }
    }

    /// The file tools take the same roots through the built-in rules: a read
    /// in another checkout needs no approval, and a write there still asks.
    #[test_case(READ_TOOL => true ; "a_read")]
    #[test_case(WRITE_TOOL => false ; "a_write")]
    fn another_checkout_is_readable_without_a_prompt(tool: &str) -> bool {
        let repository = repository();
        let manager = mgr_with(PermissionsConfig::default(), repository.main.clone());
        let target = repository.worktree.join(NOTE);
        allows_without_prompt(
            &manager,
            &legacy_request(
                &manager,
                ToolKey::native(tool),
                &[&target.to_string_lossy()],
            ),
        )
    }

    #[test_case(|tree: &Tree| tree.project.clone() => true ; "the_project")]
    #[test_case(|tree: &Tree| tree.worktree.clone() => true ; "another_checkout")]
    #[test_case(|tree: &Tree| tree.documents.clone() => false ; "the_projects_documents")]
    fn git_runs_only_in_the_repositorys_checkouts(directory: fn(&Tree) -> PathBuf) -> bool {
        let tree = tree();
        tree.roots.admits_git(&directory(&tree))
    }
}
