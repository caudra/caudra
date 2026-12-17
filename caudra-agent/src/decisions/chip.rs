//! What a decision's chip says and how loud it is, the same for every front
//! end that draws one.

use super::{DecisionFeature, DecisionNote, NoteAnchor, NoteOutcome, PendingDecision};
use super::{PendingPhase, ScreeningVerdict};

const QUEUED: &str = "waiting to screen";
const RETRYING: &str = "retrying screening";

const RANKING: ChipWords = words(
    "ranking",
    "ranked",
    "would rank",
    "ranking failed",
    "kept the order",
);
const DECIDING: ChipWords = words(
    "deciding",
    "decided",
    "would decide",
    "decision failed",
    "no change",
);

/// How loud a chip is, quietest first, so the loudest present colours a
/// header that only counts them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tone {
    Quiet,
    Shadow,
    Pending,
    Acted,
    Loud,
}

impl Tone {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Quiet => "quiet",
            Self::Shadow => "shadow",
            Self::Pending => "pending",
            Self::Acted => "acted",
            Self::Loud => "loud",
        }
    }
}

/// What a feature's chip says while it waits, once it acted, in shadow, when
/// the engine failed, and when it found nothing to do. `loud` features act by
/// warning the reader, so an acted chip warns too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChipWords {
    pub pending: &'static str,
    pub acted: &'static str,
    pub shadow: &'static str,
    pub failed: &'static str,
    pub quiet: &'static str,
    pub loud: bool,
}

impl ChipWords {
    /// What a wait says, held up by `phase` or only the engine thinking.
    pub fn waiting(&self, phase: Option<PendingPhase>) -> &'static str {
        match phase {
            Some(PendingPhase::Queued) => QUEUED,
            Some(PendingPhase::Retrying) => RETRYING,
            None => self.pending,
        }
    }

    /// What an answer says, and how loud: a screening verdict names itself,
    /// so a row stored before screening said never reads as a flag.
    pub fn settled(
        &self,
        outcome: NoteOutcome,
        screening: Option<ScreeningVerdict>,
    ) -> (&'static str, Tone) {
        match (outcome, screening) {
            (NoteOutcome::Shadow, _) => (self.shadow, Tone::Shadow),
            (NoteOutcome::Acted | NoteOutcome::FellBack, Some(verdict)) => {
                (verdict.label(), Tone::Loud)
            }
            (NoteOutcome::Acted, None) if self.loud => (self.acted, Tone::Loud),
            (NoteOutcome::Acted, None) => (self.acted, Tone::Acted),
            (NoteOutcome::FellBack, None) => (self.failed, Tone::Loud),
        }
    }
}

impl DecisionFeature {
    pub const fn chip_words(&self) -> ChipWords {
        match self {
            Self::SourceCodeContext => words(
                "reranking",
                "reranked",
                "would rerank",
                "rerank failed",
                "kept the order",
            ),
            Self::MemorySearch | Self::HistorySearch => RANKING,
            Self::MemoryDuplicates => words(
                "checking duplicates",
                "may duplicate",
                "would flag duplicates",
                "duplicate check failed",
                "no duplicates",
            ),
            Self::AutoScreening => loud(words(
                "screening",
                "asked you",
                "would ask",
                "screening failed",
                "no concerns",
            )),
            Self::ShellEffect => loud(words(
                "checking writes",
                "may write",
                "would warn",
                "write check failed",
                "no writes",
            )),
            Self::ContentScreening => words(
                "screening result",
                "screening result",
                "would flag",
                "screening failed",
                "nothing flagged",
            ),
            Self::OutputPointers => words(
                "finding omitted lines",
                "pointed",
                "would point",
                "pointing failed",
                "no pointers",
            ),
            Self::SubagentRouting => words(
                "routing",
                "routed",
                "would route",
                "routing failed",
                "kept the route",
            ),
            Self::MemoryRecall => words(
                "recalling notes",
                "recalled",
                "would recall",
                "recall failed",
                "no notes",
            ),
            Self::SkillSuggestions => deciding("matching skills", "no skill"),
            Self::CodeSuggestions => deciding("matching code modules", "no code module"),
            Self::GoalPrescreen => deciding("checking goal", "goal checked"),
            Self::QuestionToolNudge => deciding("checking question", "no nudge"),
            Self::MemoryNudge => deciding("checking for a correction", "no correction"),
            Self::MemoryPlacement => deciding("judging where the note belongs", "no suggestion"),
            Self::TodoNudge => deciding("sizing the request", "sized"),
            Self::CompactionRetention => deciding("picking results to keep", "kept as is"),
            Self::LearningSalience => deciding("screening history", "nothing screened out"),
            Self::MemoryVolatility => deciding("checking whether a note dates", "lasting"),
            Self::MemoryStillTrue => deciding("checking a note against later work", "no bearing"),
            Self::MemoryIndex => deciding("reading the topic index", "no topic"),
            Self::SkillCandidate => deciding("judging a skill draft", "no skill"),
            Self::Browser => deciding("choosing a browser step", "no step"),
            Self::Computer => deciding("choosing a desktop step", "no step"),
            Self::TaskOutcome => deciding("labelling a finished turn", "no label"),
            Self::Code | Self::PermissionAdvice => DECIDING,
        }
    }

    /// Whether a wait on a call that ends with nothing to do leaves a quiet
    /// chip: a feature that runs for the turn leaves one wherever it waits.
    /// A turn's own wait always does.
    pub const fn keeps_quiet_on_call(&self) -> bool {
        matches!(
            self,
            Self::MemoryRecall
                | Self::SkillSuggestions
                | Self::CodeSuggestions
                | Self::GoalPrescreen
                | Self::QuestionToolNudge
                | Self::MemoryNudge
                | Self::TodoNudge
                | Self::CompactionRetention
        )
    }
}

impl DecisionNote {
    pub fn chip(&self) -> (&'static str, Tone) {
        self.feature
            .chip_words()
            .settled(self.outcome, self.screening)
    }
}

impl PendingDecision {
    pub fn waiting_chip(&self) -> &'static str {
        self.feature.chip_words().waiting(self.phase)
    }

    /// The quiet words a wait that settled leaves behind, `None` when it
    /// leaves nothing.
    pub fn quiet_chip(&self) -> Option<&'static str> {
        (matches!(self.anchor, NoteAnchor::History(_)) || self.feature.keeps_quiet_on_call())
            .then(|| self.feature.chip_words().quiet)
    }
}

const fn words(
    pending: &'static str,
    acted: &'static str,
    shadow: &'static str,
    failed: &'static str,
    quiet: &'static str,
) -> ChipWords {
    ChipWords {
        pending,
        acted,
        shadow,
        failed,
        quiet,
        loud: false,
    }
}

const fn loud(words: ChipWords) -> ChipWords {
    ChipWords {
        loud: true,
        ..words
    }
}

/// [`DECIDING`] with words of its own for the wait and for a quiet answer.
const fn deciding(pending: &'static str, quiet: &'static str) -> ChipWords {
    ChipWords {
        pending,
        quiet,
        ..DECIDING
    }
}
