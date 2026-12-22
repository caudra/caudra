use rusqlite::{OptionalExtension, Row, params};

use super::lifecycle::{bump, required};
use super::{
    BootPurpose, ComputerKind, ComputerStore, Lifecycle, LifecycleError, parse_computer_id,
};
use crate::id::{ComputerId, NodeId};
use crate::sessions::{from_i64, id_from_row, to_i64};

const BINDING: &str = "computer node";
const COMPUTER: &str = "computer_nodes.computer_id";
const REVISION: &str = "computer_nodes.revision";
const BOOT: &str = "computer_lifecycles.boot";
const EXPIRY: &str = "computer_nodes.expires_at";
const REVOCATION_BATCH: i64 = 128;
const COLUMNS: &str = "computer_id, hub, host, revision, expires_at, archive_sha256";

pub(crate) const TABLES: &str = r#"
CREATE TABLE computer_nodes (
    computer_id    TEXT PRIMARY KEY,
    hub            BLOB NOT NULL CHECK (length(hub) = 16),
    host           BLOB NOT NULL CHECK (length(host) = 16),
    revision       INTEGER NOT NULL CHECK (revision > 0),
    expires_at     INTEGER,
    archive_sha256 BLOB NOT NULL CHECK (length(archive_sha256) = 32),
    revoked        INTEGER NOT NULL DEFAULT 0 CHECK (revoked IN (0, 1))
) STRICT;
CREATE INDEX computer_nodes_pending ON computer_nodes (hub, host, computer_id) WHERE revoked = 1;
CREATE TRIGGER computer_node_removed AFTER DELETE ON computers BEGIN
    UPDATE computer_nodes SET revoked = 1 WHERE computer_id = OLD.computer_id;
END;
CREATE TRIGGER computer_node_discarded AFTER UPDATE OF intent, deadline_ms ON computer_lifecycles
WHEN NEW.intent = 'discard' OR NEW.deadline_ms IS NOT OLD.deadline_ms BEGIN
    UPDATE computer_nodes SET revoked = 1 WHERE computer_id = NEW.computer_id;
END;
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputerNode {
    pub computer: ComputerId,
    pub hub: NodeId,
    pub host: NodeId,
    pub revision: u64,
    pub expires_at: Option<u64>,
    pub archive_sha256: [u8; 32],
}

fn node(row: &Row<'_>) -> Result<ComputerNode, LifecycleError> {
    Ok(ComputerNode {
        computer: parse_computer_id(&row.get::<_, String>(0)?, COMPUTER)?,
        hub: id_from_row(row, 1)?,
        host: id_from_row(row, 2)?,
        revision: from_i64(row.get(3)?, REVISION)?,
        expires_at: row
            .get::<_, Option<i64>>(4)?
            .map(|end| from_i64(end, EXPIRY))
            .transpose()?,
        archive_sha256: row.get(5)?,
    })
}

impl ComputerStore {
    pub fn enroll_node(
        &mut self,
        reviewed: &Lifecycle,
        hub: NodeId,
        host: NodeId,
        archive_sha256: [u8; 32],
        now: u64,
    ) -> Result<ComputerNode, LifecycleError> {
        let transaction = self.immediate()?;
        let id = reviewed.computer;
        let state = required(&transaction, id)?;
        let expires_at = state.launch.deadline_ms;
        if state != *reviewed
            || state.pending.is_some()
            || state.kind == ComputerKind::Draft
            || state.boot_purpose != BootPurpose::Normal
            || state.kind == ComputerKind::Disposable && expires_at.is_none()
            || expires_at.is_some_and(|end| end <= now)
        {
            return Err(LifecycleError::Changed(BINDING));
        }
        let revision = bump(&transaction, id, state.revision)?;
        let inserted = transaction.execute(
            "INSERT INTO computer_nodes (computer_id, hub, host, revision, expires_at, archive_sha256) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(computer_id) DO NOTHING",
            params![id.to_string(), hub.as_bytes().as_slice(), host.as_bytes().as_slice(),
                to_i64(revision, REVISION)?, expires_at.map(|end| to_i64(end, EXPIRY)).transpose()?, archive_sha256],
        )?;
        if inserted != 1 {
            return Err(LifecycleError::Changed(BINDING));
        }
        transaction.commit()?;
        Ok(ComputerNode {
            computer: id,
            hub,
            host,
            revision,
            expires_at,
            archive_sha256,
        })
    }

