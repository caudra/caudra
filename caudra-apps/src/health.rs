//! How an installed app is doing, read from its ledger, its bindings and what it depends on now:
//! the connections saved, the user's MCP servers, the decision engine and the embedding endpoint.
//! One [`Health`] for the apps page's badge, and every [`Reason`] behind it. [`preflight`] checks
//! the same dependencies before a trigger occurrence runs.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use caudra_storage::apps::{
    AppActivity, AppBinding, AppError, OccurrenceStatus, RunRecord, RunStatus,
};
use caudra_storage::id::AppRunId;
use serde::Serialize;
use serde_json::{Value, json};

use crate::bindings::{Available, MCP_SERVICE, McpTool, SESSION_SERVICE, granted_tool};
use crate::engine::{ErrorKind, ToolError};
use crate::invoke::{Apps, InvokeError, holds};
use crate::meta::AppMeta;
use crate::store::Revision;
use crate::triggers::BUDGET_WINDOW;

/// How long a trigger counts as limited after it last settled an occurrence as limited: the
/// rolling window its runs are budgeted in.
pub const LIMITED_WINDOW: Duration = BUDGET_WINDOW;
/// How long past its wall-time limit a run may stay started before whether it finished is
/// unknown: the server running it stopped, or its record was never written.
pub const STALL_GRACE: Duration = Duration::from_secs(60);
/// Why a run the user dismissed failed, and the occurrence it ran for with it.
pub const DISMISSED: &str =
    "Dismissed on the Apps page. Caudra does not know whether the run finished.";
const DISMISSED_AT: &str = "dismissed_at";
const OUTCOME_ERROR: &str = "error";
const ERROR_KIND: &str = "kind";
const EFFECT_OUTCOME: &str = "outcome";
const UNKNOWN: &str = "unknown";
/// What the detail of an occurrence [`preflight`] refused starts with. Health skips such an
/// occurrence: the dependency reason that refused it stands on its own.
pub const NEEDS_SETUP: &str = "Needs setup: ";

/// How an app is doing. The variants are in precedence order: an app is as the first of them
/// any of its [`Reason`]s gives it, so `Failing` > `Unknown` > `NeedsSetup` > `Limited` >
/// `Paused` > `Ok`. A paused trigger gives `Paused` only while every trigger the app declares is
/// paused; with others running it is a note an `Ok` app may carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    /// Its newest finished run failed or was refused, or a trigger's newest occurrence did.
    Failing,
    /// Whether something it did took effect is unknown: a write through a connection that may
    /// have reached the service, or a run that never finished.
    Unknown,
    /// Something it declares is not usable: a role or messaging name without a binding that
    /// holds, an MCP server gone or failing, or the decision engine or embedding endpoint.
    NeedsSetup,
    /// A trigger spent its runs within [`LIMITED_WINDOW`].
    Limited,
    /// Every trigger it declares is paused.
    Paused,
    Ok,
}

/// One thing behind an app's [`Health`]. Unix milliseconds throughout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reason {
    /// The newest finished run failed or was refused.
    RunFailed {
        run: String,
        tool: String,
        status: RunStatus,
        error: Option<ErrorKind>,
        finished_at: Option<u64>,
    },
    /// The newest occurrence of a trigger that left the queue failed or was refused before or
    /// in its run.
    TriggerFailed {
        trigger: String,
        status: OccurrenceStatus,
        detail: Option<String>,
        at: u64,
    },
    /// The newest finished run did something whose outcome is unknown.
    OutcomeUnknown {
        run: String,
        tool: String,
        finished_at: Option<u64>,
    },
    /// A run is still started long past its wall-time limit.
    RunStalled {
        run: String,
        tool: String,
        started_at: u64,
    },
    /// A role or messaging name has no binding that holds for the active revision.
    Unbound {
        role: String,
        service: String,
    },
    /// A role is bound to a connection that is no longer saved, or that signs in as another user
    /// than the one the role was granted for.
    ConnectionGone {
        role: String,
        service: String,
        connection: String,
        label: String,
    },
    /// A trigger settled an occurrence as limited.
    TriggerLimited {
        trigger: String,
        at: u64,
    },
    TriggerPaused {
        trigger: String,
        since: u64,
    },
    /// An MCP role is bound to a server the user's MCP config no longer serves as granted.
    McpServerGone {
        role: String,
        server: String,
        cause: McpGoneCause,
    },
    /// An MCP role's server is defined as granted, and this process saw it fail.
    McpUnusable {
        role: String,
        server: String,
        cause: McpUnusableCause,
    },
    /// The app asks the decision engine, which cannot answer.
    DecisionsUnavailable {
        cause: EndpointProblem,
    },
    /// The app asks the embedding endpoint, which cannot answer.
    EmbeddingsUnavailable {
        cause: EndpointProblem,
    },
}

/// Why a bound MCP server is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum McpGoneCause {
    /// Neither the global mcp.toml nor the hub defines it now.
    Removed,
    Disabled,
    /// Its definition is not the one the role was granted.
    Changed,
}

/// What this process saw go wrong with a bound MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum McpUnusableCause {
    /// It needs a sign-in on the MCP page.
    SignIn,
    Refused,
    StartFailed,
    /// It no longer lists a tool the role was granted.
    ToolGone,
    /// It lists a tool the role was granted as a read as one that may write.
    GrantChanged,
    /// The user's MCP config did not read, so whether it still serves the role as granted is
    /// unknown until it does.
    ConfigUnreadable,
}

/// Why the decision engine or the embedding endpoint cannot answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndpointProblem {
    NotConfigured,
    /// It needs a key and none is saved.
    Credential,
    /// It refused the key it was last asked with.
    Refused,
}

impl EndpointProblem {
    fn describe(self, endpoint: &str) -> String {
        match self {
            Self::NotConfigured => "not configured".to_owned(),
            Self::Credential => "no key saved".to_owned(),
            Self::Refused => format!("{endpoint} refused its key"),
        }
    }
}

/// Whether the decision engine or the embedding endpoint can answer, as far as the process knows
/// without asking it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointReadiness {
    Ready,
    Unavailable(EndpointProblem),
}

/// The user's MCP servers as one read found them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpServers {
    pub servers: Vec<McpServerState>,
    /// Every file of the config read. When one did not, a server missing or defined otherwise
    /// may be one that file defines.
    pub complete: bool,
}

