//! Durable placement worklists. Only addresses and journal sequence numbers are
//! queued; note bodies remain in their normal journal. A dream's ledger and its
//! move/proposal checkpoint commit together, including across a process crash.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::memory_collections::{CollectionMeta, CreatedBy};
use crate::memory_journal::{LIVE, MemoryJournal, MemoryJournalError};

pub(crate) const TABLES: &str = r#"
CREATE TABLE memory_placement_original (
 scope TEXT PRIMARY KEY REFERENCES memory_collections(scope) ON DELETE CASCADE,
 metadata TEXT NOT NULL
) STRICT;
CREATE TABLE memory_placement_jobs (
 id INTEGER PRIMARY KEY AUTOINCREMENT, scope TEXT NOT NULL REFERENCES memory_collections(scope) ON DELETE CASCADE,
 project TEXT NOT NULL, scopes TEXT NOT NULL, authority TEXT NOT NULL, spec TEXT NOT NULL,
 preview INTEGER NOT NULL, status TEXT NOT NULL
) STRICT;
CREATE INDEX memory_placement_project ON memory_placement_jobs(project,status);
CREATE INDEX memory_placement_focus ON memory_placement_jobs(scope,project,id);
CREATE TABLE memory_placement_items (
 job INTEGER NOT NULL REFERENCES memory_placement_jobs(id) ON DELETE CASCADE,
 source TEXT NOT NULL, name TEXT NOT NULL, seq INTEGER NOT NULL, result TEXT,
 run INTEGER, op INTEGER, PRIMARY KEY(job,source,name)
) STRICT;
CREATE INDEX memory_placement_batch ON memory_placement_items(job,result);
CREATE INDEX memory_placement_op ON memory_placement_items(run,op) WHERE run IS NOT NULL;
CREATE TABLE memory_placement_guards (
 run INTEGER PRIMARY KEY REFERENCES learning_runs(id) ON DELETE CASCADE,
 project TEXT NOT NULL, scopes TEXT NOT NULL, authority TEXT NOT NULL, binding TEXT
) STRICT;
CREATE TABLE memory_placement_moves (
 run INTEGER NOT NULL REFERENCES memory_placement_guards(run) ON DELETE CASCADE,
 op INTEGER NOT NULL, source TEXT NOT NULL, destination TEXT NOT NULL, name TEXT NOT NULL,
 source_seq INTEGER NOT NULL, image_hash BLOB NOT NULL, PRIMARY KEY(run,op)
) STRICT;
CREATE INDEX memory_placement_move_source ON memory_placement_moves(source,name);
CREATE INDEX memory_placement_move_destination ON memory_placement_moves(destination,name);
"#;

const WRITE: &str = "memory placement review";
pub const BATCH: i64 = 6;
const ACTIVE: &str = "status IN ('queued','running')";
const PINNED_PREVIEWS: i64 = 8;
// Persist the consent policy on new real jobs only. Old proposals and their
// inspection/undo guards remain valid; old worklists confer no new authority.
pub const UNATTENDED_POLICY: &str = "configured-audience-v1";

