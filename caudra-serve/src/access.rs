//! Whether the hub lets a request reach a node: who asks, the node and the
//! scopes it holds here, what on the node the request reaches, and whether
//! it changes anything. Every way into a node asks [`authorize`], and the
//! node then checks again against its link limits: the roots, new sessions,
//! permission mode and services hubs may use there. The hub that manages
//! the node sets them through `manage/limits`, and a node no hub manages
//! keeps its own. Either way they bound what any grant here opens, for
//! every hub, the managing one too: sessions, files, terminals, the
//! browser, mail and memory. Management is no workload and no link
//! service: a node is managed only by the one hub it names its managing
//! hub, which [`Scope::Manage`] stands for here, and the node checks that
//! again for every management request, paused or not.

use std::collections::BTreeSet;

use axum::Json;
use axum::response::{IntoResponse, Response};
use caudra_config::LinkService;
use caudra_link::CloseCode;
use http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::auth::Principal;

/// What the hub lets a paired node serve, or do with it. A node pairs with
/// every scope but [`Scope::MailControl`], which only the hub's owner grants,
/// and the owner narrows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub(crate) enum Scope {
    /// Its sessions and projects, over ACP, native attach and HTTP.
    #[serde(rename = "sessions")]
    Sessions,
    #[serde(rename = "workbench")]
    Workbench,
    #[serde(rename = "terminal")]
    Terminal,
    #[serde(rename = "browser")]
    Browser,
    /// Agent messaging through this hub.
    #[serde(rename = "mail")]
    Mail,
    /// The hub opens a persistent agent on the node when mail waits for it.
    #[serde(rename = "mail:wake")]
    MailWake,
    /// Global memory collections the hub shares with the node.
    #[serde(rename = "memory")]
    Memory,
    /// The hub's owner changes the topic subscriptions, consumer groups and
    /// broadcast opt-in of the node's sessions. The node checks it too.
    #[serde(rename = "mail:control")]
    MailControl,
    /// Its settings and provider accounts. No owner grants it: a node holds it while
    /// it names this hub its managing hub, and the hub's own node always.
    #[serde(rename = "manage", skip_deserializing)]
    Manage,
}

impl Scope {
    /// Every scope the hub's owner grants.
    pub(crate) const ALL: [Self; 8] = [
        Self::Sessions,
        Self::Workbench,
        Self::Terminal,
        Self::Browser,
        Self::Mail,
        Self::MailWake,
        Self::Memory,
        Self::MailControl,
    ];

    /// Every scope, as the hub grants its own node and the processes that
    /// share its state.
    pub(crate) fn all() -> BTreeSet<Self> {
        Self::ALL.into()
    }

    /// What pairing grants a node unless its invitation names scopes: every
    /// scope but [`Scope::MailControl`], which the owner grants explicitly.
    pub(crate) fn paired() -> BTreeSet<Self> {
        Self::ALL
            .into_iter()
            .filter(|scope| *scope != Self::MailControl)
            .collect()
    }

    /// `granted`, with [`Scope::Manage`] when the node lets this hub manage
    /// it.
    pub(crate) fn held(mut granted: BTreeSet<Self>, managed: bool) -> BTreeSet<Self> {
        if managed {
            granted.insert(Self::Manage);
        }
        granted
    }

    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scope| scope.name() == name)
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Sessions => "sessions",
            Self::Workbench => "workbench",
            Self::Terminal => "terminal",
            Self::Browser => "browser",
            Self::Mail => "mail",
            Self::MailWake => "mail:wake",
            Self::MailControl => "mail:control",
            Self::Memory => "memory",
            Self::Manage => "manage",
        }
    }
}

/// Who asks the hub to reach a node.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Requester<'a> {
    /// The command line, with the server's secret.
    Cli,
    Device,
    /// A process sharing the hub's state, as it attaches to a session or
    /// opens its mail channel.
    Local,
    /// A paired node, as it opens its own mail channel.
    Node(&'a str),
    /// The hub's own work: the lists it keeps of each node, and waking the
    /// agents its mail waits for.
    Hub,
    /// Whoever holds a ticket or capability a node put in a frame's URL.
    Capability,
}

impl<'a> Requester<'a> {
    /// A principal as it asks the hub. A hub calling this process over a
    /// link reaches nothing beyond the hub's own work.
    pub(crate) fn of(principal: &'a Principal) -> Self {
        match principal {
            Principal::Cli => Self::Cli,
            Principal::Device(_) => Self::Device,
            Principal::Hub(_) => Self::Hub,
        }
    }

