//! Where a session worked on a commission: the markers an assignee writes at
//! each claim, resume, release, revoke and finish, which an owner's live view
//! scopes the session's history by. Markers are for display alone and never
//! reach the model. Each is placed by its `anchor`, an id generated when it was
//! written, so every history item generated after it compares greater. Rows go
//! with their session through the schema's cascade, survive a session rewrite,
//! and a fork starts with none. Each session keeps its newest
//! [`MAX_COMMISSION_SPANS_PER_SESSION`].

use std::{fmt, str::FromStr};

use rusqlite::{Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::id::{CommissionId, ItemId, SessionId};
use crate::sessions::{SessionDatabase, SessionError, from_i64, to_i64};
use crate::workflow::{UnknownVariant, parse_column, text_enum};

/// Markers each session keeps. An insert past it drops the oldest.
pub const MAX_COMMISSION_SPANS_PER_SESSION: usize = 1000;
const SPAN_COLUMNS: &str = "anchor, commission_id, attempt, kind, at_ms";
const ANCHOR_FIELD: &str = "commission_spans.anchor";
const COMMISSION_FIELD: &str = "commission_spans.commission_id";
const KIND_FIELD: &str = "commission_spans.kind";
const AT_FIELD: &str = "commission_spans.at_ms";
const LIMIT_FIELD: &str = "commission_spans.limit";

/// Schema 58.
pub(crate) const TABLE: &str = r#"
CREATE TABLE commission_spans (
    session_id    BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    anchor        BLOB NOT NULL CHECK (length(anchor) = 16),
    commission_id TEXT NOT NULL,
    attempt       INTEGER NOT NULL CHECK (attempt >= 1),
    kind          TEXT NOT NULL CHECK (kind IN ('claim', 'resume', 'release', 'revoke', 'finish')),
    at_ms         INTEGER NOT NULL,
    PRIMARY KEY (session_id, anchor)
) STRICT, WITHOUT ROWID;
"#;

// What a marker records: the session claimed the commission, ran another turn
// on it, let it go as it closed, lost it to the hub, or settled it.
text_enum! {
    SpanKind as "commission span kind" {
        Claim = "claim",
        Resume = "resume",
        Release = "release",
        Revoke = "revoke",
        Finish = "finish",
    }
}

impl SpanKind {
    /// Whether the session works on the commission after this marker.
    pub fn opens(self) -> bool {
        matches!(self, Self::Claim | Self::Resume)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommissionSpan {
    pub anchor: ItemId,
    pub commission: CommissionId,
    pub attempt: u32,
    pub kind: SpanKind,
    pub at_ms: u64,
}

/// Where the session worked on `commission`, from `markers` oldest first: each
/// stretch from a claim or resume up to the marker that ends it, or open while
/// none did yet. A history item belongs to a stretch when its id is past the
/// start and before the end.
pub fn stretches(
    markers: &[CommissionSpan],
    commission: CommissionId,
) -> Vec<(ItemId, Option<ItemId>)> {
    let mut stretches: Vec<(ItemId, Option<ItemId>)> = Vec::new();
    let mut open = None;
    for marker in markers {
        match (marker.commission == commission, marker.kind.opens(), open) {
            (true, true, None) => open = Some(marker.anchor),
            (_, false, Some(start)) | (false, true, Some(start)) => {
                stretches.push((start, Some(marker.anchor)));
                open = None;
            }
            _ => {}
        }
    }
    stretches.extend(open.map(|start| (start, None)));
    stretches
}

/// Whether the item `id` falls within one of `stretches`.
pub fn within(stretches: &[(ItemId, Option<ItemId>)], id: ItemId) -> bool {
    stretches
        .iter()
        .any(|(start, end)| id > *start && end.is_none_or(|end| id < end))
}

impl SessionDatabase {
    /// Records `markers` of `session_id`, keeping one already recorded, then
    /// drops its oldest past [`MAX_COMMISSION_SPANS_PER_SESSION`] in the same
    /// transaction.
    pub fn insert_commission_spans(
        &self,
        session_id: SessionId,
        markers: &[CommissionSpan],
    ) -> Result<(), SessionError> {
        if markers.is_empty() {
            return Ok(());
        }
        let session_id = session_id.as_bytes().as_slice();
        let transaction =
            Transaction::new_unchecked(self.connection(), TransactionBehavior::Immediate)?;
        {
            let mut insert = transaction.prepare(&format!(
                "INSERT OR IGNORE INTO commission_spans (session_id, {SPAN_COLUMNS}) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)"
            ))?;
            for marker in markers {
                insert.execute(params![
                    session_id,
                    marker.anchor.as_bytes().as_slice(),
                    marker.commission.to_string(),
                    marker.attempt,
                    marker.kind.as_str(),
                    to_i64(marker.at_ms, AT_FIELD)?,
                ])?;
            }
        }
        transaction.execute(
            "DELETE FROM commission_spans WHERE session_id = ?1 AND anchor <= (\
                 SELECT anchor FROM commission_spans WHERE session_id = ?1 \
                 ORDER BY anchor DESC LIMIT 1 OFFSET ?2)",
            params![
                session_id,
                to_i64(MAX_COMMISSION_SPANS_PER_SESSION, LIMIT_FIELD)?
            ],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// A session's markers, oldest first.
    pub fn load_commission_spans(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<CommissionSpan>, SessionError> {
        let mut statement = self.connection().prepare(&format!(
            "SELECT {SPAN_COLUMNS} FROM commission_spans WHERE session_id = ?1 ORDER BY anchor"
        ))?;
        let mut rows = statement.query(params![session_id.as_bytes().as_slice()])?;
        let mut markers = Vec::new();
        while let Some(row) = rows.next()? {
            markers.push(read_span(row)?);
        }
        Ok(markers)
    }
}

fn read_span(row: &Row<'_>) -> Result<CommissionSpan, SessionError> {
    let anchor: Vec<u8> = row.get(0)?;
    let anchor = <[u8; 16]>::try_from(anchor.as_slice()).map_err(|_| {
        SessionError::CorruptDatabaseValue {
            field: ANCHOR_FIELD,
            reason: format!("{} bytes", anchor.len()),
        }
    })?;
    let commission: String = row.get(1)?;
    Ok(CommissionSpan {
        anchor: ItemId::from_bytes(anchor),
        commission: commission
            .parse()
            .map_err(|error| SessionError::CorruptDatabaseValue {
                field: COMMISSION_FIELD,
                reason: format!("{error}"),
            })?,
        attempt: row.get(2)?,
        kind: parse_column(row, 3, KIND_FIELD)?,
        at_ms: from_i64(row.get(4)?, AT_FIELD)?,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::StateDir;
    use crate::sessions::Session;

    const CWD: &str = "/project";
    const MODEL: &str = "test/model";
    const AT_MS: u64 = 1_767_225_600_000;
    const ATTEMPT: u32 = 1;

    fn database() -> (TempDir, SessionDatabase, SessionId) {
        let dir = TempDir::new().unwrap();
        let mut database =
            SessionDatabase::open(&StateDir::from_path(dir.path().to_path_buf())).unwrap();
        let session = Session::<Value, Value, Value>::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        (dir, database, session.id)
    }

    fn marker(commission: CommissionId, kind: SpanKind) -> CommissionSpan {
        CommissionSpan {
            anchor: ItemId::generate(),
            commission,
            attempt: ATTEMPT,
            kind,
            at_ms: AT_MS,
        }
    }

    #[test]
    fn markers_read_back_in_order_and_once() {
        let (_dir, database, session) = database();
        let commission = CommissionId::generate();
        let markers = [
            marker(commission, SpanKind::Claim),
            marker(commission, SpanKind::Resume),
            marker(commission, SpanKind::Finish),
        ];
        database.insert_commission_spans(session, &markers).unwrap();
        database
            .insert_commission_spans(session, &markers[..1])
            .unwrap();
        assert_eq!(database.load_commission_spans(session).unwrap(), markers);
    }

    #[test]
    fn markers_go_with_their_session() {
        let (_dir, mut database, session) = database();
        let commission = CommissionId::generate();
        database
            .insert_commission_spans(session, &[marker(commission, SpanKind::Claim)])
            .unwrap();
        database.delete(session, None).unwrap();
        assert!(database.load_commission_spans(session).unwrap().is_empty());
    }

    #[test_case(SpanKind::Finish ; "finish")]
    #[test_case(SpanKind::Revoke ; "revoke")]
    #[test_case(SpanKind::Release ; "release")]
    fn a_stretch_runs_from_its_claim_to_its_end(end: SpanKind) {
        let commission = CommissionId::generate();
        let before = ItemId::generate();
        let claim = marker(commission, SpanKind::Claim);
        let during = ItemId::generate();
        let ended = marker(commission, end);
        let after = ItemId::generate();
        let stretches = stretches(&[claim, ended], commission);
        assert_eq!(stretches, [(claim.anchor, Some(ended.anchor))]);
        assert_eq!(
            [before, during, after].map(|id| within(&stretches, id)),
            [false, true, false]
        );
    }

    #[test]
    fn another_commissions_markers_neither_open_nor_extend_a_stretch() {
        let (ours, theirs) = (CommissionId::generate(), CommissionId::generate());
        let claim = marker(ours, SpanKind::Claim);
        let other = marker(theirs, SpanKind::Claim);
        let other_end = marker(theirs, SpanKind::Finish);
        let resumed = marker(ours, SpanKind::Resume);
        let open = stretches(&[claim, other, other_end, resumed], ours);
        assert_eq!(
            open,
            [(claim.anchor, Some(other.anchor)), (resumed.anchor, None)]
        );
    }
}
