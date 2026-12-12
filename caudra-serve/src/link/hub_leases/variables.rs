//! The node's end of the shell variables its managing hub lends: which
//! entries it lends, in memory only and bound to the tenure the hub told
//! them in, screened against the names a shell command may receive, and
//! each value, leased of the hub for the digest the node holds and renewed
//! before its term ends. A value lives in memory only and goes with the
//! link it came over, the entry, or the hub's management of the node.

use std::collections::HashMap;
use std::time::Duration;

use caudra_agent::lent_env::{
    LentEntry, LentKind, LentVariable, LentVariables, Withheld, WithheldVariable,
    notify_lent_changed,
};
use caudra_agent::secrets::{SecretValue, check_name};
use caudra_link::LinkError;
use caudra_link::control::{
    Control, HubVariable, HubVariableKind, LeaseGrant, LeaseOutcome, LeaseResource,
    MAX_HUB_VARIABLES, Message, REFUSED_DEFINITION, REFUSED_DUPLICATE_NAME, REFUSED_TOO_MANY,
    REFUSED_VARIABLE_NAME, RefusedVariable,
};
use caudra_link::identity::{Locator, random_id};
use caudra_storage::auth::now_millis;

use super::{HubLeases, LEASE_TERM, Leasing, RENEW_BEFORE, millis};
use crate::link::hub_provider_accounts::{LEASE_BUSY, LEASE_NOT_LEASABLE};

/// How long the node waits to ask again for an entry the hub refused, the
/// first time and at most, as the hub may lend it once a reference it reads
/// resolves again or its assignment arrives.
const FIRST_RETRY: Duration = Duration::from_secs(30);
const LAST_RETRY: Duration = RENEW_BEFORE;
const RETRY_DOUBLINGS: u32 = 4;

/// What a hub lends of shell variables and the tenure it told them in,
/// with each value held and each request still out, all of which go with
/// it.
pub(super) struct VariablesFrom {
    pub(super) hub: String,
    pub(super) tenure: Locator,
    /// Every entry it lends that is well formed, the refused among them
    /// included, which `withheld` names.
    listed: Vec<HubVariable>,
    refused: Vec<RefusedVariable>,
    held: HashMap<String, HeldValue>,
    asked: HashMap<String, AskedValue>,
    /// Why the node refused, or the hub refused to lend, each entry it
    /// holds no value of for a reason, by entry id.
    withheld: HashMap<String, Withholding>,
}

/// Why an entry gives no value, and when the node asks for it again: never
/// for one it refuses itself, which only a new list changes, and after a
/// backoff for one the hub refused, which may lend it later.
struct Withholding {
    code: String,
    retry: Option<Retry>,
}

struct Retry {
    /// Unix milliseconds.
    at_ms: u64,
    refusals: u32,
}

impl Withholding {
    fn permanent(code: String) -> Self {
        Self { code, retry: None }
    }

    /// The hub's refusal `code`, refused `refusals` times running, asked
    /// for again after a wait that doubles with each, from
    /// [`FIRST_RETRY`] up to [`LAST_RETRY`].
    fn refused_by_hub(code: String, refusals: u32, now_ms: u64) -> Self {
        let wait = millis(FIRST_RETRY)
            .saturating_mul(1_u64 << refusals.saturating_sub(1).min(RETRY_DOUBLINGS))
            .min(millis(LAST_RETRY));
        Self {
            code,
            retry: Some(Retry {
                at_ms: now_ms.saturating_add(wait),
                refusals,
            }),
        }
    }

    fn due(&self, now_ms: u64) -> bool {
        self.retry
            .as_ref()
            .is_some_and(|retry| retry.at_ms <= now_ms)
    }
}

/// A value the hub lent for the digest `digest`, until `until_ms`, in Unix
/// milliseconds.
struct HeldValue {
    digest: String,
    value: SecretValue,
    until_ms: u64,
}

/// A request for an entry's value, asked over the link `link` for the
/// digest `digest`.
struct AskedValue {
    id: String,
    digest: String,
    link: u64,
}

impl VariablesFrom {
    fn takes(&self, id: &str, digest: &str) -> bool {
        self.listed
            .iter()
            .any(|variable| variable.id == id && variable.digest == digest)
    }

