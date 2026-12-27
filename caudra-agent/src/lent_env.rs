//! Variables the managing hub lends this machine's local shell commands, held in memory only,
//! and the hub's own choice of value for a name in its `set` slot. The link client installs the
//! source, so this crate never depends on the server.
//!
//! A shell command receives a lent value below everything the machine sets itself: `pass`,
//! `set`, its secrets and the variables Workcell forces all win over it. Only the agents of
//! General receive any.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::sync::{Arc, PoisonError, RwLock};

use caudra_config::shell_env::is_forwarded;
use caudra_storage::id::SpaceId;
use caudra_storage::spaces::GENERAL;
use event_listener::{Event, EventListener};
use serde::Serialize;
use workcell_tool_contract::shell_env::EnvPattern;

use crate::secrets::redact::Redactor;
use crate::secrets::{SecretValue, SessionSecrets, check_name};

/// Why a node refuses every entry when the hub lends two for one name.
pub const REFUSED_DUPLICATE: &str = "the hub lends two entries under this name";

static SOURCE: RwLock<Option<Arc<dyn LentEnvSource>>> = RwLock::new(None);
static CHANGED: Event = Event::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LentKind {
    /// A literal value, which the hub masks and may reveal.
    Variable,
    /// A value the hub never shows, including one a reference resolves to. Shell output hides it.
    Secret,
}

/// The hub's entry a variable comes from, by name and never by value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LentEntry {
    pub name: String,
    pub id: String,
    pub label: String,
    pub kind: LentKind,
}

/// A variable the hub lends now, with its value and the hub's digest of the entry it came from.
#[derive(Debug, Clone)]
pub struct LentVariable {
    pub entry: LentEntry,
    pub value: SecretValue,
    pub digest: String,
}

