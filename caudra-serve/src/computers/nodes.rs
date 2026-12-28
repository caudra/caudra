use std::ops::Not;
use std::sync::{Arc, Weak};
use std::time::Duration;

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::{Extension, Json};
use caudra_computer::backend::ComputerState;
use caudra_computer::microsandbox::node::{BuildPin, GuestTarget, NodeArchive};
use caudra_computer::registry::{DisposableRequest, NewNode, RegistryError, UNSUPPORTED_ACCOUNT};
use caudra_computer::runtime::home;
use caudra_link::identity::Locator;
use caudra_link::{CloseCode, LinkError};
use caudra_providers::computer::meter::{self, Choice};
use caudra_storage::auth::now_millis;
use caudra_storage::computers::{ComputerNode, ComputerStore, Lifecycle, LifecycleError};
use caudra_storage::id::{ComputerId, NodeId};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(test)]
use super::service::FAKE_NODE_DIGEST;
use super::{ComputerRefusal, ComputerView, NodeBuilds, service, versioned};
use crate::auth::Principal;
use crate::lifetime::Lifetime;
use crate::link::{
    ArchiveAction, ArchiveView, ComputerTarget, FundingAction, FundingError, FundingView, LinkHub,
    RemoteAction, Review, SessionAction, SessionRefusal, TurnView, spawn_blocking,
};
use crate::node::NodeState;

pub(super) const PATH: &str = "/computers/_node";
pub(super) const PROTOCOL: u32 = 1;
pub(crate) const NODE_UPDATE_LIMIT: Duration = Duration::from_secs(420);
const WRONG_PROTOCOL: &str = "Update Caudra before changing which computers can run sessions.";
const CHANGED: &str = "computer node";
pub(super) const BUILD_MISSING: &str =
    "Stage a verified Linux build that matches this hub before enabling Caudra.";
const LINK_UNAVAILABLE: &str = "Caudra could not confirm the computer's registration with this hub. Check its status and try again.";

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Funding {
        request: FundingAction,
    },
    PrepareWorkspace {
        target: ComputerTarget,
        directory: String,
    },
    /// The MCP servers set up in a computer, which its sessions can use.
    Servers {
        target: ComputerTarget,
    },
    Session {
        request: SessionAction,
    },
    Archive {
        request: ArchiveAction,
    },
    Remote {
        request: RemoteAction,
    },
    /// Which verified Linux builds the machine that holds the computers has, `host` or this
    /// one. `download` is the owner's consent to fetch the published one there.
    Builds {
        host: Option<NodeId>,
        #[serde(default)]
        download: bool,
    },
    /// The models and accounts of this hub that a computer may be allowed to use.
    Models,
    Status {
        id: ComputerId,
    },
    Enable {
        id: ComputerId,
        name: String,
        boot: u64,
        revision: u64,
        archive_sha256: [u8; 32],
    },
    /// Starts a disposable computer of this machine with Caudra in it, which installs only as
    /// a computer boots.
    Launch {
        request: Box<DisposableRequest>,
        archive_sha256: [u8; 32],
    },
    Disable {
        id: ComputerId,
        enrollment: u64,
    },
    Stage {
        id: ComputerId,
        enrollment: u64,
        archive_sha256: [u8; 32],
    },
    Restart {
        id: ComputerId,
        enrollment: u64,
        boot: u64,
        revision: u64,
        archive_sha256: [u8; 32],
    },
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Registration {
    Builds {
        view: Box<NodeBuilds>,
    },
    Models {
        choices: Vec<Choice>,
    },
    Funding {
        view: Box<FundingView>,
    },
    Servers {
        names: Vec<String>,
    },
    Session {
        view: TurnView,
    },
    Archive {
        view: ArchiveView,
    },
    Workspace {
        guest: NodeId,
        instance: Locator,
        available: bool,
    },
    Review {
        review: Review,
    },
    Disconnected {
        enrollment: u64,
    },
    Expired {
        enrollment: u64,
    },
    Staged {
        enrollment: u64,
        archive_sha256: [u8; 32],
    },
    InstallationVerified {
        enrollment: u64,
        boot: u64,
        archive_sha256: [u8; 32],
    },
    Disabled,
    Unconfirmed {
        enrollment: u64,
    },
    Registered {
        enrollment: u64,
    },
    Launched {
        enrollment: u64,
        computer: Value,
    },
    Connected {
        enrollment: u64,
        boot: u64,
    },
}

