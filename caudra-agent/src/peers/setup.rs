//! The messaging setup check: what `caudra message check`, `/peers` and the
//! web read from one set of facts, each line with how to fix what fails.

use caudra_config::decisions::FeatureMode;
use serde::{Deserialize, Serialize};

use super::mail::{HubStatus, RegisteredAgent};
use super::{NEEDS_SERVE, NO_HUB, handle_address};

pub const MESSAGING_ON: &str = "Agent messaging is on";
pub const MESSAGING_OFF: &str =
    "Agent messaging is off. Set `agent_messaging = true` under [experimental] in caudra.toml";
pub const SERVE_ON: &str = "The serve switch is on";
pub const MAIL_SERVICE_ON: &str = "This machine's link carries mail";
pub const MAIL_SERVICE_OFF: &str = "The link limits leave out mail, so this machine sends and takes none through a paired hub. Name mail with each other service in caudra link limits --service, or change the limits on the hub that manages this machine";
pub const LOCAL_HUB: &str = "Hub: this machine's own server";
pub const PAIRED_HUB: &str = "Hub: paired hub";
pub const HUB_FAILED: &str = "The hub did not answer:";
pub const HUB_PAUSED: &str = "The hub's owner paused mail, so it queues and wakes no agent. Run `caudra message resume` on the hub's machine";
pub const NO_AGENTS: &str =
    "This machine runs no persistent agent. `caudra agents create` makes one that wakes on mail";
pub const AGENT_WAKEABLE: &str = "wakes on mail";
pub const AGENT_LIVE: &str = "running now";
pub const AGENT_ASLEEP: &str = "cannot wake now:";
pub const NO_ENGINE: &str = "No decision engine is configured, so messages are delivered unscreened. Pick one with `caudra decisions use <name>`, or add one with `caudra auth login --decision`";
pub const SCREENING_OFF: &str = "Content screening is off, so messages are delivered unscreened. Set `content_screening` under [decisions.features] to `advise` or `enforce`";
pub const SCREENING_ON: &str = "Messages are screened";
pub const PUSH_ON: &str = "Push alerts are on";
pub const PUSH_OFF: &str = "Push alerts are off. Set `push = true` under [experimental] on the hub's machine to get alerts on your phone";

/// Where this machine's mail goes, or why it goes nowhere.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HubReach {
    /// This machine's own server is the hub.
    Local { status: HubStatus },
    /// A hub this machine is paired with.
    Paired { status: HubStatus },
    /// No hub runs here and none is paired.
    Missing,
    /// The hub was chosen but did not answer, for `reason`.
    Failed { reason: String },
}

/// The decision engine that screens the messages this machine takes in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Screening {
    /// The active endpoint's name, none when no engine is configured.
    pub engine: Option<String>,
    pub mode: FeatureMode,
}

/// What the check reads. A fact a surface cannot know is `None`, and the
/// check says nothing of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupFacts {
    pub messaging: bool,
    pub serve: bool,
    pub mail_service: Option<bool>,
    pub hub: HubReach,
    pub screening: Option<Screening>,
    pub push: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Ok,
    Note,
    Warning,
    Error,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Note => "note",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupLine {
    pub level: Level,
    pub text: String,
}

impl SetupLine {
    fn new(level: Level, text: impl Into<String>) -> Self {
        Self {
            level,
            text: text.into(),
        }
    }
}

/// The facts, the check's lines, and whether messaging works, as
/// `GET /api/messaging/status` answers them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupReport {
    pub facts: SetupFacts,
    pub lines: Vec<SetupLine>,
    pub passed: bool,
}

impl SetupReport {
    pub fn of(facts: SetupFacts) -> Self {
        let lines = check(&facts);
        Self {
            passed: passed(&lines),
            lines,
            facts,
        }
    }
}

/// What `facts` mean for messaging, one line each, errors and how to fix them.
pub fn check(facts: &SetupFacts) -> Vec<SetupLine> {
    let mut lines = vec![
        if facts.messaging {
            SetupLine::new(Level::Ok, MESSAGING_ON)
        } else {
            SetupLine::new(Level::Error, MESSAGING_OFF)
        },
        if facts.serve {
            SetupLine::new(Level::Ok, SERVE_ON)
        } else {
            SetupLine::new(Level::Error, NEEDS_SERVE)
        },
    ];
    lines.extend(facts.mail_service.map(|on| {
        if on {
            SetupLine::new(Level::Ok, MAIL_SERVICE_ON)
        } else {
            SetupLine::new(Level::Error, MAIL_SERVICE_OFF)
        }
    }));
    match &facts.hub {
        HubReach::Local { status } => {
            lines.push(SetupLine::new(
                Level::Ok,
                format!("{LOCAL_HUB} ({})", status.hub.label),
            ));
            hub_lines(status, &mut lines);
        }
        HubReach::Paired { status } => {
            lines.push(SetupLine::new(
                Level::Ok,
                format!("{PAIRED_HUB} {}", status.hub.label),
            ));
            hub_lines(status, &mut lines);
        }
        HubReach::Missing => lines.push(SetupLine::new(Level::Error, NO_HUB)),
        HubReach::Failed { reason } => {
            lines.push(SetupLine::new(
                Level::Error,
                format!("{HUB_FAILED} {reason}"),
            ));
        }
    }
    lines.extend(facts.screening.as_ref().map(|screening| {
        match (&screening.engine, &screening.mode) {
            (None, _) => SetupLine::new(Level::Warning, NO_ENGINE),
            (Some(_), FeatureMode::Off) => SetupLine::new(Level::Warning, SCREENING_OFF),
            (Some(engine), mode) => SetupLine::new(
                Level::Ok,
                format!("{SCREENING_ON} by {engine} in {} mode", mode.as_str()),
            ),
        }
    }));
    lines.extend(facts.push.map(|on| {
        if on {
            SetupLine::new(Level::Ok, PUSH_ON)
        } else {
            SetupLine::new(Level::Note, PUSH_OFF)
        }
    }));
    lines
}

