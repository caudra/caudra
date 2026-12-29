//! Answers which project a folder belongs to: from its stored binding when
//! it has one, else by matching its fingerprint against the registry and
//! storing the verdict.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use caudra_files::scm::fingerprint::{Fingerprint, FingerprintKind, fingerprint};
use caudra_storage::auth::now_millis;
use caudra_storage::id::SpaceId;
use caudra_storage::project_identity::{ProjectId, ProjectMatch, ProjectResolver};
use caudra_storage::project_registry::{
    Binding, BindingState, DecidedBy, Decision, EvidenceKind, LOCAL_NODE, Matches, ProjectRecord,
    ProjectRegistry, ProjectRegistryError,
};
use caudra_storage::projects::keeps_documents;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::{GENERAL, ItemKind};
use caudra_storage::{StateDir, checkout};
use tracing::{info, warn};

use super::matching::{Verdict, decide as judge, evidence, roots_agree};
use super::operator::fingerprint_of;
use super::sync::tell_changed;
use super::{
    ADOPTED_REVISION, BoundFolders, Folder, GIT_MARKER, MARKER_ISSUER, ProjectsError,
    RECHECK_AFTER_MS, TOUCH_AFTER_MS, bound, marker, open, project_kind,
};

pub(super) struct Resolver {
    state: StateDir,
    auto_bind: AtomicBool,
    /// Opened on first use and kept, so a lookup opens no connection.
    database: Mutex<Option<SessionDatabase>>,
}

impl Resolver {
    pub(super) fn new(state: StateDir, auto_bind: bool) -> Self {
        Self {
            state,
            auto_bind: AtomicBool::new(auto_bind),
            database: Mutex::new(None),
        }
    }

    /// Whether a sole match binds from now on, as `[projects] auto_bind` says.
    pub(super) fn set_auto_bind(&self, auto_bind: bool) {
        self.auto_bind.store(auto_bind, Ordering::Relaxed);
    }

    pub(super) fn with_registry<T>(
        &self,
        work: impl FnOnce(&ProjectRegistry<'_>) -> Result<T, ProjectsError>,
    ) -> Result<T, ProjectsError> {
        self.with_database(|database| work(&database.project_registry()))
    }

    /// Runs `work` on the kept connection, or a new one while another call
    /// holds it, without holding the lock, as `work` may fingerprint.
    fn with_database<T>(
        &self,
        work: impl FnOnce(&SessionDatabase) -> Result<T, ProjectsError>,
    ) -> Result<T, ProjectsError> {
        let kept = self.slot().take();
        let database = match kept {
            Some(database) => database,
            None => open(&self.state)?,
        };
        let result = work(&database);
        self.slot().get_or_insert(database);
        result
    }

    fn slot(&self) -> MutexGuard<'_, Option<SessionDatabase>> {
        self.database.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn find(
        &self,
        folder: &Folder,
        space: SpaceId,
        now: u64,
    ) -> Result<Option<ProjectMatch>, ProjectsError> {
        let auto_bind = self.auto_bind.load(Ordering::Relaxed);
        self.with_database(|database| resolve(database, &self.state, folder, space, auto_bind, now))
    }

    pub(super) fn project_at(&self, cwd: &Path, space: SpaceId, now: u64) -> Option<ProjectMatch> {
        let folder = Folder::of(cwd);
        self.find(&folder, space, now).unwrap_or_else(|error| {
            warn!(
                local_id = folder.local_id,
                cwd = %cwd.display(),
                %error,
                "cannot resolve the folder's project"
            );
            None
        })
    }
}

impl ProjectResolver for Resolver {
    fn project_for(&self, cwd: &Path, space: SpaceId) -> Option<ProjectMatch> {
        self.project_at(cwd, space, now_millis())
    }

