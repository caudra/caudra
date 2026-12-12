//! The journal in machine-wide recording order rather than note timestamp order.

use rusqlite::params;
use serde::Serialize;
use serde_json::Value;

use super::{DREAM_ORIGIN_PREFIX, EntryOrigin, MemoryJournal, MemoryJournalError, ORIGIN_FIELD};

pub const DEFAULT_LIMIT: i64 = 50;
pub const MAX_LIMIT: i64 = 200;
pub(super) const SCAN_LIMIT: i64 = 2000;
const PRESENT: &str = "SELECT kind = 'note' FROM memory_entries
    WHERE scope=?1 AND name=?2 AND forgotten=0 ORDER BY seq DESC LIMIT 1";

const PAGE: &str = "
WITH visible(scope) AS (SELECT value FROM json_each(?1)), events AS (
SELECT e.rowid AS id, e.created_ms, e.scope, e.name, t.from_scope, e.origin, e.model,
       CASE WHEN t.to_seq IS NOT NULL THEN 'moved' WHEN e.kind='delete' THEN 'deleted'
         WHEN (SELECT prev.kind='note' AND prev.forgotten=0 FROM memory_entries prev
               WHERE prev.scope=e.scope AND prev.name=e.name AND prev.seq<e.seq
               ORDER BY prev.seq DESC LIMIT 1) THEN 'edited' ELSE 'created' END AS action,
       EXISTS (SELECT 1 FROM memory_placement_guards
               WHERE run=CAST(substr(e.origin,length(?5)+1) AS INTEGER) AND e.origin=?5||run) AS placement,
       e.forgotten=0 AND (e.scope IN visible OR coalesce(t.from_scope IN visible,0))
         AND (?3 IS NULL OR e.scope=?3 OR t.from_scope IS ?3)
         AND (e.kind!='delete' OR NOT EXISTS (
           SELECT 1 FROM memory_transfers out
           WHERE (out.from_scope,out.name,out.from_seq)=(e.scope,e.name,e.seq))) AS included
FROM memory_entries e NOT INDEXED
LEFT JOIN memory_transfers t ON (t.to_scope,t.to_seq)=(e.scope,e.seq)
WHERE e.rowid < ?2)
SELECT id,created_ms,scope,name,from_scope,origin,model,action,placement,
       included AND (?6 IS NULL OR action=?6) AND (?7 IS NULL OR ?7 IS CASE
         WHEN placement THEN 'placement' WHEN origin IN ('external','import') THEN 'operator'
         WHEN origin='synced' THEN 'synced' ELSE substr(origin,1,instr(origin,':')-1) END)
FROM events ORDER BY id DESC LIMIT ?4";

#[derive(Default)]
pub struct Filters<'a> {
    pub scope: Option<&'a str>,
    pub action: Option<&'a str>,
    pub by: Option<&'a str>,
}

impl<'a> From<Option<&'a str>> for Filters<'a> {
    fn from(scope: Option<&'a str>) -> Self {
        Self {
            scope,
            ..Self::default()
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Created,
    Edited,
    Deleted,
    Moved,
}

#[derive(Debug)]
pub struct Activity {
    pub at_ms: i64,
    pub scope: String,
    pub name: String,
    pub present: bool,
    pub action: Action,
    pub from: Option<String>,
    pub origin: EntryOrigin,
    pub model: Option<String>,
    pub placement: bool,
}

pub struct ActivityPage {
    pub entries: Vec<Activity>,
    pub next: Option<i64>,
}

impl MemoryJournal {
    /// Forget blanks rows in place, so the exclusive rowid boundary survives erasure.
    pub fn activity<'a>(
        &self,
        visible: &[String],
        filters: impl Into<Filters<'a>>,
        before: Option<i64>,
        limit: i64,
    ) -> Result<ActivityPage, MemoryJournalError> {
        let filters = filters.into();
        let visible = Value::from(visible.to_vec()).to_string();
        let limit = limit.clamp(1, MAX_LIMIT);
        let mut statement = self.connection().prepare(PAGE)?;
        let mut presence = self.connection().prepare(PRESENT)?;
        let mut rows = statement.query(params![
            visible,
            before.unwrap_or(i64::MAX),
            filters.scope,
            SCAN_LIMIT + 1,
            DREAM_ORIGIN_PREFIX,
            filters.action,
            filters.by
        ])?;
        let mut entries = Vec::new();
        let mut last = None;
        let mut scanned = 0;
        while let Some(row) = rows.next()? {
            let included = row.get::<_, bool>(9)?;
            if scanned == SCAN_LIMIT || (included && entries.len() == limit as usize) {
                return Ok(ActivityPage {
                    entries,
                    next: last,
                });
            }
            last = Some(row.get(0)?);
            scanned += 1;
            if !included {
                continue;
            }
            let from: Option<String> = row.get(4)?;
            let origin = row.get::<_, String>(5)?;
            let scope: String = row.get(2)?;
            let name: String = row.get(3)?;
            entries.push(Activity {
                at_ms: row.get(1)?,
                present: presence.query_row([&scope, &name], |r| r.get(0))?,
                scope,
                name,
                action: match row.get::<_, String>(7)?.as_str() {
                    "moved" => Action::Moved,
                    "deleted" => Action::Deleted,
                    "edited" => Action::Edited,
                    "created" => Action::Created,
                    value => {
                        return Err(MemoryJournalError::Invalid {
                            field: "action",
                            value: value.to_owned(),
                        });
                    }
                },
                from,
                origin: EntryOrigin::from_storage_name(&origin).ok_or(
                    MemoryJournalError::Invalid {
                        field: ORIGIN_FIELD,
                        value: origin,
                    },
                )?,
                model: row.get(6)?,
                placement: row.get(8)?,
            });
        }
        Ok(ActivityPage {
            entries,
            next: None,
        })
    }
}