    /// Whether it proved who it is, so may learn which nodes are paired.
    pub(crate) fn credentialed(self) -> bool {
        !matches!(self, Self::Capability)
    }

    fn kind(self) -> &'static str {
        match self {
            Self::Cli => "the command line",
            Self::Device => "a device",
            Self::Local => "a process of this machine",
            Self::Node(_) => "a node",
            Self::Hub => "the hub, acting for no one,",
            Self::Capability => "a frame",
        }
    }
}

/// What on a node a request reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Resource {
    /// Its HTTP routes of `service`, `None` for its sessions and projects.
    Routes(Option<LinkService>),
    /// An ACP socket to its sessions.
    Acp,
    /// A native attach to one of its sessions.
    Native,
    /// The node's mail channel to the hub.
    Mail,
    /// An agent the hub opens on it for mail.
    Wake,
    /// The node's memory channel to the hub.
    Memory,
    /// Its projects channel, by which the hub's operator binds its folders.
    Projects,
    /// Its management routes: its settings and provider accounts.
    Manage,
}

impl Resource {
    fn scope(self) -> Scope {
        match self {
            Self::Routes(None) | Self::Acp | Self::Native => Scope::Sessions,
            Self::Routes(Some(LinkService::Workbench)) => Scope::Workbench,
            Self::Routes(Some(LinkService::Terminal)) => Scope::Terminal,
            Self::Routes(Some(LinkService::Browser)) => Scope::Browser,
            Self::Routes(Some(LinkService::Mail)) | Self::Mail => Scope::Mail,
            Self::Routes(Some(LinkService::Memory)) | Self::Memory => Scope::Memory,
            Self::Wake => Scope::MailWake,
            Self::Projects | Self::Manage => Scope::Manage,
        }
    }

    fn kind(self) -> &'static str {
        match self {
            Self::Routes(_) => "the node's routes",
            Self::Acp => "the node's sessions over ACP",
            Self::Native => "the node's sessions by native attach",
            Self::Mail => "the node's mail channel",
            Self::Wake => "the node's agents to wake them",
            Self::Memory => "the node's memory channel",
            Self::Projects => "the node's project folders",
            Self::Manage => "the node's settings and provider accounts",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Read,
    /// Anything else: a write, a socket, or a channel.
    Change,
}

/// The node a request reaches: its id, and the scopes the hub granted it.
pub(crate) struct Target<'a> {
    pub id: &'a str,
    pub scopes: &'a BTreeSet<Scope>,
}

#[derive(Debug, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[expect(
    clippy::enum_variant_names,
    reason = "the names are the refusal kinds clients read"
)]
pub(crate) enum Refusal {
    #[error("This hub does not grant the node the {} scope", .scope.name())]
    NotGranted { scope: Scope },
    #[error(
        "This hub does not manage the node. On the node, caudra link manage hands it management"
    )]
    NotManaging,
    #[error("This hub does not let {} reach {}", .requester, .resource)]
    NotPermitted {
        requester: &'static str,
        resource: &'static str,
    },
}

impl Refusal {
    pub(crate) fn close_code(&self) -> CloseCode {
        CloseCode::PolicyDenied
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct Refused {
            #[serde(flatten)]
            kind: Refusal,
            error: String,
        }
        let error = self.to_string();
        (StatusCode::FORBIDDEN, Json(Refused { kind: self, error })).into_response()
    }
}

/// Whether the hub lets `requester` reach `resource` of `node` to `action`
/// it: what each requester may ask for at all, then whether the hub granted
/// the node the scope that covers it.
pub(crate) fn authorize(
    requester: Requester,
    node: Target,
    resource: Resource,
    action: Action,
) -> Result<(), Refusal> {
    let permitted = match (requester, resource) {
        (
            Requester::Cli | Requester::Device,
            Resource::Routes(_) | Resource::Acp | Resource::Projects | Resource::Manage,
        ) => true,
        (Requester::Local, Resource::Native | Resource::Mail) => true,
        (Requester::Node(id), Resource::Mail | Resource::Memory) => id == node.id,
        (Requester::Hub, Resource::Routes(_)) => action == Action::Read,
        (Requester::Hub, Resource::Wake) => true,
        (Requester::Capability, Resource::Routes(_)) => true,
        _ => false,
    };
    let scope = resource.scope();
    let refusal = if !permitted {
        Refusal::NotPermitted {
            requester: requester.kind(),
            resource: resource.kind(),
        }
    } else if !node.scopes.contains(&scope) {
        if scope == Scope::Manage {
            Refusal::NotManaging
        } else {
            Refusal::NotGranted { scope }
        }
    } else {
        return Ok(());
    };
    tracing::debug!(node = node.id, ?requester, ?resource, ?action, %refusal, "the hub refused to reach a node");
    Err(refusal)
}

