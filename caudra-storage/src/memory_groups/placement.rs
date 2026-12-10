//! Revalidate the complete reviewed transfer, not just whichever surviving
//! edit rows the caller found. This runs under the final filesystem-effect
//! transaction for application, approval and undo, including whole-run undo.
use super::{BodyChange, Ledger, Moved, ScopedGroup};
use crate::memory_collections::Collection;
use crate::memory_journal::{MemoryJournalError, body_hash};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeMap;

fn run(ledger: &Ledger) -> Option<i64> {
    match ledger {
        Ledger::Applied { run_id, .. } => Some(*run_id),
        Ledger::Accepted { edits } | Ledger::Reverted { edits, .. } => {
            edits.first().map(|(r, _)| *r)
        }
        _ => None,
    }
}
pub(super) fn protected(db: &Connection, ledger: &Ledger) -> rusqlite::Result<bool> {
    let Some(run) = run(ledger) else {
        return Ok(false);
    };
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM memory_placement_guards WHERE run=?1)",
        [run],
        |r| r.get(0),
    )
}

fn address(scope: &str, name: &str) -> String {
    if Collection::from_scope(scope).is_some() {
        format!("{scope}/{name}")
    } else {
        name.to_owned()
    }
}

pub(super) fn may_propose(
    db: &Connection,
    parts: &[(&str, &super::ChangeGroup)],
) -> Result<bool, MemoryJournalError> {
    let Some((_, first)) = parts.first() else {
        return Ok(false);
    };
    if !protected(db, &first.ledger)? {
        for (_, group) in parts.iter().skip(1) {
            if protected(db, &group.ledger)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let Ledger::Applied { run_id, op, .. } = &first.ledger else {
        return Ok(false);
    };
    let Some((source,destination,name,digest))=db.query_row("SELECT source,destination,name,image_hash FROM memory_placement_moves WHERE run=?1 AND op=?2",params![run_id,op],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,Vec<u8>>(3)?))).optional()? else{return Ok(false)};
    if parts.len() != 2 {
        return Ok(false);
    }
    let mut sides = 0;
    for (scope, group) in parts {
        let Ledger::Applied {
            run_id: r,
            op: o,
            edits,
            ..
        } = &group.ledger
        else {
            return Ok(false);
        };
        let [edit] = edits.as_slice() else {
            return Ok(false);
        };
        if r != run_id || o != op || edit.path != address(scope, &name) || edit.target != "memory" {
            return Ok(false);
        }
        sides |= match (&edit.before, &edit.after) {
            (Some(raw), None) if *scope == source && body_hash(raw).as_slice() == digest => 1,
            (None, Some(raw)) if *scope == destination && body_hash(raw).as_slice() == digest => 2,
            _ => return Ok(false),
        };
    }
    Ok(sides == 3)
}

