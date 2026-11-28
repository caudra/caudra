//! Continual learning: a background pump that reads what happened in a
//! project's conversations since it last looked, has a learner child agent
//! pick out what is worth keeping, and applies the checked result to the
//! project's instruction files, the user's own, and project memory. It never
//! takes a turn of the conversation it runs beside.

pub mod apply;
pub mod digest;
pub mod dream;
pub mod problem;
pub mod pump;
pub mod runner;
pub mod skills;
pub mod targets;

#[cfg(test)]
mod end_to_end_tests;
#[cfg(test)]
mod eval;

use serde::{Deserialize, Serialize};

use crate::types::AgentEvent;

#[cfg(debug_assertions)]
pub use pump::LearnerProbe;
pub use pump::{Learner, LearnerDeps, LearnerHandle};

/// One step of a learner run, for a frontend that shows the run as it goes.
#[derive(Debug, Clone, Serialize)]
pub struct LearnerActivity {
    pub run_id: i64,
    pub step: LearnerStep,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LearnerStep {
    /// The run handed the learner this prompt.
    Started { prompt: String },
    /// What the learner did, as its own chat would show it.
    Event(Box<AgentEvent>),
    /// The run is recorded with this outcome.
    Finished { outcome: String },
}

/// What one run changed, for the frontends to mention.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnedNotice {
    pub run_id: i64,
    pub summary: String,
    pub notes: usize,
    pub project: usize,
    pub local: usize,
    pub global: usize,
}

impl LearnedNotice {
    /// `Learned 2 notes · AGENTS.md`: what changed, in a few words.
    pub fn headline(&self) -> String {
        let mut parts = Vec::new();
        if self.notes > 0 {
            let noun = if self.notes == 1 { "note" } else { "notes" };
            parts.push(format!("{} memory {noun}", self.notes));
        }
        for (count, label) in [
            (self.project, "project instructions"),
            (self.local, "AGENTS.local.md"),
            (self.global, "your AGENTS.md"),
        ] {
            if count > 0 {
                parts.push(label.to_owned());
            }
        }
        format!("Learned: {}", parts.join(" · "))
    }

    pub fn changed(&self) -> bool {
        self.notes + self.project + self.local + self.global > 0
    }
}
