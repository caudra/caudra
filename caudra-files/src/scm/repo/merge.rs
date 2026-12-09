//! Whether `head` merges into `base`, and what merging one file looks like,
//! worked out as `git merge-tree` does: every object the merge writes stays in
//! memory, and the object database, the index and the working tree are never
//! touched.
//!
//! `base` is the side merged into, "current" in the merge editor's words, and
//! `head` the side merged in, "incoming". Several merge bases are first merged
//! into a virtual one, as git does.
//!
//! The merge has no budget of its own: neither the walk to the merge bases
//! nor the rename detection stops early (the rename limit git's config sets
//! aside), so a caller that must answer in time waits for it elsewhere.
//!
//! No program the config names runs: merges use git's own drivers only, and
//! blobs pass no filter driver. A file whose attributes pick a merge driver
//! the config defines conflicts, as only that driver can tell how it merges;
//! one merged into a virtual merge base merges with git's own driver.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use gix::ObjectId;
use gix::Repository;
use gix::attrs::StateRef;
use gix::bstr::{BStr, BString, ByteSlice};
use gix::index::entry::{Mode, Stage};
use gix::merge::blob::builtin_driver::text::Labels;
use gix::merge::commit::Options as CommitMergeOptions;
use gix::merge::tree::{Conflict, Outcome, Resolution, ResolutionFailure, TreatAsUnresolved};
use gix::worktree::stack::state::attributes::Source as AttributeSource;
use serde::{Deserialize, Serialize};

use super::compare::commit_id;
use super::conflict::{StageEntry, Stages, short, sides};
use super::{ConflictKind, ConflictLabels, ConflictSides, Repo, ScmError, read_error};
use crate::fs::confined::MAX_FILE_BYTES;

/// The most conflicting files one answer lists.
pub const MERGE_CONFLICT_FILES: usize = 100;
/// What git calls the base it merges out of several merge bases.
const MERGED_ANCESTORS: &str = "merged common ancestors";
/// The config sections whose subsections each define a program to run on
/// blobs: `merge.<driver>` and `filter.<driver>`.
const MERGE_SECTION: &str = "merge";
const FILTER_SECTION: &str = "filter";
/// The key of a `merge.<driver>` section that names its program.
const DRIVER_KEY: &str = "driver";
/// The merge driver for a file whose attributes name none.
const DEFAULT_DRIVER_KEY: &str = "merge.default";
const MERGE_ATTRIBUTE: &str = "merge";

/// How merging `head` into `base` would go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Mergeability {
    /// `base` already has every commit `head` has.
    UpToDate,
    /// `head` has every commit `base` has, so `base` moves forward to it.
    FastForward,
    /// The two share no history.
    Unrelated,
    /// The merge goes through without a conflict.
    Clean,
    Conflicts {
        /// By path, at most [`MERGE_CONFLICT_FILES`].
        files: Vec<MergeConflict>,
        truncated: bool,
    },
}

/// Why a path conflicts. `Rename` and `Type` come from what the merge
/// reports; the rest are read off what each side holds at the path, as the
/// merge editor reads a conflict git left in the index. A file that only
/// `gitattributes` mark binary still reads as `Content`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeConflictKind {
    /// Both sides changed the same lines of a text file.
    Content,
    /// Both sides added a text file the merge base did not have.
    AddAdd,
    /// `base` changed the file and `head` deleted it.
    ModifyDelete,
    /// `base` deleted the file and `head` changed it.
    DeleteModify,
    /// The sides moved the file apart: renamed it to different paths, or one
    /// renamed it and the other deleted it. The path only the merge base
    /// holds, where the file was renamed from, is listed too.
    Rename,
    /// A side is not text: binary, a symlink, a submodule, or past the size
    /// limit. It is settled by picking a side.
    Binary,
    /// The sides hold different kinds of entry at the path, such as a file
    /// and a symlink or a folder, so git moved one of them aside.
    Type,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeConflict {
    pub path: String,
    /// Where the file was before a rename moved it to `path`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub kind: MergeConflictKind,
}

/// What the merge reported about a path besides its stages.
#[derive(Default)]
struct Note {
    kind: Option<MergeConflictKind>,
    from: Option<String>,
}

impl From<ConflictKind> for MergeConflictKind {
    fn from(kind: ConflictKind) -> Self {
        match kind {
            ConflictKind::Text => Self::Content,
            ConflictKind::AddedByBoth => Self::AddAdd,
            ConflictKind::DeletedByUs => Self::DeleteModify,
            ConflictKind::DeletedByThem => Self::ModifyDelete,
            ConflictKind::Binary => Self::Binary,
        }
    }
}

