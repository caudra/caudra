//! Which shared memory collections a session sees, after its project's own
//! `local` collection: those whose targets cover where it runs, the most
//! specific first, then those seen everywhere. A sensitive collection shows
//! only where an operator bound the folder to its project, one this machine
//! stopped using shows nowhere on it, and one of another space shows only
//! where that space shares it.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;

use caudra_config::spaces::SpaceView;
use caudra_storage::StateDir;
use caudra_storage::id::SpaceId;
use caudra_storage::memory_collections::{
    Collection, CollectionKind, CollectionMeta, CreatedBy, GLOBAL_DIR,
};
use caudra_storage::paths::canonicalize_clean;
use caudra_storage::project_identity::{ProjectId, ProjectMatch, ProjectResolver};
use caudra_storage::project_registry::{BindingState, DecidedBy};
use caudra_storage::projects::local_project_id;
use caudra_storage::spaces::{Access, GENERAL, ItemKind};
use tracing::warn;

use super::store::{MemoryError, MemoryStore};
use crate::projects;

/// How a shared collection reaches a session, the nearest first.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Reach {
    /// A target covers the session, as many folders deep as it names.
    Target(Reverse<usize>),
    Everywhere,
}

/// The resolver every session decides visibility with: this process's
/// kept resolver for `state`.
pub fn session_resolver(state: &StateDir) -> Arc<dyn ProjectResolver> {
    projects::shared(state)
}

pub(super) struct RecordedProjects<'a>(pub &'a MemoryStore);

impl ProjectResolver for RecordedProjects<'_> {
    fn project_for(&self, cwd: &Path, _space: SpaceId) -> Option<ProjectMatch> {
        let (key, subpath) = projects::binding_location(cwd);
        let journal = self.0.journal();
        let registry = journal.project_registry();
        let decision = registry.binding(&key).ok()??.decision;
        if !matches!(decision.state, BindingState::Bound | BindingState::Stale) {
            return None;
        }
        Some(ProjectMatch {
            project: registry.canonical(decision.project?).ok()?,
            subpath,
            confirmed: decision.decided_by == Some(DecidedBy::Operator),
        })
    }

    fn project_of(&self, local_id: &str) -> Option<ProjectId> {
        let journal = self.0.journal();
        journal.project_registry().project_of(local_id).ok()?
    }

    fn same_project(&self, a: &ProjectId, b: &ProjectId) -> bool {
        let journal = self.0.journal();
        let registry = journal.project_registry();
        matches!((registry.canonical(*a), registry.canonical(*b)), (Ok(a), Ok(b)) if a == b)
    }
}

/// What a session at `cwd` may do with the notes or the board of the folder
/// `kept`. They follow the project that folder is bound to, and those of a
/// folder without one are General's, unless the user bound a folder that
/// `cwd` is in. The session's own folder is no answer: an agent can write the
/// files that put it into another project.
pub(crate) fn local_access(
    resolver: &dyn ProjectResolver,
    cwd: &Path,
    kept: &str,
    view: &SpaceView,
) -> Option<Access> {
    let around = resolver.project_for(cwd, view.space());
    let project = match local_project_id(cwd) == kept {
        true => resolver
            .project_of(&local_project_id(&canonicalize_clean(cwd)))
            .or_else(|| Some(around.filter(|at| at.confirmed)?.project)),
        false => resolver.project_of(kept),
    };
    match project {
        Some(project) => view.access(ItemKind::Project, &project.to_string()),
        None => (view.space() == GENERAL).then_some(Access::Home),
    }
}

/// The shared collections a session at `cwd` sees, in [`select`]'s order.
/// None when the rows cannot be read.
pub fn visible(state: &StateDir, cwd: &Path, view: &SpaceView) -> Vec<CollectionMeta> {
    match shared_rows(state) {
        Ok((rows, last_reads)) => select(&*session_resolver(state), cwd, view, rows, &last_reads),
        Err(error) => {
            warn!(%error, "memory collections unreadable, only local memory is visible");
            Vec::new()
        }
    }
}

/// Every shared collection, and when the notes of each were last read, by
/// scope. The fallback collection and every folder under the global
/// directory get a row first.
pub fn shared_rows(
    state: &StateDir,
) -> Result<(Vec<CollectionMeta>, HashMap<String, i64>), MemoryError> {
    let fallback = Collection::fallback();
    let store = MemoryStore::global(state, &fallback)?;
    let journal = store.journal();
    let rows = journal.collections();
    rows.ensure_shared(&fallback, CreatedBy::System, None)?;
    for collection in folders(state)? {
        rows.ensure_shared(&collection, CreatedBy::System, None)?;
    }
    Ok((rows.list_shared()?, journal.last_reads()?))
}

