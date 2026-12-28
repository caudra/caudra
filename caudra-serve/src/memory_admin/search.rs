mod matching;

use std::sync::Arc;

use axum::response::Response;
use caudra_agent::memory::store::{MemoryError, project_ids_while, project_scope};
use caudra_agent::projects::kept_access;
use caudra_config::spaces::SpaceView;
use caudra_providers::tokens::estimate_tokens_cached;
use caudra_storage::id::SpaceId;
use caudra_storage::memory_collections::{
    Collection, CollectionKind, CollectionStoreError, CreatedBy,
};
use caudra_storage::memory_journal::{MemoryJournal, heading};
use caudra_storage::spaces::ItemKind;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::{
    Address, AdminError, MemoryAdmin, address, answered, blocking, bound_folders, in_inventory,
    live_files, readable,
};
use matching::{Hit, QueryMatcher};

const MAX_QUERY: usize = 200;
const DEFAULT_LIMIT: i64 = 20;
const GLOBAL_LIMIT: i64 = 50;
const SCOPED_LIMIT: i64 = 200;
const READ_BUDGET: u64 = 16 << 20;
const VISIT_BUDGET: usize = 32768;
const HASH_DIGITS: usize = 16;

#[derive(Deserialize)]
pub(crate) struct SearchQuery {
    q: Option<String>,
    collection: Option<String>,
    limit: Option<i64>,
    /// Keeps the search to what the agents of this space may use.
    space: Option<SpaceId>,
}

impl SearchQuery {
    fn text(&self) -> Result<&str, AdminError> {
        self.q
            .as_deref()
            .map(str::trim)
            .filter(|q| (1..=MAX_QUERY).contains(&q.chars().count()))
            .ok_or_else(|| AdminError::InvalidQuery {
                field: "q",
                message: format!("Enter a search of 1 to {MAX_QUERY} characters."),
            })
    }

    fn limit(&self) -> usize {
        self.limit.unwrap_or(DEFAULT_LIMIT).clamp(
            1,
            if self.collection.is_some() {
                SCOPED_LIMIT
            } else {
                GLOBAL_LIMIT
            },
        ) as usize
    }
}

#[derive(Serialize)]
struct CollectionHit {
    id: String,
    kind: CollectionKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    description: String,
    note_count: usize,
    r#match: Hit,
}

#[derive(Serialize)]
struct NoteHit {
    collection: String,
    name: String,
    heading: String,
    tokens: u64,
    updated_ms: i64,
    r#match: Hit,
}

enum Found {
    Collection(CollectionHit),
    Note(NoteHit),
}

#[derive(Default, Serialize)]
struct Results {
    collections: Vec<CollectionHit>,
    notes: Vec<NoteHit>,
    truncated: bool,
}

struct Top {
    rows: Vec<((u32, i64), Found)>,
    limit: usize,
    truncated: bool,
}

impl Top {
    fn insert(&mut self, rank: (u32, i64), row: impl FnOnce() -> Found) {
        let pos = self.rows.partition_point(|(key, _)| *key >= rank);
        if self.rows.len() == self.limit {
            self.truncated = true;
            if pos == self.limit {
                return;
            }
            self.rows.pop();
        }
        self.rows.insert(pos, (rank, row()));
    }
}

