//! A move review binds a checkout and its effective audience, not just a pair of names.
use std::path::Path;

use caudra_agent::projects::binding_location;
use caudra_storage::memory_journal::MemoryJournal;
use caudra_storage::project_registry::{BindingState, DecidedBy};
use caudra_storage::projects::local_project_id;
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Address, AdminError, CollectionDetail, Context, MemoryAdmin, Nodes, address};

#[derive(Deserialize)]
pub(crate) struct Selection {
    from: String,
    to: String,
    project: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Review {
    pub project: String,
    pub token: String,
}

pub(super) fn changed() -> AdminError {
    AdminError::Refused(
        "The move audience changed. Review the destination again.",
        "stale_move_audience",
        StatusCode::PRECONDITION_FAILED,
    )
}

/// Called in a single read snapshot to issue the token and in *each* transfer's
/// write transaction to check it. Never call the session resolver, which can write.
pub(super) fn token(
    journal: &MemoryJournal,
    from: &Address,
    to: &Address,
    project: &str,
) -> Result<String, AdminError> {
    let cwd = Path::new(project);
    if !cwd.is_absolute() || !cwd.is_dir() || from == to || !matches!(from, Address::Shared(_)) {
        return Err(changed());
    }
    let canonical = cwd.canonicalize().map_err(|_| changed())?;
    let local = local_project_id(cwd);
    let (key, subpath) = binding_location(cwd);
    let registry = journal.project_registry();
    let binding = registry.binding(&key).map_err(|_| changed())?;
    let decision = binding
        .as_ref()
        .map(|b| &b.decision)
        .filter(|d| matches!(d.state, BindingState::Bound | BindingState::Stale));
    let effective = decision
        .and_then(|d| d.project)
        .map(|p| registry.canonical(p))
        .transpose()
        .map_err(|_| changed())?;
    let confirmed =
        effective.is_some() && decision.is_some_and(|d| d.decided_by == Some(DecidedBy::Operator));
    let scopes = [from.scope(), to.scope()];
    let mut revisions = Vec::new();
    for (address, scope) in [from, to].into_iter().zip(&scopes) {
        let row = journal.collections().get(scope)?.ok_or_else(changed)?;
        let visible = match address {
            Address::Local(id) => *id == local,
            Address::Shared(c) => {
                if journal.mirrors(c.as_str())? || (row.sensitive && !confirmed) {
                    return Err(changed());
                }
                let mut covered = row.everywhere;
                for t in &row.targets {
                    covered |= Some(registry.canonical(t.project).map_err(|_| changed())?)
                        == effective
                        && t.subpath.as_ref().is_none_or(|p| subpath.is_within(p));
                }
                covered
            }
        };
        if !visible {
            return Err(changed());
        }
        revisions.push(row.revision);
    }
    let authority = journal.placement_authority(&[
        scopes[0].clone(),
        scopes[1].clone(),
        format!("projects/{key}"),
    ])?;
    let generations = journal.collections().generations()?;
    let material = json!([
        project,
        canonical,
        local,
        key,
        subpath,
        effective,
        confirmed,
        scopes,
        revisions,
        authority,
        generations.get(&scopes[0]),
        generations.get(&scopes[1])
    ]);
    Ok(Sha256::digest(material.to_string())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

impl MemoryAdmin {
    pub(crate) fn review_move(
        &self,
        selection: Selection,
        nodes: &Nodes,
    ) -> Result<Value, AdminError> {
        let Selection { from, to, project } = selection;
        let from = address(&from)?;
        let to = address(&to)?;
        let db = self.project_database()?;
        let known = db
            .local_session_locations()
            .map_err(|e| AdminError::Storage(e.to_string()))?
            .iter()
            .any(|s| s.cwd == project)
            || db
                .project_registry()
                .bindings()
                .map_err(|e| AdminError::Storage(e.to_string()))?
                .iter()
                .any(|b| b.root == project);
        if !known {
            return Err(changed());
        }
        let mut source = self.detail(&from, nodes)?;
        let mut target = self.detail(&to, nodes)?;
        self.journal()?.read_snapshot(|journal| {
            let guard = token(journal, &from, &to, &project)?;
            let context = Context::read(journal, nodes)?;
            for (addr, CollectionDetail { collection, .. }) in
                [(&from, &mut source), (&to, &mut target)]
            {
                *collection = context.view(
                    addr,
                    self.row(journal, addr)?,
                    collection.note_count,
                    collection.tokens,
                );
            }
            Ok(json!({"token":guard,"source":source,"target":target}))
        })
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use caudra_agent::memory::store::MemoryStore;
    use caudra_storage::StateDir;
    use caudra_storage::fault::{self, Fault};
    use caudra_storage::memory_collections::{Collection, CollectionDraft, CreatedBy};
    use caudra_storage::memory_journal::{EntryOrigin, MemoryJournal};
    use caudra_storage::project_registry::{Binding, BindingState, Decision};
    use caudra_storage::spaces::GENERAL;
    use tempfile::tempdir;
    use test_case::test_case;

    use super::Review;
    use super::{AdminError, MemoryAdmin, Nodes, Selection, binding_location};
    use crate::memory_admin::{Bulk, BulkItem, BulkKind};

    #[test_case(true; "binding")]
    #[test_case(false; "membership")]
    fn reviewed_move_refuses_an_audience_change_between_transfers(rebind: bool) {
        let tmp = tempdir().unwrap();
        let checkout = tempdir().unwrap();
        let state = StateDir::from_path(tmp.path().to_owned());
        let admin = MemoryAdmin::new(state.clone());
        let other_writer = MemoryJournal::open(&state).unwrap();
        let from = Collection::new("team").unwrap();
        let to = Collection::new("ops").unwrap();
        for collection in [&from, &to] {
            other_writer
                .collections()
                .create(
                    collection,
                    &CollectionDraft {
                        everywhere: true,
                        ..CollectionDraft::default()
                    },
                    CreatedBy::Operator,
                    GENERAL,
                )
                .unwrap();
        }
        let (key, _) = binding_location(checkout.path());
        let project = checkout.path().to_str().unwrap().to_owned();
        other_writer
            .project_registry()
            .upsert_binding(&Binding {
                local_id: key.clone(),
                decision: Decision {
                    state: BindingState::Pending,
                    project: None,
                    decided_by: None,
                    candidates: vec![],
                },
                root: project.clone(),
                fingerprint: "{}".into(),
                fingerprinted_ms: 0,
                last_seen_ms: 0,
                bound_ms: None,
            })
            .unwrap();
        let source = MemoryStore::global(&state, &from).unwrap();
        let dest = MemoryStore::global(&state, &to).unwrap();
        let items = ["first.md", "second.md"]
            .into_iter()
            .map(|name| BulkItem {
                collection: from.to_string(),
                name: name.into(),
                revision: source
                    .write(name, name, &EntryOrigin::External)
                    .unwrap()
                    .unwrap(),
            })
            .collect();
        let preview = admin
            .review_move(
                Selection {
                    from: from.to_string(),
                    to: to.to_string(),
                    project: project.clone(),
                },
                &Nodes::new(),
            )
            .unwrap();
        let token = preview["token"].as_str().unwrap().to_owned();
        let catalog = admin.revision().unwrap();
        fault::at(Fault::ReviewedMoveTransferred, move || {
            if rebind {
                other_writer
                    .project_registry()
                    .forget_binding(&key)
                    .unwrap();
            } else {
                other_writer.add_sync_member("ops", "new-node").unwrap();
            }
            Ok(())
        });
        let result = admin.bulk(
            &catalog,
            Bulk {
                action: BulkKind::Move,
                to: Some(to.to_string()),
                review: Some(Review { project, token }),
                items,
            },
        );
        assert!(matches!(
            result,
            Err(AdminError::Refused(
                _,
                "stale_move_audience",
                http::StatusCode::PRECONDITION_FAILED
            ))
        ));
        assert_eq!(source.file("first.md").unwrap(), None);
        assert_eq!(dest.file("first.md").unwrap().as_deref(), Some("first.md"));
        assert_eq!(
            source.file("second.md").unwrap().as_deref(),
            Some("second.md")
        );
        assert_eq!(dest.file("second.md").unwrap(), None);
    }
}