#[derive(Serialize)]
pub(super) struct Answer {
    /// This hub's own ID, which names it as the host of its own computers in other actions.
    hub: NodeId,
    #[serde(flatten)]
    registration: Registration,
    /// The build chosen for the computer, which a status compares with the ones its host has.
    #[serde(skip_serializing_if = "Option::is_none")]
    archive_sha256: Option<[u8; 32]>,
    /// Whether the last restart of its node was never confirmed.
    #[serde(skip_serializing_if = "Not::not")]
    repair: bool,
}

impl Answer {
    fn new(hub: NodeId, registration: Registration) -> Self {
        Self {
            hub,
            registration,
            archive_sha256: None,
            repair: false,
        }
    }
}

fn changed() -> ComputerRefusal {
    RegistryError::from(LifecycleError::Changed(CHANGED)).into()
}

fn funding_refusal(error: FundingError) -> ComputerRefusal {
    let status = match error {
        FundingError::Link(LinkError::Closed(CloseCode::PolicyDenied | CloseCode::Revoked)) => {
            return changed();
        }
        FundingError::Link(error) => return unavailable(error),
        FundingError::Recovering => StatusCode::SERVICE_UNAVAILABLE,
        FundingError::Invalid | FundingError::Unsupported(_) | FundingError::OverLimit(_) => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
    };
    ComputerRefusal::Request {
        status,
        message: error.to_string(),
    }
}