/// Whether messaging works as `lines` found it.
pub fn passed(lines: &[SetupLine]) -> bool {
    lines.iter().all(|line| line.level != Level::Error)
}

fn hub_lines(status: &HubStatus, lines: &mut Vec<SetupLine>) {
    if status.paused {
        lines.push(SetupLine::new(Level::Warning, HUB_PAUSED));
    }
    if status.agents.is_empty() {
        lines.push(SetupLine::new(Level::Note, NO_AGENTS));
    }
    lines.extend(status.agents.iter().map(agent_line));
}

fn agent_line(agent: &RegisteredAgent) -> SetupLine {
    let name = handle_address(&agent.alias);
    match (&agent.reason, agent.live) {
        (_, true) => SetupLine::new(Level::Ok, format!("Agent {name}: {AGENT_LIVE}")),
        (None, false) => SetupLine::new(Level::Ok, format!("Agent {name}: {AGENT_WAKEABLE}")),
        (Some(reason), false) => SetupLine::new(
            Level::Warning,
            format!("Agent {name}: {AGENT_ASLEEP} {reason}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use caudra_config::decisions::FeatureMode;
    use caudra_storage::id::AgentId;
    use test_case::test_case;

    use super::{
        AGENT_ASLEEP, HubReach, Level, MAIL_SERVICE_OFF, MESSAGING_OFF, NO_ENGINE, SCREENING_OFF,
        Screening, SetupFacts, check, passed,
    };
    use crate::peers::mail::{HubStatus, RegisteredAgent, SenderNode};
    use crate::peers::{NEEDS_SERVE, NO_HUB};

    const HUB: &str = "studio";
    const ENGINE: &str = "local";
    const ALIAS: &str = "reviewer";
    const UNREACHABLE: &str = "could not reach hub studio";
    const NODE_DOWN: &str = "No Caudra process on its machine is linked";

    fn status(agents: Vec<RegisteredAgent>) -> HubStatus {
        HubStatus {
            hub: SenderNode {
                id: HUB.into(),
                label: HUB.into(),
            },
            paused: false,
            agents,
        }
    }

    fn agent(reason: Option<&str>) -> RegisteredAgent {
        RegisteredAgent {
            alias: ALIAS.into(),
            agent: AgentId::generate(),
            node: HUB.into(),
            cwd: "/".into(),
            live: false,
            wakeable: reason.is_none(),
            reason: reason.map(str::to_owned),
        }
    }

    fn healthy() -> SetupFacts {
        SetupFacts {
            messaging: true,
            serve: true,
            mail_service: Some(true),
            hub: HubReach::Paired {
                status: status(vec![agent(None)]),
            },
            screening: Some(Screening {
                engine: Some(ENGINE.into()),
                mode: FeatureMode::Advise,
            }),
            push: Some(true),
        }
    }

    fn texts(facts: &SetupFacts, level: Level) -> Vec<String> {
        check(facts)
            .into_iter()
            .filter(|line| line.level == level)
            .map(|line| line.text)
            .collect()
    }

    #[test]
    fn a_complete_setup_passes_without_warnings() {
        let facts = healthy();
        assert!(passed(&check(&facts)));
        assert!(texts(&facts, Level::Warning).is_empty());
        assert!(texts(&facts, Level::Error).is_empty());
    }

    #[test_case(|facts| facts.hub = HubReach::Missing, NO_HUB; "no_hub")]
    #[test_case(|facts| facts.hub = HubReach::Failed { reason: UNREACHABLE.into() }, UNREACHABLE; "unreachable_hub")]
    #[test_case(|facts| facts.mail_service = Some(false), MAIL_SERVICE_OFF; "mail_service_off")]
    #[test_case(|facts| facts.messaging = false, MESSAGING_OFF; "messaging_flag_off")]
    #[test_case(|facts| facts.serve = false, NEEDS_SERVE; "serve_flag_off")]
    fn a_failure_fails_the_check_and_says_how_to_fix_it(
        break_it: fn(&mut SetupFacts),
        expected: &str,
    ) {
        let mut facts = healthy();
        break_it(&mut facts);
        let lines = check(&facts);
        assert!(!passed(&lines));
        let errors = texts(&facts, Level::Error);
        assert!(
            errors.len() == 1 && errors[0].contains(expected),
            "{errors:?}"
        );
    }

    #[test_case(None, FeatureMode::Enforce, NO_ENGINE; "no_engine")]
    #[test_case(Some(ENGINE), FeatureMode::Off, SCREENING_OFF; "screening_off")]
    fn unscreened_delivery_warns_but_passes(
        engine: Option<&str>,
        mode: FeatureMode,
        warning: &str,
    ) {
        let mut facts = healthy();
        facts.screening = Some(Screening {
            engine: engine.map(str::to_owned),
            mode,
        });
        assert!(passed(&check(&facts)));
        assert_eq!(texts(&facts, Level::Warning), [warning]);
    }

    #[test]
    fn an_agent_that_cannot_wake_warns_with_why() {
        let mut facts = healthy();
        facts.hub = HubReach::Local {
            status: status(vec![agent(Some(NODE_DOWN))]),
        };
        assert!(passed(&check(&facts)));
        let warnings = texts(&facts, Level::Warning);
        assert!(
            warnings.len() == 1
                && warnings[0].contains(AGENT_ASLEEP)
                && warnings[0].contains(NODE_DOWN),
            "{warnings:?}"
        );
    }
}