fn search(
    admin: &MemoryAdmin,
    query: SearchQuery,
    mut remaining: u64,
    mut visits: usize,
    stop: &CancellationToken,
) -> Result<Results, AdminError> {
    let mut matcher = QueryMatcher::new(query.text()?);
    let mut top = Top {
        rows: Vec::new(),
        limit: query.limit(),
        truncated: false,
    };
    let journal = admin.journal()?;
    let rows = journal.collections();
    let mut clipped = false;
    let mut visit = || {
        if stop.is_cancelled() || visits == 0 {
            clipped = true;
            false
        } else {
            visits -= 1;
            true
        }
    };
    let mut candidates = Vec::new();
    if let Some(id) = &query.collection {
        let address = address(id)?;
        let scope = address.scope();
        if let Some(meta) = rows.get(&scope)? {
            candidates.push((address, meta));
        } else {
            match &address {
                Address::Shared(c) if c == &Collection::fallback() => {
                    rows.ensure_shared(c, CreatedBy::System, None)?
                }
                Address::Local(_)
                    if admin.folder(&scope)?.exists().map_err(MemoryError::from)? =>
                {
                    rows.ensure_local(&scope)?
                }
                _ => return Err(AdminError::NoCollection),
            };
            candidates.push((address, rows.get(&scope)?.ok_or(AdminError::NoCollection)?));
        }
    } else {
        rows.ensure_shared(&Collection::fallback(), CreatedBy::System, None)?;
        for id in project_ids_while(&admin.state, &mut visit).map_err(MemoryError::from)? {
            if stop.is_cancelled() {
                return Ok(Results {
                    truncated: true,
                    ..Results::default()
                });
            }
            rows.ensure_local(&project_scope(&id))?;
        }
        if stop.is_cancelled() {
            return Ok(Results {
                truncated: true,
                ..Results::default()
            });
        }
        let metas = rows.first_rows(VISIT_BUDGET as u32 + 1)?;
        top.truncated |= metas.len() > VISIT_BUDGET;
        candidates.extend(
            metas
                .into_iter()
                .take(VISIT_BUDGET)
                .filter_map(|m| Some((Address::of_scope(&m.scope)?, m))),
        );
    }
    if let Some(space) = query.space {
        let usable = usable_in(&journal, space)?;
        candidates.retain(|(address, _)| usable(address));
    }
    'catalog: for (address, meta) in candidates {
        if remaining == 0 || !visit() {
            top.truncated = true;
            break;
        }
        let id = address.to_string();
        let folder = admin.folder(&meta.scope)?;
        let mut partial = false;
        let files = live_files(&journal, &meta.scope, &folder, || {
            let keep = visit();
            partial |= !keep;
            keep
        })?;
        let project = match &address {
            Address::Local(p) => Some(p.as_str()),
            Address::Shared(_) => None,
        };
        let collection_hit = query
            .collection
            .is_none()
            .then(|| {
                matcher.best([
                    ("name", project.map_or(id.as_str(), project_name)),
                    ("description", &meta.description),
                    ("belongs", &meta.belongs),
                    ("excludes", &meta.excludes),
                ])
            })
            .flatten();
        let mut note_count = 0;
        for file in files {
            if stop.is_cancelled() || remaining == 0 || file.size > remaining {
                top.truncated = true;
                break 'catalog;
            }
            remaining -= file.size;
            let body = readable(&folder, &file.name, file.size)?;
            if collection_hit.is_some()
                && in_inventory(&journal, &meta.scope, &file.name, body.is_some())?
            {
                note_count += 1;
            }
            let Some(body) = body else {
                continue;
            };
            let heading = heading(&body);
            if let Some((score, hit)) = matcher.note(&file.name, &heading, &body) {
                top.insert((score, file.modified_ms), || {
                    Found::Note(NoteHit {
                        collection: id.clone(),
                        name: file.name,
                        heading,
                        tokens: u64::from(estimate_tokens_cached(&body)),
                        updated_ms: file.modified_ms,
                        r#match: hit,
                    })
                });
            }
        }
        if partial {
            top.truncated = true;
            break;
        }
        if let Some((score, hit)) = collection_hit {
            top.insert((score, meta.updated_ms), || {
                Found::Collection(CollectionHit {
                    id,
                    kind: meta.kind,
                    project: project.map(str::to_owned),
                    description: meta.description,
                    note_count,
                    r#match: hit,
                })
            });
        }
    }
    let mut results = Results {
        truncated: top.truncated || clipped || stop.is_cancelled(),
        ..Results::default()
    };
    for (_, row) in top.rows {
        match row {
            Found::Collection(c) => results.collections.push(c),
            Found::Note(n) => results.notes.push(n),
        }
    }
    Ok(results)
}

