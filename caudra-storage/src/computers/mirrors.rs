use std::collections::BTreeMap;

use rusqlite::{Transaction, params};
use serde::{Deserialize, Serialize};

use super::lifecycle::{
    Claim, Intent, Lease, LifecycleError, Reference, TEMPLATE, claim_in, held, insert_draft,
    release, required,
};
use super::templates::{
    SystemId, SystemState, TemplateSystem, references_in, system_in, template_in,
};
use super::{BootPurpose, ComputerRecord, ComputerStore, insert_record};
use crate::id::ComputerId;
use crate::sessions::{deserialize_json, to_i64};
use crate::spaces::GENERAL;

pub(crate) const TEMPLATE_MIRRORS: &str = r#"
ALTER TABLE computer_templates ADD COLUMN source TEXT NOT NULL DEFAULT '"local"';
ALTER TABLE computer_templates ADD COLUMN manager TEXT;
ALTER TABLE computer_template_systems ADD COLUMN kept_for_pinned INTEGER NOT NULL DEFAULT 0;
CREATE TABLE computer_template_mirrors (
    template_id TEXT NOT NULL REFERENCES computer_templates(template_id) ON DELETE CASCADE,
    node TEXT NOT NULL,
    manager TEXT NOT NULL,
    state TEXT NOT NULL CHECK(json_valid(state)),
    PRIMARY KEY (template_id, node)
) STRICT;
"#;
const MIRROR: &str = "template mirror";
const STATE: &str = "computer_template_mirrors.state";

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TemplateSource {
    #[default]
    Local,
    Mirror {
        /// The home machine as the managing hub names it, which routes the mirror's sync.
        home_node: String,
        home_template_id: ComputerId,
        /// The home machine's label when the hub last installed a version, for people on any
        /// machine: `home_node` means another machine to everyone but the hub.
        #[serde(default)]
        home_label: String,
    },
    Detached,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MirrorStatus {
    Synced,
    Syncing,
    Offline,
    Failed { error: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Mirror {
    pub node: String,
    pub versions: Vec<u32>,
    pub synced: Option<u32>,
    pub status: MirrorStatus,
    pub pending: Vec<u32>,
    pub stopping: bool,
    pub restart: Option<MirrorRestart>,
}

/// A follower a person agreed to restart, as it was then.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewedFollower {
    pub id: ComputerId,
    pub boot: u64,
}

/// The followers on a mirror to restart once `version` is installed there.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MirrorRestart {
    pub version: u32,
    pub followers: Vec<ReviewedFollower>,
}

fn encode(value: &impl Serialize) -> Result<String, LifecycleError> {
    serde_json::to_string(value).map_err(|_| LifecycleError::Changed(MIRROR))
}

pub(super) fn enqueue(
    tx: &Transaction<'_>,
    template: ComputerId,
    version: Option<u32>,
) -> Result<(), LifecycleError> {
    tx.execute(
        "UPDATE computer_template_mirrors SET state=json_set(state,'$.status','syncing') \
         WHERE template_id=?1",
        [template.to_string()],
    )?;
    if let Some(version) = version {
        tx.execute(
            "UPDATE computer_template_mirrors SET state=json_insert(state,'$.pending[#]',?2) \
             WHERE template_id=?1",
            params![template.to_string(), version],
        )?;
    }
    Ok(())
}

impl ComputerStore {
    pub fn detach_unmanaged(
        &mut self,
        local: &str,
        manager: Option<&str>,
    ) -> Result<(), LifecycleError> {
        self.database.connection().execute(
            "UPDATE computer_templates SET source=?3,manager=NULL,revision=revision+1, \
             current_version=coalesce(current_version,(SELECT max(version) FROM computer_template_systems s \
             WHERE s.template_id=computer_templates.template_id AND state='published')) WHERE manager<>?1 AND manager IS NOT ?2",
            params![local,manager,encode(&TemplateSource::Detached)?])?;
        Ok(())
    }
    pub fn mirrors(
        &self,
        template: ComputerId,
        manager: Option<&str>,
    ) -> Result<Vec<Mirror>, LifecycleError> {
        let mut query = self.database.connection().prepare_cached(
            "SELECT state FROM computer_template_mirrors WHERE template_id=?1 \
             AND (?2 IS NULL OR manager=?2) ORDER BY node",
        )?;
        let mut rows = query.query(params![template.to_string(), manager])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            result.push(deserialize_json(&row.get::<_, String>(0)?, STATE)?);
        }
        Ok(result)
    }

    pub fn save_mirror(
        &mut self,
        template: ComputerId,
        manager: &str,
        revision: u64,
        mirror: &Mirror,
    ) -> Result<(), LifecycleError> {
        let tx = self.immediate()?;
        let Some(home) = template_in(&tx, template)? else {
            return Err(LifecycleError::Changed(TEMPLATE));
        };
        if home.source != TemplateSource::Local || home.revision != revision {
            return Err(LifecycleError::Changed(TEMPLATE));
        }
        let changed=tx.execute(
            "INSERT INTO computer_template_mirrors(template_id,node,manager,state) VALUES (?1,?2,?3,?4) \
             ON CONFLICT(template_id,node) DO UPDATE SET state=excluded.state \
             WHERE manager=excluded.manager AND NOT json_extract(state,'$.stopping')",
            params![template.to_string(),mirror.node,manager,encode(mirror)?])?;
        if changed == 0 {
            return Err(LifecycleError::Changed(MIRROR));
        }
        tx.commit()?;
        Ok(())
    }

    pub fn stop_mirror(
        &mut self,
        template: ComputerId,
        node: &str,
        manager: &str,
        done: bool,
    ) -> Result<(), LifecycleError> {
        let tx = self.immediate()?;
        let sql = if done {
            "DELETE FROM computer_template_mirrors WHERE template_id=?1 AND node=?2 AND manager=?3"
        } else {
            "UPDATE computer_template_mirrors SET state=json_set(state,'$.stopping',json('true')) \
             WHERE template_id=?1 AND node=?2 AND (manager=?3 OR ?3='self')"
        };
        tx.execute(sql, params![template.to_string(), node, manager])?;
        tx.commit()?;
        Ok(())
    }

    /// Queues `version` for each mirror `followers` names, and the restart of those followers
    /// once it is installed there. Other mirrors restart nothing.
    pub fn restart_mirrors(
        &mut self,
        template: ComputerId,
        version: u32,
        followers: &BTreeMap<String, Vec<ReviewedFollower>>,
    ) -> Result<(), LifecycleError> {
        let tx = self.immediate()?;
        let mut changed = 0;
        for (node, reviewed) in followers {
            let restart = encode(&MirrorRestart {
                version,
                followers: reviewed.clone(),
            })?;
            changed += tx.execute(
                "UPDATE computer_template_mirrors SET state=json_insert(json_set(state,'$.restart',json(?3),'$.status','syncing'),'$.pending[#]',?4) \
                 WHERE template_id=?1 AND node=?2",
                params![template.to_string(), node, restart, version],
            )?;
        }
        if changed > 0 {
            // A sync already in flight must not acknowledge a restart it never saw.
            tx.execute(
                "UPDATE computer_templates SET revision=revision+1 WHERE template_id=?1",
                [template.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn install_mirror(
        &mut self,
        manager: &str,
        home: &str,
        home_label: &str,
        metadata: &ComputerRecord,
        system: &TemplateSystem,
        current: Option<u32>,
    ) -> Result<bool, LifecycleError> {
        let tx = self.immediate()?;
        let template = metadata.id;
        let key = template.to_string();
        let version = system.version.ok_or(LifecycleError::Changed(MIRROR))?;
        if system.template != template || system.state != SystemState::Published {
            return Err(LifecycleError::Changed(MIRROR));
        }
        let source = TemplateSource::Mirror {
            home_node: home.into(),
            home_template_id: template,
            home_label: home_label.into(),
        };
        if let Some(existing) = template_in(&tx, template)? {
            if !matches!(&existing.source, TemplateSource::Mirror { home_node, home_template_id, .. } if home_node == home && *home_template_id == template)
                || !managed(&tx, template, manager)?
            {
                return Err(LifecycleError::Changed(MIRROR));
            }
            if tx
                .prepare_cached(
                    "SELECT 1 FROM computer_template_systems WHERE template_id=?1 AND version=?2",
                )?
                .exists(params![key, version])?
            {
                return Ok(false);
            }
        } else {
            // Schema 91 keys templates by the image/settings record. No lifecycle means
            // this metadata can seed links but is not a computer or a writable draft.
            insert_record(&tx, metadata, GENERAL)?;
            tx.execute(
                "INSERT INTO computer_templates(template_id,name,last_version,revision,created_ms,source,manager) \
                 VALUES(?1,?2,0,0,?3,?4,?5)",
                params![key,metadata.name,to_i64(metadata.created_ms,"created_ms")?,encode(&source)?,manager])?;
        }
        tx.execute(
            "INSERT INTO computer_template_systems(template_id,version,state,artifact,size_bytes,notes,sealed_ms,published_ms) \
             VALUES(?1,?2,'published',?3,?4,?5,?6,?7)",
            params![key,version,system.artifact,to_i64(system.size_bytes,"size_bytes")?,system.notes,
                to_i64(system.sealed_ms,"sealed_ms")?,system.published_ms.map(|n|to_i64(n,"published_ms")).transpose()?])?;
        tx.execute(
            "UPDATE computer_templates SET last_version=max(last_version,?2),revision=revision+1, \
             current_version=CASE WHEN ?2=?3 THEN ?2 ELSE current_version END,source=?4 WHERE template_id=?1",
            params![key, version, current, encode(&source)?],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn reconcile_mirror(
        &mut self,
        manager: &str,
        template: ComputerId,
        current: Option<u32>,
        published: &[u32],
    ) -> Result<Vec<TemplateSystem>, LifecycleError> {
        let systems = self.systems(template)?;
        let tx = self.immediate()?;
        if !managed(&tx, template, manager)? {
            return Err(LifecycleError::Changed(MIRROR));
        }
        let key = template.to_string();
        let available = current.filter(|v| {
            published.contains(v)
                && systems
                    .iter()
                    .any(|s| s.version == Some(*v) && s.state == SystemState::Published)
        });
        let mut changed=tx.execute(
            "UPDATE computer_templates SET current_version=?2 WHERE template_id=?1 AND current_version IS NOT ?2",
            params![key,available])?;
        let mut retired = Vec::new();
        for system in systems {
            if system.version.is_some_and(|v| published.contains(&v)) {
                continue;
            }
            let refs = references_in(&tx, system.id)?;
            if refs.is_empty() {
                changed += tx.execute(
                    "UPDATE computer_template_systems SET state='retired' WHERE system_id=?1 AND state<>'retired'",
                    [system.id.get()],
                )?;
                retired.push(system);
            } else {
                let pinned = refs.iter().any(|r| matches!(r, Reference::Pinned(_)));
                changed+=tx.execute(
                    "UPDATE computer_template_systems SET kept_for_pinned=?2 WHERE system_id=?1 AND kept_for_pinned<>?2",
                    params![system.id.get(),pinned])?;
            }
        }
        if changed > 0 {
            tx.execute(
                "UPDATE computer_templates SET revision=revision+1 WHERE template_id=?1",
                [key],
            )?;
        }
        tx.commit()?;
        Ok(retired)
    }

    pub fn detach_mirror(
        &mut self,
        template: ComputerId,
        manager: &str,
    ) -> Result<(), LifecycleError> {
        let tx = self.immediate()?;
        tx.execute(
            "UPDATE computer_templates SET source=?3,manager=NULL,revision=revision+1, \
             current_version=coalesce(current_version,(SELECT max(version) FROM computer_template_systems \
              WHERE template_id=?1 AND state='published')) WHERE template_id=?1 AND manager=?2",
            params![template.to_string(),manager,encode(&TemplateSource::Detached)?])?;
        tx.commit()?;
        Ok(())
    }

    /// Gives a detached mirror an editable draft that boots from `system`. The create claim
    /// holds it until [`Self::finish_independent`] makes the template local.
    pub fn begin_independent(
        &mut self,
        template: ComputerId,
        revision: u64,
        system: SystemId,
        claim: &Claim,
    ) -> Result<Lease, LifecycleError> {
        let tx = self.immediate()?;
        let detached = template_in(&tx, template)?
            .filter(|home| home.source == TemplateSource::Detached && home.revision == revision);
        let published = system_in(&tx, system)?
            .filter(|s| s.template == template && s.state == SystemState::Published);
        if detached.is_none() || published.is_none() {
            return Err(LifecycleError::Changed(MIRROR));
        }
        insert_draft(&tx, template)?;
        tx.execute(
            "UPDATE computer_lifecycles SET system_id=?2 WHERE computer_id=?1",
            params![template.to_string(), system.get()],
        )?;
        let lease = claim_in(
            &tx,
            &required(&tx, template)?,
            Intent::Create,
            claim,
            BootPurpose::Maintenance,
        )?;
        tx.commit()?;
        Ok(lease)
    }

    pub fn finish_independent(&mut self, lease: &Lease) -> Result<u64, LifecycleError> {
        let tx = self.immediate()?;
        let lifecycle = held(&tx, lease)?;
        release(&tx, &lifecycle, None)?;
        let key = lease.computer.to_string();
        let changed = tx.execute(
            "UPDATE computer_templates SET source=?2,revision=revision+1 WHERE template_id=?1 AND source=?3",
            params![key, encode(&TemplateSource::Local)?, encode(&TemplateSource::Detached)?],
        )?;
        if changed == 0 {
            return Err(LifecycleError::Changed(MIRROR));
        }
        let revision = template_in(&tx, lease.computer)?
            .ok_or(LifecycleError::Changed(MIRROR))?
            .revision;
        tx.commit()?;
        Ok(revision)
    }

    /// Takes back a draft [`Self::begin_independent`] started, leaving the mirror detached.
    pub fn undo_independent(
        &mut self,
        template: ComputerId,
        plan: &str,
    ) -> Result<(), LifecycleError> {
        let tx = self.immediate()?;
        tx.execute(
            "DELETE FROM computer_lifecycles WHERE computer_id=?1 AND intent=?2 AND intent_plan=?3",
            params![template.to_string(), Intent::Create.as_str(), plan],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn managed(
    tx: &Transaction<'_>,
    template: ComputerId,
    manager: &str,
) -> Result<bool, LifecycleError> {
    Ok(tx
        .prepare_cached("SELECT 1 FROM computer_templates WHERE template_id=?1 AND manager=?2")?
        .exists(params![template.to_string(), manager])?)
}