    pub fn node_enrollment(&self, id: ComputerId) -> Result<Option<ComputerNode>, LifecycleError> {
        self.database
            .connection()
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM computer_nodes WHERE computer_id = ?1 AND revoked = 0"
            ))?
            .query_row([id.to_string()], |row| Ok(node(row)))
            .optional()?
            .transpose()
    }

    pub fn enrolled_nodes(
        &self,
        hub: NodeId,
        host: NodeId,
    ) -> Result<Vec<ComputerNode>, LifecycleError> {
        let mut query = self.database.connection().prepare_cached(&format!(
            "SELECT {COLUMNS} FROM computer_nodes WHERE hub = ?1 AND host = ?2 AND revoked = 0"
        ))?;
        let mut rows = query.query(params![
            hub.as_bytes().as_slice(),
            host.as_bytes().as_slice()
        ])?;
        let mut nodes = Vec::new();
        while let Some(row) = rows.next()? {
            nodes.push(node(row)?);
        }
        Ok(nodes)
    }

    pub fn node_for_boot(
        &self,
        id: ComputerId,
        boot: u64,
        now: u64,
    ) -> Result<Option<ComputerNode>, LifecycleError> {
        self.database
            .connection()
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM computer_nodes n WHERE computer_id = ?1 AND revoked = 0 \
             AND (expires_at IS NULL OR expires_at > ?2) AND EXISTS (\
                 SELECT 1 FROM computer_lifecycles l WHERE l.computer_id = n.computer_id \
                 AND boot = ?3 AND boot_purpose = 'normal' AND intent IS NULL \
                 AND kind <> 'draft' AND deadline_ms IS n.expires_at)"
            ))?
            .query_row(
                params![id.to_string(), to_i64(now, EXPIRY)?, to_i64(boot, BOOT)?],
                |row| Ok(node(row)),
            )
            .optional()?
            .transpose()
    }

    pub fn node_candidates(
        &self,
        hub: NodeId,
        host: NodeId,
        now: u64,
    ) -> Result<Vec<(ComputerNode, String, u64)>, LifecycleError> {
        let mut query = self.database.connection().prepare_cached(
            "SELECT n.computer_id, n.hub, n.host, n.revision, n.expires_at, n.archive_sha256, c.name, l.boot \
             FROM computer_nodes n JOIN computer_lifecycles l USING(computer_id) JOIN computers c USING(computer_id) \
             WHERE n.hub = ?1 AND n.host = ?2 AND n.revoked = 0 AND (n.expires_at IS NULL OR n.expires_at > ?3) \
             AND l.boot_purpose = 'normal' AND l.intent IS NULL AND l.kind <> 'draft' AND l.deadline_ms IS n.expires_at"
        )?;
        let mut rows = query.query(params![
            hub.as_bytes().as_slice(),
            host.as_bytes().as_slice(),
            to_i64(now, EXPIRY)?
        ])?;
        let mut candidates = Vec::new();
        while let Some(row) = rows.next()? {
            candidates.push((node(row)?, row.get(6)?, from_i64(row.get(7)?, BOOT)?));
        }
        Ok(candidates)
    }

    pub fn stage_node_archive(
        &mut self,
        reviewed: &Lifecycle,
        binding: &ComputerNode,
        digest: [u8; 32],
        now: u64,
    ) -> Result<(), LifecycleError> {
        let transaction = self.immediate()?;
        let id = binding.computer;
        let state = required(&transaction, id)?;
        if state != *reviewed
            || state.pending.is_some()
            || state.kind == ComputerKind::Draft
            || state.launch.deadline_ms != binding.expires_at
            || binding.expires_at.is_some_and(|end| end <= now)
        {
            return Err(LifecycleError::Changed(BINDING));
        }
        let changed = transaction.execute(
            "UPDATE computer_nodes SET archive_sha256 = ?1 WHERE computer_id = ?2 AND hub = ?3 \
             AND host = ?4 AND revision = ?5 AND archive_sha256 = ?6 AND revoked = 0",
            params![
                digest,
                id.to_string(),
                binding.hub.as_bytes().as_slice(),
                binding.host.as_bytes().as_slice(),
                to_i64(binding.revision, REVISION)?,
                binding.archive_sha256
            ],
        )?;
        if changed != 1 {
            return Err(LifecycleError::Changed(BINDING));
        }
        if digest != binding.archive_sha256 {
            bump(&transaction, id, state.revision)?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn revoke_node(&mut self, binding: &ComputerNode) -> Result<(), LifecycleError> {
        self.change_revocation(binding, false)
    }

    pub fn acknowledge_node_revocation(
        &mut self,
        binding: &ComputerNode,
    ) -> Result<(), LifecycleError> {
        self.change_revocation(binding, true)
    }

    fn change_revocation(
        &mut self,
        binding: &ComputerNode,
        acknowledged: bool,
    ) -> Result<(), LifecycleError> {
        let statement = if acknowledged {
            "DELETE FROM computer_nodes WHERE revoked = 1 AND"
        } else {
            "UPDATE computer_nodes SET revoked = 1 WHERE"
        };
        let changed = self.database.connection().execute(
            &format!("{statement} computer_id = ?1 AND hub = ?2 AND host = ?3 AND revision = ?4"),
            params![
                binding.computer.to_string(),
                binding.hub.as_bytes().as_slice(),
                binding.host.as_bytes().as_slice(),
                to_i64(binding.revision, REVISION)?
            ],
        )?;
        if changed != 1 {
            return Err(LifecycleError::Changed(BINDING));
        }
        Ok(())
    }

    pub fn pending_node_revocations(
        &mut self,
        hub: NodeId,
        host: NodeId,
        now: u64,
    ) -> Result<Vec<ComputerNode>, LifecycleError> {
        let now = to_i64(now, EXPIRY)?;
        let scope = params![hub.as_bytes().as_slice(), host.as_bytes().as_slice(), now];
        if !self.database.connection().query_row(
            "SELECT EXISTS(SELECT 1 FROM computer_nodes WHERE hub = ?1 AND host = ?2 AND (revoked = 1 OR expires_at <= ?3))",
            scope,
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(Vec::new());
        }
        let transaction = self.immediate()?;
        transaction.execute(
            "UPDATE computer_nodes SET revoked = 1 WHERE hub = ?1 AND host = ?2 AND revoked = 0 AND expires_at <= ?3",
            scope,
        )?;
        let pending = transaction
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM computer_nodes WHERE hub = ?1 AND host = ?2 AND revoked = 1 \
             ORDER BY computer_id LIMIT ?3"
            ))?
            .query_and_then(
                params![
                    hub.as_bytes().as_slice(),
                    host.as_bytes().as_slice(),
                    REVOCATION_BATCH
                ],
                node,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        transaction.commit()?;
        Ok(pending)
    }
}