fn session_refusal(refusal: SessionRefusal) -> ComputerRefusal {
    let status = match refusal {
        SessionRefusal::Link(LinkError::Closed(CloseCode::PolicyDenied | CloseCode::Revoked)) => {
            return changed();
        }
        SessionRefusal::Link(error) => return unavailable(error),
        SessionRefusal::Space(refusal) => return refusal.into(),
        SessionRefusal::Invalid | SessionRefusal::Incognito => StatusCode::UNPROCESSABLE_ENTITY,
        SessionRefusal::Unfunded
        | SessionRefusal::HubOnly
        | SessionRefusal::Busy
        | SessionRefusal::Crowded
        | SessionRefusal::Answered => StatusCode::CONFLICT,
        SessionRefusal::Missing | SessionRefusal::Unarchived => StatusCode::NOT_FOUND,
        SessionRefusal::History(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    ComputerRefusal::Request {
        status,
        message: refusal.to_string(),
    }
}

fn unavailable(_: LinkError) -> ComputerRefusal {
    ComputerRefusal::Request {
        status: StatusCode::SERVICE_UNAVAILABLE,
        message: LINK_UNAVAILABLE.into(),
    }
}

pub(crate) fn verify_cache(digest: [u8; 32]) -> Result<NodeArchive, ComputerRefusal> {
    let missing = || ComputerRefusal::Request {
        status: StatusCode::CONFLICT,
        message: BUILD_MISSING.into(),
    };
    let pin = GuestTarget::native()
        .and_then(|target| BuildPin::for_local_hub(target, digest))
        .map_err(|_| missing())?;
    pin.cached(&home::directory()?).map_err(|_| missing())
}

/// Refuses a digest whose build is not here. Tests have no build, so the one
/// their backend names passes.
fn check_cache(digest: [u8; 32]) -> Result<(), ComputerRefusal> {
    #[cfg(test)]
    if digest == FAKE_NODE_DIGEST {
        return Ok(());
    }
    verify_cache(digest).map(drop)
}

fn local(
    store: &ComputerStore,
    links: &LinkHub,
    id: ComputerId,
) -> Result<Option<ComputerNode>, ComputerRefusal> {
    let node = store.node_enrollment(id).map_err(RegistryError::from)?;
    if node
        .as_ref()
        .is_some_and(|node| node.host != links.own_id() || node.hub != node.host)
    {
        return Err(changed());
    }
    Ok(node)
}

pub(super) fn register(
    store: &mut ComputerStore,
    links: &LinkHub,
    reviewed: &Lifecycle,
    digest: [u8; 32],
) -> Result<Registration, ComputerRefusal> {
    let _grant = links.granting();
    let here = links.own_id();
    let id = reviewed.computer;
    let node = match local(store, links, id)? {
        Some(node)
            if node.archive_sha256 == digest
                && store.lifecycle(id).map_err(RegistryError::from)?.as_ref() == Some(reviewed) =>
        {
            node
        }
        Some(_) => return Err(changed()),
        None => store
            .enroll_node(reviewed, here, here, digest, now_millis())
            .map_err(RegistryError::from)?,
    };
    if store
        .node_for_boot(id, reviewed.boot, now_millis())
        .map_err(RegistryError::from)?
        .as_ref()
        != Some(&node)
    {
        return Err(changed());
    }
    links
        .reserve_local_computer(&node, reviewed.boot)
        .map_err(unavailable)?;
    Ok(Registration::Registered {
        enrollment: node.revision,
    })
}

pub(super) async fn apply(
    State(state): State<Arc<NodeState>>,
    Extension(principal): Extension<Principal>,
    Extension(lifetime): Extension<Lifetime>,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Json<Answer>, ComputerRefusal> {
    if !matches!(principal, Principal::Device(_)) {
        return Err(ComputerRefusal::DeviceOnly);
    }
    let links = state
        .hub_links
        .as_ref()
        .and_then(Weak::upgrade)
        .ok_or(ComputerRefusal::Unavailable)?;
    let Json(body) = body?;
    let action = versioned(body, PROTOCOL, WRONG_PROTOCOL)?;
    let _hold = lifetime.hold(NODE_UPDATE_LIMIT);
    let hub = links.own_id();
    let answer = move |registration| Ok(Json(Answer::new(hub, registration)));
    if let Action::Models = action {
        let choices = spawn_blocking(move || meter::choices(&state.state_dir)).await?;
        return answer(Registration::Models { choices });
    }
    if let Action::Funding { request } = action {
        let view = links
            .computer_funding(request)
            .await
            .map_err(funding_refusal)?;
        return answer(Registration::Funding {
            view: Box::new(view),
        });
    }
    if let Action::Servers { target } = action {
        let names = links
            .computer_servers(state.computers.as_deref(), target)
            .await
            .map_err(unavailable)?;
        return answer(Registration::Servers { names });
    }
    if let Action::Session { request } = action {
        let view = links
            .computer_session(state.computers.clone(), request)
            .await
            .map_err(session_refusal)?;
        return answer(Registration::Session { view });
    }
    if let Action::Archive { request } = action {
        let view = links
            .computer_archive(request)
            .await
            .map_err(session_refusal)?;
        return answer(Registration::Archive { view });
    }
    if let Action::PrepareWorkspace { target, directory } = action {
        let (guest, instance, available) = links
            .prepare_computer_workspace(state.computers.as_deref(), target, directory)
            .await
            .map_err(unavailable)?;
        return answer(Registration::Workspace {
            guest,
            instance,
            available,
        });
    }
    if let Action::Remote { request } = action {
        let archive_sha256 = links.remote_archive(&request).await.map_err(unavailable)?;
        let registration = links.remote_node(request).await.map_err(unavailable)?;
        return Ok(Json(Answer {
            archive_sha256,
            ..Answer::new(hub, registration)
        }));
    }
    if let Action::Builds { host, download } = action {
        let view = match host.filter(|host| *host != hub) {
            Some(host) => links
                .remote_builds(host, download)
                .await
                .map_err(unavailable)?,
            None if download => service(&state)?.download_node().await?,
            None => service(&state)?.node_builds().await?,
        };
        let view = Box::new(view);
        return answer(Registration::Builds { view });
    }
    let service = service(&state)?;
    if let Action::Launch {
        request,
        archive_sha256,
    } = action
    {
        spawn_blocking(move || check_cache(archive_sha256)).await??;
        let node = NewNode {
            hub,
            host: hub,
            archive_sha256,
        };
        let computer = service
            .mutate(move |computers| async move {
                Ok(computers.new_enrolled_disposable(*request, node).await?)
            })
            .await?;
        let reviewed = computer.lifecycle.clone();
        let registration = spawn_blocking(move || {
            let mut store = ComputerStore::open(&state.state_dir)?;
            let registered = register(&mut store, &links, &reviewed, archive_sha256);
            state.projects.changes().computers();
            registered
        })
        .await??;
        let Registration::Registered { enrollment } = registration else {
            return Err(changed());
        };
        return answer(Registration::Launched {
            enrollment,
            computer: json!(ComputerView::from(&computer)),
        });
    }
    if let Action::Stage {
        id,
        enrollment,
        archive_sha256,
    }
    | Action::Restart {
        id,
        enrollment,
        archive_sha256,
        ..
    } = action
    {
        let restart = match action {
            Action::Restart { boot, revision, .. } => Some((boot, revision)),
            _ => None,
        };
        let storage = state.state_dir.clone();
        let archive = spawn_blocking(move || {
            let store = ComputerStore::open(&storage)?;
            let binding = local(&store, &links, id)?.ok_or_else(changed)?;
            if let Some((boot, revision)) = restart
                && store
                    .lifecycle(id)
                    .map_err(RegistryError::from)?
                    .is_none_or(|current| current.boot != boot || current.revision < revision)
            {
                return Err(changed());
            }
            if binding.revision != enrollment
                || !links
                    .local_computer_reserved(&binding)
                    .map_err(unavailable)?
            {
                return Err(changed());
            }
            verify_cache(archive_sha256)
        })
        .await??;
        let computers = service.computers().await?;
        let result = if let Some((boot, revision)) = restart {
            computers.restart_local_node(id, revision, &archive).await?;
            Registration::InstallationVerified {
                enrollment,
                boot,
                archive_sha256,
            }
        } else {
            computers
                .stage_local_node(id, Some(enrollment), &archive)
                .await?;
            Registration::Staged {
                enrollment,
                archive_sha256,
            }
        };
        state.projects.changes().computers();
        return answer(result);
    }
    let reviewed = if let Action::Enable {
        id,
        name,
        boot,
        revision,
        ..
    } = &action
    {
        let vm = service.computers().await?.get(name).await?;
        if vm.record.id != *id
            || vm.lifecycle.boot != *boot
            || vm.lifecycle.revision != *revision
            || !matches!(
                vm.state,
                Some(ComputerState::Running | ComputerState::Stopped)
            )
        {
            return Err(changed());
        }
        if vm.settings.node_user().is_none() {
            return Err(ComputerRefusal::Request {
                status: StatusCode::CONFLICT,
                message: UNSUPPORTED_ACCOUNT.into(),
            });
        }
        Some(vm.lifecycle)
    } else {
        None
    };
    spawn_blocking(move || {
        let mut store = ComputerStore::open(&state.state_dir)?;
        let result = match action {
            Action::Funding { .. }
            | Action::Models
            | Action::Builds { .. }
            | Action::Servers { .. }
            | Action::Session { .. }
            | Action::Archive { .. }
            | Action::PrepareWorkspace { .. }
            | Action::Remote { .. }
            | Action::Launch { .. }
            | Action::Stage { .. }
            | Action::Restart { .. } => {
                return Err(changed());
            }
            Action::Status { id } => {
                let Some(node) = local(&store, &links, id)? else {
                    return answer(Registration::Disabled);
                };
                let enrollment = node.revision;
                let registration = if let Some(boot) = links.connected_local_boot(&node)
                    && store
                        .node_for_boot(id, boot, now_millis())
                        .map_err(RegistryError::from)?
                        .as_ref()
                        == Some(&node)
                {
                    Registration::Connected { enrollment, boot }
                } else if links.local_computer_reserved(&node).map_err(unavailable)? {
                    Registration::Registered { enrollment }
                } else {
                    Registration::Unconfirmed { enrollment }
                };
                return Ok(Json(Answer {
                    hub,
                    registration,
                    archive_sha256: Some(node.archive_sha256),
                    repair: node.restart_revision.is_some() && !node.restart_verified,
                }));
            }
            Action::Enable { archive_sha256, .. } => {
                verify_cache(archive_sha256)?;
                register(
                    &mut store,
                    &links,
                    &reviewed.ok_or_else(changed)?,
                    archive_sha256,
                )
            }
            Action::Disable { id, enrollment } => {
                let _grant = links.granting();
                let node = local(&store, &links, id)?
                    .filter(|n| n.revision == enrollment)
                    .ok_or_else(changed)?;
                store.revoke_node(&node).map_err(RegistryError::from)?;
                links.revoke_local_computer(&node).map_err(unavailable)?;
                match store.acknowledge_node_revocation(&node) {
                    Ok(()) | Err(LifecycleError::Changed(_)) => (),
                    Err(error) => return Err(RegistryError::from(error).into()),
                }
                Ok(Registration::Disabled)
            }
        };
        state.projects.changes().computers();
        result.and_then(answer)
    })
    .await?
}
