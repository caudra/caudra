use axum::Json;
use axum::response::{IntoResponse, Response};
use caudra_config::LinkService;
use caudra_link::control::ProcessKind;
use caudra_link::identity::Locator;
use caudra_storage::id::{SessionId, SessionRef};
use http::StatusCode;
use serde::{Deserialize, Serialize};

use super::{Attached, Carries, Linked, PolicyView};
use crate::node::NOT_SERVED;
use crate::projects::ProjectError;
use crate::terminal::TerminalRefusal;
use crate::workbench::page::{HELPER_SEGMENT, PAGE_SEGMENT, UNSELECTED_INSTANCE};

pub(super) const CONTROL_PAUSED: &str = "Remote control is paused";
const NEW_SESSIONS_OFF: &str = "this machine lets a hub reach only the sessions it already runs, since its link limits turn new sessions off";
const SESSION_OUTSIDE_ROOTS: &str =
    "is outside every root its link limits let a hub start sessions in";
const SESSION_NOT_SERVED: &str = "session is not served by this process";
const MISSING_DIRECTORY: &str = "Choose the new session's directory";
const NO_INSTANCE: &str = "No linked instance admits this request";
pub(crate) const MACHINE_NOT_SERVED: &str = "A TUI serves hubs only its sessions. caudra node serves its machine's terminals, browser, workbench, and settings";
/// What a process serves for its whole machine, which a TUI never serves a
/// hub.
const MACHINE_SERVICES: [LinkService; 3] = [
    LinkService::Terminal,
    LinkService::Browser,
    LinkService::Workbench,
];
/// The first segment of each node route, relative to the node's prefix.
const TERMINALS_SEGMENT: &str = "terminals";
/// Served as terminals are, since a computer's terminals are among them.
const COMPUTERS_SEGMENT: &str = "computers";
const BROWSER_SEGMENT: &str = "browser";
const OVERVIEW_SEGMENT: &str = "overview";
pub(crate) const WORKTREES_SEGMENT: &str = "worktrees";
const SESSIONS_SEGMENT: &str = "sessions";
const INCOGNITO_SEGMENT: &str = "incognito";
const PROJECTS_SEGMENT: &str = "projects";
const FOLDERS_SEGMENT: &str = "folders";
const MEDIA_SEGMENT: &str = "media";
const MANAGE_SEGMENT: &str = "manage";
const SHEET_SEGMENT: &str = "sheet";
const PDF_SEGMENT: &str = "pdf";