pub(super) fn intact(
    db: &Connection,
    parts: &[ScopedGroup<'_>],
    moves: &[Moved],
) -> Result<bool, MemoryJournalError> {
    let mut verified = BTreeMap::<(i64, i64), (Moved, u8)>::new();
    let mut ordinary = false;
    for part in parts {
        if let Ledger::Accepted { edits } | Ledger::Reverted { edits, .. } = &part.group.ledger
            && edits.windows(2).any(|e| e[0].0 != e[1].0)
        {
            return Ok(false);
        }
        if !protected(db, &part.group.ledger)? {
            ordinary = true;
            continue;
        }
        let Some(run) = run(&part.group.ledger) else {
            return Ok(false);
        };
        let undo = matches!(part.group.ledger, Ledger::Reverted { .. });
        let len = match &part.group.ledger {
            Ledger::Applied { edits, .. } => edits.len(),
            Ledger::Accepted { edits } | Ledger::Reverted { edits, .. } => edits.len(),
            _ => return Ok(false),
        };
        if len == 0 || len != part.group.changes.len() {
            return Ok(false);
        }
        for (i, change) in part.group.changes.iter().enumerate() {
            let path = address(part.scope, &change.name);
            let (op, before, after) = match &part.group.ledger {
                Ledger::Applied { op, edits, .. } => {
                    let e = &edits[i];
                    if e.target != "memory" || e.path != path {
                        return Ok(false);
                    }
                    // The worker cannot turn a preview into an unattended write,
                    // or transfer a mirror's files as if it were the owning hub.
                    let allowed: bool = db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM memory_placement_items p
                         JOIN memory_placement_jobs j ON j.id=p.job
                         WHERE p.run=?1 AND p.op=?2 AND j.preview=0 AND json_extract(j.spec,'$.policy')=?4)
                         AND NOT EXISTS(SELECT 1 FROM memory_sync_accepted
                         WHERE active=1 AND 'global/'||collection=?3)",
                        params![run, op, part.scope, crate::memory_placement::UNATTENDED_POLICY],
                        |r| r.get(0),
                    )?;
                    if !allowed {
                        return Ok(false);
                    }
                    (*op, e.before.clone(), e.after.clone())
                }
                Ledger::Accepted { edits } | Ledger::Reverted { edits, .. } => {
                    let row=db.query_row("SELECT op,before,after FROM learning_edits WHERE run_id=?1 AND seq=?2 AND path=?3 AND target='memory' AND reverted_ms IS NULL AND ((?4 AND (proposal IS NULL OR proposal='accepted')) OR (NOT ?4 AND proposal='open'))",params![run,edits[i].1,path,undo],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<String>>(2)?))).optional()?;
                    let Some((op, before, after)) = row else {
                        return Ok(false);
                    };
                    let count: i64 = db.query_row(
                        "SELECT count(*) FROM learning_edits WHERE run_id=?1 AND op=?2",
                        params![run, op],
                        |r| r.get(0),
                    )?;
                    if count != 2 {
                        return Ok(false);
                    }
                    (op, before, after)
                }
                _ => return Ok(false),
            };
            let pair=db.query_row("SELECT source,destination,name,image_hash,source_seq FROM memory_placement_moves WHERE run=?1 AND op=?2",params![run,op],|r| Ok((Moved{from:r.get(0)?,to:r.get(1)?,name:r.get(2)?},r.get::<_,Vec<u8>>(3)?,r.get::<_,i64>(4)?))).optional()?;
            let Some((mut movement, digest, source_seq)) = pair else {
                return Ok(false);
            };
            let original = match (before, after) {
                (Some(body), None) if part.scope == movement.from => body,
                (None, Some(body)) if part.scope == movement.to => body,
                _ => return Ok(false),
            };
            if body_hash(&original).as_slice() != digest {
                return Ok(false);
            }
            if matches!(part.group.ledger, Ledger::Accepted { .. })
                && !db.query_row(
                    "SELECT coalesce(max(seq)=?3,0) FROM memory_entries WHERE scope=?1 AND name=?2",
                    params![movement.from, movement.name, source_seq],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Ok(false);
            }
            if undo {
                std::mem::swap(&mut movement.from, &mut movement.to);
            }
            if movement.name != change.name || !moves.contains(&movement) {
                return Ok(false);
            }
            let image = part.images.get(&change.name);
            let bit = match (&change.body, image) {
                (BodyChange::Remove, Some(Some(raw)))
                    if part.scope == movement.from && body_hash(raw).as_slice() == digest =>
                {
                    1
                }
                (BodyChange::Write(raw), Some(None))
                    if part.scope == movement.to && body_hash(raw).as_slice() == digest =>
                {
                    2
                }
                _ => return Ok(false),
            };
            let (_, bits) = verified.entry((run, op)).or_insert((movement, 0));
            if *bits & bit != 0 {
                return Ok(false);
            }
            *bits |= bit;
        }
    }
    Ok(verified.is_empty()
        || (!ordinary
            && verified.len() == moves.len()
            && verified.values().all(|(_, bits)| *bits == 3)))
}

#[cfg(test)]
mod tests {
    use crate::{StateDir, learning::LearningStore, memory_journal::MemoryJournal};
    use rusqlite::params;
    use tempfile::tempdir;

    #[test]
    fn placement_review_inspection_pins_edits_and_relevant_binding_state() {
        let dir = tempdir().unwrap();
        let state = StateDir::from_path(dir.path().into());
        let reader = LearningStore::open(&state).unwrap();
        let other = MemoryJournal::open(&state).unwrap();
        let scope = "projects/nested-session";
        let scopes = vec![scope.to_owned()];
        other.collections().ensure_local(scope).unwrap();
        let authority = other.checkout_authority(&scopes, "selected").unwrap();
        let run = reader
            .begin_placement("repo", "worker", 10, 60000, 0, "cwd")
            .unwrap()
            .unwrap()
            .id;
        assert_eq!(
            reader.placement_context(run).unwrap(),
            Some(("cwd".into(), vec![]))
        );
        let db = other.connection();
        db.execute("INSERT INTO project_bindings(local_id,state,fingerprint,root,fingerprinted_ms,last_seen_ms) VALUES('unrelated','pending','','/other',1,1)",[]).unwrap();
        db.execute(
            "INSERT INTO project_aliases VALUES('unrelated-alias','other')",
            [],
        )
        .unwrap();
        assert_eq!(
            other.checkout_authority(&scopes, "selected").unwrap(),
            authority
        );
        db.execute(
            "UPDATE memory_placement_guards SET scopes=json_array(?2),authority=?3,binding='selected' WHERE run=?1",
            params![run, scope, authority],
        )
        .unwrap();
        let edits=reader.inspect_edits(run,||{
            let visible=reader.placement_context(run).unwrap()==Some(("cwd".into(),scopes.clone()));
            db.execute("INSERT INTO project_bindings(local_id,state,fingerprint,root,fingerprinted_ms,last_seen_ms) VALUES('selected','pending','','/selected',1,1)",[]).unwrap();
            db.execute("INSERT INTO learning_edits(run_id,seq,op,target,path,after,evidence) VALUES (?1,0,0,'memory','secret.md','private','[]')",[run]).unwrap();
            visible
        }).unwrap().unwrap();
        assert!(edits.is_empty());
        assert!(reader.placement_context(run).unwrap().unwrap().1.is_empty());
    }
}