/// One of the user's MCP servers, global or lent by the hub, as health reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerState {
    pub name: String,
    /// What it answers for now, which a binding names as its identity.
    pub authority: String,
    pub enabled: bool,
    /// What this process saw of it, running under `authority`; `None` while it does not run it
    /// or it has not settled.
    pub observed: Option<McpObserved>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpObserved {
    /// It runs and lists these tools.
    Listing(Vec<McpTool>),
    /// It did not get as far as listing tools.
    Failed(McpUnusableCause),
}

impl Reason {
    /// Whether it keeps a schedule occurrence from running: what does not hold until the user
    /// changes something. What this process saw fail, which may pass on its own, does not.
    pub fn blocks_runs(&self) -> bool {
        match self {
            Self::Unbound { .. } | Self::ConnectionGone { .. } | Self::McpServerGone { .. } => true,
            Self::McpUnusable { cause, .. } => matches!(
                cause,
                McpUnusableCause::ToolGone | McpUnusableCause::GrantChanged
            ),
            Self::DecisionsUnavailable { cause } | Self::EmbeddingsUnavailable { cause } => {
                matches!(
                    cause,
                    EndpointProblem::NotConfigured | EndpointProblem::Credential
                )
            }
            _ => false,
        }
    }

    pub fn health(&self) -> Health {
        match self {
            Self::RunFailed { .. } | Self::TriggerFailed { .. } => Health::Failing,
            Self::OutcomeUnknown { .. } | Self::RunStalled { .. } => Health::Unknown,
            Self::Unbound { .. }
            | Self::ConnectionGone { .. }
            | Self::McpServerGone { .. }
            | Self::McpUnusable { .. }
            | Self::DecisionsUnavailable { .. }
            | Self::EmbeddingsUnavailable { .. } => Health::NeedsSetup,
            Self::TriggerLimited { .. } => Health::Limited,
            Self::TriggerPaused { .. } => Health::Paused,
        }
    }
}

/// The reason in plain words, such as `mcp role tracker: server linear is disabled`.
impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RunFailed { tool, status, .. } => match status {
                RunStatus::Refused => write!(f, "a run of {tool} was refused"),
                _ => write!(f, "a run of {tool} failed"),
            },
            Self::TriggerFailed {
                trigger, detail, ..
            } => match detail {
                Some(detail) => write!(f, "trigger {trigger} failed: {detail}"),
                None => write!(f, "trigger {trigger} failed"),
            },
            Self::OutcomeUnknown { tool, .. } => {
                write!(f, "whether a run of {tool} took effect is unknown")
            }
            Self::RunStalled { tool, .. } => write!(f, "a run of {tool} never finished"),
            Self::Unbound { role, service } => match service.as_str() {
                SESSION_SERVICE => write!(f, "messaging name {role}: no session bound"),
                MCP_SERVICE => write!(f, "mcp role {role}: no server bound"),
                service => write!(f, "connection role {role}: no {service} connection bound"),
            },
            Self::ConnectionGone { role, label, .. } => write!(
                f,
                "connection role {role}: connection {label} removed or signed in as another user"
            ),
            Self::TriggerLimited { trigger, .. } => {
                write!(f, "trigger {trigger} used up its runs for the hour")
            }
            Self::TriggerPaused { trigger, .. } => write!(f, "trigger {trigger} is paused"),
            Self::McpServerGone {
                role,
                server,
                cause,
            } => {
                let gone = match cause {
                    McpGoneCause::Removed => "was removed",
                    McpGoneCause::Disabled => "is disabled",
                    McpGoneCause::Changed => "changed since it was granted",
                };
                write!(f, "mcp role {role}: server {server} {gone}")
            }
            Self::McpUnusable {
                role,
                server,
                cause,
            } => {
                let unusable = match cause {
                    McpUnusableCause::SignIn => "needs a sign-in",
                    McpUnusableCause::Refused => "refused the connection",
                    McpUnusableCause::StartFailed => "did not start",
                    McpUnusableCause::ToolGone => "no longer lists a granted tool",
                    McpUnusableCause::GrantChanged => {
                        "now lists a tool granted as a read as a write"
                    }
                    McpUnusableCause::ConfigUnreadable => "could not be read from the MCP config",
                };
                write!(f, "mcp role {role}: server {server} {unusable}")
            }
            Self::DecisionsUnavailable { cause } => {
                write!(f, "decisions: {}", cause.describe("the engine"))
            }
            Self::EmbeddingsUnavailable { cause } => {
                write!(f, "embeddings: {}", cause.describe("the endpoint"))
            }
        }
    }
}

/// An app's health and its reasons, the weightiest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Assessment {
    pub health: Health,
    pub reasons: Vec<Reason>,
    /// When the assessment changes with nothing else happening, unix milliseconds: a run
    /// passes its stall limit, or a trigger's limited window ends.
    pub changes_at: Option<u64>,
}

/// What `assess` and [`preflight`] read besides the ledger. A dependency that is `None` could
/// not be read, and is not checked.
pub struct Context<'a> {
    /// The connections saved now.
    pub available: Option<&'a [Available]>,
    /// The user's MCP servers now.
    pub mcp: Option<&'a McpServers>,
    pub decisions: Option<EndpointReadiness>,
    pub embeddings: Option<EndpointReadiness>,
    pub now_ms: u64,
    /// How long a run may stay started: the wall-time limit and [`STALL_GRACE`].
    pub stalled_after: Duration,
}

impl Context<'_> {
    /// Whether `run`, still started, is past its stall limit, so whether it finished is unknown.
    pub fn stalled(&self, run: &RunRecord) -> bool {
        self.now_ms.saturating_sub(run.started_at) > self.stall_ms()
    }

    fn stall_ms(&self) -> u64 {
        millis(self.stalled_after)
    }
}

impl Apps {
    /// What the ledger holds of each installed app at a glance, by name, counting the
    /// occurrences settled as limited over the [`LIMITED_WINDOW`] before `now_ms`. Blocks.
    pub fn activities(&self, now_ms: u64) -> Result<BTreeMap<String, AppActivity>, InvokeError> {
        let database = self.database();
        let mut activity = database.app_activity(None, limited_since(now_ms))?;
        Ok(database
            .app_installations()?
            .into_iter()
            .map(|installation| {
                let found = activity.remove(&installation.id).unwrap_or_default();
                (installation.name, found)
            })
            .collect())
    }