#[derive(Default, Deserialize)]
pub(crate) struct Selection {
    pub node: Option<String>,
    pub instance: Option<String>,
    pub session: Option<String>,
    pub cwd: Option<String>,
    #[serde(default)]
    pub new_session: bool,
    #[serde(skip)]
    pub service: Option<LinkService>,
    /// It manages the node: reaches its settings or provider accounts, which one
    /// process of the node serves for the whole machine.
    #[serde(skip)]
    pub manage: bool,
    #[serde(skip)]
    http: bool,
    #[serde(skip)]
    mutation: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct InstanceRefusal {
    instance: String,
    process_kind: ProcessKind,
    pid: u32,
    reason: String,
}

impl InstanceRefusal {
    fn new(attached: &Attached, reason: String) -> Self {
        Self {
            instance: attached.instance.to_string(),
            process_kind: attached.process_kind.clone(),
            pid: attached.pid,
            reason,
        }
    }
}

fn explain(candidates: &[InstanceRefusal]) -> String {
    match candidates {
        [] => NO_INSTANCE.to_owned(),
        [only] => only.reason.clone(),
        _ => candidates
            .iter()
            .map(|candidate| {
                let kind = match candidate.process_kind {
                    ProcessKind::Tui => "TUI",
                    ProcessKind::Headless => "Headless node",
                    ProcessKind::Server => "Server",
                };
                format!("{kind} (PID {}): {}", candidate.pid, candidate.reason)
            })
            .collect::<Vec<_>>()
            .join("; "),
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum RoutingRefusal {
    #[error("This instance is not linked")]
    UnknownInstance,
    #[error("The session's instance is offline")]
    OfflineInstance,
    #[error("{}", explain(.candidates))]
    SessionNotServed { candidates: Vec<InstanceRefusal> },
    #[error("{}", explain(.candidates))]
    PolicyDenied { candidates: Vec<InstanceRefusal> },
    #[error("{}", explain(.candidates))]
    ServiceDenied {
        service: &'static str,
        candidates: Vec<InstanceRefusal>,
    },
}

impl IntoResponse for RoutingRefusal {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct Refusal {
            #[serde(flatten)]
            kind: RoutingRefusal,
            error: String,
        }
        let status = match self {
            Self::UnknownInstance | Self::SessionNotServed { .. } => StatusCode::NOT_FOUND,
            Self::OfflineInstance => StatusCode::SERVICE_UNAVAILABLE,
            Self::PolicyDenied { .. } | Self::ServiceDenied { .. } => StatusCode::FORBIDDEN,
        };
        let error = self.to_string();
        (status, Json(Refusal { kind: self, error })).into_response()
    }
}

impl Selection {
    /// The selection for an HTTP request for `path`, relative to a node's
    /// prefix, with the service it reaches, `None` for its sessions and
    /// projects and for its management. A path whose first segment no node
    /// route starts with reaches nothing, so no scope covers it.
    pub(crate) fn for_http(mut self, path: &str, mutation: bool) -> Option<Self> {
        self.http = true;
        self.mutation = mutation;
        let mut parts = path.trim_start_matches('/').split('/');
        self.service = match parts.next()? {
            TERMINALS_SEGMENT | COMPUTERS_SEGMENT => Some(LinkService::Terminal),
            BROWSER_SEGMENT => Some(LinkService::Browser),
            OVERVIEW_SEGMENT => Some(LinkService::Workbench),
            WORKTREES_SEGMENT => match parts.nth(1) {
                None | Some(SESSIONS_SEGMENT) => None,
                Some(operation) => {
                    let segment = match operation {
                        PAGE_SEGMENT => parts.nth(1),
                        HELPER_SEGMENT => parts.next(),
                        _ => None,
                    };
                    if let Some(instance) = segment {
                        self.instance =
                            (instance != UNSELECTED_INSTANCE).then(|| instance.to_owned());
                    }
                    Some(LinkService::Workbench)
                }
            },
            SESSIONS_SEGMENT => {
                if let Some(session) = parts.next().filter(|id| id.parse::<SessionRef>().is_ok()) {
                    self.session = Some(session.to_owned());
                }
                None
            }
            PROJECTS_SEGMENT | FOLDERS_SEGMENT | MEDIA_SEGMENT | SHEET_SEGMENT | PDF_SEGMENT
            | INCOGNITO_SEGMENT => None,
            MANAGE_SEGMENT => {
                self.manage = true;
                None
            }
            _ => return None,
        };
        Some(self)
    }

    /// Whether it reaches what a process serves for its whole machine: its
    /// terminals, browser, workbench, or management.
    fn machine(&self) -> bool {
        self.manage
            || self
                .service
                .is_some_and(|service| MACHINE_SERVICES.contains(&service))
    }

    /// Whether the hub's own node serves it for a node of this machine,
    /// which shares the hub's state directory, that `only_tuis` link: the
    /// browsers of the server that state directory runs, and while only
    /// TUIs link the node, the rest of what a process serves for its whole
    /// machine, for the folders they lend the hub.
    pub(crate) fn served_by_hub(&self, only_tuis: bool) -> bool {
        self.service == Some(LinkService::Browser) || (only_tuis && self.machine())
    }

    /// Why `attached` never serves this request: a TUI serves hubs only the
    /// sessions it announced, so never one `unannounced` asks for, and none
    /// of its machine's services.
    fn refused_by_kind(&self, attached: &Attached, unannounced: bool) -> Option<&'static str> {
        if attached.process_kind != ProcessKind::Tui {
            None
        } else if unannounced {
            Some(SESSION_NOT_SERVED)
        } else {
            self.machine().then_some(MACHINE_NOT_SERVED)
        }
    }

    fn reason(&self, policy: &PolicyView) -> Option<String> {
        if policy.paused && (self.new_session || self.mutation) {
            return Some(CONTROL_PAUSED.to_owned());
        }
        if let Some(service) = self.service
            && !policy.services.contains(service.name())
        {
            return Some(format!("{NOT_SERVED} {}", service.name()));
        }
        if self.new_session {
            if !policy.allow_new_sessions {
                return Some(NEW_SESSIONS_OFF.to_owned());
            }
            if self.cwd.is_none() {
                return Some(MISSING_DIRECTORY.to_owned());
            }
        }
        if let Some(cwd) = &self.cwd
            && !policy.roots.iter().any(|root| below(cwd, root))
        {
            return Some(if self.service == Some(LinkService::Terminal) {
                TerminalRefusal::OutsideRoots(cwd.into()).to_string()
            } else if self.http {
                ProjectError::OutsideRoots(cwd.into()).to_string()
            } else {
                format!("{cwd} {SESSION_OUTSIDE_ROOTS}")
            });
        }
        None
    }
}

impl Linked {
    /// The processes whose links carry channels.
    pub(super) fn serving(&self) -> impl Iterator<Item = &Attached> {
        self.instances
            .iter()
            .filter(|attached| attached.carries == Carries::Channels)
    }