impl Repo {
    /// How merging commit `head` into commit `base` would go.
    #[expect(
        clippy::disallowed_methods,
        reason = "worker-side: only the git engine's job handler reaches it"
    )]
    pub(in crate::scm) fn mergeability(
        &self,
        base: &str,
        head: &str,
    ) -> Result<Mergeability, ScmError> {
        let (mut repo, drivers) = self.merge_repository()?;
        let side_labels = side_labels(base, head);
        let (base, head) = (commit_id(&repo, base)?, commit_id(&repo, head)?);
        let Some(merge_base) = repo.merge_base(base, head).map_err(read_error)? else {
            return Ok(Mergeability::Unrelated);
        };
        match merge_base.detach() {
            id if id == head => return Ok(Mergeability::UpToDate),
            id if id == base => return Ok(Mergeability::FastForward),
            _ => {}
        }
        let checked_out = repo.index_or_empty().map_err(read_error)?;
        repo.object_cache_size_if_unset(
            repo.compute_object_cache_size_for_tree_diffs(&checked_out),
        );
        let options = repo.tree_merge_options().map_err(read_error)?;
        let merged = repo
            .merge_commits(base, head, side_labels, options.into())
            .map_err(read_error)?
            .tree_merge;
        let driven = driven_paths(&repo, &merged.conflicts, &drivers)?;
        let unresolved = TreatAsUnresolved::git();
        let mut staged = if merged.has_unresolved_conflicts(unresolved) {
            unmerged_stages(&merged)?
        } else {
            BTreeMap::new()
        };
        let conflicts: Vec<&Conflict> = merged
            .conflicts
            .iter()
            .filter(|conflict| conflict.is_unresolved(unresolved))
            .collect();
        for conflict in &conflicts {
            if !paths(conflict).any(|path| staged.contains_key(&text(path))) {
                staged.insert(text(conflict.ours.location()), Stages::default());
            }
        }
        let mut notes = notes(&conflicts);
        for path in driven {
            notes
                .entry(path.clone())
                .or_default()
                .kind
                .get_or_insert(MergeConflictKind::Content);
            staged.entry(path).or_default();
        }
        if staged.is_empty() {
            return Ok(Mergeability::Clean);
        }
        let truncated = staged.len() > MERGE_CONFLICT_FILES;
        let files = staged
            .into_iter()
            .take(MERGE_CONFLICT_FILES)
            .map(|(path, stages)| {
                let note = notes.remove(&path).unwrap_or_default();
                Ok(MergeConflict {
                    kind: match note.kind {
                        Some(kind) => kind,
                        None => kind_of(&repo, &stages)?,
                    },
                    from: note.from.filter(|from| *from != path),
                    path,
                })
            })
            .collect::<Result<_, ScmError>>()?;
        Ok(Mergeability::Conflicts { files, truncated })
    }

    /// What merging `head` into `base` makes of one file: the merge base's,
    /// `base`'s and `head`'s side as the merge editor reads a conflict. A
    /// file the merge leaves conflicted reads each side where the merge
    /// found it, such as at both paths of a file renamed apart; any other
    /// is read at `path`, or at `from` on a side with nothing at `path`.
    /// `labels.base` names the merge base, whatever the caller set.
    #[expect(
        clippy::disallowed_methods,
        reason = "worker-side: only the git engine's job handler reaches it"
    )]
    pub(in crate::scm) fn merge_preview(
        &self,
        base: &str,
        head: &str,
        path: &str,
        from: Option<&str>,
        labels: ConflictLabels,
    ) -> Result<ConflictSides, ScmError> {
        let (repo, _) = self.merge_repository()?;
        let side_labels = side_labels(base, head);
        let (base, head) = (commit_id(&repo, base)?, commit_id(&repo, head)?);
        let options = repo.tree_merge_options().map_err(read_error)?;
        let merged = repo
            .merge_commits(
                base,
                head,
                side_labels,
                CommitMergeOptions::from(options).with_allow_missing_merge_base(true),
            )
            .map_err(read_error)?;
        let ancestor_label = merged.merge_bases.as_ref().map(|bases| match bases.len() {
            1 => short(*bases.first()),
            _ => MERGED_ANCESTORS.to_owned(),
        });
        let stages = match conflict_stages(&merged.tree_merge, path, from)? {
            Some(stages) => stages,
            None => {
                let trees = [
                    merged.merge_base_tree_id,
                    tree_of(&repo, base)?,
                    tree_of(&repo, head)?,
                ];
                let mut stages = Stages::default();
                for (stage, tree) in stages.iter_mut().zip(trees) {
                    *stage = match file_at(&repo, tree, path)? {
                        Some(file) => Some(file),
                        None => from
                            .map(|from| file_at(&repo, tree, from))
                            .transpose()?
                            .flatten(),
                    };
                }
                stages
            }
        };
        if stages.iter().all(Option::is_none) {
            return Err(ScmError::NoSuchPath(path.to_owned()));
        }
        for stage in stages.iter().flatten() {
            if matches!(stage.mode, Mode::FILE | Mode::FILE_EXECUTABLE)
                && repo.find_header(stage.id).map_err(read_error)?.size() > MAX_FILE_BYTES
            {
                return Err(ScmError::TooLarge);
            }
        }
        Ok(ConflictSides {
            labels: ConflictLabels {
                base: ancestor_label,
                ..labels
            },
            ..sides(&repo, &stages)?
        })
    }

    /// The repository with every object a merge writes kept in memory and no
    /// program its config names left to run, and the merge drivers it named.
    fn merge_repository(&self) -> Result<(Repository, HashSet<BString>), ScmError> {
        let mut repo = self.open()?.with_object_memory();
        let drivers = without_external_programs(&mut repo)?;
        Ok((repo, drivers))
    }
}