/// The shared `rows` a session at `cwd` sees: of those its space knows of,
/// the ones a target covers, the most specific target first, then those seen
/// everywhere. Ties go to the collection whose notes were read last
/// (`last_reads`, by scope), then by name.
pub fn select(
    resolver: &dyn ProjectResolver,
    cwd: &Path,
    view: &SpaceView,
    rows: Vec<CollectionMeta>,
    last_reads: &HashMap<String, i64>,
) -> Vec<CollectionMeta> {
    let at = resolver.project_for(cwd, view.space());
    let mut reached: Vec<(Reach, CollectionMeta)> = rows
        .into_iter()
        .filter(|meta| meta.kind == CollectionKind::Shared && meta.used_here)
        .filter(|meta| {
            Collection::from_scope(&meta.scope)
                .is_some_and(|collection| view.sees(ItemKind::Memory, collection.as_str()))
        })
        .filter_map(|meta| Some((reach(&meta, at.as_ref(), resolver)?, meta)))
        .collect();
    reached.sort_by(|(reach, meta), (other_reach, other)| {
        reach
            .cmp(other_reach)
            .then_with(|| {
                last_reads
                    .get(&other.scope)
                    .cmp(&last_reads.get(&meta.scope))
            })
            .then_with(|| meta.scope.cmp(&other.scope))
    });
    reached.into_iter().map(|(_, meta)| meta).collect()
}

fn reach(
    meta: &CollectionMeta,
    at: Option<&ProjectMatch>,
    resolver: &dyn ProjectResolver,
) -> Option<Reach> {
    if meta.sensitive && !at.is_some_and(|at| at.confirmed) {
        return None;
    }
    if meta.everywhere {
        return Some(Reach::Everywhere);
    }
    let at = at?;
    meta.targets
        .iter()
        .filter(|target| target.covers(at, resolver))
        .map(|target| {
            target
                .subpath
                .as_ref()
                .map_or(0, |subpath| subpath.as_str().matches('/').count())
        })
        .max()
        .map(|depth| Reach::Target(Reverse(depth)))
}

/// Every folder under the global directory named as a collection.
fn folders(state: &StateDir) -> io::Result<Vec<Collection>> {
    let entries = match fs::read_dir(state.persistent_path().join(GLOBAL_DIR)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut collections = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        if let Some(collection) = entry
            .file_name()
            .to_str()
            .and_then(|name| Collection::new(name).ok())
        {
            collections.push(collection);
        }
    }
    Ok(collections)
}

#[cfg(test)]
mod tests {
    use caudra_config::spaces::SpaceContext;
    use caudra_storage::memory_collections::CollectionDraft;
    use caudra_storage::memory_journal::MemoryJournal;
    use caudra_storage::project_identity::{NoProject, ProjectId, Target};
    use tempfile::tempdir;
    use test_case::test_case;

    use super::*;
    use crate::spaces::tests::{Fixture, space};

    const CWD: &str = "/checkout";
    const ROOT: &str = "";
    const BILLING: &str = "services/billing/";
    const SERVICES: &str = "services/";
    const SERV: &str = "serv/";
    const WHOLE: &str = "whole";
    const NEAR: &str = "near";
    const DEEP: &str = "deep";
    const PREFIX: &str = "prefix";
    const OTHER: &str = "other";
    const SECRET: &str = "secret";
    const EVERYWHERE: &str = "everywhere";
    const HIDDEN: &str = "hidden";
    const ALIAS: &str = "alias";
    const READ_LATER: &str = "read-later";
    const READ_EARLIER: &str = "read-earlier";
    const UNREAD: &str = "unread";
    const LOCAL_SCOPE: &str = "projects/test";
    const EARLIER_MS: i64 = 1_000;
    const LATER_MS: i64 = 2_000;

    struct Fake {
        at: Option<ProjectMatch>,
        aliases: Vec<(ProjectId, ProjectId)>,
    }

    impl ProjectResolver for Fake {
        fn project_for(&self, _cwd: &Path, _space: SpaceId) -> Option<ProjectMatch> {
            self.at.clone()
        }

        fn project_of(&self, _local_id: &str) -> Option<ProjectId> {
            None
        }

        fn same_project(&self, a: &ProjectId, b: &ProjectId) -> bool {
            a == b
                || self
                    .aliases
                    .iter()
                    .any(|(old, new)| (old, new) == (a, b) || (old, new) == (b, a))
        }
    }

    struct World {
        project: ProjectId,
        other: ProjectId,
        merged: ProjectId,
    }

    impl World {
        fn new() -> Self {
            Self {
                project: ProjectId::generate(),
                other: ProjectId::generate(),
                merged: ProjectId::generate(),
            }
        }