    /// What the ledger holds of the app `name` at a glance, as [`Apps::activities`]. Blocks.
    pub fn activity(&self, name: &str, now_ms: u64) -> Result<AppActivity, InvokeError> {
        let installation = self.installation(name)?;
        Ok(self
            .database()
            .app_activity(Some(installation.id), limited_since(now_ms))?
            .remove(&installation.id)
            .unwrap_or_default())
    }

    /// The bytes of every key and value the app `name` stores, which its state limit bounds.
    /// Blocks.
    pub fn state_usage(&self, name: &str) -> Result<u64, InvokeError> {
        let installation = self.installation(name)?;
        Ok(self.database().app_state_usage(installation.id)?)
    }

    /// How long a run may stay started before whether it finished is unknown.
    pub fn stalled_after(&self) -> Duration {
        self.limits().wall_time + STALL_GRACE
    }

    /// Finishes the app `name`'s run `run`, left started past [`Self::stalled_after`] at
    /// `now_ms`, as failed with its outcome unknown and dismissed, and the trigger occurrence it
    /// ran for as failed with it. Nothing retries either, and neither counts against the app's
    /// health any more. Blocks.
    pub fn dismiss_run(&self, name: &str, run: AppRunId, now_ms: u64) -> Result<(), InvokeError> {
        let installation = self.installation(name)?;
        let record = self
            .database()
            .app_run(installation.id, run)?
            .ok_or(AppError::RunNotFound(run))?;
        let context = Context {
            available: None,
            mcp: None,
            decisions: None,
            embeddings: None,
            now_ms,
            stalled_after: self.stalled_after(),
        };
        if record.status == RunStatus::Started && !context.stalled(&record) {
            return Err(InvokeError::NotStalled { run });
        }
        let outcome = json!({
            OUTCOME_ERROR: ToolError {
                kind: ErrorKind::UnknownOutcome,
                message: DISMISSED.to_owned(),
                line: None,
                column: None,
            },
            DISMISSED_AT: now_ms,
        });
        Ok(self.database().dismiss_app_run(
            installation.id,
            run,
            &outcome.to_string(),
            DISMISSED,
        )?)
    }
}

