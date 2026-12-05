//! The change request templates a branch holds: read from its committed tree,
//! never the working tree, and matched without regard to case.

use std::collections::HashMap;
use std::iter;

use gix::bstr::{BStr, ByteSlice};
use gix::{ObjectId, Repository};
use serde::{Deserialize, Serialize};

use super::{BRANCH_PREFIX, Repo, ScmError, read_error, resolve, valid_branch_name};

/// The most of a template's text kept.
pub const MAX_TEMPLATE_BYTES: usize = 8 * 1024;
/// How many entries of one directory are looked at, so a huge tree costs no
/// more than a bounded scan.
const MAX_DIRECTORY_ENTRIES: usize = 10_000;
const MAX_TEMPLATES: usize = 50;
/// A template that size is a mistake, never read.
const MAX_BLOB_BYTES: u64 = 1024 * 1024;
const TEMPLATE_EXTENSION: &str = ".md";
const PATH_SEPARATOR: char = '/';
const REMOTE_PREFIX: &str = "refs/remotes/";
const DEFAULT_REMOTE: &str = "origin";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Template {
    pub name: String,
    /// Where the tree holds it, as the tree spells it.
    pub path: String,
    /// At most [`MAX_TEMPLATE_BYTES`], cut on a character boundary.
    pub body: String,
}

/// Where a code host looks for change request templates.
pub struct TemplatePaths<'a> {
    /// The first of these that exists is a template.
    pub files: &'a [String],
    /// Every `.md` file in each of these is a template.
    pub directories: &'a [String],
    /// Listed first among a directory's templates.
    pub preferred: Option<&'a str>,
}

impl Repo {
    /// The templates `paths` finds on the branch `base`, local or else
    /// remote-tracking: the first file that exists, then each directory's
    /// templates, `preferred` first and the rest by name.
    pub(in crate::scm) fn change_request_templates(
        &self,
        base: &str,
        paths: &TemplatePaths<'_>,
    ) -> Result<Vec<Template>, ScmError> {
        let repo = self.open()?;
        let mut trees = Trees::new(&repo, base_tree(&repo, base)?);
        let mut templates = Vec::new();
        for path in paths.files {
            if let Some(template) = trees.file_at(path)? {
                templates.push(template);
                break;
            }
        }
        for directory in paths.directories {
            let Some((spelled, tree)) = trees.entry_at(directory)? else {
                continue;
            };
            let mut found = markdown_files(trees.entries(tree)?, &spelled);
            found.sort_by_cached_key(|(name, _, _)| {
                let preferred = paths
                    .preferred
                    .is_some_and(|preferred| name.eq_ignore_ascii_case(preferred));
                (!preferred, name.to_lowercase())
            });
            for (name, path, id) in found {
                if templates.len() == MAX_TEMPLATES {
                    return Ok(templates);
                }
                if let Some(body) = body_of(&repo, id)? {
                    templates.push(Template { name, path, body });
                }
            }
        }
        Ok(templates)
    }
}

/// The tree of the commit the branch `base` points at, here or on a remote.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn base_tree(repo: &Repository, base: &str) -> Result<ObjectId, ScmError> {
    if !valid_branch_name(base) {
        return Err(ScmError::UnknownRef(base.to_owned()));
    }
    let mut remotes: Vec<String> = repo
        .remote_names()
        .into_iter()
        .map(|name| name.to_string())
        .collect();
    remotes.sort_by_key(|remote| remote != DEFAULT_REMOTE);
    let commit = iter::once(format!("{BRANCH_PREFIX}{base}"))
        .chain(
            remotes
                .iter()
                .map(|remote| format!("{REMOTE_PREFIX}{remote}/{base}")),
        )
        .find_map(|name| resolve(repo, &name).ok())
        .ok_or_else(|| ScmError::UnknownRef(base.to_owned()))?;
    Ok(repo
        .find_commit(commit)
        .map_err(read_error)?
        .tree_id()
        .map_err(read_error)?
        .detach())
}

/// One entry of a tree, as far as a template lookup needs it.
struct Entry {
    name: String,
    blob: bool,
    id: ObjectId,
}

/// The trees of one lookup below `root`, each read once and only its first
/// [`MAX_DIRECTORY_ENTRIES`] entries, however many paths look into it.
struct Trees<'r> {
    repo: &'r Repository,
    root: ObjectId,
    read: HashMap<ObjectId, Vec<Entry>>,
}

impl<'r> Trees<'r> {
    fn new(repo: &'r Repository, root: ObjectId) -> Self {
        Self {
            repo,
            root,
            read: HashMap::new(),
        }
    }