/// Why an entry the hub lends gives shell commands nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub enum Withheld {
    /// The link is down, or the lease has not arrived yet.
    Unavailable,
    Refused(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WithheldVariable {
    pub entry: LentEntry,
    pub reason: Withheld,
    /// The hub's digest of the entry as listed when it was withheld.
    pub digest: String,
}

/// What the managing hub lends now: the values held, and the entries it lends that give none.
#[derive(Debug, Clone, Default)]
pub struct LentVariables {
    pub hub: String,
    pub held: Vec<LentVariable>,
    pub withheld: Vec<WithheldVariable>,
}

/// The hub's own choice for its `set` slot of one name.
#[derive(Debug, Clone)]
pub enum HubChoice {
    /// `entry`'s value replaces the config's `set` value, or adds one.
    Use {
        entry: LentEntry,
        value: SecretValue,
    },
    /// The hub uses no entry for the name, so its config `set` value is skipped.
    Skip,
}

/// Where the lent variables and the hub's choices come from. Both default to none.
pub trait LentEnvSource: Send + Sync {
    /// What the managing hub lends this machine now.
    fn lent(&self) -> LentVariables {
        LentVariables::default()
    }

    /// The hub's choice per name for its own shell commands' `set` slot.
    fn hub_choices(&self) -> BTreeMap<String, HubChoice> {
        BTreeMap::new()
    }
}

/// Makes `source` what every local shell command of this process reads lent variables from.
pub fn install_lent_env(source: Arc<dyn LentEnvSource>) {
    *SOURCE.write().unwrap_or_else(PoisonError::into_inner) = Some(source);
}

/// Wakes every [`lent_changed`] listener: a lease arrived, was refused or dropped, or the list
/// of entries the hub lends changed.
pub fn notify_lent_changed() {
    CHANGED.notify(usize::MAX);
}

/// Fires at the next [`notify_lent_changed`]. Listen before reading what is lent, so a change
/// between the read and the wait still wakes it.
pub fn lent_changed() -> EventListener {
    CHANGED.listen()
}

/// Where a shell command's own value of a name comes from, which wins over a lent one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnSource {
    Forwarded,
    Set,
    Secret,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum LentStatus {
    Active,
    Overridden(OwnSource),
    Unavailable,
    Refused(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LentRow {
    #[serde(flatten)]
    pub entry: LentEntry,
    pub status: LentStatus,
}

/// What this machine sets itself above the lent layer, by name.
pub struct OwnValues<'a> {
    pub patterns: &'a [EnvPattern],
    /// The config's `set`, as written or resolved: only its names count.
    pub set: &'a BTreeMap<String, String>,
    /// Whether Caudra sees a host variable a pattern could forward.
    pub visible: &'a dyn Fn(&str) -> bool,
    /// Whether a name in `set` is a remembered secret.
    pub remembered: &'a dyn Fn(&str) -> bool,
    pub secrets: Option<&'a SessionSecrets>,
}

/// The lent variables and the hub's choices at one moment, screened: a name a shell command
/// cannot receive, or one two entries lend, is refused rather than held.
#[derive(Debug, Clone, Default)]
pub struct HubLayer {
    pub lent: LentVariables,
    pub choices: BTreeMap<String, HubChoice>,
}

impl HubLayer {
    /// What the installed source holds now, none without one.
    pub fn current() -> Self {
        let source = SOURCE
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        match source {
            Some(source) => Self::new(source.lent(), source.hub_choices()),
            None => Self::default(),
        }
    }

    /// What reaches the shell commands of `space`.
    pub fn for_space(space: SpaceId) -> Self {
        if space == GENERAL {
            Self::current()
        } else {
            Self::default()
        }
    }

    pub fn new(lent: LentVariables, mut choices: BTreeMap<String, HubChoice>) -> Self {
        choices.retain(|name, _| check_name(name).is_ok());
        Self {
            lent: screened(lent),
            choices,
        }
    }

    /// The lent layer of a shell command's environment.
    pub(crate) fn lent_overlay(&self) -> impl Iterator<Item = (String, OsString)> + '_ {
        self.lent.held.iter().map(|variable| {
            (
                variable.entry.name.clone(),
                OsString::from(variable.value.expose()),
            )
        })
    }

    /// The `set` slot: the config's values, with the hub's choices replacing or skipping theirs.
    pub(crate) fn set_overlay<'a>(
        &'a self,
        set: &'a BTreeMap<String, String>,
    ) -> impl Iterator<Item = (String, OsString)> + 'a {
        let configured = set
            .iter()
            .filter(|(name, _)| !self.choices.contains_key(*name))
            .map(|(name, value)| (name.clone(), OsString::from(value)));
        let chosen = self
            .choices
            .iter()
            .filter_map(|(name, choice)| match choice {
                HubChoice::Use { value, .. } => {
                    Some((name.clone(), OsString::from(value.expose())))
                }
                HubChoice::Skip => None,
            });
        configured.chain(chosen)
    }

    /// Whether the `set` slot holds `name` once the hub's choices apply.
    pub fn sets(&self, set: &BTreeMap<String, String>, name: &str) -> bool {
        match self.choices.get(name) {
            Some(HubChoice::Use { .. }) => true,
            Some(HubChoice::Skip) => false,
            None => set.contains_key(name),
        }
    }

    /// Shows every lent and chosen secret as `${NAME}`. A literal variable stays readable.
    pub fn hide(&self, redactor: &mut Redactor) {
        for variable in &self.lent.held {
            if variable.entry.kind == LentKind::Secret {
                redactor.hide_variable(&variable.entry.name, variable.value.expose());
            }
        }
        for (name, choice) in &self.choices {
            if let HubChoice::Use { entry, value } = choice
                && entry.kind == LentKind::Secret
            {
                redactor.hide_variable(name, value.expose());
            }
        }
    }

    /// Every entry the hub lends, and whether shell commands receive its value.
    pub fn rows(&self, own: &OwnValues<'_>) -> Vec<LentRow> {
        let held = self.lent.held.iter().map(|variable| LentRow {
            status: match self.own_source(own, &variable.entry.name) {
                Some(source) => LentStatus::Overridden(source),
                None => LentStatus::Active,
            },
            entry: variable.entry.clone(),
        });
        let withheld = self.lent.withheld.iter().map(|variable| LentRow {
            entry: variable.entry.clone(),
            status: match &variable.reason {
                Withheld::Unavailable => LentStatus::Unavailable,
                Withheld::Refused(reason) => LentStatus::Refused(reason.clone()),
            },
        });
        let mut rows: Vec<LentRow> = held.chain(withheld).collect();
        rows.sort_by(|left, right| left.entry.name.cmp(&right.entry.name));
        rows
    }

    fn own_source(&self, own: &OwnValues<'_>, name: &str) -> Option<OwnSource> {
        if own.secrets.is_some_and(|secrets| secrets.provides(name)) {
            return Some(OwnSource::Secret);
        }
        if self.sets(own.set, name) {
            let remembered = !self.choices.contains_key(name) && (own.remembered)(name);
            return Some(match remembered {
                true => OwnSource::Secret,
                false => OwnSource::Set,
            });
        }
        ((own.visible)(name) && is_forwarded(own.patterns, name)).then_some(OwnSource::Forwarded)
    }
}

