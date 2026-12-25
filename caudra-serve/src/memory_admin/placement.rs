//! Operator placement reviews. Draft metadata is input to a review, not a patch.
use axum::{body::Bytes, response::Response};
use caudra_agent::learning::dream::placement::{Catalog, Row, catalog, reviewed};
use caudra_agent::memory::store::project_scope;
use caudra_agent::projects::{BoundFolders, binding_location};
use caudra_storage::id::SpaceId;
use caudra_storage::memory_collections::{Collection, CollectionPatch, check};
use caudra_storage::memory_journal::MemoryJournal;
use caudra_storage::memory_placement::{ReviewSpec, StartError, UNATTENDED_POLICY};
use caudra_storage::project_identity::{ProjectId, ProjectMatch, ProjectResolver};
use caudra_storage::project_registry::{BindingState, DecidedBy, Decision};
use caudra_storage::projects::local_project_id;
use caudra_storage::spaces::SpaceTree;
use http::{HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use super::{
    Address, AdminError, ChangedCollection, ManageGuard, MemoryAdmin, Nodes, address, answered,
    blocking, collection_match, parsed, targets,
};

#[derive(Deserialize)]
pub(crate) struct QueryProject {
    pub project: Option<String>,
    pub job: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    project: String,
    #[serde(default)]
    policy: Value,
    draft: Option<ChangedCollection>,
    #[serde(default)]
    add_nodes: Vec<String>,
    #[serde(default)]
    remove_nodes: Vec<String>,
}

impl Start {
    fn preview(&self) -> bool {
        self.draft.is_some() || !self.add_nodes.is_empty() || !self.remove_nodes.is_empty()
    }
}

fn invalid(field: &'static str, message: &str) -> AdminError {
    AdminError::Invalid {
        field,
        message: message.to_owned(),
    }
}

/// A session resolver can adopt a project, refresh evidence or touch a binding.
/// An operator looking at review options must not do any of those things.
struct Persisted {
    bindings: BTreeMap<String, Decision>,
    aliases: HashMap<ProjectId, ProjectId>,
    folders: BoundFolders,
    tree: SpaceTree,
}

impl Persisted {
    fn canonical(&self, project: ProjectId) -> ProjectId {
        self.aliases.get(&project).copied().unwrap_or(project)
    }
}

impl ProjectResolver for Persisted {
    fn project_for(&self, cwd: &Path, _space: SpaceId) -> Option<ProjectMatch> {
        let (key, subpath) = binding_location(cwd);
        let decision = self.bindings.get(&key)?;
        if !matches!(decision.state, BindingState::Bound | BindingState::Stale) {
            return None;
        }
        Some(ProjectMatch {
            project: self.canonical(decision.project?),
            subpath,
            confirmed: decision.decided_by == Some(DecidedBy::Operator),
        })
    }

    fn same_project(&self, a: &ProjectId, b: &ProjectId) -> bool {
        self.canonical(*a) == self.canonical(*b)
    }
}

impl Persisted {
    fn catalog(&self, journal: &MemoryJournal, cwd: &Path) -> Result<Catalog, AdminError> {
        let mut rows = Catalog::new();
        let shared = journal.collections().list_shared()?;
        for meta in reviewed(&self.tree, &self.folders, self, cwd, shared) {
            if let Some(collection) = Collection::from_scope(&meta.scope) {
                rows.insert(
                    meta.scope.clone(),
                    Row {
                        members: journal.sync_members(collection.as_str())?,
                        mirrored: journal.mirrors(collection.as_str())?,
                        meta,
                    },
                );
            }
        }
        if let Some(meta) = journal
            .collections()
            .get(&project_scope(&local_project_id(cwd)))?
        {
            rows.insert(
                meta.scope.clone(),
                Row {
                    meta,
                    members: BTreeSet::new(),
                    mirrored: false,
                },
            );
        }
        Ok(rows)
    }
}

impl MemoryAdmin {
    fn placement_options(
        &self,
        journal: &MemoryJournal,
        address: &Address,
    ) -> Result<(BTreeSet<String>, Persisted), AdminError> {
        let db = self.project_database()?;
        let mut paths: BTreeSet<_> = db
            .local_session_locations()
            .map_err(|e| AdminError::Storage(e.to_string()))?
            .into_iter()
            .map(|s| s.cwd)
            .collect();
        let registry = journal.project_registry();
        let bindings = registry
            .bindings()
            .map_err(|e| AdminError::Storage(e.to_string()))?;
        paths.extend(bindings.iter().map(|b| b.root.clone()));
        let tree = journal
            .spaces()
            .tree()
            .map_err(|e| AdminError::Storage(e.to_string()))?;
        let resolver = Persisted {
            bindings: bindings
                .into_iter()
                .map(|b| (b.local_id, b.decision))
                .collect(),
            aliases: registry
                .aliases()
                .map_err(|e| AdminError::Storage(e.to_string()))?
                .into_iter()
                .collect(),
            folders: BoundFolders::among(&tree, &registry)
                .map_err(|e| AdminError::Storage(e.to_string()))?,
            tree,
        };
        let row = journal
            .collections()
            .get(&address.scope())?
            .ok_or(AdminError::NoCollection)?;
        paths.retain(|cwd| {
            let path = Path::new(cwd);
            path.is_absolute()
                && path.is_dir()
                && match address {
                    Address::Local(id) => *id == local_project_id(path),
                    Address::Shared(_) => {
                        let (tree, folders) = (&resolver.tree, &resolver.folders);
                        !reviewed(tree, folders, &resolver, path, vec![row.clone()]).is_empty()
                    }
                }
        });
        Ok((paths, resolver))
    }

    fn placement(
        &self,
        address: Address,
        selected: Option<&str>,
        job: Option<i64>,
        start: Option<(u64, Start)>,
        nodes: &Nodes,
    ) -> Result<Value, AdminError> {
        let journal = self.journal()?;
        if start.is_none() {
            return journal.read_snapshot(|journal| {
                self.placement_in(journal, address, selected, job, None, nodes)
            });
        }
        self.placement_in(&journal, address, selected, job, start, nodes)
    }

    fn placement_in(
        &self,
        journal: &MemoryJournal,
        address: Address,
        selected: Option<&str>,
        mut job: Option<i64>,
        start: Option<(u64, Start)>,
        nodes: &Nodes,
    ) -> Result<Value, AdminError> {
        let (options, resolver) = self.placement_options(journal, &address)?;
        let projects: Vec<_> = options.iter().map(|p| json!({"id":p,"label":p})).collect();
        let selected = start.as_ref().map(|(_, s)| s.project.as_str()).or(selected);
        let project = match selected {
            Some(p) if options.contains(p) => p.to_owned(),
            Some(_) => {
                return Err(invalid(
                    "project",
                    "Choose a project that can see this collection.",
                ));
            }
            None if options.len() == 1 => options.iter().next().cloned().unwrap_or_default(),
            None => {
                if let Some(active) =
                    journal.active_placement_project(&address.scope(), &options)?
                {
                    active
                } else {
                    return Ok(
                        json!({"projects":projects,"project":null,"reason":"manual","changes":[],"current_reason":"manual","current_changes":[],"up_to_date":false,"review":null}),
                    );
                }
            }
        };
        let cwd = Path::new(&project);
        let catalog = if start.is_some() {
            catalog(&self.state, cwd)?
        } else {
            resolver.catalog(journal, cwd)?
        };
        let scope = address.scope();
        let focus = catalog.get(&scope).ok_or(AdminError::NoCollection)?;
        let scopes: Vec<_> = catalog.keys().cloned().collect();
        let binding = caudra_agent::projects::binding_location(cwd).0;
        let authority = journal.checkout_authority(&scopes, &binding)?;
        let mut metadata = focus.metadata();
        let (mut reason, mut changes) =
            journal.placement_reason(&focus.meta, &project, &metadata)?;
        if let Some((expected, start)) = start {
            if expected != focus.meta.revision {
                return Err(self.stale(&address, nodes));
            }
            let preview = start.preview();
            if preview && focus.mirrored {
                return Err(AdminError::ReadOnly);
            }
            let before = metadata.clone();
            if let Some(draft) = start.draft {
                if matches!(address, Address::Local(_))
                    && (draft.sensitive.is_some()
                        || draft.everywhere.is_some()
                        || draft.targets.is_some())
                {
                    return Err(invalid("draft", super::LOCAL_TEXT_ONLY));
                }
                let mut next = focus.meta.draft();
                let patch = CollectionPatch {
                    description: draft.description,
                    belongs: draft.belongs,
                    excludes: draft.excludes,
                    sensitive: draft.sensitive,
                    everywhere: draft.everywhere,
                    targets: draft
                        .targets
                        .map(|v| {
                            self.known(
                                targets(v)?,
                                draft.everywhere.unwrap_or(next.everywhere),
                                &next.targets,
                            )
                        })
                        .transpose()?,
                };
                patch.apply(&mut next);
                check(focus.meta.kind, &next)?;
                metadata = json!(next);
            }
            let mut members = focus.members.clone();
            for id in &start.remove_nodes {
                if matches!(address, Address::Local(_))
                    || !members.remove(id)
                    || start.add_nodes.contains(id)
                {
                    return Err(invalid(
                        "remove_nodes",
                        "Choose a current member to remove.",
                    ));
                }
            }
            for id in &start.add_nodes {
                if matches!(address, Address::Local(_))
                    || !nodes.get(id).is_some_and(|n| n.memory_allowed)
                {
                    return Err(invalid(
                        "add_nodes",
                        "Choose a linked node with memory access.",
                    ));
                }
                if !members.insert(id.clone()) {
                    return Err(invalid("add_nodes", "This node is already a member."));
                }
            }
            metadata["members"] = json!(members);
            if preview {
                reason = "edited".to_owned();
                changes = json!(
                    metadata
                        .as_object()
                        .into_iter()
                        .flatten()
                        .filter(|(k, v)| before.get(k) != Some(*v))
                        .map(|(k, v)| json!({"field":k,"before":before[k],"after":v}))
                        .collect::<Vec<_>>()
                );
            }
            for row in catalog.values() {
                row.place().store(&self.state, cwd)?.reconcile()?;
            }
            let spec = ReviewSpec {
                metadata,
                reason: reason.clone(),
                changes: changes.clone(),
                preview,
                add_nodes: start.add_nodes,
            };
            job = journal
                .start_placement(&focus.meta, &project, &scopes, &authority, &binding, &spec)
                .map_err(|error| match error {
                    StartError::Storage(error) => AdminError::from(error),
                    StartError::Busy(review) => AdminError::PlacementBusy(review),
                })?;
            if job.is_none() {
                return Err(AdminError::Refused(
                    "The review or its collection changed. Reload before starting another review.",
                    "stale",
                    StatusCode::CONFLICT,
                ));
            }
            // Read the committed job and current freshness just like a pinned poll.
            return self.placement(address, Some(&project), job, None, nodes);
        }
        let up_to_date = reason == "unchanged"
            && !journal.placement_dirty(&scope, &project, &scopes, &authority)?;
        if reason == "unchanged" && !up_to_date {
            reason = "manual".to_owned();
        }
        let review = journal.placement_progress(&scope, &project, job)?;
        if job.is_some() && review.is_none() {
            return Err(AdminError::Refused(
                "Review not found.",
                "not_found",
                StatusCode::NOT_FOUND,
            ));
        }
        let current_reason = reason.clone();
        let current_changes = changes.clone();
        if job.is_some()
            && let Some(spec) = review.as_ref().and_then(|r| r.spec.as_ref())
        {
            reason = spec.reason.clone();
            changes = spec.changes.clone();
        }
        Ok(
            json!({"projects":projects,"project":project,"reason":reason,"changes":changes,"review":review,"up_to_date":up_to_date,"current_reason":current_reason,"current_changes":current_changes}),
        )
    }
}

pub(crate) async fn get(admin: MemoryAdmin, id: String, q: QueryProject) -> Response {
    answered(
        blocking(None, move || {
            admin.placement(
                address(&id)?,
                q.project.as_deref(),
                q.job,
                None,
                &Nodes::new(),
            )
        })
        .await,
    )
}

pub(crate) async fn start(
    admin: MemoryAdmin,
    id: String,
    nodes: Nodes,
    guard: Option<ManageGuard>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    answered(
        blocking(guard, move || {
            let revision = collection_match(&headers)?;
            let start: Start = parsed(&body)?;
            if !start.preview() && start.policy.as_str() != Some(UNATTENDED_POLICY) {
                return Err(AdminError::Refused(
                    "Reload this page to review the current automatic move policy before starting.",
                    "placement_policy_changed",
                    StatusCode::CONFLICT,
                ));
            }
            admin.placement(address(&id)?, None, None, Some((revision, start)), &nodes)
        })
        .await,
    )
}