    /// The entries of the tree `id`, none when it is no tree.
    #[expect(
        clippy::disallowed_methods,
        reason = "worker-side: only the git engine's job handler reaches it"
    )]
    fn entries(&mut self, id: ObjectId) -> Result<&[Entry], ScmError> {
        if !self.read.contains_key(&id) {
            let entries = match self.repo.find_tree(id) {
                Ok(tree) => tree
                    .iter()
                    .take(MAX_DIRECTORY_ENTRIES)
                    .map(|entry| {
                        entry.map(|entry| Entry {
                            name: lossy(entry.inner.filename),
                            blob: entry.inner.mode.is_blob(),
                            id: entry.inner.oid.to_owned(),
                        })
                    })
                    .collect::<Result<_, _>>()
                    .map_err(read_error)?,
                Err(_) => Vec::new(),
            };
            self.read.insert(id, entries);
        }
        Ok(&self.read[&id])
    }

    /// The template at `path`, matched without regard to case, when it is a
    /// file.
    fn file_at(&mut self, path: &str) -> Result<Option<Template>, ScmError> {
        let Some((spelled, id)) = self.entry_at(path)? else {
            return Ok(None);
        };
        if !is_blob(self.repo, id) {
            return Ok(None);
        }
        let Some(body) = body_of(self.repo, id)? else {
            return Ok(None);
        };
        let name = spelled
            .rsplit(PATH_SEPARATOR)
            .next()
            .unwrap_or(&spelled)
            .to_owned();
        Ok(Some(Template {
            name,
            path: spelled,
            body,
        }))
    }

    /// The object at `path` below the root, each component matched without
    /// regard to case and an exact match preferred, with the path as the
    /// tree spells it. An empty path is the root itself.
    fn entry_at(&mut self, path: &str) -> Result<Option<(String, ObjectId)>, ScmError> {
        let mut id = self.root;
        let mut spelled = Vec::new();
        for component in path.split(PATH_SEPARATOR).filter(|part| !part.is_empty()) {
            let entries = self.entries(id)?;
            let found = entries
                .iter()
                .find(|entry| entry.name == component)
                .or_else(|| {
                    entries
                        .iter()
                        .find(|entry| entry.name.eq_ignore_ascii_case(component))
                });
            let Some(entry) = found else {
                return Ok(None);
            };
            spelled.push(entry.name.clone());
            id = entry.id;
        }
        Ok(Some((spelled.join("/"), id)))
    }
}

/// Every `.md` blob among `entries`, the tree at `directory`, by name.
fn markdown_files(entries: &[Entry], directory: &str) -> Vec<(String, String, ObjectId)> {
    entries
        .iter()
        .filter(|entry| {
            entry.blob
                && entry.name.len() > TEMPLATE_EXTENSION.len()
                && entry
                    .name
                    .get(entry.name.len() - TEMPLATE_EXTENSION.len()..)
                    .is_some_and(|extension| extension.eq_ignore_ascii_case(TEMPLATE_EXTENSION))
        })
        .map(|entry| {
            let path = if directory.is_empty() {
                entry.name.clone()
            } else {
                format!("{directory}{PATH_SEPARATOR}{}", entry.name)
            };
            (entry.name.clone(), path, entry.id)
        })
        .collect()
}

#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn is_blob(repo: &Repository, id: ObjectId) -> bool {
    repo.find_header(id)
        .is_ok_and(|header| header.kind() == gix::object::Kind::Blob)
}

/// The blob's text up to [`MAX_TEMPLATE_BYTES`], `None` for one too large to
/// be a template.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn body_of(repo: &Repository, id: ObjectId) -> Result<Option<String>, ScmError> {
    if repo.find_header(id).map_err(read_error)?.size() > MAX_BLOB_BYTES {
        return Ok(None);
    }
    let blob = repo.find_blob(id).map_err(read_error)?;
    let text = String::from_utf8_lossy(&blob.data);
    Ok(Some(
        text[..text.floor_char_boundary(MAX_TEMPLATE_BYTES)].to_owned(),
    ))
}