fn limited_since(now_ms: u64) -> u64 {
    now_ms.saturating_sub(millis(LIMITED_WINDOW))
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// How the app whose active revision is `revision`, declaring `meta`, is doing by its `activity`,
/// which counted limited occurrences over [`LIMITED_WINDOW`].
pub fn assess(
    meta: &AppMeta,
    revision: &Revision,
    activity: &AppActivity,
    context: &Context,
) -> Assessment {
    let mut reasons = Vec::new();
    if let Some(run) = activity.finished.as_ref().filter(|run| !dismissed(run)) {
        let error = error_kind(run);
        match run.status {
            RunStatus::Failed | RunStatus::Refused if error != Some(ErrorKind::UnknownOutcome) => {
                reasons.push(Reason::RunFailed {
                    run: run.id.to_string(),
                    tool: run.tool.clone(),
                    status: run.status,
                    error,
                    finished_at: run.finished_at,
                });
            }
            _ if error == Some(ErrorKind::UnknownOutcome) || has_unknown_effect(run) => {
                reasons.push(Reason::OutcomeUnknown {
                    run: run.id.to_string(),
                    tool: run.tool.clone(),
                    finished_at: run.finished_at,
                });
            }
            _ => {}
        }
    }
    let declared = |trigger: &str| meta.trigger(trigger).is_some();
    reasons.extend(
        activity
            .latest
            .values()
            .filter(|occurrence| {
                declared(&occurrence.trigger)
                    && matches!(
                        occurrence.status,
                        OccurrenceStatus::Failed | OccurrenceStatus::Refused
                    )
                    && occurrence.detail.as_deref().is_none_or(|detail| {
                        detail != DISMISSED && !detail.starts_with(NEEDS_SETUP)
                    })
            })
            .map(|occurrence| Reason::TriggerFailed {
                trigger: occurrence.trigger.clone(),
                status: occurrence.status,
                detail: occurrence.detail.clone(),
                at: occurrence.updated_at,
            }),
    );
    let mut changes_at = None;
    if let Some(run) = &activity.open {
        match context.stalled(run) {
            true => reasons.push(Reason::RunStalled {
                run: run.id.to_string(),
                tool: run.tool.clone(),
                started_at: run.started_at,
            }),
            false => changes_at = Some(after(run.started_at, context.stall_ms())),
        }
    }
    reasons.extend(dependencies(meta, revision, &activity.bindings, context));
    let limited = activity
        .limited
        .iter()
        .filter(|(trigger, _)| declared(trigger));
    let limited_until = limited
        .clone()
        .map(|(_, at)| after(*at, millis(LIMITED_WINDOW)))
        .min();
    changes_at = changes_at.into_iter().chain(limited_until).min();
    reasons.extend(limited.map(|(trigger, at)| Reason::TriggerLimited {
        trigger: trigger.clone(),
        at: *at,
    }));
    reasons.extend(
        activity
            .paused
            .iter()
            .filter(|(trigger, _)| declared(trigger))
            .map(|(trigger, since)| Reason::TriggerPaused {
                trigger: trigger.clone(),
                since: *since,
            }),
    );
    reasons.sort_by_key(Reason::health);
    let all_paused = !meta.triggers.is_empty()
        && meta
            .triggers
            .iter()
            .all(|trigger| activity.paused.contains_key(&trigger.name));
    Assessment {
        health: reasons
            .iter()
            .map(Reason::health)
            .find(|health| *health != Health::Paused || all_paused)
            .unwrap_or(Health::Ok),
        reasons,
        changes_at,
    }
}

/// The first instant past `span` after `at`, unix milliseconds.
fn after(at: u64, span: u64) -> u64 {
    at.saturating_add(span).saturating_add(1)
}

fn dismissed(run: &RunRecord) -> bool {
    run.outcome
        .as_deref()
        .and_then(|outcome| serde_json::from_str::<Value>(outcome).ok())
        .is_some_and(|outcome| outcome.get(DISMISSED_AT).is_some())
}

/// Whether the app whose active revision is `revision`, declaring `meta` and bound by
/// `bindings`, may run a trigger occurrence: no dependency [`assess`] checks fails for good.
/// Otherwise what does, each a [`Health::NeedsSetup`] reason that [`Reason::blocks_runs`]. What
/// may pass on its own lets the run go ahead and fail with its cause.
pub fn preflight(
    meta: &AppMeta,
    revision: &Revision,
    bindings: &[AppBinding],
    context: &Context,
) -> Result<(), Vec<Reason>> {
    let reasons: Vec<Reason> = dependencies(meta, revision, bindings, context)
        .into_iter()
        .filter(Reason::blocks_runs)
        .collect();
    match reasons.is_empty() {
        true => Ok(()),
        false => Err(reasons),
    }
}

/// What the app lacks of what it declares: roles and messaging names without a binding that
/// holds, connections, MCP servers, the decision engine and the embedding endpoint as `context`
/// reads them.
fn dependencies(
    meta: &AppMeta,
    revision: &Revision,
    bindings: &[AppBinding],
    context: &Context,
) -> Vec<Reason> {
    let mut reasons: Vec<Reason> = unbound(meta, revision, bindings).collect();
    let held = || {
        bindings
            .iter()
            .filter(|binding| holds(binding, revision, meta))
    };
    if let Some(available) = context.available {
        reasons.extend(
            held()
                .filter(|binding| {
                    binding.service != SESSION_SERVICE
                        && binding.service != MCP_SERVICE
                        && !available.iter().any(|saved| {
                            saved.id == binding.connection && saved.identity == binding.identity
                        })
                })
                .map(|binding| Reason::ConnectionGone {
                    role: binding.role.clone(),
                    service: binding.service.clone(),
                    connection: binding.connection.clone(),
                    label: binding.label.clone(),
                }),
        );
    }
    if let Some(servers) = context.mcp {
        reasons.extend(
            held()
                .filter(|binding| binding.service == MCP_SERVICE)
                .filter_map(|binding| mcp_reason(meta, binding, servers)),
        );
    }
    if meta.uses.decisions
        && let Some(EndpointReadiness::Unavailable(cause)) = context.decisions
    {
        reasons.push(Reason::DecisionsUnavailable { cause });
    }
    if meta.uses.embeddings
        && let Some(EndpointReadiness::Unavailable(cause)) = context.embeddings
    {
        reasons.push(Reason::EmbeddingsUnavailable { cause });
    }
    reasons
}

/// Why the MCP role `binding` grants cannot be served by `servers`, if it cannot. A server
/// missing or defined otherwise while the config read only in part may be one the part that did
/// not read defines.
fn mcp_reason(meta: &AppMeta, binding: &AppBinding, servers: &McpServers) -> Option<Reason> {
    let unusable = |cause| {
        Some(Reason::McpUnusable {
            role: binding.role.clone(),
            server: binding.connection.clone(),
            cause,
        })
    };
    let gone = |cause| match servers.complete {
        true => Some(Reason::McpServerGone {
            role: binding.role.clone(),
            server: binding.connection.clone(),
            cause,
        }),
        false => unusable(McpUnusableCause::ConfigUnreadable),
    };
    let Some(server) = servers
        .servers
        .iter()
        .find(|server| server.name == binding.connection)
    else {
        return gone(McpGoneCause::Removed);
    };
    if !server.enabled {
        return gone(McpGoneCause::Disabled);
    }
    if server.authority != binding.identity {
        return gone(McpGoneCause::Changed);
    }
    let cause = match server.observed.as_ref()? {
        McpObserved::Failed(cause) => *cause,
        McpObserved::Listing(tools) => {
            let declared = &meta.uses.mcp_role(&binding.role)?.tools;
            listing_cause(&binding.methods, declared, tools)?
        }
    };
    unusable(cause)
}

/// Why a server listing `tools` no longer serves the `declared` tools as `granted`, if it does
/// not.
fn listing_cause(
    granted: &[String],
    declared: &[String],
    tools: &[McpTool],
) -> Option<McpUnusableCause> {
    granted.iter().find_map(|granted| {
        let (name, write) = granted_tool(granted);
        if !declared.iter().any(|tool| tool == name) {
            return None;
        }
        match tools.iter().find(|tool| tool.name == name) {
            None => Some(McpUnusableCause::ToolGone),
            Some(tool) if !write && !tool.read_only => Some(McpUnusableCause::GrantChanged),
            Some(_) => None,
        }
    })
}

/// The roles and messaging names of `meta` with no binding that holds for `revision`.
fn unbound<'a>(
    meta: &'a AppMeta,
    revision: &'a Revision,
    bindings: &'a [AppBinding],
) -> impl Iterator<Item = Reason> + 'a {
    let bound = move |role: &str, service: &str| {
        bindings.iter().any(|binding| {
            binding.role == role && binding.service == service && holds(binding, revision, meta)
        })
    };
    let roles = meta
        .uses
        .connections
        .iter()
        .map(|role| (role.name.as_str(), role.service.as_str()));
    let targets = meta
        .uses
        .message_targets()
        .iter()
        .map(|target| (target.as_str(), SESSION_SERVICE));
    let servers = meta
        .uses
        .mcp
        .iter()
        .map(|role| (role.name.as_str(), MCP_SERVICE));
    roles
        .chain(targets)
        .chain(servers)
        .filter(move |(role, service)| !bound(role, service))
        .map(|(role, service)| Reason::Unbound {
            role: role.to_owned(),
            service: service.to_owned(),
        })
}

fn error_kind(run: &RunRecord) -> Option<ErrorKind> {
    let outcome: Value = serde_json::from_str(run.outcome.as_deref()?).ok()?;
    serde_json::from_value(outcome.get(OUTCOME_ERROR)?.get(ERROR_KIND)?.clone()).ok()
}

fn has_unknown_effect(run: &RunRecord) -> bool {
    run.effects
        .as_deref()
        .and_then(|effects| serde_json::from_str::<Vec<Value>>(effects).ok())
        .is_some_and(|effects| {
            effects
                .iter()
                .any(|effect| effect.get(EFFECT_OUTCOME).and_then(Value::as_str) == Some(UNKNOWN))
        })
}

#[cfg(test)]
mod tests {
    use caudra_storage::apps::{AppBinding, OccurrenceKind, OccurrenceRecord, Principal};
    use caudra_storage::id::{AppId, AppRunId};
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::meta::parse_app;