/// A fingerprint of exactly the visible rows (not their housekeeping counters),
/// sharing grants and project bindings. Also checked *inside* the move transaction.
fn authority(db: &Connection, scopes: &str, binding: Option<&str>) -> rusqlite::Result<String> {
    let rows:String=db.query_row("WITH bindings AS (SELECT * FROM project_bindings WHERE local_id=?2 OR (?2 IS NULL AND 'projects/'||local_id IN (SELECT value FROM json_each(?1)))) SELECT json_array(?2,
        (SELECT json_group_array(json_array(scope,created_ms,description,belongs,excludes,sensitive,everywhere,targets,deleting) ORDER BY scope) FROM memory_collections WHERE scope IN (SELECT value FROM json_each(?1))),
        (SELECT json_group_array(json_array(collection,node,epoch) ORDER BY collection,node) FROM memory_sync_members WHERE 'global/'||collection IN (SELECT value FROM json_each(?1))),
        (SELECT json_group_array(json_array(collection,hub,generation,active) ORDER BY collection) FROM memory_sync_accepted WHERE 'global/'||collection IN (SELECT value FROM json_each(?1))),
        (SELECT json_group_array(json_array(local_id,project_id,state,decided_by,root) ORDER BY local_id) FROM bindings),
        (WITH RECURSIVE relevant(id) AS (
            SELECT project_id FROM bindings
            UNION SELECT json_extract(t.value,'$.project') FROM memory_collections c,json_each(c.targets) t WHERE c.scope IN (SELECT value FROM json_each(?1))
            UNION SELECT a.project_id FROM project_aliases a JOIN relevant r ON a.alias=r.id
         ) SELECT json_group_array(json_array(alias,project_id) ORDER BY alias) FROM project_aliases WHERE alias IN relevant))", params![scopes,binding], |row| row.get(0))?;
    Ok(Sha256::digest(rows.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub(crate) fn guard_holds(db: &Connection, run: i64) -> rusqlite::Result<bool> {
    let guard = db
        .query_row(
            "SELECT scopes, authority,binding FROM memory_placement_guards WHERE run=?1",
            [run],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?;
    match guard {
        None => Ok(true),
        Some((scopes, saved, Some(binding))) => {
            Ok(authority(db, &scopes, Some(&binding))? == saved)
        }
        Some(_) => Ok(false),
    }
}

/// A pending move is not authority over a different project's local scope,
/// even if its same-named note happens to have exactly the same body.
pub(crate) fn scope_holds(db: &Connection, run: i64, scope: &str) -> rusqlite::Result<bool> {
    db.query_row("SELECT NOT EXISTS(SELECT 1 FROM memory_placement_guards WHERE run=?1 AND ?2 NOT IN (SELECT value FROM json_each(scopes)))",params![run,scope],|r|r.get(0))
}

/// A claim/hash is not enough if a note changed away and back, acquiring
/// different provenance. The queued source version must still be the latest.
pub(crate) fn item_holds(db: &Connection, run: i64, op: i64) -> rusqlite::Result<bool> {
    db.query_row("SELECT NOT EXISTS(SELECT 1 FROM memory_placement_guards WHERE run=?1) OR EXISTS(SELECT 1 FROM memory_placement_items p JOIN memory_placement_jobs j ON j.id=p.job WHERE p.run=?1 AND p.op=?2 AND j.status='running' AND p.seq=(SELECT max(seq) FROM memory_entries WHERE scope=p.source AND name=p.name))",params![run,op],|r|r.get(0))
}

pub(crate) fn record_effect(
    db: &Connection,
    run: i64,
    op: i64,
    proposal: bool,
) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE memory_placement_items SET result=?3 WHERE run=?1 AND op=?2 AND result IS NULL",
        params![run, op, if proposal { "proposed" } else { "moved" }],
    )?;
    Ok(())
}

pub(crate) fn remember_original(db: &Connection, meta: &CollectionMeta) -> rusqlite::Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO memory_placement_original(scope,metadata)
         SELECT ?1,json_set(?2,'$.members',json_group_array(node ORDER BY node))
         FROM memory_sync_members WHERE 'global/'||collection=?1",
        params![meta.scope, json!(meta.draft()).to_string()],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewSpec {
    pub metadata: Value,
    pub changes: Value,
    pub reason: String,
    pub add_nodes: Vec<String>,
    pub preview: bool,
}

pub struct Work {
    pub id: i64,
    pub scope: String,
    pub spec: ReviewSpec,
}

#[derive(Debug, thiserror::Error, Serialize)]
#[error(
    "Review {id} is {status}. Open that review and let the learner finish it before starting a different review."
)]
pub struct ActiveReview {
    pub id: i64,
    pub status: String,
    pub preview: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Busy(#[from] ActiveReview),
    #[error(transparent)]
    Storage(#[from] MemoryJournalError),
}

impl From<rusqlite::Error> for StartError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

#[derive(Debug)]
pub struct Item {
    pub source: String,
    pub name: String,
    pub seq: i64,
}

#[derive(Debug, Serialize)]
pub struct Progress {
    pub id: i64,
    pub preview: bool,
    #[serde(skip)]
    pub spec: Option<ReviewSpec>,
    pub status: String,
    pub total: i64,
    pub reviewed: i64,
    pub moved: i64,
    pub proposed: i64,
    pub skipped: i64,
    pub failed: i64,
}

fn parse<T: serde::de::DeserializeOwned>(s: String) -> Result<T, MemoryJournalError> {
    serde_json::from_str(&s).map_err(|e| MemoryJournalError::Invalid {
        field: "placement checkpoint",
        value: e.to_string(),
    })
}

impl MemoryJournal {
    pub fn bind_placement_move(
        &self,
        run: i64,
        op: i64,
        source: &str,
        destination: &str,
        name: &str,
        raw: &str,
    ) -> Result<bool, MemoryJournalError> {
        let tx = self.begin_write(WRITE)?;
        if !guard_holds(&tx, run)?
            || !item_holds(&tx, run, op)?
            || !scope_holds(&tx, run, destination)?
            || source == destination
        {
            return Ok(false);
        }
        let inserted=tx.execute("INSERT INTO memory_placement_moves SELECT run,op,source,?3,name,seq,?6 FROM memory_placement_items WHERE run=?1 AND op=?2 AND source=?4 AND name=?5 AND result IS NULL",params![run,op,destination,source,name,crate::memory_journal::body_hash(raw)])?;
        tx.commit()?;
        Ok(inserted == 1)
    }
    pub fn placement_authority(&self, scopes: &[String]) -> Result<String, MemoryJournalError> {
        Ok(authority(
            self.connection(),
            &json!(scopes).to_string(),
            None,
        )?)
    }
    pub fn checkout_authority(
        &self,
        scopes: &[String],
        binding: &str,
    ) -> Result<String, MemoryJournalError> {
        Ok(authority(
            self.connection(),
            &json!(scopes).to_string(),
            Some(binding),
        )?)
    }

    /// Previous completed metadata takes precedence over the first operator edit.
    pub fn placement_reason(
        &self,
        row: &CollectionMeta,
        project: &str,
        metadata: &Value,
    ) -> Result<(String, Value), MemoryJournalError> {
        let db = self.connection();
        let completed: Option<String> = db.query_row("SELECT json_extract(spec,'$.metadata') FROM memory_placement_jobs WHERE scope=?1 AND project=?2 AND preview=0 AND status='completed' ORDER BY id DESC LIMIT 1",params![row.scope,project],|r|r.get(0)).optional()?;
        let reviewed = completed.is_some();
        let before: Option<Value> = match completed {
            Some(s) => Some(parse(s)?),
            None => db
                .query_row(
                    "SELECT metadata FROM memory_placement_original WHERE scope=?1",
                    [&row.scope],
                    |r| r.get(0),
                )
                .optional()?
                .map(parse)
                .transpose()?,
        };
        let new = before.is_none() && row.created_by == CreatedBy::Operator;
        let mut changes = Vec::new();
        if let Some(fields) = metadata.as_object() {
            for (field, after) in fields {
                let old = before.as_ref().and_then(|v| v.get(field));
                if (new || before.is_some()) && old != Some(after) {
                    changes.push(json!({"field":field,"before":old,"after":after}));
                }
            }
        }
        Ok((
            if new {
                "new"
            } else if !changes.is_empty() {
                "edited"
            } else if reviewed {
                "unchanged"
            } else {
                "manual"
            }
            .to_owned(),
            json!(changes),
        ))
    }

    pub fn active_placement_project(
        &self,
        scope: &str,
        candidates: &BTreeSet<String>,
    ) -> Result<Option<String>, MemoryJournalError> {
        Ok(self.connection().query_row(&format!("SELECT project FROM memory_placement_jobs WHERE scope=?1 AND project IN (SELECT value FROM json_each(?2)) AND preview=0 AND {ACTIVE} AND json_extract(spec,'$.policy')=?3 ORDER BY id DESC LIMIT 1"), params![scope,json!(candidates).to_string(),UNATTENDED_POLICY], |row| row.get(0)).optional()?)
    }

    pub fn placement_progress(
        &self,
        scope: &str,
        project: &str,
        job: Option<i64>,
    ) -> Result<Option<Progress>, MemoryJournalError> {
        Ok(self.connection().query_row(&format!("SELECT id,preview,
            CASE WHEN {ACTIVE} AND preview=0 AND json_extract(spec,'$.policy') IS NOT ?4 THEN 'stale' ELSE status END,
            count(i.name) FILTER(WHERE result IS NOT 'inherited'),count(result) FILTER(WHERE result IS NOT 'inherited'),count(*) FILTER(WHERE result='moved'),count(*) FILTER(WHERE result='proposed'),count(*) FILTER(WHERE result='skipped'),count(*) FILTER(WHERE result='failed'),spec FROM memory_placement_jobs j LEFT JOIN memory_placement_items i ON job=id WHERE scope=?1 AND project=?2 AND ((?3 IS NULL AND preview=0) OR id=?3) GROUP BY id ORDER BY id DESC LIMIT 1"),params![scope,project,job,UNATTENDED_POLICY],|r|Ok(Progress{id:r.get(0)?,preview:r.get(1)?,status:r.get(2)?,total:r.get(3)?,reviewed:r.get(4)?,moved:r.get(5)?,proposed:r.get(6)?,skipped:r.get(7)?,failed:r.get(8)?,spec:serde_json::from_str(&r.get::<_,String>(9)?).ok()})).optional()?)
    }

    pub fn placement_dirty(
        &self,
        scope: &str,
        project: &str,
        scopes: &[String],
        authority: &str,
    ) -> Result<bool, MemoryJournalError> {
        Ok(self.connection().query_row(&format!("SELECT NOT EXISTS(SELECT 1 FROM memory_placement_jobs j WHERE j.id=(SELECT MAX(id) FROM memory_placement_jobs WHERE scope=?1 AND project=?2 AND preview=0 AND status='completed') AND json_extract(spec,'$.policy')=?5 AND authority=?3 AND scopes=?4 AND NOT EXISTS(SELECT 1 FROM memory_entries WHERE scope IN (SELECT value FROM json_each(?4)) AND {LIVE} AND NOT EXISTS(SELECT 1 FROM memory_placement_items p WHERE p.job=j.id AND p.source=memory_entries.scope AND p.name=memory_entries.name AND p.seq=memory_entries.seq AND p.result IN ('kept','inherited'))))"),params![scope,project,authority,json!(scopes).to_string(),UNATTENDED_POLICY],|r|r.get(0))?)
    }

    pub fn start_placement(
        &self,
        row: &CollectionMeta,
        project: &str,
        scopes: &[String],
        expected_authority: &str,
        binding: &str,
        spec: &ReviewSpec,
    ) -> Result<Option<i64>, StartError> {
        let tx = self.begin_write(WRITE)?;
        let scopes = json!(scopes).to_string();
        if authority(&tx,&scopes,Some(binding))?!=expected_authority || !tx.query_row("SELECT EXISTS(SELECT 1 FROM memory_collections WHERE scope=?1 AND revision=?2 AND deleting=0)",params![row.scope,i64::try_from(row.revision).unwrap_or(-1)],|r|r.get::<_,bool>(0))? { return Ok(None); }
        let previous=tx.query_row("SELECT id,json_extract(spec,'$.policy') IS ?3 FROM memory_placement_jobs WHERE scope=?1 AND project=?2 AND preview=0 AND status='completed' ORDER BY id DESC LIMIT 1",params![row.scope,project,UNATTENDED_POLICY],|r|Ok((r.get::<_,i64>(0)?, r.get::<_,bool>(1)?))).optional()?;
        let mut stored = json!(spec);
        if !spec.preview {
            stored["policy"] = json!(UNATTENDED_POLICY);
        }
        let spec_json = stored.to_string();
        tx.execute(&format!("UPDATE memory_placement_jobs SET status='stale' WHERE scope=?1 AND project=?2 AND {ACTIVE} AND preview=0 AND json_extract(spec,'$.policy') IS NOT ?3"), params![row.scope, project, UNATTENDED_POLICY])?;
        let active = tx.query_row(
            &format!("SELECT spec,authority,id,status,preview,scopes FROM memory_placement_jobs WHERE scope=?1 AND project=?2 AND {ACTIVE}"),
            params![row.scope,project],
            |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?, ActiveReview { id:r.get(2)?, status:r.get(3)?, preview:r.get(4)? }, r.get::<_,String>(5)?)),
        ).optional()?;
        let superseded = if let Some((old, guard, active, old_scopes)) = active {
            if active.preview
                && old == spec_json
                && guard == expected_authority
                && old_scopes == scopes
            {
                return Ok(Some(active.id));
            }
            let replace = if active.preview {
                active.status == "queued"
            } else {
                !spec.preview && old != spec_json
            };
            if !replace {
                return Err(active.into());
            }
            tx.execute(
                "UPDATE memory_placement_jobs SET status='superseded' WHERE id=?1",
                [active.id],
            )?;
            Some(active.id)
        } else {
            None
        };
        // Recent terminal previews can still be polled by another tab. Their worklists
        // preserve counts, but must never contribute to a real job's baseline.
        tx.execute(
            "DELETE FROM memory_placement_jobs WHERE scope=?1 AND project=?2 AND id IS NOT ?3 AND id IS NOT ?6
             AND (preview=1 OR json_extract(spec,'$.policy')=?5)
             AND status NOT IN ('running','queued') AND id NOT IN (
                 SELECT id FROM memory_placement_jobs WHERE scope=?1 AND project=?2
                 AND preview=1 AND status NOT IN ('running','queued') ORDER BY id DESC LIMIT ?4)",
            params![
                row.scope,
                project,
                previous.map(|(id, _)| id),
                PINNED_PREVIEWS,
                UNATTENDED_POLICY, superseded
            ],
        )?;
        tx.execute("INSERT INTO memory_placement_jobs(scope,project,scopes,authority,spec,preview,status) VALUES (?1,?2,?3,?4,?5,?6,'queued')",params![row.scope,project,scopes,expected_authority,spec_json,spec.preview])?;
        let job = tx.last_insert_rowid();
        // Only a completed real review with identical rules/catalog can pay for
        // this version. Never inherit skipped, failed or changed versions.
        let baseline = previous.and_then(|(id, current)| {
            (current && !spec.preview && spec.reason == "unchanged").then_some(id)
        });
        tx.execute(&format!("INSERT INTO memory_placement_items(job,source,name,seq) SELECT ?1,e.scope,e.name,e.seq FROM memory_entries e WHERE e.scope IN (SELECT value FROM json_each(?2)) AND {} AND NOT EXISTS(SELECT 1 FROM memory_placement_items p JOIN memory_placement_jobs j ON j.id=p.job WHERE j.id=?3 AND j.authority=?4 AND p.source=e.scope AND p.name=e.name AND p.seq=e.seq AND p.result IN ('kept','inherited'))", LIVE.replace("memory_entries.scope","e.scope").replace("memory_entries.name","e.name")),params![job,scopes,baseline,expected_authority])?;
        // Carry paid-for versions forward without counting them in the progress bar.
        if let Some(baseline) = baseline {
            tx.execute(&format!("INSERT OR IGNORE INTO memory_placement_items(job,source,name,seq,result) SELECT ?1,p.source,p.name,p.seq,'inherited' FROM memory_placement_items p JOIN memory_placement_jobs j ON j.id=p.job WHERE j.id=?2 AND j.authority=?3 AND p.result IN ('kept','inherited') AND EXISTS(SELECT 1 FROM memory_entries WHERE scope=p.source AND seq=p.seq AND {LIVE})"),params![job,baseline,expected_authority])?;
        }
        tx.commit()?;
        Ok(Some(job))
    }

    pub fn pending_placement(&self, project: &str) -> Result<Option<Work>, MemoryJournalError> {
        self.connection().query_row(&format!("SELECT id,scope,spec FROM memory_placement_jobs WHERE project=?1 AND {ACTIVE} ORDER BY id LIMIT 1"),[project],|r| Ok((r.get(0)?,r.get(1)?,r.get::<_,String>(2)?))).optional()?.map(|(id,scope,s)|Ok(Work{id,scope,spec:parse(s)?})).transpose()
    }

    pub fn stale_placement(&self, id: i64) -> Result<(), MemoryJournalError> {
        self.write_one(
            WRITE,
            "UPDATE memory_placement_jobs SET status='stale' WHERE id=?1 AND status IN ('queued','running')",
            [id],
        )?;
        Ok(())
    }

    /// Called only under the project's learning lease. A new process may take
    /// any remaining rows once the old worker's lease expires.
    pub fn placement_batch(
        &self,
        id: i64,
        run: i64,
        scopes: &[String],
        binding: &str,
    ) -> Result<Vec<Item>, MemoryJournalError> {
        let tx = self.begin_write(WRITE)?;
        let scopes = json!(scopes).to_string();
        let auth = authority(&tx, &scopes, Some(binding))?;
        let ok=tx.execute(&format!("UPDATE memory_placement_jobs SET status='running' WHERE id=?1 AND scopes=?2 AND authority=?3 AND {ACTIVE} AND (preview=1 OR json_extract(spec,'$.policy')=?4)"),params![id,scopes,auth,UNATTENDED_POLICY])?;
        if ok == 0 {
            tx.execute("UPDATE memory_placement_jobs SET status='stale' WHERE id=?1 AND status IN ('queued','running')",[id])?;
            tx.commit()?;
            return Ok(vec![]);
        }
        tx.execute(
            "INSERT INTO memory_placement_guards SELECT ?1,project,?2,?3,?5 FROM memory_placement_jobs WHERE id=?4 ON CONFLICT(run) DO UPDATE SET scopes=excluded.scopes,authority=excluded.authority,binding=excluded.binding WHERE project=excluded.project",
            params![run, scopes, auth,id,binding],
        )?;
        // A move made by this sweep paid for both endpoints. Inherit the arrival
        // only at the exact journal sequence the atomic transfer recorded.
        tx.execute(&format!("INSERT OR REPLACE INTO memory_placement_items(job,source,name,seq,result) SELECT ?1,t.to_scope,t.name,t.to_seq,'inherited' FROM memory_transfers t JOIN memory_placement_items p ON p.job=?1 AND p.source=t.from_scope AND p.name=t.name AND p.result='moved' JOIN memory_entries arrival ON arrival.scope=t.to_scope AND arrival.seq=t.to_seq AND arrival.origin='dream:'||p.run WHERE EXISTS(SELECT 1 FROM memory_entries WHERE scope=t.to_scope AND seq=t.to_seq AND {LIVE})"),[id])?;
        tx.execute(&format!("INSERT INTO memory_placement_items(job,source,name,seq) SELECT ?1,scope,name,seq FROM memory_entries WHERE scope IN (SELECT value FROM json_each(?2)) AND {LIVE} ON CONFLICT(job,source,name) DO UPDATE SET seq=excluded.seq,result=NULL,run=NULL,op=NULL WHERE memory_placement_items.seq<>excluded.seq"),params![id,scopes])?;
        let items:Vec<_>=tx.prepare("SELECT source,name,seq FROM memory_placement_items WHERE job=?1 AND result IS NULL ORDER BY source,name LIMIT ?2")?.query_map(params![id,BATCH],|r| Ok(Item{source:r.get(0)?,name:r.get(1)?,seq:r.get(2)?}))?.collect::<Result<_,_>>()?;
        for (op, item) in items.iter().enumerate() {
            tx.execute("UPDATE memory_placement_items SET run=?4,op=?5 WHERE job=?1 AND source=?2 AND name=?3",params![id,item.source,item.name,run,i64::try_from(op).unwrap_or(-1)])?;
        }
        if items.is_empty() {
            tx.execute(
                "UPDATE memory_placement_jobs SET status='completed' WHERE id=?1",
                [id],
            )?;
        }
        tx.commit()?;
        Ok(items)
    }

    pub fn placement_result(
        &self,
        run: i64,
        op: usize,
        result: &str,
    ) -> Result<(), MemoryJournalError> {
        self.write_one(
            WRITE,
            "UPDATE memory_placement_items SET result=?3 WHERE run=?1 AND op=?2 AND result IS NULL",
            params![run, i64::try_from(op).unwrap_or(-1), result],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{BATCH, ReviewSpec, StartError, guard_holds, item_holds};
    use crate::{
        StateDir,
        learning::{DREAM, LearningStore},
        memory_collections::CollectionPatch,
        memory_journal::{EntryOrigin, JournalChange, MemoryJournal},
    };
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    const SCOPE: &str = "projects/example";
    const PROJECT: &str = "/example";
    const SUPERSEDED: &str = "superseded";

    #[test_case(false ; "queued")]
    #[test_case(true ; "running")]
    fn placement_only_supersedes_a_different_unattended_spec(running: bool) {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().into());
        let journal = MemoryJournal::open(&state).unwrap();
        journal.collections().ensure_local(SCOPE).unwrap();
        let row = journal.collections().get(SCOPE).unwrap().unwrap();
        let scopes = vec![SCOPE.to_owned()];
        let auth = journal.checkout_authority(&scopes, PROJECT).unwrap();
        let start = |spec: &ReviewSpec| {
            journal.start_placement(&row, PROJECT, &scopes, &auth, PROJECT, spec)
        };
        let mut spec = ReviewSpec {
            metadata: json!({}),
            changes: json!([]),
            reason: "manual".into(),
            preview: false,
            add_nodes: vec![],
        };
        write(&journal, "note.md", "original");
        let old = start(&spec).unwrap().unwrap();
        let learning = LearningStore::open(&state).unwrap();
        let run = learning
            .begin_placement(PROJECT, "worker", 1, 10000, 0, PROJECT)
            .unwrap()
            .unwrap()
            .id;
        if running {
            assert_eq!(
                journal
                    .placement_batch(old, run, &scopes, PROJECT)
                    .unwrap()
                    .len(),
                1
            );
            assert!(item_holds(journal.connection(), run, 0).unwrap());
        }
        assert!(matches!(start(&spec), Err(StartError::Busy(active)) if active.id == old));
        spec.metadata = json!({"belongs":"new rule"});
        let new = start(&spec).unwrap().unwrap();
        assert_ne!(old, new);
        assert!(
            journal
                .placement_batch(old, run, &scopes, PROJECT)
                .unwrap()
                .is_empty()
        );
        if running {
            assert!(!item_holds(journal.connection(), run, 0).unwrap());
        }
        assert_eq!(
            journal
                .placement_progress(SCOPE, PROJECT, Some(old))
                .unwrap()
                .unwrap()
                .status,
            SUPERSEDED
        );
        assert_eq!(journal.pending_placement(PROJECT).unwrap().unwrap().id, new);
    }

    fn write(j: &MemoryJournal, name: &str, body: &str) {
        j.append(
            SCOPE,
            JournalChange::Note {
                name: name.into(),
                body: body.into(),
                created_ms: 1,
                provenance: Default::default(),
            },
            &EntryOrigin::External,
            || Ok(()),
        )
        .unwrap();
    }

    #[test_case("queued", true ; "old_queue_cannot_resume")]
    #[test_case("running", true ; "partially_proposed_job_cannot_resume")]
    #[test_case("running", false ; "fresh_start_can_replace_old_running_job")]
    #[test_case("completed", false ; "legacy_proposals_and_inherited_outcomes_need_fresh_review")]
    fn placement_review_does_not_upgrade_old_consent(status: &str, resume: bool) {
        use crate::learning::Proposal;
        use rusqlite::params;
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().into());
        let j = MemoryJournal::open(&state).unwrap();
        j.collections().ensure_local(SCOPE).unwrap();
        let row = j.collections().get(SCOPE).unwrap().unwrap();
        let scopes = vec![SCOPE.to_owned()];
        let auth = j.checkout_authority(&scopes, PROJECT).unwrap();
        let learning = LearningStore::open(&state).unwrap();
        let run = learning
            .begin_placement(PROJECT, "worker", 1, 10000, 0, PROJECT)
            .unwrap()
            .unwrap()
            .id;
        for name in ["offer.md", "another.md"] {
            write(&j, name, "original");
        }
        // The serialized spec written by a pre-policy server had no policy field.
        let old =
            r#"{"metadata":{},"reason":"unchanged","changes":[],"preview":false,"add_nodes":[]}"#;
        let db = j.connection();
        db.execute("INSERT INTO memory_placement_jobs(scope,project,scopes,authority,spec,preview,status) VALUES (?1,?2,?3,?4,?5,0,?6)", params![SCOPE,PROJECT,json!(scopes).to_string(),auth,old,status]).unwrap();
        let legacy = db.last_insert_rowid();
        db.execute("INSERT INTO memory_placement_items(job,source,name,seq,result) SELECT ?1,scope,name,seq,CASE WHEN ?2='queued' THEN NULL WHEN name='offer.md' THEN 'proposed' WHEN ?2='completed' THEN 'inherited' END FROM memory_entries", params![legacy,status]).unwrap();
        if status != "queued" {
            db.execute("INSERT INTO learning_edits(run_id,seq,op,target,path,before,evidence,proposal) VALUES (?1,0,0,'memory','offer.md','original','[]','open')", [run]).unwrap();
        }
        let history = || {
            j.placement_progress(SCOPE, PROJECT, Some(legacy))
                .unwrap()
                .unwrap()
        };
        let visible = if status == "completed" {
            status
        } else {
            "stale"
        };
        let counts = |p: &super::Progress| (p.total, p.reviewed, p.proposed, p.moved);
        let before = history();
        assert_eq!(before.status, visible);
        assert_eq!(before.proposed, i64::from(status != "queued"));
        assert_eq!(
            j.placement_progress(SCOPE, PROJECT, None)
                .unwrap()
                .unwrap()
                .status,
            visible
        );
        assert_eq!(
            db.query_row(
                "SELECT status FROM memory_placement_jobs WHERE id=?1",
                [legacy],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            status
        );
        if resume {
            assert!(
                j.placement_batch(legacy, run, &scopes, PROJECT)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                j.placement_progress(SCOPE, PROJECT, Some(legacy))
                    .unwrap()
                    .unwrap()
                    .status,
                "stale"
            );
        }
        assert!(j.placement_dirty(SCOPE, PROJECT, &scopes, &auth).unwrap());
        let spec = serde_json::from_str(old).unwrap();
        let fresh = j
            .start_placement(&row, PROJECT, &scopes, &auth, PROJECT, &spec)
            .unwrap()
            .unwrap();
        assert_ne!(fresh, legacy);
        assert_eq!(history().status, visible);
        assert_eq!(counts(&history()), counts(&before));
        assert_eq!(
            j.placement_batch(fresh, run, &scopes, PROJECT)
                .unwrap()
                .len(),
            2
        );
        if status != "queued" {
            assert_eq!(
                learning.edits(run).unwrap()[0].proposal,
                Some(Proposal::Open)
            );
        }
    }

    #[test]
    fn placement_review_resumes_and_rechecks_changed_notes_but_not_internal_revisions() {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().into());
        let journal = MemoryJournal::open(&state).unwrap();
        journal.collections().ensure_local(SCOPE).unwrap();
        let row = journal.collections().get(SCOPE).unwrap().unwrap();
        let scopes = vec![SCOPE.to_owned()];
        let auth = journal.checkout_authority(&scopes, PROJECT).unwrap();
        let mut metadata = json!(row.draft());
        metadata["members"] = json!([]);
        let spec = ReviewSpec {
            metadata: metadata.clone(),
            changes: json!([]),
            reason: "manual".into(),
            preview: false,
            add_nodes: vec![],
        };
        for i in 0..BATCH + 2 {
            write(&journal, &format!("{i}.md"), "original");
        }
        assert!(
            journal
                .start_placement(&row, PROJECT, &scopes, &auth, PROJECT, &spec)
                .unwrap()
                .is_some()
        );
        let learning = LearningStore::open(&state).unwrap();
        let run = || {
            learning
                .begin(PROJECT, "worker", 1, 10000, 0, DREAM, None)
                .unwrap()
                .unwrap()
                .id
        };
        let work = journal.pending_placement(PROJECT).unwrap().unwrap();
        let first = run();
        assert_eq!(
            journal
                .placement_batch(work.id, first, &scopes, PROJECT)
                .unwrap()
                .len() as i64,
            BATCH
        );
        journal.placement_result(first, 0, "kept").unwrap();
        drop(journal);
        let journal = MemoryJournal::open(&state).unwrap();
        assert_eq!(
            journal
                .placement_progress(SCOPE, PROJECT, None)
                .unwrap()
                .unwrap()
                .reviewed,
            1
        );
        assert_eq!(
            journal.pending_placement(PROJECT).unwrap().unwrap().id,
            work.id
        );
        write(&journal, "0.md", "changed");
        for expected in [BATCH, 2, 0] {
            let id = run();
            let items = journal
                .placement_batch(work.id, id, &scopes, PROJECT)
                .unwrap();
            assert_eq!(items.len() as i64, expected);
            for idx in 0..items.len() {
                journal.placement_result(id, idx, "kept").unwrap();
            }
        }
        assert!(
            !journal
                .placement_dirty(SCOPE, PROJECT, &scopes, &auth)
                .unwrap()
        );
        assert_eq!(
            journal
                .placement_reason(&row, PROJECT, &metadata)
                .unwrap()
                .0,
            "unchanged"
        );
        let patch = CollectionPatch {
            belongs: Some("only fixtures".into()),
            ..Default::default()
        };
        let edited = journal
            .collections()
            .update(SCOPE, row.revision, &patch, true)
            .unwrap();
        let mut next = json!(edited.draft());
        next["members"] = json!([]);
        assert_eq!(
            journal.placement_reason(&edited, PROJECT, &next).unwrap().1,
            json!([{"field":"belongs","before":"","after":"only fixtures"}])
        );
        assert!(!guard_holds(journal.connection(), first).unwrap());
        let reverted = journal
            .collections()
            .update(
                SCOPE,
                edited.revision,
                &CollectionPatch {
                    belongs: Some(String::new()),
                    ..Default::default()
                },
                true,
            )
            .unwrap();
        assert_eq!(
            journal
                .placement_reason(&reverted, PROJECT, &metadata)
                .unwrap()
                .0,
            "unchanged"
        );
        write(&journal, "z.md", "new");
        assert!(
            journal
                .placement_dirty(SCOPE, PROJECT, &scopes, &auth)
                .unwrap()
        );
        assert!(
            journal
                .start_placement(
                    &reverted,
                    PROJECT,
                    &scopes,
                    &auth,
                    PROJECT,
                    &ReviewSpec {
                        reason: "unchanged".into(),
                        ..spec
                    }
                )
                .unwrap()
                .is_some()
        );
        assert_eq!(
            journal
                .placement_progress(SCOPE, PROJECT, None)
                .unwrap()
                .unwrap()
                .total,
            1
        );
    }
}
