use caudra_storage::auth::now_millis;
use caudra_storage::computers::{Launch, LifecycleError, Origin, SystemId, SystemState};
use caudra_storage::id::{ComputerId, NodeId, SpaceId};
use caudra_storage::spaces::GENERAL;
use serde::{Deserialize, Serialize};

use super::{
    AdminAccess, Computer, Computers, DraftRequest, RANDOM_SUFFIX_LEN, RegistryError, Size,
    TEMPLATE_VERSION, decode,
};
use crate::firewall::{Mode, Policy};
use crate::name;
use crate::registry::USER_CREATOR;

pub const DEFAULT_LIFETIME_MINUTES: u32 = 60;
pub const MAX_LIFETIME_MINUTES: u32 = 24 * DEFAULT_LIFETIME_MINUTES;
const MINUTE_MS: u64 = 60_000;
pub const UNSUPPORTED_ACCOUNT: &str =
    "Caudra needs an Ubuntu or Kali computer with its standard unprivileged user.";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DisposableSource {
    Image {
        image: String,
        digest: String,
        #[serde(default, skip_serializing_if = "AdminAccess::is_allowed")]
        admin: AdminAccess,
    },
    Template {
        template: ComputerId,
        version: u32,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisposableRequest {
    pub source: DisposableSource,
    pub size: Size,
    pub home_gib: u32,
    pub minutes: u32,
    #[serde(default = "Policy::offline")]
    pub firewall: Policy,
    /// The space it belongs to, General when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<SpaceId>,
}

/// A computer of its own from a template's version.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndependentRequest {
    pub name: String,
    pub template: ComputerId,
    pub version: u32,
    pub size: Size,
    pub home_gib: u32,
    #[serde(default = "Policy::offline")]
    pub firewall: Policy,
    /// The space it belongs to, General when unset.
    pub space: Option<SpaceId>,
}

/// The hub that may run sessions in a new computer, and the build of Caudra its first boot
/// installs.
#[derive(Debug, Clone, Copy)]
pub struct NewNode {
    pub hub: NodeId,
    pub host: NodeId,
    pub archive_sha256: [u8; 32],
}

impl Computers {
    pub(super) async fn published_system(
        &self,
        template: ComputerId,
        version: u32,
    ) -> Result<SystemId, RegistryError> {
        self.systems(template)
            .await?
            .into_iter()
            .find(|saved| saved.version == Some(version) && saved.state == SystemState::Published)
            .map(|saved| saved.id)
            .ok_or_else(|| LifecycleError::Changed(TEMPLATE_VERSION).into())
    }

    pub async fn independent_from_template(
        &self,
        request: IndependentRequest,
    ) -> Result<Computer, RegistryError> {
        let IndependentRequest {
            name,
            template,
            version,
            size,
            home_gib,
            firewall,
            space,
        } = request;
        name::validate(&name)?;
        self.check_disks(&size, home_gib)?;
        let system = self.published_system(template, version).await?;
        let record = self
            .child_record(&name, template, system, size, home_gib)
            .await?;
        let origin = Origin::Independent { from: Some(system) };
        self.reserve_private(
            record,
            Some((origin, space.unwrap_or(GENERAL))),
            home_gib,
            Some(version),
            firewall.normalize()?.policy,
            None,
        )
        .await
    }

    pub async fn new_disposable(
        &self,
        request: DisposableRequest,
        owner: &str,
    ) -> Result<Computer, RegistryError> {
        self.launch_disposable(request, owner, None, None).await
    }

    /// Starts a disposable computer that is enrolled with `node`'s hub from its first boot.
    pub async fn new_enrolled_disposable(
        &self,
        request: DisposableRequest,
        node: NewNode,
    ) -> Result<Computer, RegistryError> {
        self.launch_disposable(request, USER_CREATOR, None, Some(node))
            .await
    }

    pub(super) async fn launch_disposable(
        &self,
        request: DisposableRequest,
        owner: &str,
        job: Option<String>,
        node: Option<NewNode>,
    ) -> Result<Computer, RegistryError> {
        let DisposableRequest {
            source,
            size,
            home_gib,
            minutes,
            firewall,
            space,
        } = request;
        let firewall = firewall.normalize()?.policy;
        if owner != USER_CREATOR && firewall.mode != Mode::Offline {
            return Err(RegistryError::Invalid(
                "Only a user can give a disposable computer network access.".to_owned(),
            ));
        }
        if !(1..=MAX_LIFETIME_MINUTES).contains(&minutes) {
            return Err(RegistryError::Invalid(format!(
                "choose a lifetime between 1 and {MAX_LIFETIME_MINUTES} minutes"
            )));
        }
        self.check_disks(&size, home_gib)?;
        let suffix = ComputerId::generate().body();
        let name = format!("disposable-{}", &suffix[suffix.len() - RANDOM_SUFFIX_LEN..]);
        let (mut record, from) = match source {
            DisposableSource::Image {
                image,
                digest,
                admin,
            } => {
                let base = self
                    .base_record(
                        DraftRequest {
                            name,
                            image,
                            digest,
                            size,
                            home_gib,
                        },
                        admin,
                    )
                    .await?;
                (base, None)
            }
            DisposableSource::Template { template, version } => {
                let system = self.published_system(template, version).await?;
                let child = self
                    .child_record(&name, template, system, size, home_gib)
                    .await?;
                (child, Some(system))
            }
        };
        if node.is_some() && decode(&record)?.node_user().is_none() {
            return Err(RegistryError::Invalid(UNSUPPORTED_ACCOUNT.to_owned()));
        }
        record.created_by = owner.to_owned();
        let origin = Origin::Disposable {
            from,
            launch: Launch {
                by: Some(owner.to_owned()),
                deadline_ms: Some(now_millis() + u64::from(minutes) * MINUTE_MS),
                job,
            },
        };
        self.reserve_private(
            record,
            Some((origin, space.unwrap_or(GENERAL))),
            home_gib,
            None,
            firewall,
            node,
        )
        .await
    }
}