    const SOURCE: &str = r#"export const meta = {
  name: "watch",
  description: "Watches the tracker.",
  tools: { poll: { description: "Polls.", input: { type: "object" } } },
  triggers: { hourly: { schedule: { cron: "0 * * * *", timezone: "UTC" } } },
  uses: { connections: { tracker: "jira" } },
};
export async function poll(_input: {}, _ctx: AppContext) {}
export async function on_hourly(_event: ScheduleEvent, _ctx: AppContext) {}
"#;
    const DIGEST: &str = "digest";
    const TRIGGER: &str = "hourly";
    const GONE_TRIGGER: &str = "nightly";
    const ROLE: &str = "tracker";
    const SERVICE: &str = "jira";
    const CONNECTION: &str = "conn-1";
    const TOOL: &str = "poll";
    const OTHER_IDENTITY: &str = "bob";
    const NOW: u64 = 10_000_000;
    const STALLED_AFTER_MS: u64 = 90_000;
    const STALLED_AFTER: Duration = Duration::from_millis(STALLED_AFTER_MS);
    const AT: u64 = NOW - 1_000;

    #[derive(Clone, Copy)]
    enum Fact {
        TriggerFailed,
        RunUnknown,
        Unbound,
        Limited,
        Paused,
    }

    fn meta() -> AppMeta {
        parse_app(SOURCE).unwrap().meta
    }

    fn revision() -> Revision {
        Revision {
            digest: DIGEST.to_owned(),
            tree: DIGEST.to_owned(),
            published_at: 0,
            state_version: 0,
        }
    }

    fn run(status: RunStatus, outcome: Option<Value>, effects: Option<Value>) -> RunRecord {
        RunRecord {
            id: AppRunId::generate(),
            installation: AppId::generate(),
            revision: DIGEST.to_owned(),
            tool: TOOL.to_owned(),
            principal: Principal::Trigger,
            principal_id: Some(TRIGGER.to_owned()),
            status,
            input_digest: None,
            effects: effects.map(|effects| effects.to_string()),
            outcome: outcome.map(|outcome| outcome.to_string()),
            started_at: AT,
            finished_at: (status != RunStatus::Started).then_some(AT),
            occurrence: None,
        }
    }

    fn occurrence(status: OccurrenceStatus) -> OccurrenceRecord {
        OccurrenceRecord {
            id: 1,
            trigger: TRIGGER.to_owned(),
            kind: OccurrenceKind::Schedule,
            key: TRIGGER.to_owned(),
            scheduled_for: AT,
            status,
            detail: None,
            run: None,
            started_at: None,
            created_at: AT,
            updated_at: AT,
        }
    }

    fn bound() -> AppBinding {
        AppBinding {
            role: ROLE.to_owned(),
            service: SERVICE.to_owned(),
            connection: CONNECTION.to_owned(),
            label: CONNECTION.to_owned(),
            identity: String::new(),
            methods: Vec::new(),
            revision: DIGEST.to_owned(),
            granted_at: 0,
        }
    }

    fn saved() -> Vec<Available> {
        vec![Available {
            id: CONNECTION.to_owned(),
            service: SERVICE.to_owned(),
            label: CONNECTION.to_owned(),
            identity: String::new(),
        }]
    }

    fn activity(facts: &[Fact]) -> AppActivity {
        let mut activity = AppActivity {
            bindings: vec![bound()],
            ..AppActivity::default()
        };
        for fact in facts {
            match fact {
                Fact::TriggerFailed => {
                    activity
                        .latest
                        .insert(TRIGGER.to_owned(), occurrence(OccurrenceStatus::Failed));
                }
                Fact::RunUnknown => {
                    activity.finished = Some(run(
                        RunStatus::Completed,
                        None,
                        Some(json!([{ "kind": "connection", "outcome": "unknown" }])),
                    ));
                }
                Fact::Unbound => activity.bindings.clear(),
                Fact::Limited => {
                    activity.limited.insert(TRIGGER.to_owned(), AT);
                }
                Fact::Paused => {
                    activity.paused.insert(TRIGGER.to_owned(), AT);
                }
            }
        }
        activity
    }

    fn assessed(activity: &AppActivity, available: Option<&[Available]>) -> Assessment {
        assess(
            &meta(),
            &revision(),
            activity,
            &Context {
                available,
                mcp: None,
                decisions: None,
                embeddings: None,
                now_ms: NOW,
                stalled_after: STALLED_AFTER,
            },
        )
    }

    #[test_case(&[], Health::Ok ; "nothing_wrong")]
    #[test_case(&[Fact::Paused, Fact::Limited, Fact::Unbound, Fact::RunUnknown, Fact::TriggerFailed], Health::Failing ; "failing_over_everything")]
    #[test_case(&[Fact::Paused, Fact::Limited, Fact::Unbound, Fact::RunUnknown], Health::Unknown ; "unknown_over_a_connection")]
    #[test_case(&[Fact::Paused, Fact::Limited, Fact::Unbound], Health::NeedsSetup ; "a_connection_over_limits")]
    #[test_case(&[Fact::Paused, Fact::Limited], Health::Limited ; "limited_over_paused")]
    #[test_case(&[Fact::Paused], Health::Paused ; "paused")]
    fn the_weightiest_reason_sets_the_health(facts: &[Fact], expected: Health) {
        let saved = saved();

        let assessment = assessed(&activity(facts), Some(&saved));

        assert_eq!(assessment.health, expected);
        assert_eq!(assessment.reasons.len(), facts.len());
        assert!(assessment.reasons.is_sorted_by_key(Reason::health));
    }

    #[test_case(RunStatus::Refused, json!({ "error": { "kind": "capability" } }), Health::Failing ; "refused")]
    #[test_case(RunStatus::Failed, json!({ "error": { "kind": "unknown_outcome" } }), Health::Unknown ; "failed_with_its_outcome_unknown")]
    #[test_case(RunStatus::Completed, json!({ "logs": [] }), Health::Ok ; "completed")]
    fn the_newest_finished_run_counts(status: RunStatus, outcome: Value, expected: Health) {
        let saved = saved();
        let activity = AppActivity {
            finished: Some(run(status, Some(outcome), None)),
            ..activity(&[])
        };

        assert_eq!(assessed(&activity, Some(&saved)).health, expected);
    }

    #[test_case(STALLED_AFTER_MS + 1, Health::Unknown ; "past_its_limit")]
    #[test_case(STALLED_AFTER_MS, Health::Ok ; "within_its_limit")]
    fn a_run_left_started_is_unknown_past_its_limit(started_ago: u64, expected: Health) {
        let saved = saved();
        let activity = AppActivity {
            open: Some(RunRecord {
                started_at: NOW - started_ago,
                ..run(RunStatus::Started, None, None)
            }),
            ..activity(&[])
        };

        assert_eq!(assessed(&activity, Some(&saved)).health, expected);
    }

    #[test_case(Some(&[]), Health::NeedsSetup ; "deleted")]
    #[test_case(None, Health::Ok ; "unreadable")]
    fn a_binding_to_a_connection_no_longer_saved_needs_one(
        available: Option<&[Available]>,
        expected: Health,
    ) {
        assert_eq!(assessed(&activity(&[]), available).health, expected);
    }

    #[test]
    fn a_trigger_failed_settles_failing_until_it_settles_otherwise() {
        let saved = saved();
        let failed = AppActivity {
            latest: BTreeMap::from([(TRIGGER.to_owned(), occurrence(OccurrenceStatus::Failed))]),
            ..activity(&[])
        };
        let completed = AppActivity {
            latest: BTreeMap::from([(TRIGGER.to_owned(), occurrence(OccurrenceStatus::Completed))]),
            ..activity(&[])
        };

        assert_eq!(assessed(&failed, Some(&saved)).health, Health::Failing);
        assert_eq!(assessed(&completed, Some(&saved)).health, Health::Ok);
    }

    #[test]
    fn a_trigger_published_away_counts_for_nothing() {
        let saved = saved();
        let mut activity = activity(&[]);
        activity.paused.insert(GONE_TRIGGER.to_owned(), AT);
        activity.limited.insert(GONE_TRIGGER.to_owned(), AT);

        assert_eq!(assessed(&activity, Some(&saved)).health, Health::Ok);
    }

    #[test]
    fn one_paused_trigger_of_two_is_a_note_not_the_health() {
        let saved = saved();
        let mut meta = meta();
        let mut other = meta.triggers[0].clone();
        other.name = GONE_TRIGGER.to_owned();
        meta.triggers.push(other);
        let context = Context {
            available: Some(&saved),
            mcp: None,
            decisions: None,
            embeddings: None,
            now_ms: NOW,
            stalled_after: STALLED_AFTER,
        };

        let assessment = assess(&meta, &revision(), &activity(&[Fact::Paused]), &context);

        assert_eq!(assessment.health, Health::Ok);
        assert!(
            matches!(assessment.reasons[..], [Reason::TriggerPaused { .. }]),
            "{:?}",
            assessment.reasons
        );
    }

    #[test]
    fn a_dismissed_run_counts_for_nothing() {
        let saved = saved();
        let outcome = json!({ OUTCOME_ERROR: { ERROR_KIND: "unknown_outcome" }, DISMISSED_AT: AT });
        let mut dismissed = occurrence(OccurrenceStatus::Failed);
        dismissed.detail = Some(DISMISSED.to_owned());
        let activity = AppActivity {
            finished: Some(run(RunStatus::Failed, Some(outcome), None)),
            latest: BTreeMap::from([(TRIGGER.to_owned(), dismissed)]),
            ..activity(&[])
        };

        assert_eq!(assessed(&activity, Some(&saved)).health, Health::Ok);
    }

    #[test]
    fn a_connection_signing_in_as_another_user_needs_one() {
        let mut saved = saved();
        saved[0].identity = OTHER_IDENTITY.to_owned();

        assert_eq!(
            assessed(&activity(&[]), Some(&saved)).health,
            Health::NeedsSetup
        );
    }

    #[test]
    fn the_assessment_tells_when_time_alone_changes_it() {
        let saved = saved();
        let open = AppActivity {
            open: Some(RunRecord {
                started_at: AT,
                ..run(RunStatus::Started, None, None)
            }),
            ..activity(&[])
        };
        let limited = activity(&[Fact::Limited]);

        assert_eq!(
            assessed(&open, Some(&saved)).changes_at,
            Some(AT + STALLED_AFTER_MS + 1)
        );
        assert_eq!(
            assessed(&limited, Some(&saved)).changes_at,
            Some(AT + millis(LIMITED_WINDOW) + 1)
        );
        assert_eq!(assessed(&activity(&[]), Some(&saved)).changes_at, None);
    }

    const DEPENDENT: &str = r#"export const meta = {
  name: "triage",
  description: "Triages issues.",
  tools: { poll: { description: "Polls.", input: { type: "object" } } },
  triggers: { hourly: { schedule: { cron: "0 * * * *", timezone: "UTC" } } },
  uses: { mcp: { issues: { server: "linear", tools: ["list_issues", "create_issue"] } }, decisions: true },
};
export async function poll(_input: {}, _ctx: AppContext) {}
export async function on_hourly(_event: ScheduleEvent, _ctx: AppContext) {}
"#;
    const MCP_ROLE: &str = "issues";
    const SERVER: &str = "linear";
    const AUTHORITY: &str = "authority-1";
    const OTHER_AUTHORITY: &str = "authority-2";
    const LIST: &str = "list_issues";
    const CREATE: &str = "create_issue";
    const CREATE_WRITE: &str = "create_issue*";
    const UNDECLARED: &str = "delete_issue";
    const SETUP_DETAIL: &str = "mcp role issues: server linear is disabled";
    const NO_ENGINE_DETAIL: &str = "decisions: not configured";
    const TOOL_GONE_DETAIL: &str = "mcp role issues: server linear no longer lists a granted tool";

    enum Server {
        Missing,
        Disabled,
        Changed,
        Unobserved,
        Failed(McpUnusableCause),
        Lists(&'static [(&'static str, bool)]),
    }

    fn dependent() -> AppMeta {
        parse_app(DEPENDENT).unwrap().meta
    }

    fn mcp_bound(methods: &[&str]) -> AppBinding {
        AppBinding {
            role: MCP_ROLE.to_owned(),
            service: MCP_SERVICE.to_owned(),
            connection: SERVER.to_owned(),
            label: SERVER.to_owned(),
            identity: AUTHORITY.to_owned(),
            methods: methods.iter().map(|method| (*method).to_owned()).collect(),
            revision: DIGEST.to_owned(),
            granted_at: 0,
        }
    }

    fn servers(server: Server) -> McpServers {
        McpServers {
            servers: server_states(server),
            complete: true,
        }
    }

    fn server_states(server: Server) -> Vec<McpServerState> {
        let state = |enabled, authority: &str, observed| McpServerState {
            name: SERVER.to_owned(),
            authority: authority.to_owned(),
            enabled,
            observed,
        };
        match server {
            Server::Missing => Vec::new(),
            Server::Disabled => vec![state(false, AUTHORITY, None)],
            Server::Changed => vec![state(true, OTHER_AUTHORITY, None)],
            Server::Unobserved => vec![state(true, AUTHORITY, None)],
            Server::Failed(cause) => vec![state(true, AUTHORITY, Some(McpObserved::Failed(cause)))],
            Server::Lists(tools) => {
                let tools = tools
                    .iter()
                    .map(|(name, read_only)| McpTool {
                        name: (*name).to_owned(),
                        read_only: *read_only,
                        refused: None,
                    })
                    .collect();
                vec![state(true, AUTHORITY, Some(McpObserved::Listing(tools)))]
            }
        }
    }

    fn gone(cause: McpGoneCause) -> Option<Reason> {
        Some(Reason::McpServerGone {
            role: MCP_ROLE.to_owned(),
            server: SERVER.to_owned(),
            cause,
        })
    }

    fn unusable(cause: McpUnusableCause) -> Option<Reason> {
        Some(Reason::McpUnusable {
            role: MCP_ROLE.to_owned(),
            server: SERVER.to_owned(),
            cause,
        })
    }

    fn dependent_activity(methods: &[&str]) -> AppActivity {
        AppActivity {
            bindings: vec![mcp_bound(methods)],
            ..AppActivity::default()
        }
    }

    fn dependent_context<'a>(
        mcp: Option<&'a McpServers>,
        decisions: Option<EndpointReadiness>,
    ) -> Context<'a> {
        Context {
            available: Some(&[]),
            mcp,
            decisions,
            embeddings: None,
            now_ms: NOW,
            stalled_after: STALLED_AFTER,
        }
    }

    #[test_case(Server::Missing, &[LIST, CREATE_WRITE], gone(McpGoneCause::Removed) ; "removed")]
    #[test_case(Server::Disabled, &[LIST, CREATE_WRITE], gone(McpGoneCause::Disabled) ; "disabled")]
    #[test_case(Server::Changed, &[LIST, CREATE_WRITE], gone(McpGoneCause::Changed) ; "changed")]
    #[test_case(Server::Unobserved, &[LIST, CREATE_WRITE], None ; "not_running")]
    #[test_case(Server::Failed(McpUnusableCause::SignIn), &[LIST, CREATE_WRITE], unusable(McpUnusableCause::SignIn) ; "sign_in")]
    #[test_case(Server::Failed(McpUnusableCause::Refused), &[LIST, CREATE_WRITE], unusable(McpUnusableCause::Refused) ; "refused")]
    #[test_case(Server::Failed(McpUnusableCause::StartFailed), &[LIST, CREATE_WRITE], unusable(McpUnusableCause::StartFailed) ; "start_failed")]
    #[test_case(Server::Lists(&[(LIST, true), (CREATE, false)]), &[LIST, CREATE_WRITE], None ; "lists_as_granted")]
    #[test_case(Server::Lists(&[(LIST, true), (CREATE, true)]), &[LIST, CREATE_WRITE], None ; "a_write_now_reads")]
    #[test_case(Server::Lists(&[(CREATE, false)]), &[LIST, CREATE_WRITE], unusable(McpUnusableCause::ToolGone) ; "tool_gone")]
    #[test_case(Server::Lists(&[(LIST, false), (CREATE, false)]), &[LIST, CREATE_WRITE], unusable(McpUnusableCause::GrantChanged) ; "grant_changed")]
    #[test_case(Server::Lists(&[(LIST, true), (CREATE, false)]), &[LIST, CREATE_WRITE, UNDECLARED], None ; "an_undeclared_grant_unlisted")]
    fn an_mcp_server_that_cannot_serve_its_role_needs_setup(
        server: Server,
        methods: &[&str],
        expected: Option<Reason>,
    ) {
        let servers = servers(server);
        let context = dependent_context(Some(&servers), Some(EndpointReadiness::Ready));

        let assessment = assess(
            &dependent(),
            &revision(),
            &dependent_activity(methods),
            &context,
        );

        assert_eq!(assessment.reasons, Vec::from_iter(expected.clone()));
        let health = match expected {
            Some(_) => Health::NeedsSetup,
            None => Health::Ok,
        };
        assert_eq!(assessment.health, health);
    }

    #[test_case(EndpointReadiness::Ready, None ; "ready")]
    #[test_case(EndpointReadiness::Unavailable(EndpointProblem::NotConfigured), Some(EndpointProblem::NotConfigured) ; "not_configured")]
    #[test_case(EndpointReadiness::Unavailable(EndpointProblem::Credential), Some(EndpointProblem::Credential) ; "credential")]
    #[test_case(EndpointReadiness::Unavailable(EndpointProblem::Refused), Some(EndpointProblem::Refused) ; "refused")]
    fn an_unavailable_decision_engine_needs_setup(
        readiness: EndpointReadiness,
        expected: Option<EndpointProblem>,
    ) {
        let servers = servers(Server::Unobserved);
        let context = dependent_context(Some(&servers), Some(readiness));

        let assessment = assess(
            &dependent(),
            &revision(),
            &dependent_activity(&[LIST, CREATE_WRITE]),
            &context,
        );

        let expected: Vec<Reason> = expected
            .map(|cause| Reason::DecisionsUnavailable { cause })
            .into_iter()
            .collect();
        assert_eq!(assessment.reasons, expected);
    }

    #[test_case(EndpointReadiness::Ready, None ; "ready")]
    #[test_case(EndpointReadiness::Unavailable(EndpointProblem::NotConfigured), Some("embeddings: not configured") ; "not_configured")]
    #[test_case(EndpointReadiness::Unavailable(EndpointProblem::Credential), Some("embeddings: no key saved") ; "credential")]
    #[test_case(EndpointReadiness::Unavailable(EndpointProblem::Refused), Some("embeddings: the endpoint refused its key") ; "refused")]
    fn an_unavailable_embedding_endpoint_needs_setup(
        readiness: EndpointReadiness,
        expected: Option<&str>,
    ) {
        let servers = servers(Server::Unobserved);
        let mut embedding = dependent();
        embedding.uses.embeddings = true;
        let context = Context {
            embeddings: Some(readiness),
            ..dependent_context(Some(&servers), None)
        };

        let assessment = assess(
            &embedding,
            &revision(),
            &dependent_activity(&[LIST, CREATE_WRITE]),
            &context,
        );

        let reasons: Vec<String> = assessment.reasons.iter().map(Reason::to_string).collect();
        assert_eq!(reasons, Vec::from_iter(expected));
        assert_eq!(
            assessment.health,
            expected.map_or(Health::Ok, |_| Health::NeedsSetup)
        );
    }

    #[test]
    fn an_app_that_declares_no_dependency_is_not_checked_for_it() {
        let saved = saved();
        let servers = servers(Server::Missing);
        let context = Context {
            available: Some(&saved),
            mcp: Some(&servers),
            decisions: Some(EndpointReadiness::Unavailable(
                EndpointProblem::NotConfigured,
            )),
            embeddings: Some(EndpointReadiness::Unavailable(
                EndpointProblem::NotConfigured,
            )),
            now_ms: NOW,
            stalled_after: STALLED_AFTER,
        };

        let assessment = assess(&meta(), &revision(), &activity(&[]), &context);

        assert_eq!(assessment.health, Health::Ok);
    }

    #[test]
    fn a_dependency_that_could_not_be_read_is_not_checked() {
        let context = dependent_context(None, None);

        let assessment = assess(
            &dependent(),
            &revision(),
            &dependent_activity(&[LIST, CREATE_WRITE]),
            &context,
        );

        assert_eq!(assessment.health, Health::Ok);
    }

    #[test]
    fn failing_outweighs_a_dependency() {
        let servers = servers(Server::Disabled);
        let context = dependent_context(Some(&servers), Some(EndpointReadiness::Ready));
        let activity = AppActivity {
            latest: BTreeMap::from([(TRIGGER.to_owned(), occurrence(OccurrenceStatus::Failed))]),
            ..dependent_activity(&[LIST, CREATE_WRITE])
        };

        let assessment = assess(&dependent(), &revision(), &activity, &context);

        assert_eq!(assessment.health, Health::Failing);
        assert_eq!(assessment.reasons.len(), 2);
        assert_eq!(assessment.reasons[1].health(), Health::NeedsSetup);
    }

    #[test_case(Server::Disabled, Health::NeedsSetup ; "while_it_lasts")]
    #[test_case(Server::Unobserved, Health::Ok ; "once_restored")]
    fn an_occurrence_preflight_refused_is_not_a_failure(server: Server, expected: Health) {
        let servers = servers(server);
        let context = dependent_context(Some(&servers), Some(EndpointReadiness::Ready));
        let mut refused = occurrence(OccurrenceStatus::Refused);
        refused.detail = Some(format!("{NEEDS_SETUP}{SETUP_DETAIL}"));
        let activity = AppActivity {
            latest: BTreeMap::from([(TRIGGER.to_owned(), refused)]),
            ..dependent_activity(&[LIST, CREATE_WRITE])
        };

        let assessment = assess(&dependent(), &revision(), &activity, &context);

        assert_eq!(assessment.health, expected);
    }

    #[test_case(Server::Disabled, EndpointReadiness::Ready, &[SETUP_DETAIL] ; "a_disabled_server")]
    #[test_case(Server::Unobserved, EndpointReadiness::Unavailable(EndpointProblem::NotConfigured), &[NO_ENGINE_DETAIL] ; "no_decision_engine")]
    #[test_case(Server::Unobserved, EndpointReadiness::Ready, &[] ; "ready")]
    #[test_case(Server::Failed(McpUnusableCause::SignIn), EndpointReadiness::Ready, &[] ; "a_server_that_needs_a_sign_in")]
    #[test_case(Server::Failed(McpUnusableCause::StartFailed), EndpointReadiness::Ready, &[] ; "a_server_that_did_not_start")]
    #[test_case(Server::Unobserved, EndpointReadiness::Unavailable(EndpointProblem::Refused), &[] ; "a_refused_key")]
    #[test_case(Server::Lists(&[(CREATE, false)]), EndpointReadiness::Ready, &[TOOL_GONE_DETAIL] ; "a_tool_gone")]
    fn preflight_names_each_dependency_that_does_not_hold(
        server: Server,
        decisions: EndpointReadiness,
        expected: &[&str],
    ) {
        let servers = servers(server);
        let context = dependent_context(Some(&servers), Some(decisions));

        let checked = preflight(
            &dependent(),
            &revision(),
            &[mcp_bound(&[LIST, CREATE_WRITE])],
            &context,
        );

        let named: Vec<String> = checked
            .err()
            .unwrap_or_default()
            .iter()
            .map(Reason::to_string)
            .collect();
        assert_eq!(named, expected);
    }

    #[test_case(Server::Missing ; "missing")]
    #[test_case(Server::Changed ; "defined_otherwise")]
    fn a_server_a_partial_config_lacks_is_unknown_not_removed(server: Server) {
        let servers = McpServers {
            complete: false,
            ..servers(server)
        };
        let context = dependent_context(Some(&servers), Some(EndpointReadiness::Ready));
        let bindings = [mcp_bound(&[LIST, CREATE_WRITE])];

        let assessment = assess(
            &dependent(),
            &revision(),
            &dependent_activity(&[LIST, CREATE_WRITE]),
            &context,
        );

        assert_eq!(
            assessment.reasons,
            Vec::from_iter(unusable(McpUnusableCause::ConfigUnreadable))
        );
        assert_eq!(
            preflight(&dependent(), &revision(), &bindings, &context),
            Ok(())
        );
    }

    #[test]
    fn preflight_names_a_removed_connection() {
        let unread = Context {
            available: None,
            ..dependent_context(None, None)
        };

        assert_eq!(preflight(&meta(), &revision(), &[bound()], &unread), Ok(()));
        assert_eq!(
            preflight(
                &meta(),
                &revision(),
                &[bound()],
                &dependent_context(None, None)
            )
            .unwrap_err()
            .iter()
            .map(Reason::to_string)
            .collect::<Vec<_>>(),
            [format!(
                "connection role {ROLE}: connection {CONNECTION} removed or signed in as another user"
            )]
        );
    }
}
