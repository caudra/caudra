//! A spec as the runtime arms it: the registered data, its validated header and its digest,
//! refused when this frontend cannot observe one of its triggers or a feature it needs is off.

use caudra_config::{Feature, FeatureFlags};
use caudra_hooks::meta::{HookMeta, META_VARIABLE, MessagingCaps, Trigger, TriggerKind};
use caudra_hooks::request::HookError;
use caudra_hooks::spec::{HookAction, HookKind, HookSpec};

pub const UNAVAILABLE_IN_SDK: &str = "is unavailable in SDK sessions";
pub const NAME_MISMATCH: &str = "the hook is armed under another name than its meta.name";
const NEEDS_FEATURE: &str = "needs";
const MESSAGING_FIELD: &str = "messaging";
/// The triggers an SDK session cannot serve: it shows no prompt for `needs_input` to wait on,
/// and its hooks take no peer messages or group work.
const SDK_REFUSED_TRIGGERS: [(TriggerKind, &str); 4] = [
    (TriggerKind::NeedsInput, "needs_input"),
    (TriggerKind::MessageReceived, "message_received"),
    (TriggerKind::WorkFinished, "work_finished"),
    (TriggerKind::CommissionFinished, "commission_finished"),
];

/// Where the session runs, which decides the triggers and capabilities its hooks may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frontend {
    Tui,
    /// Shows no question form or permission prompt to wait on, and opens no peer session.
    Sdk,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HookEntry {
    pub spec: HookSpec,
    pub meta: HookMeta,
    pub digest: String,
}

impl HookEntry {
    /// Validates `spec` as hook `name` for a session on `frontend` with `features`.
    pub fn check(
        name: &str,
        spec: HookSpec,
        features: FeatureFlags,
        frontend: Frontend,
    ) -> Result<Self, HookError> {
        let invalid = |reason: String| HookError::Invalid {
            name: name.to_owned(),
            reason,
        };
        let meta = spec.parse().map_err(|error| invalid(error.to_string()))?;
        if meta.name != name {
            return Err(invalid(format!(
                "{NAME_MISMATCH}: {name:?} is not {:?}",
                meta.name
            )));
        }
        check_features(&meta, features).map_err(invalid)?;
        check_frontend(&meta, frontend).map_err(invalid)?;
        Ok(Self {
            digest: spec.digest(),
            spec,
            meta,
        })
    }

    pub const fn kind(&self) -> HookKind {
        self.spec.action.kind()
    }

    /// The handler's TypeScript, or `None` for a prompt hook.
    pub fn source(&self) -> Option<&str> {
        match &self.spec.action {
            HookAction::Source(source) => Some(source),
            HookAction::Prompt(_) => None,
        }
    }
}

pub fn needed_features(meta: &HookMeta) -> Vec<Feature> {
    let messaging = meta.messaging != MessagingCaps::default()
        || meta.triggers.iter().any(|trigger| {
            matches!(
                trigger,
                Trigger::MessageReceived(_)
                    | Trigger::WorkFinished { .. }
                    | Trigger::CommissionFinished { .. }
            )
        });
    messaging
        .then_some(Feature::AgentMessaging)
        .into_iter()
        .collect()
}

/// Refuses a hook that uses messaging while that feature is turned off.
fn check_features(meta: &HookMeta, features: FeatureFlags) -> Result<(), String> {
    needed_features(meta)
        .into_iter()
        .find(|&feature| !features.enabled(feature))
        .map_or(Ok(()), |feature| Err(format!("{NEEDS_FEATURE} {feature}")))
}

/// Refuses, in an SDK session, a hook that needs what only the TUI serves, naming what.
fn check_frontend(meta: &HookMeta, frontend: Frontend) -> Result<(), String> {
    if frontend == Frontend::Tui {
        return Ok(());
    }
    for (index, trigger) in meta.triggers.iter().enumerate() {
        if let Some((_, kind)) = SDK_REFUSED_TRIGGERS
            .iter()
            .find(|(refused, _)| *refused == trigger.kind())
        {
            return Err(format!(
                "{META_VARIABLE}.triggers[{index}]: {kind} {UNAVAILABLE_IN_SDK}"
            ));
        }
    }
    if meta.messaging != MessagingCaps::default() {
        return Err(format!(
            "{META_VARIABLE}.{MESSAGING_FIELD} {UNAVAILABLE_IN_SDK}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const NAME: &str = "nudge";

    fn prompt(trigger: &str) -> HookSpec {
        HookSpec {
            action: HookAction::Prompt("Keep going.".to_owned()),
            meta: Some(json!({
                "name": NAME,
                "description": "Nudges the session",
                "triggers": [{ "kind": trigger }],
            })),
        }
    }

    #[test_case(Frontend::Tui, "needs_input" => true; "tui_serves_needs_input")]
    #[test_case(Frontend::Sdk, "needs_input" => false; "sdk_refuses_needs_input")]
    #[test_case(Frontend::Sdk, "idle" => true; "sdk_serves_idle")]
    fn a_frontend_arms_only_what_it_observes(frontend: Frontend, trigger: &str) -> bool {
        HookEntry::check(NAME, prompt(trigger), FeatureFlags::all(), frontend).is_ok()
    }

    #[test]
    fn a_hook_arms_only_under_its_own_name() {
        let error = HookEntry::check("other", prompt("idle"), FeatureFlags::all(), Frontend::Tui)
            .unwrap_err();

        assert!(error.to_string().contains(NAME_MISMATCH), "{error}");
    }
}