/// Whether the agents of `space` may use a collection.
fn usable_in(
    journal: &MemoryJournal,
    space: SpaceId,
) -> Result<impl Fn(&Address) -> bool, AdminError> {
    let holder = journal.spaces().check_holder(space);
    holder.map_err(CollectionStoreError::from)?;
    let (folders, tree) = bound_folders(journal)?;
    let view = SpaceView::of(space, Arc::new(tree))
        .map_err(|refusal| AdminError::Storage(refusal.to_string()))?;
    Ok(move |address: &Address| match address {
        Address::Shared(collection) => view.sees(ItemKind::Memory, collection.as_str()),
        Address::Local(project) => kept_access(&view, folders.keeper(project, None)).is_some(),
    })
}

pub(crate) async fn get(admin: MemoryAdmin, query: SearchQuery) -> Response {
    let stop = CancellationToken::new();
    let _guard = stop.clone().drop_guard();
    answered(
        blocking(None, move || {
            search(&admin, query, READ_BUDGET, VISIT_BUDGET, &stop)
        })
        .await,
    )
}

fn project_name(id: &str) -> &str {
    id.rsplit_once('-')
        .filter(|(_, suffix)| {
            suffix.len() == HASH_DIGITS
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .map_or(id, |(name, _)| name)
}

#[cfg(test)]
mod tests {
    use super::{AdminError, READ_BUDGET, SearchQuery, VISIT_BUDGET, search};
    use crate::memory_admin::{Address, BODY_READS, MemoryAdmin, Nodes};
    use caudra_agent::memory::store::{MemoryStore, collection_dir};
    use caudra_agent::projects::{bind, unbind};
    use caudra_storage::StateDir;
    use caudra_storage::id::SpaceId;
    use caudra_storage::memory_collections::{Collection, CollectionDraft, CreatedBy};
    use caudra_storage::memory_journal::EntryOrigin;
    use caudra_storage::project_registry::{DecidedBy, LOCAL_NODE, ProjectKind};
    use caudra_storage::projects::local_project_id;
    use caudra_storage::spaces::{Access, GENERAL, ItemKind};
    use std::{collections::BTreeSet, fs, time::Instant};
    use tempfile::tempdir;
    use test_case::test_case;
    use tokio_util::sync::CancellationToken;

    const SPACE: &str = "Client";
    const OTHER_SPACE: &str = "Release";
    const LENT: &str = "lent";
    const ACTOR: &str = "test";

    /// The notes that a space may not use match better, so they would come
    /// first and fill the limit.
    #[test]
    fn a_space_finds_only_what_it_may_use() {
        let root = tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let state = StateDir::from_path(root.join("state"));
        let admin = MemoryAdmin::new(state.clone());
        let journal = admin.journal().unwrap();
        let (registry, spaces) = (journal.project_registry(), journal.spaces());
        let [space, other] = [SPACE, OTHER_SPACE].map(|name| spaces.made(name));
        let shared = |name: &str, home: SpaceId| {
            let collection = Collection::new(name).unwrap();
            let draft = CollectionDraft::default();
            journal
                .collections()
                .create(&collection, &draft, CreatedBy::Operator, home)
                .unwrap();
            MemoryStore::global(&state, &collection).unwrap()
        };
        let local = |name: &str, home: Option<SpaceId>| {
            let folder = root.join(name);
            fs::create_dir(&folder).unwrap();
            match home {
                Some(home) => {
                    let project = registry
                        .create(name, ProjectKind::Folder, LOCAL_NODE, false)
                        .unwrap()
                        .id;
                    registry.place(project, home).unwrap();
                    bind(&state, &folder, project, DecidedBy::Operator).unwrap();
                }
                None => unbind(&state, &folder).unwrap(),
            }
            let id = local_project_id(&folder);
            MemoryStore::project(&state, &id).unwrap().unwrap()
        };
        let usable = [
            shared("own", space),
            shared(LENT, other),
            local("client", Some(space)),
            local("client/inside", None),
        ];
        let kept_from_it = [
            shared("release", other),
            shared("habits", GENERAL),
            local("product", Some(other)),
            local("apart", None),
        ];
        spaces
            .share(ItemKind::Memory, LENT, space, Some(Access::Read), ACTOR)
            .unwrap();
        for (stores, name) in [(&usable, "note.md"), (&kept_from_it, "needle.md")] {
            for store in stores {
                store.write(name, "needle", &EntryOrigin::External).unwrap();
            }
        }

        let query = SearchQuery {
            q: Some("needle".into()),
            collection: None,
            limit: Some(usable.len() as i64),
            space: Some(space),
        };
        let stop = CancellationToken::new();
        let found = search(&admin, query, READ_BUDGET, VISIT_BUDGET, &stop).unwrap();

        let searched: BTreeSet<_> = found
            .notes
            .into_iter()
            .map(|note| note.collection)
            .collect();
        let usable = usable.map(|store| Address::of_scope(store.scope()).unwrap().to_string());
        assert_eq!(searched, BTreeSet::from(usable));
        assert!(!found.truncated);
    }

    #[test_case("needle"; "one_inventory")]
    fn memory_inventory_distinguishes_unreadable_notes_and_caches_reads(q: &str) {
        let root = tempdir().unwrap();
        let state = StateDir::from_path(root.path().to_owned());
        let c = Collection::new(q).unwrap();
        let store = MemoryStore::global(&state, &c).unwrap();
        let dir = collection_dir(&state, &c);
        store.write("was-text", q, &EntryOrigin::External).unwrap();
        fs::write(dir.join("was-text"), [0xff]).unwrap();
        fs::write(dir.join("never-text"), [0xff]).unwrap();
        fs::write(dir.join("still-text"), q).unwrap();
        let admin = MemoryAdmin::new(state);
        let nodes = Nodes::new();
        BODY_READS.set(0);
        admin.assignments().unwrap();
        assert_eq!(BODY_READS.get(), 0);
        let detail = admin.detail(&Address::Shared(c.clone()), &nodes).unwrap();
        assert_eq!(detail.notes.len(), 2);
        assert_eq!(detail.collection.note_count, 2);
        assert_eq!(
            detail
                .notes
                .iter()
                .find(|n| n.name == "was-text")
                .unwrap()
                .tokens,
            0
        );
        BODY_READS.set(0);
        let catalog = admin.catalog(&nodes).unwrap();
        let view = catalog.collections.iter().find(|v| v.id == q).unwrap();
        assert_eq!(
            (view.note_count, view.tokens),
            (2, detail.collection.tokens)
        );
        admin.detail(&Address::Shared(c), &nodes).unwrap();
        assert_eq!(BODY_READS.get(), 0);
        let result = search(
            &admin,
            SearchQuery {
                q: Some(q.into()),
                collection: None,
                limit: None,
                space: None,
            },
            READ_BUDGET,
            VISIT_BUDGET,
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(result.collections[0].note_count, 2);
        assert_eq!(result.notes.len(), 1);
        assert_eq!(result.notes[0].name, "still-text");
    }

    #[test_case(2000; "two_thousand_notes")]
    #[ignore = "debug latency measurement"]
    fn memory_search_timings(count: usize) {
        let root = tempdir().unwrap();
        let state = StateDir::from_path(root.path().to_owned());
        let collection = Collection::fallback();
        let dir = collection_dir(&state, &collection);
        fs::create_dir_all(&dir).unwrap();
        for i in 0..count {
            let body = format!(
                "# Release {i}\n{}",
                "Release verification notes and regression coverage.\n".repeat(40)
            );
            fs::write(dir.join(format!("note-{i}.md")), body).unwrap();
        }
        MemoryStore::global(&state, &collection)
            .unwrap()
            .reconcile()
            .unwrap();
        let admin = MemoryAdmin::new(state);
        let nodes = Nodes::new();
        for run in ["cold", "warm"] {
            let start = Instant::now();
            assert_eq!(
                admin.catalog(&nodes).unwrap().collections[0].note_count,
                count
            );
            eprintln!("{run} catalog: {:?}", start.elapsed());
        }
        let start = Instant::now();
        assert_eq!(
            admin
                .detail(&Address::Shared(collection), &nodes)
                .unwrap()
                .notes
                .len(),
            count
        );
        eprintln!("detail: {:?}", start.elapsed());
        let start = Instant::now();
        assert_eq!(
            search(
                &admin,
                SearchQuery {
                    q: Some("release verification".into()),
                    collection: None,
                    limit: None,
                    space: None,
                },
                READ_BUDGET,
                VISIT_BUDGET,
                &CancellationToken::new()
            )
            .unwrap()
            .notes
            .len(),
            20
        );
        eprintln!("search: {:?}", start.elapsed());
    }

    #[test_case(5, 1, true; "budget_exhausted")]
    #[test_case(10, 2, false; "budget_fits")]
    fn search_read_budget(remaining: u64, shown: usize, truncated: bool) {
        let root = tempdir().unwrap();
        let state = StateDir::from_path(root.path().to_owned());
        let collection = Collection::fallback();
        let dir = collection_dir(&state, &collection);
        fs::create_dir_all(&dir).unwrap();
        for name in ["a.md", "b.md"] {
            fs::write(dir.join(name), "found").unwrap();
        }
        let query = SearchQuery {
            q: Some("found".into()),
            collection: Some(collection.to_string()),
            limit: None,
            space: None,
        };
        let result = search(
            &MemoryAdmin::new(state),
            query,
            remaining,
            VISIT_BUDGET,
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!((result.notes.len(), result.truncated), (shown, truncated));
    }

    #[test_case(true; "cancelled")]
    #[test_case(false; "entry_limited")]
    fn search_stops_before_reading_bodies(cancelled: bool) {
        let root = tempdir().unwrap();
        let state = StateDir::from_path(root.path().to_owned());
        let c = Collection::fallback();
        let dir = collection_dir(&state, &c);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("found.md"), "found").unwrap();
        let stop = CancellationToken::new();
        if cancelled {
            stop.cancel();
        }
        BODY_READS.set(0);
        let results = search(
            &MemoryAdmin::new(state),
            SearchQuery {
                q: Some("found".into()),
                collection: Some(c.to_string()),
                limit: None,
                space: None,
            },
            READ_BUDGET,
            if cancelled { VISIT_BUDGET } else { 1 },
            &stop,
        )
        .unwrap();
        assert!(results.truncated);
        assert!(results.notes.is_empty());
        assert_eq!(BODY_READS.get(), 0);
    }

    #[test_case(true, 400, 200; "scoped")]
    #[test_case(false, 400, 50; "unscoped")]
    #[test_case(true, -10, 1; "minimum")]
    fn limit(scoped: bool, asked: i64, expected: usize) {
        assert_eq!(
            SearchQuery {
                q: None,
                collection: scoped.then(String::new),
                limit: Some(asked),
                space: None,
            }
            .limit(),
            expected
        );
    }

    #[test_case(None; "absent")]
    #[test_case(Some("  ".to_owned()); "empty")]
    #[test_case(Some("é".repeat(201)); "long")]
    fn refuses_invalid_query(q: Option<String>) {
        assert!(matches!(
            SearchQuery {
                q,
                collection: None,
                limit: None,
                space: None,
            }
            .text(),
            Err(AdminError::InvalidQuery { field: "q", .. })
        ));
    }
}