        fn at(&self, subpath: &str, confirmed: bool) -> Fake {
            Fake {
                at: Some(ProjectMatch {
                    project: self.project,
                    subpath: subpath.parse().unwrap(),
                    confirmed,
                }),
                aliases: vec![(self.merged, self.project)],
            }
        }

        fn target(&self, project: ProjectId, subpath: Option<&str>) -> Target {
            Target {
                project,
                subpath: subpath.map(|subpath| subpath.parse().unwrap()),
            }
        }

        /// Every kind of row: targets at several depths, one elsewhere, a
        /// merged id, one seen everywhere, sensitive ones, and a local row.
        fn rows(&self) -> Vec<CollectionMeta> {
            vec![
                row(OTHER, |meta| {
                    meta.targets = vec![self.target(self.other, None)];
                }),
                row(WHOLE, |meta| {
                    meta.targets = vec![self.target(self.project, None)];
                }),
                row(PREFIX, |meta| {
                    meta.targets = vec![self.target(self.project, Some(SERV))];
                }),
                row(DEEP, |meta| {
                    meta.targets = vec![self.target(self.project, Some(BILLING))];
                }),
                row(NEAR, |meta| {
                    meta.targets = vec![
                        self.target(self.other, None),
                        self.target(self.project, Some(SERVICES)),
                    ];
                }),
                row(ALIAS, |meta| {
                    meta.targets = vec![self.target(self.merged, Some(SERVICES))];
                }),
                row(SECRET, |meta| {
                    meta.sensitive = true;
                    meta.targets = vec![self.target(self.project, None)];
                }),
                row(EVERYWHERE, |meta| meta.everywhere = true),
                CollectionMeta {
                    kind: CollectionKind::Local,
                    scope: LOCAL_SCOPE.to_owned(),
                    ..row(LOCAL_SCOPE, |_| {})
                },
            ]
        }
    }

    fn row(name: &str, shape: impl FnOnce(&mut CollectionMeta)) -> CollectionMeta {
        let mut meta = CollectionMeta {
            scope: format!("{GLOBAL_DIR}/{name}"),
            kind: CollectionKind::Shared,
            description: String::new(),
            belongs: String::new(),
            excludes: String::new(),
            sensitive: false,
            everywhere: false,
            targets: Vec::new(),
            created_by: CreatedBy::Operator,
            origin_node: None,
            created_ms: 0,
            updated_ms: 0,
            operator_edited_ms: None,
            revision: 1,
            used_here: true,
        };
        shape(&mut meta);
        meta
    }

    fn names(selected: &[CollectionMeta]) -> Vec<&str> {
        selected
            .iter()
            .filter_map(|meta| meta.scope.strip_prefix(&format!("{GLOBAL_DIR}/")))
            .collect()
    }

    fn select_with(
        resolver: &dyn ProjectResolver,
        rows: Vec<CollectionMeta>,
    ) -> Vec<CollectionMeta> {
        let view = SpaceContext::detached().held();
        select(resolver, Path::new(CWD), &view, rows, &HashMap::new())
    }

    #[test_case(BILLING, false, &[DEEP, ALIAS, NEAR, WHOLE, EVERYWHERE] ; "deepest_target_first")]
    #[test_case(SERVICES, false, &[ALIAS, NEAR, WHOLE, EVERYWHERE] ; "a_target_below_is_left_out")]
    #[test_case(ROOT, false, &[WHOLE, EVERYWHERE] ; "the_root_sees_whole_project_targets")]
    #[test_case(ROOT, true, &[SECRET, WHOLE, EVERYWHERE] ; "a_confirmed_folder_sees_sensitive_ones")]
    fn targets_covering_the_session_show_before_everywhere(
        subpath: &str,
        confirmed: bool,
        expected: &[&str],
    ) {
        let world = World::new();

        let selected = select_with(&world.at(subpath, confirmed), world.rows());

        assert_eq!(names(&selected), expected);
    }

    #[test]
    fn a_subpath_target_matches_whole_components_only() {
        let world = World::new();

        let selected = select_with(&world.at("services/", false), world.rows());

        assert!(!names(&selected).contains(&PREFIX));
    }

    #[test]
    fn a_target_naming_a_merged_id_still_covers() {
        let world = World::new();

        let selected = select_with(&world.at(SERVICES, false), world.rows());

        assert!(names(&selected).contains(&ALIAS));
    }