    /// Each entry the node takes that it holds no current value of and
    /// asks for none, with its digest, at `now_ms`: one it never held or
    /// whose term ends within [`RENEW_BEFORE`], or one the hub refused once
    /// its wait ended, but never one the node refuses itself.
    fn due(&self, now_ms: u64) -> Vec<(String, String)> {
        let renew_from = now_ms.saturating_add(millis(RENEW_BEFORE));
        self.listed
            .iter()
            .filter(|variable| {
                let current = self.held.get(&variable.id).is_some_and(|held| {
                    held.digest == variable.digest && held.until_ms > renew_from
                });
                !current
                    && self
                        .withheld
                        .get(&variable.id)
                        .is_none_or(|withholding| withholding.due(now_ms))
                    && !self.asked.values().any(|asked| asked.id == variable.id)
            })
            .map(|variable| (variable.id.clone(), variable.digest.clone()))
            .collect()
    }

    fn lent(&self, now_ms: u64) -> LentVariables {
        let entry = |variable: &HubVariable| LentEntry {
            name: variable.name.clone(),
            id: variable.id.clone(),
            label: variable.label.clone(),
            kind: match variable.kind {
                HubVariableKind::Variable => LentKind::Variable,
                HubVariableKind::Secret => LentKind::Secret,
            },
        };
        let mut lent = LentVariables {
            hub: self.hub.clone(),
            ..LentVariables::default()
        };
        for variable in &self.listed {
            match self
                .held
                .get(&variable.id)
                .filter(|held| held.digest == variable.digest && held.until_ms > now_ms)
            {
                Some(held) => lent.held.push(LentVariable {
                    entry: entry(variable),
                    value: held.value.clone(),
                    digest: variable.digest.clone(),
                }),
                None => lent.withheld.push(WithheldVariable {
                    entry: entry(variable),
                    reason: self
                        .withheld
                        .get(&variable.id)
                        .map_or(Withheld::Unavailable, |withholding| {
                            Withheld::Refused(withholding.code.clone())
                        }),
                    digest: variable.digest.clone(),
                }),
            }
        }
        lent
    }
}

impl Leasing {
    pub(super) fn variables_by(&self, hub: &str) -> Option<&VariablesFrom> {
        self.variables
            .as_ref()
            .filter(|variables| variables.hub == hub)
    }

    /// The shell variables of `hub`'s the node refuses now.
    pub(super) fn refused_variables(&self, hub: &str) -> Vec<RefusedVariable> {
        self.variables_by(hub)
            .map(|variables| variables.refused.clone())
            .unwrap_or_default()
    }

    /// Drops every value `hub` lent and each request for one, as its link
    /// ended, keeping which entries it lends.
    pub(super) fn drop_variable_values(&mut self, hub: &str) {
        if let Some(variables) = self.variables.as_mut().filter(|kept| kept.hub == hub) {
            if !variables.held.is_empty() {
                tracing::info!(%hub, "dropped the shell variables a hub lent as its link ended");
            }
            variables.held.clear();
            variables.asked.clear();
            notify_lent_changed();
        }
    }

    /// Takes `told` as what `hub` lends in `tenure`, keeping each value held
    /// for an entry and digest it lends still, or drops what it lent without
    /// a tenure or once it lends nothing.
    pub(super) fn keep_variables(
        &mut self,
        hub: &str,
        tenure: Option<&Locator>,
        told: Vec<HubVariable>,
    ) {
        match tenure {
            Some(tenure) if !told.is_empty() => {
                let (listed, refused) = screen_variables(told);
                let (held, asked) = self
                    .variables
                    .take()
                    .filter(|kept| kept.hub == hub && kept.tenure == *tenure)
                    .map(|kept| (kept.held, kept.asked))
                    .unwrap_or_default();
                let withheld = refused
                    .iter()
                    .filter(|refusal| listed.iter().any(|variable| variable.id == refusal.id))
                    .map(|refusal| {
                        (
                            refusal.id.clone(),
                            Withholding::permanent(refusal.code.clone()),
                        )
                    })
                    .collect();
                let mut kept = VariablesFrom {
                    hub: hub.to_owned(),
                    tenure: tenure.clone(),
                    listed,
                    refused,
                    held,
                    asked,
                    withheld,
                };
                let current: Vec<(String, String)> = kept
                    .listed
                    .iter()
                    .filter(|variable| !kept.withheld.contains_key(&variable.id))
                    .map(|variable| (variable.id.clone(), variable.digest.clone()))
                    .collect();
                let takes = |id: &str, digest: &str| {
                    current
                        .iter()
                        .any(|(kept_id, kept_digest)| kept_id == id && kept_digest == digest)
                };
                kept.held.retain(|id, held| takes(id, &held.digest));
                kept.asked
                    .retain(|_, asked| takes(&asked.id, &asked.digest));
                self.variables = Some(kept);
                notify_lent_changed();
            }
            _ if self.variables_by(hub).is_some() => {
                tracing::info!(%hub, "dropped the shell variables a hub no longer lends");
                self.variables = None;
                notify_lent_changed();
            }
            _ => {}
        }
    }
}