/// The sides named as given, as `git merge-tree` names them: the merge
/// suffixes a side it moves out of another's way with its name.
fn side_labels<'a>(base: &'a str, head: &'a str) -> Labels<'a> {
    Labels {
        ancestor: None,
        current: Some(base.into()),
        other: Some(head.into()),
    }
}

/// Drops every merge and filter driver from `repo`'s config, so nothing read
/// through `repo` runs a program the config names, and returns the names of
/// the merge drivers that named one.
pub(super) fn without_external_programs(
    repo: &mut Repository,
) -> Result<HashSet<BString>, ScmError> {
    let mut config = repo.config_snapshot_mut();
    let mut drivers = HashSet::new();
    let mut dropped = Vec::new();
    for name in [MERGE_SECTION, FILTER_SECTION] {
        for (section, id) in config.sections_and_ids_by_name(name).into_iter().flatten() {
            let Some(driver) = section.header().subsection_name() else {
                continue;
            };
            if name == MERGE_SECTION && section.value(DRIVER_KEY).is_some() {
                drivers.insert(driver.to_owned());
            }
            dropped.push(id);
        }
    }
    for id in dropped {
        config.remove_section_by_id(id);
    }
    config.commit().map_err(read_error)?;
    Ok(drivers)
}

/// The paths among `conflicts` whose content was merged and whose attributes
/// pick one of `drivers`, read as the merge reads them: from the checked-out
/// index, or `HEAD` without one.
fn driven_paths(
    repo: &Repository,
    conflicts: &[Conflict],
    drivers: &HashSet<BString>,
) -> Result<BTreeSet<String>, ScmError> {
    let mut driven = BTreeSet::new();
    if drivers.is_empty() {
        return Ok(driven);
    }
    let index = repo
        .index_or_load_from_head_or_empty()
        .map_err(read_error)?;
    let mut stack = repo
        .attributes_only(&index, AttributeSource::IdMapping)
        .map_err(read_error)?;
    let mut outcome = stack.selected_attribute_matches([MERGE_ATTRIBUTE]);
    let default = repo.config_snapshot().string(DEFAULT_DRIVER_KEY);
    for conflict in conflicts
        .iter()
        .filter(|conflict| conflict.content_merge().is_some())
    {
        let path = conflict.ours.location();
        stack
            .at_entry(path, None)
            .map_err(read_error)?
            .matching_attributes(&mut outcome);
        let driver = match outcome
            .iter_selected()
            .next()
            .map(|found| found.assignment.state)
        {
            Some(StateRef::Value(name)) => Some(name.as_bstr().to_owned()),
            Some(StateRef::Unspecified) | None => default.clone(),
            Some(StateRef::Set | StateRef::Unset) => None,
        };
        if driver.is_some_and(|driver| drivers.contains(&driver)) {
            driven.insert(text(path));
        }
    }
    Ok(driven)
}

/// The stages the merge leaves in the index, by path, as git leaves a
/// conflicted merge.
fn unmerged_stages(merged: &Outcome<'_>) -> Result<BTreeMap<String, Stages>, ScmError> {
    let index = merged
        .index(TreatAsUnresolved::git(), None)
        .map_err(read_error)?;
    let mut staged = BTreeMap::<String, Stages>::new();
    for entry in index.entries() {
        let slot = match entry.stage() {
            Stage::Unconflicted => continue,
            Stage::Base => 0,
            Stage::Ours => 1,
            Stage::Theirs => 2,
        };
        staged.entry(text(entry.path(&index))).or_default()[slot] = Some(StageEntry {
            id: entry.id,
            mode: entry.mode,
        });
    }
    Ok(staged)
}

/// The stages of the unresolved conflict that names `path`, else `from`, as
/// the merge holds them: each side where that side has the file, gathered
/// from every path the conflict names.
fn conflict_stages(
    merged: &Outcome<'_>,
    path: &str,
    from: Option<&str>,
) -> Result<Option<Stages>, ScmError> {
    let unresolved = TreatAsUnresolved::git();
    if !merged.has_unresolved_conflicts(unresolved) {
        return Ok(None);
    }
    let staged = unmerged_stages(merged)?;
    let stages_of = |wanted: &str| {
        merged
            .conflicts
            .iter()
            .filter(|conflict| conflict.is_unresolved(unresolved))
            .filter(|conflict| paths(conflict).any(|named| named == BStr::new(wanted)))
            .find_map(|conflict| {
                let mut stages = Stages::default();
                for found in paths(conflict).filter_map(|named| staged.get(&text(named))) {
                    for (stage, entry) in stages.iter_mut().zip(found) {
                        *stage = stage.or(*entry);
                    }
                }
                stages.iter().any(Option::is_some).then_some(stages)
            })
    };
    Ok(stages_of(path).or_else(|| from.and_then(stages_of)))
}

fn text(path: &BStr) -> String {
    path.to_str_lossy().into_owned()
}

