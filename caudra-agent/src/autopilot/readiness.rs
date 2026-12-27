//! What an engagement lacks, told once when it starts: the content screening
//! that keeps injected text from earning a grant, and a bound delegate model
//! that can be used. Neither stops autopilot from engaging.

use std::fmt;
use std::sync::Arc;

use caudra_config::ModelPolicy;
use caudra_providers::model_registry::{self, Binding};
use caudra_providers::provider::provider_for_slug;
use caudra_providers::{Model, ModelPurpose, Timeouts};
use serde::Serialize;

use super::AutopilotHandle;
use crate::decisions::{DecisionFeature, Decisions};
use crate::types::AutopilotEvent;

const INJECTION_RISK: &str = "autopilot may approve calls after a fetched page or a tool's output tries to instruct the agent";

/// Something an engagement runs without, with what the user can do about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutopilotCaveat {
    /// No decision endpoint is active, so nothing screens content.
    NoDecisionEndpoint,
    /// An endpoint is active, and content screening is off.
    ContentScreeningOff,
    /// The bound Autopilot model cannot be used, and autopilot never replaces it.
    DelegateUnavailable { model: String, reason: String },
}

impl fmt::Display for AutopilotCaveat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDecisionEndpoint => write!(
                f,
                "No decision endpoint is active, so {INJECTION_RISK}. Add one with /login or select one with `caudra decisions use <name>`, then turn on content screening in /decisions."
            ),
            Self::ContentScreeningOff => write!(
                f,
                "Content screening is off, so {INJECTION_RISK}. Turn it on in /decisions."
            ),
            Self::DelegateUnavailable { model, reason } => write!(
                f,
                "Autopilot's model {model} cannot be used, so everything it would decide is left to you: {reason}. Pick another with /autopilot model."
            ),
        }
    }
}

/// What one engagement lacks, found while it ran.
#[derive(Debug)]
pub struct EngagementCaveats {
    engagement: u32,
    caveats: Vec<AutopilotCaveat>,
}

impl EngagementCaveats {
    /// Sends each caveat while its engagement still runs, and nothing once it ended or
    /// another took its place. `send` runs under the lock that ends the engagement, so no
    /// caveat follows its `Ended`, and it must not reach the autopilot itself.
    pub fn announce(self, autopilot: &AutopilotHandle, mut send: impl FnMut(AutopilotEvent)) {
        let state = autopilot.lock();
        if !state.engaged || state.engagement != self.engagement {
            return;
        }
        for caveat in self.caveats {
            send(AutopilotEvent::Caveat {
                engagement: self.engagement,
                caveat,
            });
        }
    }
}

/// What the engagement running now lacks, `None` when none runs.
pub async fn autopilot_caveats(
    autopilot: &AutopilotHandle,
    decisions: Option<Decisions>,
    chat_model: Arc<Model>,
    policy: Arc<ModelPolicy>,
) -> Option<EngagementCaveats> {
    let engagement = running_engagement(autopilot)?;
    let screening = screening_caveat(decisions.as_ref());
    let delegate = delegate_caveat(chat_model, policy).await;
    Some(EngagementCaveats {
        engagement,
        caveats: screening.into_iter().chain(delegate).collect(),
    })
}

pub fn running_engagement(autopilot: &AutopilotHandle) -> Option<u32> {
    autopilot.engagement().filter(|_| autopilot.is_engaged())
}

/// Whether content screening guards this session's grants.
fn screening_caveat(decisions: Option<&Decisions>) -> Option<AutopilotCaveat> {
    match decisions.filter(|decisions| decisions.endpoint().is_some()) {
        None => Some(AutopilotCaveat::NoDecisionEndpoint),
        Some(decisions) if !decisions.enabled(&DecisionFeature::ContentScreening) => {
            Some(AutopilotCaveat::ContentScreeningOff)
        }
        Some(_) => None,
    }
}

