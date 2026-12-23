use std::collections::BTreeSet;

use caudra_storage::computer_history::Retention;
use caudra_storage::usage_ledger::inference::Quota;
use serde::{Deserialize, Serialize};

use super::ComputerTrust;

const FIRST_FUNDING_FORMAT: u32 = 9;
const MAX_MODELS: usize = 16;
const MAX_LABEL: usize = 256;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Initiation {
    Guest,
    Hub,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub model: String,
    pub account: String,
    pub output_cap: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Access {
    pub initiation: Initiation,
    pub retention: Retention,
    pub models: Vec<Selection>,
    pub daily: Quota,
    pub parent: Quota,
}

impl Access {
    fn valid(&self) -> bool {
        let daily = &self.daily;
        let parent = &self.parent;
        let mut selected = BTreeSet::new();
        let label = |s: &str| {
            !s.is_empty()
                && s.len() <= MAX_LABEL
                && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        };
        self.retention != Retention::Incognito
            && daily.maximum.tokens <= MAX_SAFE_INTEGER
            && daily.maximum.cost_micros <= MAX_SAFE_INTEGER
            && (1..=daily.maximum.tokens).contains(&parent.maximum.tokens)
            && (1..=daily.maximum.cost_micros).contains(&parent.maximum.cost_micros)
            && (1..=daily.attempts).contains(&parent.attempts)
            && (1..=daily.concurrent).contains(&parent.concurrent)
            && daily.concurrent <= daily.attempts
            && parent.concurrent <= parent.attempts
            && (1..=MAX_MODELS).contains(&self.models.len())
            && self.models.iter().all(|choice| {
                label(&choice.model)
                    && label(&choice.account)
                    && choice
                        .model
                        .split_once('/')
                        .is_some_and(|(slug, id)| !slug.is_empty() && !id.is_empty())
                    && (1..=parent.maximum.tokens).contains(&u64::from(choice.output_cap))
                    && selected.insert((&choice.model, &choice.account))
            })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Funding {
    revision: u64,
    access: Option<Access>,
}

impl Funding {
    pub(super) fn valid(&self, version: u32) -> bool {
        version >= FIRST_FUNDING_FORMAT
            && self.revision > 0
            && self.access.as_ref().is_none_or(Access::valid)
    }
}

impl ComputerTrust {
    pub(super) fn funding_revision(&self) -> u64 {
        self.funding.as_ref().map_or(0, |funding| funding.revision)
    }
}

#[cfg(caudra_computers)]
pub(crate) use owner::{FundingAction, FundingError, FundingView};

#[cfg(caudra_computers)]
mod owner {
    use std::result::Result as StdResult;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use caudra_link::{LinkError, NodeId, Result};
    use caudra_providers::computer::meter::Route;
    use caudra_storage::auth::now_millis;
    use caudra_storage::computer_history::Retention;
    use caudra_storage::id::ComputerId;
    use serde::{Deserialize, Serialize};
    use thiserror::Error;

    use super::{Access, ComputerTrust, Funding, Initiation};
    use crate::link::registry::NodeRegistry;
    use crate::link::registry::computers::{ComputerBinding, ComputerPermit, denied};
    use crate::link::{LinkHub, blocking};

    #[derive(Debug, Error)]
    pub(crate) enum FundingError {
        #[error(
            "Choose at least one model. Every limit must be 1 or more, and a turn's limits cannot be higher than the computer's daily limits."
        )]
        Invalid,
        #[error(
            "Caudra cannot limit what {0} costs with this account. Choose a model with a known price and context window, and an account that uses an API key."
        )]
        Unsupported(String),
        #[error(
            "One request to {0} could go over the limits for a turn. Raise those limits or lower the model's output limit."
        )]
        OverLimit(String),
        #[error("Caudra has not finished checking earlier model requests. Try again shortly.")]
        Recovering,
        #[error(transparent)]
        Link(#[from] LinkError),
    }

    #[derive(Deserialize)]
    #[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
    pub(crate) enum FundingAction {
        Inspect {
            host: NodeId,
            id: ComputerId,
            enrollment: u64,
        },
        Set {
            review: Review,
            access: Access,
        },
        Disable {
            review: Review,
        },
    }

    #[derive(Clone, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub(crate) struct Review {
        pub binding: ComputerBinding,
        pub guest: NodeId,
        pub revision: u64,
    }

    #[derive(Serialize)]
    pub(crate) struct FundingView {
        pub review: Review,
        pub access: Option<Access>,
        default_initiation: Initiation,
        default_retention: Retention,
    }

    impl ComputerTrust {
        fn view(&self) -> Result<FundingView> {
            let guest = self.guest.as_ref().ok_or_else(denied)?.node_id();
            Ok(FundingView {
                review: Review {
                    binding: self.binding.clone(),
                    guest,
                    revision: self.funding_revision(),
                },
                access: self
                    .funding
                    .as_ref()
                    .and_then(|funding| funding.access.clone()),
                default_initiation: if self.binding.expires_at.is_some() {
                    Initiation::Hub
                } else {
                    Initiation::Guest
                },
                default_retention: Retention::Hub,
            })
        }
    }

    impl NodeRegistry {
        pub(in crate::link) fn inspect_funding(
            &self,
            hub: NodeId,
            host: NodeId,
            id: ComputerId,
            enrollment: u64,
        ) -> Result<FundingView> {
            self.read()?
                .computers
                .iter()
                .find(|entry| {
                    let binding = &entry.binding;
                    binding.hub == hub
                        && binding.host == host
                        && binding.computer == id
                        && binding.revision == enrollment
                        && entry.revoked_at.is_none()
                })
                .ok_or_else(denied)?
                .view()
        }

        pub(in crate::link) fn set_funding(
            &self,
            hub: NodeId,
            review: &Review,
            grant: Option<(&ComputerPermit, Access)>,
        ) -> Result<FundingView> {
            let (permit, access) = grant.unzip();
            if review.binding.hub != hub || access.as_ref().is_some_and(|access| !access.valid()) {
                return Err(denied());
            }
            self.update(|registry| {
                if let Some(permit) = permit {
                    let now = now_millis();
                    if permit.check(now)? != &review.binding {
                        return Err(denied());
                    }
                    registry.bound(&review.binding, now)?;
                }
                let entry = registry
                    .computers
                    .iter_mut()
                    .find(|entry| {
                        entry.binding == review.binding
                            && entry.owns(review.guest)
                            && entry.revoked_at.is_none()
                    })
                    .ok_or_else(denied)?;
                let revision = review.revision.checked_add(1).ok_or_else(denied)?;
                if entry.funding_revision() != review.revision {
                    if entry
                        .funding
                        .as_ref()
                        .is_some_and(|saved| saved.revision == revision && saved.access == access)
                    {
                        return entry.view();
                    }
                    return Err(denied());
                }
                entry.funding = Some(Funding {
                    revision,
                    access: access.clone(),
                });
                entry.view()
            })
        }
    }

    impl LinkHub {
        pub(crate) async fn computer_funding(
            self: &Arc<Self>,
            action: FundingAction,
        ) -> StdResult<FundingView, FundingError> {
            let hub = self.own_id();
            let links = Arc::clone(self);
            let changed = !matches!(action, FundingAction::Inspect { .. });
            let view = blocking(move || {
                let registry = &links.pairing.registry;
                match action {
                    FundingAction::Inspect {
                        host,
                        id,
                        enrollment,
                    } => Ok(registry.inspect_funding(hub, host, id, enrollment)?),
                    FundingAction::Set { review, access } => {
                        if !access.valid() {
                            return Err(FundingError::Invalid);
                        }
                        for selection in &access.models {
                            let maximum = Route::pinned(
                                &links.store,
                                &selection.model,
                                &selection.account,
                                selection.output_cap,
                            )
                            .and_then(|route| route.maximum())
                            .map_err(|_| FundingError::Unsupported(selection.model.clone()))?;
                            if maximum.tokens > access.parent.maximum.tokens
                                || maximum.cost_micros > access.parent.maximum.cost_micros
                            {
                                return Err(FundingError::OverLimit(selection.model.clone()));
                            }
                        }
                        if !links.inference_recovered.load(Ordering::Acquire) {
                            return Err(FundingError::Recovering);
                        }
                        let _guard = links.granting();
                        let target = &review.binding;
                        let permit = registry
                            .connected_computer(
                                hub,
                                target.host,
                                target.computer,
                                target.revision,
                                now_millis(),
                            )
                            .ok_or_else(denied)?;
                        if permit.check(now_millis())? != target
                            || permit.connection()?.guest != review.guest
                        {
                            return Err(denied().into());
                        }
                        Ok(registry.set_funding(hub, &review, Some((&permit, access)))?)
                    }
                    FundingAction::Disable { review } => {
                        Ok(registry.set_funding(hub, &review, None)?)
                    }
                }
            })
            .await??;
            if changed {
                self.computer_changed();
            }
            Ok(view)
        }
    }
}