    /// Whether `instance` is linked for local control only.
    pub(super) fn controls_only(&self, instance: &Locator) -> bool {
        self.instances
            .iter()
            .any(|attached| attached.instance == *instance && attached.carries == Carries::Control)
    }

    /// The process that announced `session`, while its link carries channels.
    pub(super) fn holder(&self, session: SessionId) -> Option<&Attached> {
        let announced = self.sessions.get(&session).filter(|told| !told.offline)?;
        self.serving()
            .find(|attached| attached.instance == announced.holder.instance)
    }

    pub(super) fn select(&self, selection: &Selection) -> Result<&Attached, RoutingRefusal> {
        if let Some(instance) = &selection.instance {
            let attached = self.serving_instance(instance)?;
            return match selection.refused_by_kind(attached, false) {
                None => Ok(attached),
                Some(reason) => Err(RoutingRefusal::PolicyDenied {
                    candidates: vec![InstanceRefusal::new(attached, reason.to_owned())],
                }),
            };
        }
        if selection.manage {
            let (tuis, others): (Vec<&Attached>, Vec<&Attached>) = self
                .serving()
                .partition(|attached| attached.process_kind == ProcessKind::Tui);
            return preferred(others.into_iter()).ok_or_else(|| RoutingRefusal::PolicyDenied {
                candidates: tuis
                    .into_iter()
                    .map(|tui| InstanceRefusal::new(tui, MACHINE_NOT_SERVED.to_owned()))
                    .collect(),
            });
        }
        let owner = selection.session.as_ref().and_then(|session| {
            session
                .parse::<SessionRef>()
                .ok()
                .and_then(|session| self.sessions.get(&session.id()))
                .filter(|_| !selection.machine())
        });
        if let Some(owner) = owner {
            let attached = self
                .serving()
                .find(|attached| attached.instance == owner.holder.instance)
                .filter(|_| !owner.offline)
                .ok_or(RoutingRefusal::OfflineInstance)?;
            return match selection.reason(&attached.policy) {
                None => Ok(attached),
                Some(reason) => Err(RoutingRefusal::PolicyDenied {
                    candidates: vec![InstanceRefusal::new(attached, reason)],
                }),
            };
        }
        self.admitted(selection, selection.session.is_some())
    }