#[cfg(test)]
mod tests {
    use caudra_config::LinkService;
    use test_case::test_case;

    use super::{Action, Refusal, Requester, Resource, Scope, Target, authorize};

    const NODE: &str = "node-a";
    const OTHER_NODE: &str = "node-b";
    const ALL: &[Scope] = &Scope::ALL;
    const NO_TERMINAL: &[Scope] = &[Scope::Sessions, Scope::Workbench, Scope::Browser];
    const NO_MAIL: &[Scope] = &[Scope::Sessions, Scope::MailWake];
    const NO_WAKE: &[Scope] = &[Scope::Sessions, Scope::Mail];
    const MANAGED: &[Scope] = &[Scope::Sessions, Scope::Manage];

    #[derive(Debug, PartialEq, Eq)]
    enum Decision {
        Admitted,
        NotPermitted,
        NotGranted(Scope),
        NotManaging,
    }

    fn decide(
        requester: Requester,
        scopes: &[Scope],
        resource: Resource,
        action: Action,
    ) -> Decision {
        let scopes = scopes.iter().copied().collect();
        let target = Target {
            id: NODE,
            scopes: &scopes,
        };
        match authorize(requester, target, resource, action) {
            Ok(()) => Decision::Admitted,
            Err(Refusal::NotPermitted { .. }) => Decision::NotPermitted,
            Err(Refusal::NotGranted { scope }) => Decision::NotGranted(scope),
            Err(Refusal::NotManaging) => Decision::NotManaging,
        }
    }