impl HubLeases {
    /// Drops each value whose term ended at `now_ms`, and asks `hub` for
    /// each value that is due.
    pub(super) fn renew_variables(&self, hub: &str, now_ms: u64) {
        let (control, due) = {
            let mut leasing = self.leasing();
            let Some(variables) = leasing.variables.as_mut().filter(|kept| kept.hub == hub) else {
                return;
            };
            let before = variables.held.len();
            variables.held.retain(|_, held| held.until_ms > now_ms);
            if variables.held.len() != before {
                tracing::info!(%hub, "dropped hub shell variables whose term ended");
                notify_lent_changed();
            }
            let due = variables.due(now_ms);
            (
                leasing.links.get(hub).map(|(_, control)| control.clone()),
                due,
            )
        };
        if let Some(control) = control {
            self.ask_values(hub, &control, due);
        }
    }

    fn ask_values(&self, hub: &str, control: &Control, due: Vec<(String, String)>) {
        for (id, digest) in due {
            if let Err(error) = self.ask_value(hub, control, id, digest) {
                tracing::debug!(%hub, %error, "could not ask a hub for a shell variable");
            }
        }
    }

    fn ask_value(
        &self,
        hub: &str,
        control: &Control,
        id: String,
        digest: String,
    ) -> Result<(), LinkError> {
        let request = random_id()?;
        let key = request.to_string();
        {
            let mut leasing = self.leasing();
            let link = leasing.links.get(hub).map_or(0, |(token, _)| *token);
            let Some(variables) = leasing.variables.as_mut().filter(|kept| kept.hub == hub) else {
                return Ok(());
            };
            variables.asked.insert(
                key.clone(),
                AskedValue {
                    id: id.clone(),
                    digest: digest.clone(),
                    link,
                },
            );
        }
        let sent = control.send(Message::LeaseRequest {
            request,
            resource: LeaseResource::ShellVariable,
            provider: String::new(),
            name: id,
            rejected: None,
            definition: Some(digest),
        });
        if let Err(error) = sent {
            if let Some(variables) = self.leasing().variables.as_mut() {
                variables.asked.remove(&key);
            }
            return Err(error);
        }
        Ok(())
    }