    pub(super) fn serving_instance(&self, instance: &str) -> Result<&Attached, RoutingRefusal> {
        let instance = Locator::parse(instance).map_err(|_| RoutingRefusal::UnknownInstance)?;
        self.serving()
            .find(|attached| attached.instance == instance)
            .ok_or(RoutingRefusal::UnknownInstance)
    }

    /// The process that opens a persistent agent's conversation in `cwd`,
    /// `new` when it was never opened: one that starts sessions it did not
    /// announce, so never a TUI, and one the policy admits.
    pub(super) fn agent_host(&self, cwd: &str, new: bool) -> Result<&Attached, RoutingRefusal> {
        let selection = Selection {
            cwd: Some(cwd.to_owned()),
            new_session: new,
            mutation: true,
            ..Selection::default()
        };
        self.admitted(&selection, true)
    }

    /// The serving process `selection` admits, where a TUI serves only the
    /// sessions it announced and so never one `unannounced` asks for. Of
    /// several, the one [`preferred`] picks serves it.
    fn admitted(
        &self,
        selection: &Selection,
        unannounced: bool,
    ) -> Result<&Attached, RoutingRefusal> {
        let mut admitted = Vec::new();
        let mut candidates = Vec::new();
        for attached in self.serving() {
            let reason = selection
                .refused_by_kind(attached, unannounced)
                .map(str::to_owned)
                .or_else(|| selection.reason(&attached.policy));
            match reason {
                Some(reason) => candidates.push(InstanceRefusal::new(attached, reason)),
                None => admitted.push(attached),
            }
        }
        if let Some(attached) = preferred(admitted.into_iter()) {
            return Ok(attached);
        }
        let refusal = if let Some(service) = selection.service
            && self
                .serving()
                .all(|attached| !attached.policy.services.contains(service.name()))
        {
            RoutingRefusal::ServiceDenied {
                service: service.name(),
                candidates,
            }
        } else if selection.session.is_some() {
            RoutingRefusal::SessionNotServed { candidates }
        } else {
            RoutingRefusal::PolicyDenied { candidates }
        };
        Err(refusal)
    }
}

/// Whether `path` is `root` or a folder in it. Both belong to another machine,
/// which may run another OS. The selected node resolves symlinks and enforces
/// roots again before serving the request.
pub(crate) fn below(path: &str, root: &str) -> bool {
    let windows = root.starts_with("\\\\") || root.as_bytes().get(1) == Some(&b':');
    match (components(path, windows), components(root, windows)) {
        (Some(path), Some(root)) => path.starts_with(&root),
        _ => false,
    }
}

/// Of `processes`, the `caudra node`, else the one linked longest. A paired
/// node links one process, so only the hub's own machine, whose TUIs link
/// beside its node, ever has a choice.
fn preferred<'a>(processes: impl Iterator<Item = &'a Attached>) -> Option<&'a Attached> {
    processes.min_by_key(|attached| {
        (
            attached.process_kind != ProcessKind::Headless,
            attached.linked_at,
        )
    })
}