/// Every path a conflict names: where each side's change is, where it came
/// from, and where the merge moved a side to.
fn paths(conflict: &Conflict) -> impl Iterator<Item = &BStr> {
    [&conflict.ours, &conflict.theirs]
        .into_iter()
        .flat_map(|change| [change.location(), change.source_location()])
        .chain(moved_to(&conflict.resolution))
}

/// What the merge reported about each path of the unresolved `conflicts`:
/// the kind its outcome names, and where a rename moved the file from.
fn notes(conflicts: &[&Conflict]) -> HashMap<String, Note> {
    let mut notes = HashMap::<String, Note>::new();
    for conflict in conflicts {
        for change in [&conflict.ours, &conflict.theirs] {
            if change.location() != change.source_location() {
                notes.entry(text(change.location())).or_default().from =
                    Some(text(change.source_location()));
            }
        }
        for moved in moved_to(&conflict.resolution) {
            let note = notes.entry(text(moved)).or_default();
            note.from = note
                .from
                .take()
                .or_else(|| Some(text(conflict.ours.source_location())));
        }
        if let Some(kind) = reported_kind(&conflict.resolution) {
            for path in paths(conflict) {
                notes.entry(text(path)).or_default().kind = Some(kind);
            }
        }
    }
    notes
}

/// Where the merge moved a side out of another's way.
fn moved_to(resolution: &Result<Resolution, ResolutionFailure>) -> impl Iterator<Item = &BStr> {
    let (one, other) = match resolution {
        Err(ResolutionFailure::DistinctTypes {
            our_location,
            their_location,
        }) => (Some(our_location), Some(their_location)),
        _ => (moved_alone(resolution), None),
    };
    one.into_iter().chain(other).map(|moved| moved.as_bstr())
}

/// Where the merge moved the one side it moved out of another's way.
fn moved_alone(resolution: &Result<Resolution, ResolutionFailure>) -> Option<&BString> {
    match resolution {
        Ok(
            Resolution::OursModifiedTheirsRenamedAndChangedThenRename {
                final_location: Some(moved),
                ..
            }
            | Resolution::SourceLocationAffectedByRename {
                final_location: moved,
            },
        )
        | Err(
            ResolutionFailure::OursModifiedTheirsDirectoryThenOursRenamed {
                renamed_unique_path_to_modified_blob: moved,
            }
            | ResolutionFailure::OursDirectoryTheirsNonDirectoryTheirsRenamed {
                renamed_unique_path_of_theirs: moved,
            }
            | ResolutionFailure::OursAddedTheirsAddedTypeMismatch {
                their_unique_location: moved,
            }
            | ResolutionFailure::DirectoryRename {
                final_location: moved,
                ..
            },
        ) => Some(moved),
        _ => None,
    }
}

/// The kind a merge outcome names outright, `None` where only the stages
/// tell.
fn reported_kind(resolution: &Result<Resolution, ResolutionFailure>) -> Option<MergeConflictKind> {
    match resolution {
        Err(
            ResolutionFailure::OursRenamedTheirsRenamedDifferently { .. }
            | ResolutionFailure::OursRenamedTheirsRenamedToSameLocation
            | ResolutionFailure::OursDeletedTheirsRenamed
            | ResolutionFailure::DirectoryRename { .. },
        ) => Some(MergeConflictKind::Rename),
        Err(
            ResolutionFailure::DistinctTypes { .. }
            | ResolutionFailure::OursAddedTheirsAddedTypeMismatch { .. }
            | ResolutionFailure::OursModifiedTheirsRenamedTypeMismatch
            | ResolutionFailure::OursModifiedTheirsDirectoryThenOursRenamed { .. }
            | ResolutionFailure::OursDirectoryTheirsNonDirectoryTheirsRenamed { .. },
        ) => Some(MergeConflictKind::Type),
        Err(ResolutionFailure::SubmoduleMerge | ResolutionFailure::SubmoduleAddAdd) => {
            Some(MergeConflictKind::Binary)
        }
        _ => None,
    }
}

/// How the stages of a conflicted path conflict.
fn kind_of(repo: &Repository, stages: &Stages) -> Result<MergeConflictKind, ScmError> {
    Ok(match stages {
        [_, Some(current), Some(incoming)] if !same_type(current.mode, incoming.mode) => {
            MergeConflictKind::Type
        }
        [_, None, None] => MergeConflictKind::Rename,
        _ => sides(repo, stages)?.kind.into(),
    })
}

fn same_type(one: Mode, other: Mode) -> bool {
    let file = |mode| matches!(mode, Mode::FILE | Mode::FILE_EXECUTABLE);
    one == other || (file(one) && file(other))
}

#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn tree_of(repo: &Repository, commit: ObjectId) -> Result<ObjectId, ScmError> {
    Ok(repo
        .find_commit(commit)
        .map_err(read_error)?
        .tree_id()
        .map_err(read_error)?
        .detach())
}