#[cfg(test)]
mod tests {
    use std::slice;

    use test_case::test_case;

    use crate::StateDir;
    use crate::computers::tests::{claim, fixture, record};
    use crate::computers::{BootPurpose, ComputerStore, Intent, Launch, Origin};
    use crate::id::NodeId;

    const NAME: &str = "dev";
    const ARCHIVE: [u8; 32] = [7; 32];
    const NOW: u64 = 10;
    const END: u64 = 20;

    #[test_case(true; "discard_claim")]
    #[test_case(false; "cli_removal")]
    fn offline_revocations_survive_reopen_and_name_reuse(discard: bool) {
        let (temp, mut store) = fixture();
        let vm = record(NAME);
        let id = vm.id;
        store.insert(&vm).unwrap();
        let hub = NodeId::generate();
        let host = NodeId::generate();
        let state = store.lifecycle(id).unwrap().unwrap();
        let binding = store.enroll_node(&state, hub, host, ARCHIVE, NOW).unwrap();
        if discard {
            store
                .begin(id, binding.revision, Intent::Discard, &claim())
                .unwrap();
            assert_eq!(
                store.pending_node_revocations(hub, host, NOW).unwrap(),
                slice::from_ref(&binding)
            );
        }
        assert!(store.remove_if(NAME, id).unwrap());
        drop(store);
        let mut store = ComputerStore::open(&StateDir::from_path(temp.path().to_owned())).unwrap();
        let replacement = record(NAME);
        store.insert(&replacement).unwrap();
        assert_eq!(
            store
                .node_for_boot(replacement.id, state.boot, NOW)
                .unwrap(),
            None
        );
        assert!(
            store
                .pending_node_revocations(host, hub, NOW)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store.pending_node_revocations(hub, host, NOW).unwrap(),
            slice::from_ref(&binding)
        );
        store.acknowledge_node_revocation(&binding).unwrap();
        assert!(
            store
                .pending_node_revocations(hub, host, NOW)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn maintenance_suspends_a_binding_and_old_acks_cannot_remove_a_new_one() {
        let (_temp, mut store) = fixture();
        let vm = record(NAME);
        let id = vm.id;
        store.insert(&vm).unwrap();
        let hub = NodeId::generate();
        let state = store.lifecycle(id).unwrap().unwrap();
        let binding = store.enroll_node(&state, hub, hub, ARCHIVE, NOW).unwrap();
        assert!(store.enroll_node(&state, hub, hub, ARCHIVE, NOW).is_err());
        let maintenance = store
            .begin_start(id, binding.revision, &claim(), BootPurpose::Maintenance)
            .unwrap();
        let revision = store.finish(&maintenance, true).unwrap();
        assert!(store.node_candidates(hub, hub, NOW).unwrap().is_empty());
        assert_eq!(
            store.node_for_boot(id, maintenance.boot, NOW).unwrap(),
            None
        );
        let normal = store
            .begin_start(id, revision, &claim(), BootPurpose::Normal)
            .unwrap();
        assert_eq!(store.node_for_boot(id, normal.boot, NOW).unwrap(), None);
        assert!(store.node_candidates(hub, hub, NOW).unwrap().is_empty());
        store.finish(&normal, true).unwrap();
        assert_eq!(
            store.node_candidates(hub, hub, NOW).unwrap(),
            [(binding.clone(), NAME.to_owned(), normal.boot)]
        );
        assert!(
            store
                .node_candidates(hub, NodeId::generate(), NOW)
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.node_for_boot(id, state.boot, NOW).unwrap(), None);
        assert_eq!(
            store.node_for_boot(id, normal.boot, NOW).unwrap().as_ref(),
            Some(&binding)
        );
        store.revoke_node(&binding).unwrap();
        assert!(store.node_candidates(hub, hub, NOW).unwrap().is_empty());
        let state = store.lifecycle(id).unwrap().unwrap();
        assert!(store.enroll_node(&state, hub, hub, ARCHIVE, NOW).is_err());
        store.acknowledge_node_revocation(&binding).unwrap();
        let next = store.enroll_node(&state, hub, hub, ARCHIVE, NOW).unwrap();
        assert!(store.acknowledge_node_revocation(&binding).is_err());
        assert!(store.revoke_node(&binding).is_err());
        assert_eq!(
            store.node_for_boot(id, normal.boot, NOW).unwrap(),
            Some(next)
        );
    }

    #[test_case(false; "expired")]
    #[test_case(true; "lifetime_changed")]
    fn a_disposable_cannot_extend_its_grant(extended: bool) {
        let (_temp, mut store) = fixture();
        let hub = NodeId::generate();
        let launch = Launch {
            deadline_ms: Some(END),
            ..Launch::default()
        };
        let origin = Origin::Disposable { from: None, launch };
        let lease = store.insert_as(&record(NAME), &origin, &claim()).unwrap();
        store.finish(&lease, true).unwrap();
        let state = store.lifecycle(lease.computer).unwrap().unwrap();
        let binding = store.enroll_node(&state, hub, hub, ARCHIVE, NOW).unwrap();
        let now = if extended {
            let later = Launch {
                deadline_ms: Some(END * 2),
                ..state.launch
            };
            store
                .set_launch(lease.computer, binding.revision, &later)
                .unwrap();
            NOW
        } else {
            END
        };
        assert_eq!(
            store
                .node_for_boot(lease.computer, lease.boot, now)
                .unwrap(),
            None
        );
        assert_eq!(
            store.pending_node_revocations(hub, hub, now).unwrap(),
            [binding]
        );
        assert_eq!(
            store
                .node_for_boot(lease.computer, lease.boot, NOW)
                .unwrap(),
            None
        );
    }
}