    #[test_case(None, &[EVERYWHERE] ; "no_project")]
    #[test_case(Some(false), &[EVERYWHERE] ; "unconfirmed")]
    #[test_case(Some(true), &[EVERYWHERE, SECRET] ; "confirmed")]
    fn a_sensitive_collection_seen_everywhere_needs_a_confirmed_project(
        confirmed: Option<bool>,
        expected: &[&str],
    ) {
        let world = World::new();
        let resolver = match confirmed {
            Some(confirmed) => world.at(ROOT, confirmed),
            None => Fake {
                at: None,
                aliases: Vec::new(),
            },
        };
        let rows = vec![
            row(SECRET, |meta| {
                meta.sensitive = true;
                meta.everywhere = true;
            }),
            row(EVERYWHERE, |meta| meta.everywhere = true),
        ];

        assert_eq!(names(&select_with(&resolver, rows)), expected);
    }

    #[test]
    fn without_a_project_only_collections_seen_everywhere_show() {
        let world = World::new();

        let selected = select_with(&NoProject, world.rows());

        assert_eq!(names(&selected), [EVERYWHERE]);
    }

    #[test]
    fn ties_go_to_the_collection_read_last_then_by_name() {
        let rows = [UNREAD, READ_EARLIER, READ_LATER]
            .map(|name| row(name, |meta| meta.everywhere = true))
            .to_vec();
        let last_reads = HashMap::from([
            (format!("{GLOBAL_DIR}/{READ_EARLIER}"), EARLIER_MS),
            (format!("{GLOBAL_DIR}/{READ_LATER}"), LATER_MS),
        ]);

        let view = SpaceContext::detached().held();
        let selected = select(&NoProject, Path::new(CWD), &view, rows, &last_reads);

        assert_eq!(names(&selected), [READ_LATER, READ_EARLIER, UNREAD]);
    }

    #[test]
    fn leftover_folder_stays_in_its_space() {
        let directory = tempdir().unwrap();
        let state = StateDir::from_path(directory.path().to_owned());
        let owner = space(&state, WHOLE);
        let collection = Collection::new(OTHER).unwrap();
        let journal = MemoryJournal::open(&state).unwrap();
        let rows = journal.collections();
        let row = rows
            .create(
                &collection,
                &CollectionDraft::default(),
                CreatedBy::Dreamer,
                owner,
            )
            .unwrap();
        rows.retire(&row.scope, row.revision).unwrap();
        fs::create_dir_all(state.persistent_path().join(collection.subdir())).unwrap();

        let seen_from = |space| {
            let view = SpaceContext::enter(&state, None, space).unwrap().held();
            names(&visible(&state, Path::new(CWD), &view)).contains(&OTHER)
        };

        assert!(seen_from(owner));
        assert!(!seen_from(GENERAL));
    }

    #[test]
    fn unbound_notes_belong_to_general() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let access = |resolver: &dyn ProjectResolver| {
            let kept = local_project_id(&fixture.cwd);
            [GENERAL, fixture.home, fixture.other].map(|space| {
                let view = fixture.context(space).held();
                local_access(resolver, &fixture.cwd, &kept, &view)
            })
        };
        fixture.share(
            ItemKind::Project,
            &fixture.project.to_string(),
            Some(Access::Read),
        );

        assert_eq!(access(&NoProject), [Some(Access::Home), None, None]);
        assert_eq!(
            access(&*session_resolver(&fixture.state)),
            [None, Some(Access::Home), Some(Access::Read)]
        );
    }

    #[test_case(DecidedBy::Marker, [Some(Access::Home), None] ; "bound_by_a_marker")]
    #[test_case(DecidedBy::Operator, [None, Some(Access::Home)] ; "bound_by_the_user")]
    fn notes_of_a_folder_go_to_a_project_around_it_only_where_the_user_bound_that(
        decided_by: DecidedBy,
        expected: [Option<Access>; 2],
    ) {
        let fixture = Fixture::new(decided_by);
        projects::write_marker(&fixture.cwd, fixture.project, false).unwrap();
        let inside = fixture.cwd.join(DEEP);
        fs::create_dir(&inside).unwrap();
        let resolver = session_resolver(&fixture.state);

        let access = [GENERAL, fixture.home].map(|space| {
            let view = fixture.context(space).held();
            local_access(&*resolver, &inside, &local_project_id(&inside), &view)
        });

        assert_eq!(access, expected);
    }

    #[test]
    fn a_collection_not_used_here_shows_nowhere() {
        let world = World::new();
        let rows = vec![
            row(WHOLE, |meta| {
                meta.targets = vec![world.target(world.project, None)];
                meta.used_here = false;
            }),
            row(HIDDEN, |meta| {
                meta.everywhere = true;
                meta.used_here = false;
            }),
            row(EVERYWHERE, |meta| meta.everywhere = true),
        ];

        let selected = select_with(&world.at(ROOT, true), rows);

        assert_eq!(names(&selected), [EVERYWHERE]);
    }
}