    /// Takes `hub`'s answer, over the link `link`, to request `request`
    /// when it asked for a shell variable's value, and gives `outcome` back
    /// otherwise. A value is kept only while the request went over that
    /// link, the node takes the entry with the digest it asked for, and the
    /// hub lent it in the tenure it manages the node in now and told the
    /// entry in.
    pub(super) fn variables_answered(
        &self,
        hub: &str,
        link: u64,
        request: &str,
        outcome: LeaseOutcome,
        now_ms: u64,
    ) -> Option<LeaseOutcome> {
        let tenure = self.tenure(hub);
        let mut leasing = self.leasing();
        let Some(variables) = leasing.variables.as_mut().filter(|kept| kept.hub == hub) else {
            return Some(outcome);
        };
        let Some(asked) = variables.asked.remove(request) else {
            return Some(outcome);
        };
        let current = asked.link == link
            && tenure.as_ref() == Some(&variables.tenure)
            && variables.takes(&asked.id, &asked.digest);
        match outcome {
            LeaseOutcome::Granted {
                grant: LeaseGrant::Value { value },
                tenure: lent_in,
            } if current && lent_in == variables.tenure => {
                tracing::trace!(%hub, variable = %asked.id, "holding a shell variable a hub lent");
                variables.withheld.remove(&asked.id);
                variables.held.insert(
                    asked.id,
                    HeldValue {
                        digest: asked.digest,
                        value: SecretValue::new(value.expose().to_owned()),
                        until_ms: now_ms.saturating_add(millis(LEASE_TERM)),
                    },
                );
            }
            LeaseOutcome::Granted { .. } if current => {
                tracing::warn!(%hub, variable = %asked.id, "refused a lease of something other than a shell variable's value");
                variables.held.remove(&asked.id);
                variables.withheld.insert(
                    asked.id,
                    Withholding::permanent(LEASE_NOT_LEASABLE.to_owned()),
                );
            }
            LeaseOutcome::Granted { .. } => {
                tracing::info!(%hub, variable = %asked.id, "dropped a lease that came after its shell variable was withdrawn");
            }
            LeaseOutcome::Refused { code } if code == LEASE_BUSY => {
                tracing::info!(%hub, variable = %asked.id, "a busy hub refused a shell variable; asking again later");
            }
            LeaseOutcome::Refused { code } => {
                tracing::info!(%hub, variable = %asked.id, %code, "the hub refused to lend a shell variable");
                variables.held.remove(&asked.id);
                if current {
                    let refusals = variables
                        .withheld
                        .get(&asked.id)
                        .and_then(|withholding| withholding.retry.as_ref())
                        .map_or(1, |retry| retry.refusals.saturating_add(1));
                    let withholding = Withholding::refused_by_hub(code, refusals, now_ms);
                    variables.withheld.insert(asked.id, withholding);
                }
            }
        }
        notify_lent_changed();
        None
    }

    /// What the hub that manages the node now lends of shell variables,
    /// while it does so in the tenure it told them in.
    pub(crate) fn lent_variables(&self) -> LentVariables {
        let Some(hub) = self
            .leasing()
            .variables
            .as_ref()
            .map(|variables| variables.hub.clone())
        else {
            return LentVariables::default();
        };
        let tenure = self.tenure(&hub);
        let leasing = self.leasing();
        leasing
            .variables_by(&hub)
            .filter(|variables| tenure.as_ref() == Some(&variables.tenure))
            .map(|variables| variables.lent(now_millis()))
            .unwrap_or_default()
    }
}

/// The well-formed variables among `told`, which the node lists, and why
/// it refuses each it refuses: over the bounds or out of shape, which it
/// does not list, a name no shell command may receive, or a name the hub
/// lends twice, which refuses every entry of it.
fn screen_variables(told: Vec<HubVariable>) -> (Vec<HubVariable>, Vec<RefusedVariable>) {
    let mut names: HashMap<String, usize> = HashMap::new();
    for variable in told.iter().take(MAX_HUB_VARIABLES) {
        *names.entry(variable.name.clone()).or_default() += 1;
    }
    let mut listed = Vec::new();
    let mut refused = Vec::new();
    for (position, variable) in told.into_iter().enumerate() {
        let well_formed = position < MAX_HUB_VARIABLES && variable.takes();
        let code = if position >= MAX_HUB_VARIABLES {
            Some(REFUSED_TOO_MANY)
        } else if !well_formed {
            Some(REFUSED_DEFINITION)
        } else if check_name(&variable.name).is_err() {
            Some(REFUSED_VARIABLE_NAME)
        } else if names.get(&variable.name).is_some_and(|count| *count > 1) {
            Some(REFUSED_DUPLICATE_NAME)
        } else {
            None
        };
        if let Some(code) = code {
            tracing::warn!(variable = %variable.id, code, "refused a shell variable the hub lends");
            refused.push(RefusedVariable {
                id: variable.id.clone(),
                code: code.to_owned(),
            });
        }
        if well_formed {
            listed.push(variable);
        }
    }
    (listed, refused)
}

#[cfg(test)]
mod tests {
    use caudra_link::control::HUB_VARIABLE_DIGEST_CHARS;
    use test_case::test_case;

    use super::*;