fn lossy(name: &BStr) -> String {
    name.to_str_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use gix::objs::tree::{self, EntryKind};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const MAIN: &str = "main";
    const TOPIC: &str = "topic";
    const COMMITTED: &str = "## Summary\n\n## Testing\n";
    const UNCOMMITTED: &str = "the working tree's text";
    const PREFERRED: &str = "Default.md";

    fn git(root: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(root)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
    }

    /// A repository whose `main` holds `files`, checked out on `topic`.
    fn repository(files: &[(&str, &str)]) -> (TempDir, Repo) {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        git(root, &["init", "-q", "-b", MAIN]);
        for (key, value) in [
            ("user.name", "Ada"),
            ("user.email", "ada@example.invalid"),
            ("commit.gpgsign", "false"),
        ] {
            git(root, &["config", key, value]);
        }
        fs::write(root.join("README"), "readme").unwrap();
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "templates"]);
        git(root, &["switch", "-qc", TOPIC]);
        let repo = Repo::discover(root).unwrap();
        (tmp, repo)
    }

    fn owned(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| (*path).to_owned()).collect()
    }

    fn found(repo: &Repo, files: &[&str], directories: &[&str]) -> Vec<(String, String)> {
        let (files, directories) = (owned(files), owned(directories));
        repo.change_request_templates(
            MAIN,
            &TemplatePaths {
                files: &files,
                directories: &directories,
                preferred: Some(PREFERRED),
            },
        )
        .unwrap()
        .into_iter()
        .map(|template| (template.name, template.path))
        .collect()
    }

    #[test_case(&[".GitHub/Pull_Request_Template.md"], ".GitHub/Pull_Request_Template.md" ; "any_case")]
    #[test_case(&["docs/pull_request_template.md", ".github/pull_request_template.md"], ".github/pull_request_template.md" ; "first_listed_wins")]
    fn the_first_file_that_exists_is_the_template(present: &[&str], expected: &str) {
        let files: Vec<(&str, &str)> = present.iter().map(|path| (*path, COMMITTED)).collect();
        let (_tmp, repo) = repository(&files);

        let templates = found(
            &repo,
            &[
                ".github/pull_request_template.md",
                "pull_request_template.md",
                "docs/pull_request_template.md",
            ],
            &[],
        );

        let name = expected.rsplit('/').next().unwrap().to_owned();
        assert_eq!(templates, [(name, expected.to_owned())]);
    }

    #[test]
    fn a_directorys_templates_list_the_preferred_one_first_then_by_name() {
        let (_tmp, repo) = repository(&[
            (".gitlab/merge_request_templates/bug.md", COMMITTED),
            (".gitlab/merge_request_templates/default.MD", COMMITTED),
            (".gitlab/merge_request_templates/Feature.md", COMMITTED),
            (".gitlab/merge_request_templates/notes.txt", COMMITTED),
        ]);

        let templates = found(&repo, &[], &[".gitlab/merge_request_templates"]);

        let names: Vec<&str> = templates.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["default.MD", "bug.md", "Feature.md"]);
        assert_eq!(templates[1].1, ".gitlab/merge_request_templates/bug.md");
    }

    #[test]
    fn templates_come_from_the_committed_tree_and_are_capped() {
        let long = "é".repeat(MAX_TEMPLATE_BYTES);
        let (tmp, repo) = repository(&[("pull_request_template.md", &long)]);
        fs::write(tmp.path().join("pull_request_template.md"), UNCOMMITTED).unwrap();
        let files = owned(&["pull_request_template.md"]);

        let templates = repo
            .change_request_templates(
                MAIN,
                &TemplatePaths {
                    files: &files,
                    directories: &[],
                    preferred: None,
                },
            )
            .unwrap();

        let body = &templates[0].body;
        assert!(body.len() <= MAX_TEMPLATE_BYTES);
        assert!(long.starts_with(body.as_str()));
    }

    #[test]
    fn each_tree_is_read_once_however_many_paths_look_into_it() {
        let (_tmp, repo) = repository(&[(".github/a.md", COMMITTED), (".github/b.md", COMMITTED)]);
        let open = repo.open().unwrap();
        let mut trees = Trees::new(&open, base_tree(&open, MAIN).unwrap());

        for path in [
            ".github/a.md",
            ".GITHUB/b.md",
            ".github/gone.md",
            "docs/c.md",
        ] {
            trees.file_at(path).unwrap();
        }

        assert_eq!(trees.read.len(), 2);
    }

    #[test]
    fn entries_past_the_bound_are_never_read() {
        let (_tmp, repo) = repository(&[]);
        let open = repo.open().unwrap();
        let blob = open.write_blob(COMMITTED).unwrap().detach();
        let entries = (0..=MAX_DIRECTORY_ENTRIES)
            .map(|index| tree::Entry {
                mode: EntryKind::Blob.into(),
                filename: numbered(index).into(),
                oid: blob,
            })
            .collect();
        let root = open
            .write_object(&gix::objs::Tree { entries })
            .unwrap()
            .detach();
        let mut trees = Trees::new(&open, root);

        assert_eq!(trees.entries(root).unwrap().len(), MAX_DIRECTORY_ENTRIES);
        assert!(trees.file_at(&numbered(0)).unwrap().is_some());
        assert!(
            trees
                .file_at(&numbered(MAX_DIRECTORY_ENTRIES))
                .unwrap()
                .is_none()
        );
    }

    /// Names that sort as they count.
    fn numbered(index: usize) -> String {
        format!("{index:05}{TEMPLATE_EXTENSION}")
    }

    #[test]
    fn a_base_that_is_no_branch_is_unknown() {
        let (_tmp, repo) = repository(&[]);
        let paths = TemplatePaths {
            files: &[],
            directories: &[],
            preferred: None,
        };

        for base in ["gone", "-x", "main..topic"] {
            let error = repo.change_request_templates(base, &paths).unwrap_err();
            assert!(matches!(error, ScmError::UnknownRef(_)), "{error}");
        }
    }
}