fn screened(lent: LentVariables) -> LentVariables {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for variable in &lent.held {
        *counts.entry(variable.entry.name.as_str()).or_default() += 1;
    }
    let refusal = |name: &str| match check_name(name) {
        Err(error) => Some(error.to_string()),
        Ok(()) if counts[name] > 1 => Some(REFUSED_DUPLICATE.to_owned()),
        Ok(()) => None,
    };
    let refusals: Vec<Option<String>> = lent
        .held
        .iter()
        .map(|variable| refusal(&variable.entry.name))
        .collect();
    let mut screened = LentVariables {
        hub: lent.hub,
        held: Vec::new(),
        withheld: lent.withheld,
    };
    for (variable, refusal) in lent.held.into_iter().zip(refusals) {
        match refusal {
            Some(reason) => screened.withheld.push(WithheldVariable {
                entry: variable.entry,
                reason: Withheld::Refused(reason),
                digest: variable.digest,
            }),
            None => screened.held.push(variable),
        }
    }
    screened
}

#[cfg(test)]
pub(crate) mod tests {
    use test_case::test_case;

    use super::*;
    use crate::secrets::SecretError;

    const HUB: &str = "hub";
    const NAME: &str = "AWS_PROFILE";
    const VALUE: &str = "prod-readonly";
    const OTHER_VALUE: &str = "staging";
    pub(crate) const PROD_ID: &str = "env_prod";
    const STAGING_ID: &str = "env_staging";
    pub(crate) const PROD_LABEL: &str = "prod";
    pub(crate) const PROD_DIGEST: &str = "prod-digest";
    const STAGING_LABEL: &str = "staging";

    pub(crate) fn entry(name: &str, id: &str, label: &str) -> LentEntry {
        LentEntry {
            name: name.to_owned(),
            id: id.to_owned(),
            label: label.to_owned(),
            kind: LentKind::Variable,
        }
    }

    pub(crate) fn held(name: &str, value: &str) -> LentVariable {
        LentVariable {
            entry: entry(name, PROD_ID, PROD_LABEL),
            value: SecretValue::new(value.to_owned()),
            digest: PROD_DIGEST.to_owned(),
        }
    }

    fn lent(held: Vec<LentVariable>) -> LentVariables {
        LentVariables {
            hub: HUB.to_owned(),
            held,
            withheld: Vec::new(),
        }
    }

    fn refusals(layer: &HubLayer) -> Vec<(String, Withheld)> {
        layer
            .lent
            .withheld
            .iter()
            .map(|withheld| (withheld.entry.name.clone(), withheld.reason.clone()))
            .collect()
    }

    #[test_case("PATH"; "allowlisted")]
    #[test_case("BASH_ENV"; "bash_startup")]
    #[test_case("NO_COLOR"; "forced")]
    #[test_case("1BAD"; "not_a_variable")]
    fn a_name_a_shell_cannot_receive_is_refused_on_receipt(name: &str) {
        let layer = HubLayer::new(lent(vec![held(name, VALUE)]), BTreeMap::new());

        let refusal = check_name(name).map(drop).unwrap_err();
        assert!(layer.lent.held.is_empty());
        assert_eq!(
            refusals(&layer),
            [(name.to_owned(), Withheld::Refused(refusal.to_string()))]
        );
        assert_eq!(layer.lent_overlay().count(), 0);
    }

    #[test]
    fn two_entries_under_one_name_are_both_refused() {
        let staging = LentVariable {
            entry: entry(NAME, STAGING_ID, STAGING_LABEL),
            value: SecretValue::new(OTHER_VALUE.to_owned()),
            digest: PROD_DIGEST.to_owned(),
        };

        let layer = HubLayer::new(lent(vec![held(NAME, VALUE), staging]), BTreeMap::new());

        assert!(layer.lent.held.is_empty());
        let refused = Withheld::Refused(REFUSED_DUPLICATE.to_owned());
        assert_eq!(
            refusals(&layer),
            [
                (NAME.to_owned(), refused.clone()),
                (NAME.to_owned(), refused)
            ]
        );
    }

    #[test]
    fn a_choice_for_a_name_a_shell_cannot_receive_is_dropped() {
        let reserved = "PATH";
        assert!(matches!(
            check_name(reserved),
            Err(SecretError::ReservedName(_))
        ));

        let layer = HubLayer::new(
            LentVariables::default(),
            BTreeMap::from([(reserved.to_owned(), HubChoice::Skip)]),
        );

        assert!(layer.choices.is_empty());
    }
}