    #[test_case(Requester::Device, ALL, Resource::Routes(None), Action::Change, Decision::Admitted ; "device_changes_sessions")]
    #[test_case(Requester::Cli, ALL, Resource::Acp, Action::Change, Decision::Admitted ; "command_line_opens_acp")]
    #[test_case(Requester::Device, NO_TERMINAL, Resource::Routes(Some(LinkService::Terminal)), Action::Change, Decision::NotGranted(Scope::Terminal) ; "device_without_the_terminal_scope")]
    #[test_case(Requester::Device, NO_TERMINAL, Resource::Routes(Some(LinkService::Workbench)), Action::Read, Decision::Admitted ; "device_reads_the_workbench")]
    #[test_case(Requester::Device, &[Scope::Terminal], Resource::Acp, Action::Change, Decision::NotGranted(Scope::Sessions) ; "acp_without_the_sessions_scope")]
    #[test_case(Requester::Device, ALL, Resource::Native, Action::Change, Decision::NotPermitted ; "device_attaches_natively")]
    #[test_case(Requester::Device, ALL, Resource::Wake, Action::Change, Decision::NotPermitted ; "device_wakes")]
    #[test_case(Requester::Local, ALL, Resource::Native, Action::Change, Decision::Admitted ; "local_process_attaches")]
    #[test_case(Requester::Local, &[Scope::Terminal], Resource::Native, Action::Change, Decision::NotGranted(Scope::Sessions) ; "local_process_attaches_without_the_sessions_scope")]
    #[test_case(Requester::Local, ALL, Resource::Routes(None), Action::Read, Decision::NotPermitted ; "local_process_reads_routes")]
    #[test_case(Requester::Node(NODE), ALL, Resource::Mail, Action::Change, Decision::Admitted ; "node_opens_its_mail")]
    #[test_case(Requester::Node(NODE), NO_MAIL, Resource::Mail, Action::Change, Decision::NotGranted(Scope::Mail) ; "node_without_the_mail_scope")]
    #[test_case(Requester::Node(OTHER_NODE), ALL, Resource::Mail, Action::Change, Decision::NotPermitted ; "node_opens_another_nodes_mail")]
    #[test_case(Requester::Node(NODE), ALL, Resource::Acp, Action::Change, Decision::NotPermitted ; "node_opens_acp")]
    #[test_case(Requester::Hub, ALL, Resource::Routes(Some(LinkService::Terminal)), Action::Read, Decision::Admitted ; "hub_lists")]
    #[test_case(Requester::Hub, ALL, Resource::Routes(None), Action::Change, Decision::NotPermitted ; "hub_changes_for_no_one")]
    #[test_case(Requester::Hub, ALL, Resource::Acp, Action::Change, Decision::NotPermitted ; "hub_opens_acp_for_no_one")]
    #[test_case(Requester::Hub, ALL, Resource::Wake, Action::Change, Decision::Admitted ; "hub_wakes")]
    #[test_case(Requester::Hub, NO_WAKE, Resource::Wake, Action::Change, Decision::NotGranted(Scope::MailWake) ; "hub_wakes_without_the_wake_scope")]
    #[test_case(Requester::Hub, NO_TERMINAL, Resource::Routes(Some(LinkService::Terminal)), Action::Read, Decision::NotGranted(Scope::Terminal) ; "hub_lists_without_the_scope")]
    #[test_case(Requester::Local, ALL, Resource::Mail, Action::Change, Decision::Admitted ; "local_process_opens_mail")]
    #[test_case(Requester::Capability, NO_TERMINAL, Resource::Routes(Some(LinkService::Browser)), Action::Read, Decision::Admitted ; "frame_loads_a_granted_service")]
    #[test_case(Requester::Capability, &[Scope::Sessions], Resource::Routes(Some(LinkService::Browser)), Action::Read, Decision::NotGranted(Scope::Browser) ; "frame_without_the_scope")]
    #[test_case(Requester::Capability, ALL, Resource::Acp, Action::Change, Decision::NotPermitted ; "frame_opens_acp")]
    #[test_case(Requester::Device, MANAGED, Resource::Manage, Action::Change, Decision::Admitted ; "device_manages_a_managed_node")]
    #[test_case(Requester::Cli, MANAGED, Resource::Manage, Action::Read, Decision::Admitted ; "command_line_reads_a_managed_node")]
    #[test_case(Requester::Device, ALL, Resource::Manage, Action::Read, Decision::NotManaging ; "device_reads_a_node_this_hub_does_not_manage")]
    #[test_case(Requester::Capability, MANAGED, Resource::Manage, Action::Read, Decision::NotPermitted ; "frame_reads_management")]
    #[test_case(Requester::Hub, MANAGED, Resource::Manage, Action::Read, Decision::NotPermitted ; "hub_reads_management_for_no_one")]
    #[test_case(Requester::Local, MANAGED, Resource::Manage, Action::Read, Decision::NotPermitted ; "local_process_reads_management")]
    #[test_case(Requester::Node(NODE), MANAGED, Resource::Manage, Action::Change, Decision::NotPermitted ; "node_manages_itself")]
    #[test_case(Requester::Node(OTHER_NODE), MANAGED, Resource::Manage, Action::Change, Decision::NotPermitted ; "sibling_node_manages")]
    #[test_case(Requester::Device, MANAGED, Resource::Projects, Action::Change, Decision::Admitted ; "device_binds_a_managed_nodes_folder")]
    #[test_case(Requester::Device, ALL, Resource::Projects, Action::Change, Decision::NotManaging ; "device_binds_a_folder_of_a_node_this_hub_does_not_manage")]
    #[test_case(Requester::Hub, MANAGED, Resource::Projects, Action::Change, Decision::NotPermitted ; "hub_binds_folders_for_no_one")]
    fn the_hub_decides_who_reaches_what_of_a_node(
        requester: Requester,
        scopes: &[Scope],
        resource: Resource,
        action: Action,
        expected: Decision,
    ) {
        assert_eq!(decide(requester, scopes, resource, action), expected);
    }

    #[test_case(Scope::Sessions, "sessions" ; "sessions")]
    #[test_case(Scope::Workbench, "workbench" ; "workbench")]
    #[test_case(Scope::Terminal, "terminal" ; "terminal")]
    #[test_case(Scope::Browser, "browser" ; "browser")]
    #[test_case(Scope::Mail, "mail" ; "mail")]
    #[test_case(Scope::MailWake, "mail:wake" ; "mail_wake")]
    #[test_case(Scope::MailControl, "mail:control" ; "mail_control")]
    fn a_scope_keeps_its_name_on_the_wire_and_the_command_line(scope: Scope, name: &str) {
        assert_eq!(serde_json::to_value(scope).unwrap(), name);
        assert_eq!(Scope::named(name), Some(scope));
    }

    #[test]
    fn pairing_never_grants_mail_control() {
        assert!(!Scope::paired().contains(&Scope::MailControl));
        assert_eq!(Scope::paired().len(), Scope::ALL.len() - 1);
    }

    #[test]
    fn no_owner_grants_manage() {
        assert_eq!(Scope::named(Scope::Manage.name()), None);
        assert!(!Scope::all().contains(&Scope::Manage));
    }
}
