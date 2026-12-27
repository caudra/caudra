//! How an arming is authorized: the exact registration it arms, the permission input every
//! check weighs, and whether a person approved it or the rules settled it without asking.

use std::collections::BTreeMap;
use std::path::Path;

use caudra_config::{CODE_TOOL_NAME, ToolKey};
use caudra_hooks::spec::ARM_SCOPE_PREFIX;
use futures_lite::future::Boxed;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::entry::HookEntry;
use crate::decisions::{DecisionContext, Decisions};
use crate::permissions::{
    DECISION_SOURCE_USER_ALWAYS, DECISION_SOURCE_USER_ONCE, DECISION_SOURCE_USER_SESSION,
    PermissionExecutorKind, PermissionPolicyError, PermissionResource, PermissionResourceAccess,
    PermissionResourceKind, PermissionRisk, PermissionSubject,
};
use crate::tools::native;
use crate::tools::registry::{PermissionIntent, PermissionScopes};

const ARM_ACTION: &str = "arm";
const REGISTRATION_SEPARATOR: char = '@';
const DELIVERY: &str = "delivery";
/// What settles an arming in a session without permission rules to weigh, such as a test's.
pub const UNCHECKED: &str = "no permission rules";
/// The decision sources of a person's answer to an arming's prompt. Any other source settled it
/// without one.
const PERSON_SOURCES: [&str; 3] = [
    DECISION_SOURCE_USER_ONCE,
    DECISION_SOURCE_USER_SESSION,
    DECISION_SOURCE_USER_ALWAYS,
];

/// How the session's mode and rules stand on an arming, weighed without asking anyone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmStanding {
    /// The mode or a rule lets it run, named by what did.
    Allows(&'static str),
    /// Only an answer to a prompt settles it.
    Asks,
    Denies,
}

/// The session's permission rules as every arming, firing and delivery weighs them.
pub trait HookRules: Send + Sync {
    /// How the rules stand on an arming with permission `scope` and `input`. Fails closed.
    fn standing(&self, scope: &str, input: &Value) -> ArmStanding;

    /// Whether `by`, which settled an arming with permission `scope` and `input` without a
    /// person and which no rule stands for, such as Auto mode's screening or autopilot, would
    /// settle the same arming now.
    fn still_settles(&self, by: &str, scope: &str, input: &Value) -> bool;

    /// Resolves once the permission mode, a rule or autopilot's engagement may have changed
    /// after it was called.
    fn changed(&self) -> Boxed<()>;

    /// Refuses a `repository` that is not open to the agents of the session's space.
    fn check_repository(&self, _repository: &Path) -> Result<(), PermissionPolicyError> {
        Ok(())
    }

    /// Whether the space the session works in, or one above it, is paused.
    fn space_paused(&self) -> bool {
        false
    }

    /// The session's decision engine, which `decide` and `rerank` ask without a prompt.
    fn decisions(&self) -> Option<Decisions> {
        None
    }

    /// What the decision log files a hook's call under.
    fn decision_context(&self, meta: Value) -> DecisionContext {
        DecisionContext {
            project: None,
            meta,
        }
    }
}

/// One registration as the gateway reviews it, before anyone approved it.
#[derive(Debug, Clone, PartialEq)]
pub struct ArmReview {
    pub name: String,
    pub registration: String,
    /// The permission input every check of this registration weighs: the effective spec,
    /// its header with events and limits, and the args.
    pub input: Value,
}

/// What the tool's gateway settled for the registration it reviewed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArmApproval {
    pub registration: String,
    /// What settled it without a person, `None` when a person answered the prompt.
    pub silent: Option<String>,
}

/// An authorized arming, kept with its binding so every firing and delivery weighs the same
/// input again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArmAuthorization {
    pub registration: String,
    pub input: Value,
    /// What settled it without a person, such as YOLO or an allow rule; `None` when a person
    /// approved it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent: Option<String>,
}

impl ArmReview {
    /// The registration of `entry` armed with `args` as given.
    pub fn new(entry: &HookEntry, args: &Value) -> Self {
        let name = entry.meta.name.clone();
        let registration = entry.spec.registration(args);
        let action = &entry.spec.action;
        let mut input = json!({
            "action": ARM_ACTION,
            "name": name,
            "registration": registration,
            "kind": action.kind().as_str(),
            action.kind().as_str(): action.text(),
            "meta": entry.meta,
            "args": args,
        });
        if let Some(delivery) = entry.spec.delivery {
            input[DELIVERY] = json!(delivery);
        }
        Self {
            name,
            registration,
            input,
        }
    }

    pub fn scope(&self) -> String {
        arm_scope(&self.name, &self.registration)
    }

    pub fn authorized(self, silent: Option<String>) -> ArmAuthorization {
        ArmAuthorization {
            registration: self.registration,
            input: self.input,
            silent,
        }
    }
}

impl ArmApproval {
    /// What `by`, the decision source that let `review`'s arming through, settled.
    pub fn settled_by(review: ArmReview, by: &str) -> Self {
        Self {
            registration: review.registration,
            silent: (!PERSON_SOURCES.contains(&by)).then(|| by.to_owned()),
        }
    }
}

impl ArmAuthorization {
    pub fn scope(&self, name: &str) -> String {
        arm_scope(name, &self.registration)
    }
}

/// The permission scope of one registration, `hook:<name>@<registration>`. A remembered
/// approval keeps it whole, so it covers that registration only, while a configured
/// `hook:<name>` rule covers every registration of the name.
pub fn arm_scope(name: &str, registration: &str) -> String {
    format!("{ARM_SCOPE_PREFIX}{name}{REGISTRATION_SEPARATOR}{registration}")
}

/// The tool an arming asks as: the `code` tool, whose `hooks.arm` call arms.
pub fn arm_tool() -> ToolKey {
    ToolKey::native(CODE_TOOL_NAME)
}

/// Whether a decision on `tool` under `scopes` settled an arming.
pub fn is_arming(tool: &ToolKey, scopes: &[String]) -> bool {
    *tool == arm_tool()
        && !scopes.is_empty()
        && scopes
            .iter()
            .all(|scope| scope.starts_with(ARM_SCOPE_PREFIX))
}

/// What an arming under `scope` asks, the same at the prompt and at every recheck.
pub fn arm_intent(scope: String) -> PermissionIntent {
    PermissionIntent::new(
        PermissionScopes::single(scope.clone()),
        vec![PermissionResource {
            kind: PermissionResourceKind::Custom {
                name: CODE_TOOL_NAME.to_owned(),
            },
            value: scope,
            access: Some(PermissionResourceAccess::Write),
            protected: false,
            requires_prompt: false,
            attributes: BTreeMap::new(),
        }],
        PermissionRisk::Medium,
    )
}

/// What an arming's prompt says it does.
pub fn arm_action(name: &str) -> String {
    format!("Arms the hook `{name}` in this session")
}

/// The identity an arming asks under: the `code` tool's.
pub fn arm_identity() -> (PermissionSubject, PermissionExecutorKind) {
    (
        PermissionSubject::Native {
            owner: native::OWNER.into(),
            contract: native::code::permission_contract().into(),
        },
        PermissionExecutorKind::Native,
    )
}

/// The configured scope `hook:<name>` widened to every registration of the name.
pub fn registrations_of(scope: &str) -> Option<String> {
    let name = scope.strip_prefix(ARM_SCOPE_PREFIX)?;
    (!name.is_empty() && !name.contains(['*', REGISTRATION_SEPARATOR]))
        .then(|| format!("{scope}{REGISTRATION_SEPARATOR}"))
}