    fn same_project(&self, a: &ProjectId, b: &ProjectId) -> bool {
        self.with_registry(|registry| Ok(registry.canonical(*a)? == registry.canonical(*b)?))
            .unwrap_or_else(|error| {
                warn!(%a, %b, %error, "cannot follow merged project ids; comparing them as given");
                a == b
            })
    }
}

pub(super) fn resolve(
    database: &SessionDatabase,
    state: &StateDir,
    folder: &Folder,
    space: SpaceId,
    auto_bind: bool,
    now: u64,
) -> Result<Option<ProjectMatch>, ProjectsError> {
    let registry = &database.project_registry();
    let Some(binding) = registry.binding(&folder.local_id)? else {
        return decide(database, state, folder, space, auto_bind, now);
    };
    let decision = &binding.decision;
    match (decision.state, decision.project, decision.decided_by) {
        (BindingState::Bound | BindingState::Stale, Some(project), _) => {
            serve(registry, folder, space, binding, project, now)
        }
        (BindingState::Refused, ..) => Ok(None),
        (BindingState::Absent, None, Some(DecidedBy::Operator)) => {
            registry.upsert_binding(&Binding {
                decision: Decision {
                    state: BindingState::Refused,
                    ..binding.decision
                },
                last_seen_ms: now,
                ..binding
            })?;
            Ok(None)
        }
        (BindingState::Absent, Some(project), Some(_)) => {
            refresh(registry, folder, space, binding, project, now)
        }
        (BindingState::Suggested | BindingState::Pending, ..)
            if now.saturating_sub(binding.fingerprinted_ms) < RECHECK_AFTER_MS
                && !became_a_repository(folder, &binding) =>
        {
            Ok(None)
        }
        _ => decide(database, state, folder, space, auto_bind, now),
    }
}

/// Whether the folder is a repository now and was none when it was
/// fingerprinted.
fn became_a_repository(folder: &Folder, binding: &Binding) -> bool {
    folder.tree.join(GIT_MARKER).exists()
        && fingerprint_of(binding).is_some_and(|before| before.kind == FingerprintKind::Folder)
}

/// A bound or stale folder's project, fingerprinted again once a day.
fn serve(
    registry: &ProjectRegistry<'_>,
    folder: &Folder,
    space: SpaceId,
    binding: Binding,
    project: ProjectId,
    now: u64,
) -> Result<Option<ProjectMatch>, ProjectsError> {
    if now.saturating_sub(binding.fingerprinted_ms) >= RECHECK_AFTER_MS {
        return refresh(registry, folder, space, binding, project, now);
    }
    if now.saturating_sub(binding.last_seen_ms) >= TOUCH_AFTER_MS
        && let Err(error) = registry.touch(&folder.local_id, now)
    {
        warn!(
            local_id = folder.local_id,
            %error,
            "cannot record that the folder was seen"
        );
    }
    Ok(Some(folder.matched(
        registry.canonical(project)?,
        binding.decision.decided_by,
    )))
}

/// Fingerprints a folder bound to `project` again. Roots that contradict the
/// project's make the binding stale, else the folder's evidence, such as a
/// remote renamed since, is recorded for it where the binding [`vouches`].
/// Never binds it elsewhere. A decision stored while the fingerprint was
/// taken, such as an unbind, wins.
fn refresh(
    registry: &ProjectRegistry<'_>,
    folder: &Folder,
    space: SpaceId,
    binding: Binding,
    project: ProjectId,
    now: u64,
) -> Result<Option<ProjectMatch>, ProjectsError> {
    let fingerprint = fingerprint(&folder.tree);
    registry.atomically(|registry| {
        let current = registry.binding(&folder.local_id)?;
        if current.as_ref().map(|current| &current.decision) != Some(&binding.decision) {
            info!(
                local_id = folder.local_id,
                %project,
                "the folder's binding changed while it was fingerprinted; keeping the new one"
            );
            return current_match(registry, folder, current);
        }
        let state = match contradicted(registry, project, &fingerprint)? {
            true => BindingState::Stale,
            false => {
                if vouches(registry, project, binding.decision.decided_by, space)? {
                    registry.record_evidence(project, LOCAL_NODE, &evidence(&fingerprint), now)?;
                }
                BindingState::Bound
            }
        };
        if state != binding.decision.state {
            info!(
                local_id = folder.local_id,
                root = %folder.tree.display(),
                %project,
                from = binding.decision.state.as_str(),
                to = state.as_str(),
                "the folder's binding changed on a new fingerprint"
            );
        }
        let decided_by = binding.decision.decided_by;
        registry.upsert_binding(&Binding {
            decision: Decision {
                state,
                ..binding.decision
            },
            fingerprint: serde_json::to_string(&fingerprint)?,
            fingerprinted_ms: now,
            last_seen_ms: now,
            ..binding
        })?;
        Ok(Some(
            folder.matched(registry.canonical(project)?, decided_by),
        ))
    })
}

/// The project `binding` holds the folder to, if it is bound.
fn current_match(
    registry: &ProjectRegistry<'_>,
    folder: &Folder,
    binding: Option<Binding>,
) -> Result<Option<ProjectMatch>, ProjectsError> {
    let Some(decision) = binding.map(|binding| binding.decision) else {
        return Ok(None);
    };
    match (decision.state, decision.project) {
        (BindingState::Bound | BindingState::Stale, Some(project)) => Ok(Some(
            folder.matched(registry.canonical(project)?, decision.decided_by),
        )),
        _ => Ok(None),
    }
}

/// Whether the evidence of a folder of `space` becomes that of `project`, to
/// which `decided_by` bound it. A marker can ship with any repository, so its
/// remotes and roots never teach the registry what the project looks like. A
/// guess does so only in the project's own space, as any agent there can give
/// the project the remote of another repository.
fn vouches(
    registry: &ProjectRegistry<'_>,
    project: ProjectId,
    decided_by: Option<DecidedBy>,
    space: SpaceId,
) -> Result<bool, ProjectsError> {
    Ok(match decided_by {
        Some(DecidedBy::Operator) => true,
        Some(DecidedBy::Auto) => registry.home(project)? == space,
        Some(DecidedBy::Marker) | None => false,
    })
}

/// Whether the folder's root commits rule out `project`'s.
fn contradicted(
    registry: &ProjectRegistry<'_>,
    project: ProjectId,
    fingerprint: &Fingerprint,
) -> Result<bool, ProjectsError> {
    let known: BTreeSet<String> = registry
        .evidence(project)?
        .into_iter()
        .filter(|record| record.evidence.kind == EvidenceKind::Root)
        .map(|record| record.evidence.value)
        .collect();
    let found = Matches {
        roots: fingerprint
            .roots
            .iter()
            .flatten()
            .filter(|root| known.contains(*root))
            .cloned()
            .collect(),
        roots_known: !known.is_empty(),
        ..Matches::default()
    };
    Ok(!roots_agree(fingerprint, &found))
}

/// Decides a folder without a settled binding. The fingerprint is taken
/// first, then the decision is made and stored in one transaction, so two
/// sessions meeting a new folder at once create one project between them. It
/// belongs to the owner the folder has so far, else to the `space` of the
/// first. Only the user hands a folder to another space than its owner's, so a
/// project of one is only suggested. A hub hears of each new decision at once.
fn decide(
    database: &SessionDatabase,
    state: &StateDir,
    folder: &Folder,
    space: SpaceId,
    auto_bind: bool,
    now: u64,
) -> Result<Option<ProjectMatch>, ProjectsError> {
    let fingerprint = fingerprint(&folder.tree);
    let marked = marker::read(&folder.tree);
    let (found, decided) = database.project_registry().atomically(|registry| {
        let current = registry.binding(&folder.local_id)?;
        if let Some(state) = current.as_ref().map(|binding| binding.decision.state)
            && matches!(
                state,
                BindingState::Bound | BindingState::Stale | BindingState::Refused
            )
        {
            return Ok((current_match(registry, folder, current)?, false));
        }
        let owner = owner(database, state, folder)?;
        let home = owner.unwrap_or(space);
        let mut decision = match marked {
            Some(project) => by_marker(database, project, &fingerprint, home, auto_bind, now)?,
            None => by_evidence(registry, &fingerprint, home, auto_bind)?,
        };
        if let (Some(owner), Some(project)) = (owner, decision.project)
            && registry.home(project)? != owner
        {
            decision = Decision {
                state: BindingState::Suggested,
                project: None,
                candidates: vec![project],
                ..decision
            };
        }
        let project = decision
            .project
            .filter(|_| decision.state == BindingState::Bound);
        if let Some(project) = project
            && vouches(registry, project, decision.decided_by, home)?
        {
            registry.record_evidence(project, LOCAL_NODE, &evidence(&fingerprint), now)?;
        }
        info!(
            local_id = folder.local_id,
            root = %folder.tree.display(),
            state = decision.state.as_str(),
            decided_by = decision.decided_by.map(DecidedBy::as_str),
            project = ?project,
            candidates = decision.candidates.len(),
            "decided the folder's project"
        );
        let decided_by = decision.decided_by;
        let decided = current.is_none_or(|known| known.decision != decision);
        registry.upsert_binding(&folder.binding(decision, &fingerprint, now)?)?;
        let found = project.map(|project| folder.matched(project, decided_by));
        Ok::<_, ProjectsError>((found, decided))
    })?;
    if decided {
        tell_changed();
    }
    Ok(found)
}

/// The space `folder` belongs to before it has a project: that of a folder
/// around it that the user bound, else General while something is kept for it.
/// A linked checkout belongs where its repository does. The folder it lies in
/// comes last, because an agent can link one there to a repository elsewhere.
pub(super) fn owner(
    database: &SessionDatabase,
    state: &StateDir,
    folder: &Folder,
) -> Result<Option<SpaceId>, ProjectsError> {
    let tree = database
        .spaces()
        .tree()
        .map_err(ProjectRegistryError::from)?;
    if !tree.is_divided() {
        return Ok(None);
    }
    let folders = BoundFolders::read(&database.project_registry())?;
    let around = |place: &Path| {
        let bound = folders.bound_by_user(place)?;
        Some(tree.home(ItemKind::Project, &bound.project.to_string()))
    };
    let owner = match around(&folder.state_root) {
        None if keeps_something(database, state, folder)? => Some(GENERAL),
        None => around(&folder.tree),
        owner => owner,
    };
    Ok(owner)
}

/// Whether notes, private graphs or cards are kept for `folder`.
fn keeps_something(
    database: &SessionDatabase,
    state: &StateDir,
    folder: &Folder,
) -> Result<bool, ProjectsError> {
    if keeps_documents(state, &folder.tree) {
        return Ok(true);
    }
    // The board of a folder that was no repository yet is under its own path.
    let boards = [
        folder.state_root.canonicalize().ok(),
        checkout::discover(&folder.tree)
            .map(|checkout| checkout.repository.as_path().to_path_buf()),
    ];
    for board in boards.iter().flatten() {
        if database.has_cards(board)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn by_evidence(
    registry: &ProjectRegistry<'_>,
    fingerprint: &Fingerprint,
    space: SpaceId,
    auto_bind: bool,
) -> Result<Decision, ProjectsError> {
    let matches = registry.matches(&evidence(fingerprint))?;
    Ok(match judge(fingerprint, &matches, auto_bind) {
        Verdict::Bind(project) => bound(project, DecidedBy::Auto),
        Verdict::Suggest(candidates) => Decision {
            state: BindingState::Suggested,
            project: None,
            decided_by: Some(DecidedBy::Auto),
            candidates,
        },
        Verdict::Create => {
            let created = registry.create(
                &fingerprint.name,
                project_kind(fingerprint),
                LOCAL_NODE,
                false,
            )?;
            registry.place(created.id, space)?;
            bound(created.id, DecidedBy::Auto)
        }
        Verdict::Unbound => Decision {
            state: BindingState::Pending,
            project: None,
            decided_by: None,
            candidates: Vec::new(),
        },
    })
}

/// Adopts the id a marker names, so a clone of a marked checkout joins the
/// project even before any registry knows it. A marker can ship with any
/// repository, so it binds only what `auto_bind` and ownership allow and
/// never against the project's root commits, and only a checkout of this
/// machine's user adopts an id no registry knows. Such a project belongs to
/// `space`. While a hub manages this machine it belongs to General until the
/// hub says otherwise, because that may know the project.
fn by_marker(
    database: &SessionDatabase,
    project: ProjectId,
    fingerprint: &Fingerprint,
    space: SpaceId,
    auto_bind: bool,
    now: u64,
) -> Result<Decision, ProjectsError> {
    let registry = &database.project_registry();
    let known = registry.get(project)?.is_some();
    if !known {
        if !fingerprint.trusted {
            return Ok(Decision {
                state: BindingState::Pending,
                project: None,
                decided_by: None,
                candidates: Vec::new(),
            });
        }
        registry.insert(&ProjectRecord {
            id: project,
            name: fingerprint.name.clone(),
            description: String::new(),
            kind: project_kind(fingerprint),
            issued_by: MARKER_ISSUER.to_owned(),
            created_ms: now,
            revision: ADOPTED_REVISION,
            synced: false,
        })?;
        let hub = database
            .spaces()
            .managed_by()
            .map_err(ProjectRegistryError::from)?;
        registry.place(project, hub.map_or(space, |_| GENERAL))?;
    }
    let project = registry.canonical(project)?;
    let binds = auto_bind && fingerprint.trusted && !contradicted(registry, project, fingerprint)?;
    Ok(match binds {
        true => bound(project, DecidedBy::Marker),
        false => Decision {
            state: BindingState::Suggested,
            project: None,
            decided_by: Some(DecidedBy::Marker),
            candidates: vec![project],
        },
    })
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    const UNLOCKED: &str = "the resolver's lock must be free while its work runs";

    #[test]
    fn the_resolver_holds_no_lock_while_its_work_runs() {
        let temp = TempDir::new().unwrap();
        let resolver = Resolver::new(StateDir::from_path(temp.path().to_path_buf()), true);

        let free = resolver
            .with_registry(|_| Ok(resolver.database.try_lock().is_ok()))
            .unwrap();

        assert!(free, "{UNLOCKED}");
        assert!(resolver.slot().is_some());
    }
}