fn components(path: &str, windows: bool) -> Option<Vec<&str>> {
    let separator = |ch| ch == '/' || (windows && ch == '\\');
    let drive = windows && path.as_bytes().get(1) == Some(&b':');
    if !path.starts_with(separator) && !(drive && path[2..].starts_with(separator)) {
        return None;
    }
    let prefix = if windows && path.starts_with("\\\\") {
        2
    } else {
        usize::from(drive)
    };
    let mut parts = Vec::new();
    for part in path.split(separator) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.len() > prefix {
                    parts.pop();
                }
            }
            _ => parts.push(part),
        }
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use caudra_config::LinkService;
    use caudra_link::control::ProcessKind;
    use test_case::test_case;

    use super::{
        CONTROL_PAUSED, InstanceRefusal, NEW_SESSIONS_OFF, SESSION_OUTSIDE_ROOTS, Selection, below,
        explain,
    };
    use crate::link::PolicyView;

    const ROOT: &str = "/work/project";
    const TERMINAL: &str = "terminal";

    #[test_case("page/cap/i/file", Some("i"); "page_instance")]
    #[test_case("page/cap/_/file", None; "no_page_instance")]
    #[test_case("page-helper/i/page-helper.js", Some("i"); "page_helper_instance")]
    #[test_case("pages/cap/keep", Some("query"); "page_keep_query_instance")]
    fn page_routing_uses_instance_segment(path: &str, expected: Option<&str>) {
        let selection = Selection {
            instance: Some("query".into()),
            ..Selection::default()
        }
        .for_http(&format!("/worktrees/tree/{path}"), false)
        .unwrap();
        assert_eq!(selection.instance.as_deref(), expected);
        assert_eq!(selection.service, Some(LinkService::Workbench));
    }

    #[test_case("status", false; "intel_status_read")]
    #[test_case("definition", false; "intel_definition_read")]
    #[test_case("ticket", true; "intel_ticket_mutation")]
    #[test_case("connect", true; "intel_upgrade_mutation")]
    fn intel_is_a_workbench_service_and_respects_pause(operation: &str, mutation: bool) {
        let selection = Selection::default()
            .for_http(&format!("/worktrees/tree/intel/{operation}"), mutation)
            .unwrap();
        assert_eq!(selection.service, Some(LinkService::Workbench));
        let policy = PolicyView {
            revision: 1,
            paused: true,
            allow_new_sessions: false,
            roots: vec![ROOT.to_owned()],
            max_permission_mode: String::new(),
            services: [LinkService::Workbench.name().to_owned()].into(),
        };
        assert_eq!(
            selection.reason(&policy),
            mutation.then(|| CONTROL_PAUSED.to_owned())
        );
        let denied = PolicyView {
            paused: false,
            services: Default::default(),
            ..policy
        };
        assert!(selection.reason(&denied).is_some());
    }

    #[test_case(false; "listing")]
    #[test_case(true; "creating")]
    fn a_paused_node_lists_folders_but_creates_none(mutation: bool) {
        let selection = Selection::default().for_http("/folders", mutation).unwrap();
        let paused = PolicyView {
            revision: 1,
            paused: true,
            allow_new_sessions: true,
            roots: vec![ROOT.to_owned()],
            max_permission_mode: String::new(),
            services: Default::default(),
        };

        assert_eq!(
            selection.reason(&paused),
            mutation.then(|| CONTROL_PAUSED.to_owned())
        );
    }

    #[test_case("/overview"; "overview")]
    #[test_case("/worktrees/tree/git/graph"; "worktree_route")]
    fn workbench_routes_need_the_workbench_service(path: &str) {
        assert_eq!(
            Selection::default()
                .for_http(path, false)
                .map(|selection| selection.service),
            Some(Some(LinkService::Workbench))
        );
    }

    #[test_case("/sessions/search", Some(None); "sessions")]
    #[test_case("/projects", Some(None); "projects")]
    #[test_case("/worktrees/tree/sessions", Some(None); "worktree_sessions")]
    #[test_case("/media/hash/frame-ticket", Some(None); "media")]
    #[test_case("/manage/provider-accounts", Some(None); "manage")]
    #[test_case("/sheet/convert", Some(None); "sheet_convert")]
    #[test_case("/pdf/diff", Some(None); "pdf_diff")]
    #[test_case("/terminals/1", Some(Some(LinkService::Terminal)); "terminal")]
    #[test_case("/computers/dev/terminals", Some(Some(LinkService::Terminal)); "computer_terminal")]
    #[test_case("/browser/project/status", Some(Some(LinkService::Browser)); "browser")]
    #[test_case("/f/media/hash/frame", None; "frame_segment")]
    #[test_case("/unknown", None; "unknown_segment")]
    #[test_case("", None; "empty")]
    fn a_route_reaches_its_service_and_an_unknown_one_nothing(
        path: &str,
        expected: Option<Option<LinkService>>,
    ) {
        assert_eq!(
            Selection::default()
                .for_http(path, false)
                .map(|selection| selection.service),
            expected
        );
    }

    #[test_case("/manage/provider-accounts/refresh", true; "management")]
    #[test_case("/projects/manage", false; "projects")]
    fn only_management_routes_manage(path: &str, manage: bool) {
        let selection = Selection::default().for_http(path, false).unwrap();

        assert_eq!(selection.manage, manage);
    }

    #[test_case(false; "one_candidate")]
    #[test_case(true; "several_candidates")]
    fn denied_candidates_keep_each_nodes_reason(several: bool) {
        let mut candidates = vec![InstanceRefusal {
            instance: String::new(),
            process_kind: ProcessKind::Tui,
            pid: 1,
            reason: NEW_SESSIONS_OFF.to_owned(),
        }];
        let expected = if several {
            candidates.push(InstanceRefusal {
                instance: String::new(),
                process_kind: ProcessKind::Headless,
                pid: 2,
                reason: CONTROL_PAUSED.to_owned(),
            });
            format!("TUI (PID 1): {NEW_SESSIONS_OFF}; Headless node (PID 2): {CONTROL_PAUSED}")
        } else {
            NEW_SESSIONS_OFF.to_owned()
        };
        assert_eq!(explain(&candidates), expected);
    }

    #[test_case(ROOT, true; "root")]
    #[test_case("/work/project/child", true; "child_cwd")]
    #[test_case("/work/elsewhere", false; "outside_cwd")]
    fn a_new_session_may_start_anywhere_inside_the_roots(cwd: &str, admitted: bool) {
        let policy = PolicyView {
            revision: 1,
            paused: false,
            allow_new_sessions: true,
            roots: vec![ROOT.to_owned()],
            max_permission_mode: String::new(),
            services: Default::default(),
        };
        let selection = Selection {
            cwd: Some(cwd.to_owned()),
            new_session: true,
            ..Selection::default()
        };
        assert_eq!(
            selection.reason(&policy),
            (!admitted).then(|| format!("{cwd} {SESSION_OUTSIDE_ROOTS}")),
        );
    }

    #[test_case("/work/project", ROOT, true; "root")]
    #[test_case("/work/project/child", ROOT, true; "descendant")]
    #[test_case("/work/project-other", ROOT, false; "shared_prefix")]
    #[test_case("/work/project/../other", ROOT, false; "parent_components")]
    #[test_case("/work/project/./child", ROOT, true; "current_components")]
    #[test_case("/work/project/child/..", ROOT, true; "parent_inside")]
    #[test_case("/work/project", "/", true; "filesystem_root")]
    #[test_case(r"C:\work\project\child", r"C:\work\project", true; "windows_descendant")]
    #[test_case(r"C:\work\project-other", r"C:\work\project", false; "windows_prefix")]
    #[test_case(r"C:\work\project\..\other", r"C:\work\project", false; "windows_traversal")]
    #[test_case(r"C:\work\project\child\..", r"C:\work\project", true; "windows_parent_inside")]
    fn remote_paths_are_matched_without_probing_the_hub_filesystem(
        path: &str,
        root: &str,
        admitted: bool,
    ) {
        assert_eq!(below(path, root), admitted);
    }

    #[test_case(false, true, true; "allowed_new")]
    #[test_case(false, false, false; "new_disabled")]
    #[test_case(true, true, false; "paused")]
    fn new_session_routing_requires_the_announced_permission(
        paused: bool,
        allow_new_sessions: bool,
        admitted: bool,
    ) {
        let policy = PolicyView {
            revision: 1,
            paused,
            allow_new_sessions,
            roots: vec![ROOT.to_owned()],
            max_permission_mode: String::new(),
            services: [TERMINAL.to_owned()].into(),
        };
        let selection = Selection {
            cwd: Some(ROOT.to_owned()),
            new_session: true,
            ..Selection::default()
        };
        assert_eq!(selection.reason(&policy).is_none(), admitted);
        assert!(
            Selection {
                cwd: None,
                ..selection
            }
            .reason(&policy)
            .is_some()
        );
    }
}