/// Whether the Autopilot job's bound model resolves and its provider signs in,
/// without a model call. An unbound job falls back to the chat model, so it
/// always has one.
async fn delegate_caveat(
    chat_model: Arc<Model>,
    policy: Arc<ModelPolicy>,
) -> Option<AutopilotCaveat> {
    let binding = model_registry::usable_binding(ModelPurpose::Autopilot, &policy)?;
    smol::unblock(move || bound_caveat(&binding, &chat_model, &policy)).await
}

fn bound_caveat(
    binding: &Binding,
    chat_model: &Model,
    policy: &ModelPolicy,
) -> Option<AutopilotCaveat> {
    let model =
        match Model::resolve_binding(ModelPurpose::Autopilot, Some(binding), chat_model, policy) {
            Ok(model) => model,
            Err(error) => {
                return Some(AutopilotCaveat::DelegateUnavailable {
                    model: binding.to_string(),
                    reason: error.to_string(),
                });
            }
        };
    if model.provider == chat_model.provider {
        return None;
    }
    provider_for_slug(&model.provider, Timeouts::default())
        .err()
        .map(|error| AutopilotCaveat::DelegateUnavailable {
            model: model.spec(),
            reason: error.user_message(),
        })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, TryLockError};
    use std::time::Instant;

    use async_trait::async_trait;
    use caudra_config::ModelPolicy;
    use caudra_config::decisions::{
        DecisionEndpoint, DecisionFeatures, DecisionProtocol, DecisionsConfig, FeatureMode,
    };
    use caudra_decision::{DecisionEngine, DecisionError, DecisionRequest, DecisionResponse};
    use caudra_providers::Model;
    use caudra_providers::model_registry::Binding;
    use caudra_storage::StateDir;
    use caudra_storage::autopilot::{AutopilotEnd, AutopilotStopper};
    use futures_lite::future;
    use test_case::test_case;

    use super::{
        AutopilotCaveat, AutopilotEvent, AutopilotHandle, Decisions, EngagementCaveats,
        autopilot_caveats, bound_caveat, screening_caveat,
    };

    const BASE_URL: &str = "http://127.0.0.1:1";
    const CHAT_SPEC: &str = "anthropic/claude-opus-5-5";
    const EXCLUDED_SPEC: &str = "openai/gpt-6-astra";
    const EXCLUDED_PATTERN: &str = "openai/*";
    const FIRST_ENGAGEMENT: u32 = 1;

    struct UnusedEngine;

    #[async_trait]
    impl DecisionEngine for UnusedEngine {
        async fn decide(
            &self,
            _request: &DecisionRequest,
            _deadline: Instant,
        ) -> Result<DecisionResponse, DecisionError> {
            future::pending().await
        }
    }

    fn decisions(content_screening: FeatureMode) -> (tempfile::TempDir, Decisions) {
        let state = tempfile::tempdir().unwrap();
        let mut config = DecisionsConfig {
            endpoint: Some(DecisionEndpoint::new(
                DecisionProtocol::TypeSafe.as_str(),
                DecisionProtocol::TypeSafe,
                BASE_URL.parse().unwrap(),
            )),
            features: DecisionFeatures::OFF,
            ..Default::default()
        };
        config.features.content_screening = content_screening;
        let decisions = Decisions::with_engine(
            config,
            &StateDir::from_path(state.path().to_path_buf()),
            UnusedEngine,
        )
        .unwrap();
        (state, decisions)
    }

    fn check(autopilot: &AutopilotHandle) -> Option<EngagementCaveats> {
        future::block_on(autopilot_caveats(
            autopilot,
            None,
            Arc::new(Model::from_spec(CHAT_SPEC).unwrap()),
            Arc::new(ModelPolicy::default()),
        ))
    }

    fn announced(autopilot: &AutopilotHandle, caveats: EngagementCaveats) -> Vec<AutopilotEvent> {
        let mut events = Vec::new();
        caveats.announce(autopilot, |event| events.push(event));
        events
    }

    fn caveats(autopilot: &AutopilotHandle) -> Vec<AutopilotEvent> {
        check(autopilot).map_or_else(Vec::new, |caveats| announced(autopilot, caveats))
    }

    fn interrupt(autopilot: &AutopilotHandle) {
        autopilot
            .end(AutopilotEnd::Stopped {
                by: AutopilotStopper::Interrupt,
            })
            .unwrap();
    }

    fn engage(autopilot: &AutopilotHandle) {
        autopilot.engage(false, None).unwrap();
    }

    #[test_case(interrupt; "ended")]
    #[test_case(|autopilot| { interrupt(autopilot); engage(autopilot); }; "replaced")]
    fn caveats_found_for_an_engagement_that_ended_before_they_were_announced_are_dropped(
        between: fn(&AutopilotHandle),
    ) {
        let autopilot = AutopilotHandle::default();
        engage(&autopilot);
        let found = check(&autopilot).unwrap();

        between(&autopilot);

        assert_eq!(announced(&autopilot, found), []);
    }

    #[test]
    fn a_caveat_is_sent_under_the_lock_that_ends_its_engagement() {
        let autopilot = AutopilotHandle::default();
        engage(&autopilot);
        let mut ends_held_off = Vec::new();

        check(&autopilot).unwrap().announce(&autopilot, |_| {
            ends_held_off.push(matches!(
                autopilot.state.try_lock(),
                Err(TryLockError::WouldBlock)
            ));
        });

        assert_eq!(ends_held_off, [true]);
    }

    #[test]
    fn an_engagement_hears_what_it_runs_without() {
        let autopilot = AutopilotHandle::default();
        let engaged = autopilot.engage(false, None);
        assert!(engaged.is_some());

        assert_eq!(
            caveats(&autopilot),
            [AutopilotEvent::Caveat {
                engagement: FIRST_ENGAGEMENT,
                caveat: AutopilotCaveat::NoDecisionEndpoint,
            }]
        );
    }

    #[test]
    fn a_session_not_engaged_hears_nothing() {
        assert_eq!(caveats(&AutopilotHandle::default()), []);
    }

    #[test]
    fn without_an_endpoint_nothing_screens() {
        assert_eq!(
            screening_caveat(None),
            Some(AutopilotCaveat::NoDecisionEndpoint)
        );
    }

    #[test]
    fn a_decisions_service_without_an_endpoint_screens_nothing() {
        let state = tempfile::tempdir().unwrap();
        let mut config = DecisionsConfig::default();
        config.features.content_screening = FeatureMode::Enforce;
        let decisions =
            Decisions::new(config, &StateDir::from_path(state.path().to_path_buf())).unwrap();

        assert_eq!(
            screening_caveat(Some(&decisions)),
            Some(AutopilotCaveat::NoDecisionEndpoint)
        );
    }

    #[test_case(FeatureMode::Off, Some(AutopilotCaveat::ContentScreeningOff); "off")]
    #[test_case(FeatureMode::Advise, None; "advise")]
    #[test_case(FeatureMode::Enforce, None; "enforce")]
    fn an_endpoint_screens_only_with_content_screening_on(
        mode: FeatureMode,
        expected: Option<AutopilotCaveat>,
    ) {
        let (_state, decisions) = decisions(mode);
        assert_eq!(screening_caveat(Some(&decisions)), expected);
    }

    #[test]
    fn a_bound_model_the_policy_refuses_is_unavailable() {
        let policy = ModelPolicy::new(&[], &[EXCLUDED_PATTERN.to_owned()]).unwrap();
        let chat = Model::from_spec(CHAT_SPEC).unwrap();

        let caveat = bound_caveat(&Binding::Exact(EXCLUDED_SPEC.into()), &chat, &policy);

        assert!(matches!(
            caveat,
            Some(AutopilotCaveat::DelegateUnavailable { model, .. }) if model == EXCLUDED_SPEC
        ));
    }

    #[test]
    fn a_bound_model_on_the_chat_provider_is_usable() {
        let chat = Model::from_spec(CHAT_SPEC).unwrap();

        let caveat = bound_caveat(
            &Binding::Exact(CHAT_SPEC.into()),
            &chat,
            &ModelPolicy::default(),
        );

        assert_eq!(caveat, None);
    }
}