    const ID: &str = "env_01jcz6vq8hf3t9xw2y5kbn4m7a";
    const OTHER_ID: &str = "env_01jcz6vq8hf3t9xw2y5kbn4m7b";
    const NAME: &str = "DEPLOY_TOKEN";
    const LABEL: &str = "staging";
    const HUB: &str = "hub";
    const RESERVED: &str = "PATH";
    const NOW_MS: u64 = 1_800_000_000_000;

    fn variable(id: &str, name: &str) -> HubVariable {
        HubVariable {
            id: id.to_owned(),
            name: name.to_owned(),
            label: LABEL.to_owned(),
            kind: HubVariableKind::Secret,
            digest: "d".repeat(HUB_VARIABLE_DIGEST_CHARS),
        }
    }

    #[test]
    fn two_entries_of_one_name_are_both_refused() {
        let (listed, refused) =
            screen_variables(vec![variable(ID, NAME), variable(OTHER_ID, NAME)]);

        assert_eq!(listed.len(), 2);
        assert_eq!(
            refused
                .iter()
                .map(|refused| refused.code.as_str())
                .collect::<Vec<_>>(),
            [REFUSED_DUPLICATE_NAME, REFUSED_DUPLICATE_NAME]
        );
    }

    #[test_case("PATH", REFUSED_VARIABLE_NAME ; "reserved")]
    #[test_case("NOT A NAME", REFUSED_VARIABLE_NAME ; "invalid")]
    fn a_name_no_shell_command_receives_is_refused(name: &str, code: &str) {
        let (listed, refused) = screen_variables(vec![variable(ID, name)]);

        assert_eq!(listed.len(), 1);
        assert_eq!(refused[0].code, code);
    }

    #[test]
    fn a_short_digest_is_refused() {
        let mut told = variable(ID, NAME);
        told.digest.pop();

        let (listed, refused) = screen_variables(vec![told]);

        assert!(listed.is_empty());
        assert_eq!(refused[0].code, REFUSED_DEFINITION);
    }

    #[test]
    fn a_refused_name_shows_refused_and_is_never_asked_for() {
        let mut leasing = Leasing::default();
        let tenure = random_id().unwrap();

        leasing.keep_variables(
            HUB,
            Some(&tenure),
            vec![variable(ID, RESERVED), variable(OTHER_ID, NAME)],
        );

        let variables = leasing.variables_by(HUB).unwrap();
        assert_eq!(
            variables.due(NOW_MS),
            [(OTHER_ID.to_owned(), "d".repeat(HUB_VARIABLE_DIGEST_CHARS))]
        );
        let lent = variables.lent(NOW_MS);
        assert_eq!(lent.withheld.len(), 2);
        assert_eq!(
            lent.withheld[0].reason,
            Withheld::Refused(REFUSED_VARIABLE_NAME.to_owned())
        );
        assert_eq!(lent.withheld[1].reason, Withheld::Unavailable);
    }

    #[test_case(1, FIRST_RETRY ; "first_refusal")]
    #[test_case(2, FIRST_RETRY * 2 ; "second_refusal")]
    #[test_case(u32::MAX, LAST_RETRY ; "bounded")]
    fn an_entry_the_hub_refused_is_asked_for_again_after_its_wait(refusals: u32, wait: Duration) {
        let mut leasing = Leasing::default();
        leasing.keep_variables(HUB, Some(&random_id().unwrap()), vec![variable(ID, NAME)]);
        let variables = leasing.variables.as_mut().unwrap();
        variables.withheld.insert(
            ID.to_owned(),
            Withholding::refused_by_hub(LEASE_NOT_LEASABLE.to_owned(), refusals, NOW_MS),
        );
        let retried_at = NOW_MS + millis(wait);

        assert!(variables.due(retried_at - 1).is_empty());
        assert_eq!(variables.due(retried_at).len(), 1);
        assert_eq!(
            variables.lent(retried_at).withheld[0].reason,
            Withheld::Refused(LEASE_NOT_LEASABLE.to_owned())
        );
    }

    #[test]
    fn an_entry_the_node_refuses_is_never_asked_for_again() {
        let mut leasing = Leasing::default();

        leasing.keep_variables(
            HUB,
            Some(&random_id().unwrap()),
            vec![variable(ID, RESERVED)],
        );

        let variables = leasing.variables_by(HUB).unwrap();
        assert!(variables.due(u64::MAX).is_empty());
    }
}