/// The file, symlink or submodule at `path` in `tree`.
#[expect(
    clippy::disallowed_methods,
    reason = "worker-side: only the git engine's job handler reaches it"
)]
fn file_at(repo: &Repository, tree: ObjectId, path: &str) -> Result<Option<StageEntry>, ScmError> {
    let entry = repo
        .find_tree(tree)
        .map_err(read_error)?
        .peel_to_entry_by_path(path)
        .map_err(read_error)?;
    Ok(entry
        .filter(|entry| !entry.mode().is_tree())
        .map(|entry| StageEntry {
            id: entry.object_id(),
            mode: entry.mode().into(),
        }))
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    use tempfile::TempDir;
    use test_case::test_case;

    use super::{MERGED_ANCESTORS, MergeConflict, MergeConflictKind, Mergeability};
    use crate::fs::confined::MAX_FILE_BYTES;
    use crate::scm::repo::{ConflictKind, ConflictLabels, ID_LENGTH, Repo, ScmError};

    const MAIN: &str = "main";
    const FEATURE: &str = "feature";
    const ORPHAN: &str = "orphan";
    const HEAD: &str = "HEAD";
    const FILE: &str = "file.txt";
    const OTHER: &str = "other.txt";
    const ADDED: &str = "added.txt";
    const MOVED: &str = "moved.txt";
    const MAIN_NAME: &str = "main-name.txt";
    const FEATURE_NAME: &str = "feature-name.txt";
    #[cfg(unix)]
    const MOVED_ASIDE: &str = "file.txt~feature";
    const BINARY: &str = "image.bin";
    const LARGE: &str = "large.txt";
    const MISSING: &str = "missing.txt";
    const BASE_TEXT: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";
    const MAIN_TEXT: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\nmain\n";
    const FEATURE_TEXT: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\nfeature\n";
    const OTHER_TEXT: &str = "other\n";
    const BASE_BYTES: &[u8] = b"\0base";
    const MAIN_BYTES: &[u8] = b"\0main";
    const FEATURE_BYTES: &[u8] = b"\0feature";
    const TEST_AUTHOR: &str = "Workbench Test";
    const TEST_EMAIL: &str = "test@example.invalid";
    const TEST_TIME: &str = "1700000000 +0000";
    const NO_GLOBAL_CONFIG: &str = "no-global-gitconfig";
    const NAME_ONLY_SEPARATOR: char = '\0';
    const CRISS_CROSS_BASES: usize = 2;
    const WRONG_STATE: &str = "the mergeability is not what merging the branches gives";
    const NOT_GIT: &str = "the conflicting paths differ from what git merge-tree lists";
    const WRONG_SIDES: &str = "the preview does not read each side of the merge";
    const WRONG_LABELS: &str = "the preview labels do not name each side of the merge";
    const NOT_CRISS_CROSS: &str = "the fixture was meant to have two merge bases";
    const WRONG_REFUSAL: &str = "the preview was not refused the way it should be";
    const DRIVER_RAN: &str = "a merge or filter driver the config names must never run";
    const NOT_WIRED: &str = "git itself was meant to run the filter while setting up";
    const GIT_DIR: &str = ".git";
    const RAN: &str = "driver-ran";
    const ATTRIBUTES: &str = ".gitattributes";
    const DRIVEN: &str = "*.txt merge=marker filter=marker\n";
    const MAIN_FIRST_TEXT: &str = "main\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";

    #[derive(Clone, Copy)]
    enum Edit {
        Write(&'static str, &'static [u8]),
        Remove(&'static str),
        Move(&'static str, &'static str),
        #[cfg(unix)]
        Link(&'static str, &'static str),
    }

    fn run(dir: &Path, args: &[&str]) -> Output {
        Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", dir.join(NO_GLOBAL_CONFIG))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", TEST_AUTHOR)
            .env("GIT_AUTHOR_EMAIL", TEST_EMAIL)
            .env("GIT_COMMITTER_NAME", TEST_AUTHOR)
            .env("GIT_COMMITTER_EMAIL", TEST_EMAIL)
            .env("GIT_AUTHOR_DATE", TEST_TIME)
            .env("GIT_COMMITTER_DATE", TEST_TIME)
            .output()
            .unwrap()
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = run(dir, args);
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Commits `edits` on `branch` and returns the commit.
    fn change(dir: &Path, branch: &str, edits: &[Edit]) -> String {
        git(dir, &["checkout", "-q", branch]);
        for edit in edits {
            match *edit {
                Edit::Write(path, bytes) => fs::write(dir.join(path), bytes).unwrap(),
                Edit::Remove(path) => fs::remove_file(dir.join(path)).unwrap(),
                Edit::Move(from, to) => fs::rename(dir.join(from), dir.join(to)).unwrap(),
                #[cfg(unix)]
                Edit::Link(path, target) => {
                    fs::remove_file(dir.join(path)).unwrap();
                    symlink(target, dir.join(path)).unwrap();
                }
            }
        }
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", branch]);
        git(dir, &["rev-parse", HEAD])
    }

    /// `main` and `feature` at one commit, then `build` moves them apart.
    fn scenario(build: fn(&Path)) -> (TempDir, Repo) {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        git(dir, &["init", "-q", "-b", MAIN]);
        fs::write(dir.join(FILE), BASE_TEXT).unwrap();
        fs::write(dir.join(OTHER), OTHER_TEXT).unwrap();
        fs::write(dir.join(BINARY), BASE_BYTES).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", MAIN]);
        git(dir, &["branch", FEATURE]);
        build(dir);
        git(dir, &["checkout", "-q", MAIN]);
        let repo = Repo::discover(dir).unwrap();
        (tmp, repo)
    }

    /// The paths `git merge-tree` leaves conflicted merging `feature` into
    /// `main`.
    fn git_conflicts(dir: &Path) -> Vec<String> {
        let output = run(
            dir,
            &[
                "merge-tree",
                "--write-tree",
                "--name-only",
                "-z",
                MAIN,
                FEATURE,
            ],
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .split(NAME_ONLY_SEPARATOR)
            .skip(1)
            .take_while(|path| !path.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn up_to_date(dir: &Path) {
        change(dir, MAIN, &[Edit::Write(FILE, MAIN_TEXT.as_bytes())]);
    }

    fn fast_forward(dir: &Path) {
        change(dir, FEATURE, &[Edit::Write(FILE, FEATURE_TEXT.as_bytes())]);
    }

    fn clean(dir: &Path) {
        change(dir, FEATURE, &[Edit::Write(FILE, FEATURE_TEXT.as_bytes())]);
        change(dir, MAIN, &[Edit::Write(OTHER, MAIN_TEXT.as_bytes())]);
    }

    fn content(dir: &Path) {
        change(dir, FEATURE, &[Edit::Write(FILE, FEATURE_TEXT.as_bytes())]);
        change(dir, MAIN, &[Edit::Write(FILE, MAIN_TEXT.as_bytes())]);
    }

    fn modify_delete(dir: &Path) {
        change(dir, FEATURE, &[Edit::Remove(FILE)]);
        change(dir, MAIN, &[Edit::Write(FILE, MAIN_TEXT.as_bytes())]);
    }

    fn delete_modify(dir: &Path) {
        change(dir, FEATURE, &[Edit::Write(FILE, FEATURE_TEXT.as_bytes())]);
        change(dir, MAIN, &[Edit::Remove(FILE)]);
    }

    fn add_add(dir: &Path) {
        change(dir, FEATURE, &[Edit::Write(ADDED, FEATURE_TEXT.as_bytes())]);
        change(dir, MAIN, &[Edit::Write(ADDED, MAIN_TEXT.as_bytes())]);
    }

    fn rename_rename(dir: &Path) {
        change(dir, FEATURE, &[Edit::Move(FILE, FEATURE_NAME)]);
        change(dir, MAIN, &[Edit::Move(FILE, MAIN_NAME)]);
    }

    fn rename_edit(dir: &Path) {
        change(
            dir,
            FEATURE,
            &[
                Edit::Move(FILE, MOVED),
                Edit::Write(MOVED, FEATURE_TEXT.as_bytes()),
            ],
        );
        change(dir, MAIN, &[Edit::Write(FILE, MAIN_TEXT.as_bytes())]);
    }

    fn binary(dir: &Path) {
        change(dir, FEATURE, &[Edit::Write(BINARY, FEATURE_BYTES)]);
        change(dir, MAIN, &[Edit::Write(BINARY, MAIN_BYTES)]);
    }

    #[cfg(unix)]
    fn type_change(dir: &Path) {
        change(dir, FEATURE, &[Edit::Write(FILE, FEATURE_TEXT.as_bytes())]);
        change(dir, MAIN, &[Edit::Link(FILE, OTHER)]);
    }

    fn unrelated(dir: &Path) {
        git(dir, &["checkout", "-q", "--orphan", ORPHAN]);
        git(dir, &["rm", "-rqf", "."]);
        fs::write(dir.join(OTHER), FEATURE_TEXT).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", ORPHAN]);
        git(dir, &["branch", "-f", FEATURE]);
    }

    /// Each branch merged the other's first commit, which leaves them two
    /// merge bases, then both changed [`FILE`].
    fn criss_cross(dir: &Path) {
        let theirs = change(dir, FEATURE, &[Edit::Write(ADDED, FEATURE_TEXT.as_bytes())]);
        let ours = change(dir, MAIN, &[Edit::Write(OTHER, MAIN_TEXT.as_bytes())]);
        git(dir, &["merge", "-q", "--no-edit", &theirs]);
        git(dir, &["checkout", "-q", FEATURE]);
        git(dir, &["merge", "-q", "--no-edit", &ours]);
        content(dir);
        let bases = git(dir, &["merge-base", "--all", MAIN, FEATURE]);
        assert_eq!(
            bases.lines().count(),
            CRISS_CROSS_BASES,
            "{NOT_CRISS_CROSS}"
        );
    }

    /// The config defines a merge driver and a filter that each leave a
    /// marker when they run, and `main`'s attributes pick both for
    /// [`FILE`], which the sides change on lines apart.
    fn driven(dir: &Path) {
        let touch = format!("touch '{}'", marker(dir).display());
        let passing = format!("{touch}; cat");
        for (key, value) in [
            ("merge.marker.driver", touch.as_str()),
            ("filter.marker.clean", &passing),
            ("filter.marker.smudge", &passing),
            ("merge.renormalize", "true"),
        ] {
            git(dir, &["config", key, value]);
        }
        change(dir, FEATURE, &[Edit::Write(FILE, FEATURE_TEXT.as_bytes())]);
        change(
            dir,
            MAIN,
            &[
                Edit::Write(ATTRIBUTES, DRIVEN.as_bytes()),
                Edit::Write(FILE, MAIN_FIRST_TEXT.as_bytes()),
            ],
        );
    }

    fn marker(dir: &Path) -> PathBuf {
        dir.join(GIT_DIR).join(RAN)
    }

    fn too_large(dir: &Path) {
        let large = vec![b'a'; MAX_FILE_BYTES as usize + 1];
        fs::write(dir.join(LARGE), &large).unwrap();
        change(dir, FEATURE, &[]);
    }

    fn conflicts(files: &[(&str, Option<&str>, MergeConflictKind)]) -> Mergeability {
        Mergeability::Conflicts {
            files: files
                .iter()
                .map(|(path, from, kind)| MergeConflict {
                    path: (*path).to_owned(),
                    from: from.map(str::to_owned),
                    kind: *kind,
                })
                .collect(),
            truncated: false,
        }
    }

    #[test_case(up_to_date, Mergeability::UpToDate ; "up_to_date")]
    #[test_case(fast_forward, Mergeability::FastForward ; "fast_forward")]
    #[test_case(clean, Mergeability::Clean ; "clean")]
    #[test_case(content, conflicts(&[(FILE, None, MergeConflictKind::Content)]) ; "content")]
    #[test_case(modify_delete, conflicts(&[(FILE, None, MergeConflictKind::ModifyDelete)]) ; "modify_delete")]
    #[test_case(delete_modify, conflicts(&[(FILE, None, MergeConflictKind::DeleteModify)]) ; "delete_modify")]
    #[test_case(add_add, conflicts(&[(ADDED, None, MergeConflictKind::AddAdd)]) ; "add_add")]
    #[test_case(rename_rename, conflicts(&[
        (FEATURE_NAME, Some(FILE), MergeConflictKind::Rename),
        (FILE, None, MergeConflictKind::Rename),
        (MAIN_NAME, Some(FILE), MergeConflictKind::Rename),
    ]) ; "rename_rename")]
    #[test_case(rename_edit, conflicts(&[(MOVED, Some(FILE), MergeConflictKind::Content)]) ; "rename_edit")]
    #[test_case(binary, conflicts(&[(BINARY, None, MergeConflictKind::Binary)]) ; "binary")]
    #[test_case(criss_cross, conflicts(&[(FILE, None, MergeConflictKind::Content)]) ; "criss_cross")]
    fn mergeability_lists_what_git_merge_tree_does(build: fn(&Path), expected: Mergeability) {
        let (tmp, repo) = scenario(build);

        let found = repo.mergeability(MAIN, FEATURE).unwrap();

        assert_eq!(found, expected, "{WRONG_STATE}");
        let paths: Vec<String> = match found {
            Mergeability::Conflicts { files, .. } => {
                files.into_iter().map(|file| file.path).collect()
            }
            _ => Vec::new(),
        };
        assert_eq!(paths, git_conflicts(tmp.path()), "{NOT_GIT}");
    }

    /// The merge keeps the symlink at the path and moves the file aside to a
    /// path named after its side, as git does.
    #[cfg(unix)]
    #[test_case((); "file_and_symlink")]
    fn a_path_whose_sides_differ_in_type_conflicts_as_a_type_change(_: ()) {
        let (tmp, repo) = scenario(type_change);

        let found = repo.mergeability(MAIN, FEATURE).unwrap();
        let moved = repo
            .merge_preview(MAIN, FEATURE, MOVED_ASIDE, Some(FILE), labels())
            .unwrap();

        assert_eq!(
            found,
            conflicts(&[
                (FILE, None, MergeConflictKind::Type),
                (MOVED_ASIDE, Some(FILE), MergeConflictKind::Type),
            ]),
            "{WRONG_STATE}"
        );
        assert_eq!(git_conflicts(tmp.path()), [FILE, MOVED_ASIDE], "{NOT_GIT}");
        assert_eq!(
            [moved.base.as_deref(), moved.incoming.as_deref()],
            [Some(BASE_TEXT), Some(FEATURE_TEXT)],
            "{WRONG_SIDES}"
        );
    }

    #[test_case((); "merge_driver_and_filter")]
    fn a_driver_the_config_names_never_runs_and_its_files_conflict(_: ()) {
        let (tmp, repo) = scenario(driven);
        let marker = marker(tmp.path());
        fs::remove_file(&marker).expect(NOT_WIRED);

        let found = repo.mergeability(MAIN, FEATURE).unwrap();
        let preview = repo.merge_preview(MAIN, FEATURE, FILE, None, labels());

        assert_eq!(
            found,
            conflicts(&[(FILE, None, MergeConflictKind::Content)]),
            "{WRONG_STATE}"
        );
        assert!(preview.is_ok(), "{WRONG_SIDES}");
        assert!(!marker.exists(), "{DRIVER_RAN}");
    }

    #[test_case((); "orphan")]
    fn branches_without_shared_history_are_unrelated(_: ()) {
        let (_tmp, repo) = scenario(unrelated);

        assert_eq!(
            repo.mergeability(MAIN, FEATURE).unwrap(),
            Mergeability::Unrelated,
            "{WRONG_STATE}"
        );
    }

    #[test_case((); "many_files")]
    fn a_long_conflict_list_is_truncated(_: ()) {
        let (tmp, repo) = scenario(|_| {});
        let dir = tmp.path();
        let names: Vec<String> = (0..=super::MERGE_CONFLICT_FILES)
            .map(|index| format!("{index:04}.txt"))
            .collect();
        for (branch, text) in [(FEATURE, FEATURE_TEXT), (MAIN, MAIN_TEXT)] {
            git(dir, &["checkout", "-q", branch]);
            for name in &names {
                fs::write(dir.join(name), text).unwrap();
            }
            git(dir, &["add", "-A"]);
            git(dir, &["commit", "-q", "-m", branch]);
        }

        let Mergeability::Conflicts { files, truncated } =
            repo.mergeability(MAIN, FEATURE).unwrap()
        else {
            panic!("{WRONG_STATE}");
        };

        assert!(truncated, "{WRONG_STATE}");
        assert_eq!(files.len(), super::MERGE_CONFLICT_FILES, "{WRONG_STATE}");
    }

    fn labels() -> ConflictLabels {
        ConflictLabels {
            current: Some(MAIN.to_owned()),
            incoming: Some(FEATURE.to_owned()),
            base: None,
        }
    }

    #[test_case(content, FILE, None, [BASE_TEXT, MAIN_TEXT, FEATURE_TEXT] ; "content")]
    #[test_case(rename_edit, MOVED, Some(FILE), [BASE_TEXT, MAIN_TEXT, FEATURE_TEXT] ; "renamed_on_head")]
    #[test_case(rename_rename, MAIN_NAME, Some(FILE), [BASE_TEXT; 3] ; "renamed_apart_at_one_name")]
    #[test_case(rename_rename, FILE, None, [BASE_TEXT; 3] ; "renamed_apart_from_the_old_name")]
    fn a_preview_reads_each_side_of_the_merge(
        build: fn(&Path),
        path: &str,
        from: Option<&str>,
        texts: [&str; 3],
    ) {
        let (tmp, repo) = scenario(build);
        let merge_base = git(tmp.path(), &["merge-base", MAIN, FEATURE]);

        let sides = repo
            .merge_preview(MAIN, FEATURE, path, from, labels())
            .unwrap();

        assert_eq!(sides.kind, ConflictKind::Text, "{WRONG_SIDES}");
        assert_eq!(
            [sides.base, sides.current, sides.incoming],
            texts.map(|text| Some(text.to_owned())),
            "{WRONG_SIDES}"
        );
        assert_eq!(
            sides.labels,
            ConflictLabels {
                base: Some(merge_base[..ID_LENGTH].to_owned()),
                ..labels()
            },
            "{WRONG_LABELS}"
        );
    }

    #[test_case(modify_delete, FILE, ConflictKind::DeletedByThem ; "deleted_on_head")]
    #[test_case(delete_modify, FILE, ConflictKind::DeletedByUs ; "deleted_on_base")]
    #[test_case(add_add, ADDED, ConflictKind::AddedByBoth ; "added_on_both")]
    #[test_case(binary, BINARY, ConflictKind::Binary ; "binary")]
    fn a_preview_says_how_the_sides_conflict(build: fn(&Path), path: &str, kind: ConflictKind) {
        let (_tmp, repo) = scenario(build);

        let sides = repo
            .merge_preview(MAIN, FEATURE, path, None, labels())
            .unwrap();

        assert_eq!(sides.kind, kind, "{WRONG_SIDES}");
    }

    #[test_case((); "two_merge_bases")]
    fn a_preview_across_a_criss_cross_reads_the_merged_ancestors(_: ()) {
        let (_tmp, repo) = scenario(criss_cross);

        let sides = repo
            .merge_preview(MAIN, FEATURE, FILE, None, labels())
            .unwrap();

        assert_eq!(
            sides.labels.base.as_deref(),
            Some(MERGED_ANCESTORS),
            "{WRONG_LABELS}"
        );
        assert_eq!(sides.base.as_deref(), Some(BASE_TEXT), "{WRONG_SIDES}");
    }

    #[test_case(too_large, LARGE, |error| matches!(error, ScmError::TooLarge) ; "too_large")]
    #[test_case(content, MISSING, |error| matches!(error, ScmError::NoSuchPath(_)) ; "missing")]
    fn a_preview_that_cannot_be_read_is_refused(
        build: fn(&Path),
        path: &str,
        refusal: fn(&ScmError) -> bool,
    ) {
        let (_tmp, repo) = scenario(build);

        let refused = repo
            .merge_preview(MAIN, FEATURE, path, None, labels())
            .unwrap_err();

        assert!(refusal(&refused), "{WRONG_REFUSAL}: {refused}");
    }
}
