use std::time::{Duration, Instant};

use crate::{Cost, Effort, FallbackReason};

const MAX_SYNTAX_BYTES: usize = 1024 * 1024;
const MAX_LINE_BYTES: usize = 4096;
const MAX_AVG_LINE_BYTES: usize = 300;
const MAX_TREE_NODES: usize = 300_000;
const MAX_MATCH_NODES: usize = 60_000;
/// Room for two sides at the size gate at the most steps per byte real
/// changes took, so the clock alone stops a large real file.
const MAX_WORK: usize = 32_000_000;
/// A full diff runs once per pair of texts, off the UI thread, behind a
/// note that it is still working.
const DIFF_DEADLINE: Duration = Duration::from_secs(2);
/// A live diff runs again whenever a draft rests, so it keeps the budget that
/// keeps up with typing.
const LIVE_WORK: usize = 8_000_000;
const LIVE_DEADLINE: Duration = Duration::from_millis(500);
const DEADLINE_STRIDE: usize = 1024;
pub(super) const PARSE_DEADLINE: Duration = Duration::from_millis(150);

pub(crate) struct Budget {
    pub tree_nodes: usize,
    pub match_nodes: usize,
    pub clock: Option<Instant>,
    pub cost: Cost,
    work: usize,
    deadline: Duration,
}

impl Budget {
    pub fn new(effort: Effort) -> Self {
        let (work, deadline) = match effort {
            Effort::Full => (MAX_WORK, DIFF_DEADLINE),
            Effort::Live => (LIVE_WORK, LIVE_DEADLINE),
        };
        Self {
            tree_nodes: MAX_TREE_NODES,
            match_nodes: MAX_MATCH_NODES,
            clock: Some(Instant::now()),
            cost: Cost::default(),
            work,
            deadline,
        }
    }

    pub fn deterministic() -> Self {
        Self {
            clock: None,
            ..Self::new(Effort::Full)
        }
    }

    pub fn unbounded() -> Self {
        Self {
            tree_nodes: usize::MAX,
            match_nodes: usize::MAX,
            work: usize::MAX,
            ..Self::deterministic()
        }
    }

    pub fn check(&mut self) -> Result<(), FallbackReason> {
        self.cost.work += 1;
        if self.cost.work > self.work {
            return Err(FallbackReason::WorkLimit);
        }
        if self.cost.work.is_multiple_of(DEADLINE_STRIDE) {
            self.deadline()?;
        }
        Ok(())
    }

    pub fn deadline(&self) -> Result<(), FallbackReason> {
        if self
            .clock
            .is_some_and(|start| start.elapsed() >= self.deadline)
        {
            return Err(FallbackReason::DiffDeadline);
        }
        Ok(())
    }

    /// When [`Budget::deadline`] fails, or `None` without a clock.
    pub fn deadline_at(&self) -> Option<Instant> {
        self.clock.map(|start| start + self.deadline)
    }

    pub fn gate(&mut self, text: &str) -> Result<(), FallbackReason> {
        if text.len() > MAX_SYNTAX_BYTES {
            return Err(FallbackReason::FileTooLarge);
        }
        let mut lines = 0;
        for line in text.split_inclusive('\n') {
            self.check()?;
            lines += 1;
            if line.len() > MAX_LINE_BYTES {
                return Err(FallbackReason::LineTooLong);
            }
        }
        if text.len() > lines * MAX_AVG_LINE_BYTES {
            return Err(FallbackReason::Minified);
        }
        self.deadline()
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{Budget, LIVE_WORK, MAX_LINE_BYTES, MAX_SYNTAX_BYTES, MAX_WORK};
    use crate::{Effort, FallbackReason};

    const GATE: &str = "the gate must report the limiting resource";
    const WORK: &str = "each effort must stop at its own work limit and not before";

    #[test_case("a\n".repeat(MAX_SYNTAX_BYTES), FallbackReason::FileTooLarge; "bytes")]
    #[test_case("x".repeat(MAX_LINE_BYTES + 1), FallbackReason::LineTooLong; "line")]
    #[test_case("x".repeat(301), FallbackReason::Minified; "average")]
    fn rejects_unaffordable_input(text: String, reason: FallbackReason) {
        assert_eq!(Budget::deterministic().gate(&text), Err(reason), "{GATE}");
    }

    #[test_case(Effort::Live, LIVE_WORK; "live")]
    #[test_case(Effort::Full, MAX_WORK; "full")]
    fn work_stops_at_the_limit_of_its_effort(effort: Effort, limit: usize) {
        let mut budget = Budget {
            clock: None,
            ..Budget::new(effort)
        };
        assert!((0..limit).all(|_| budget.check().is_ok()), "{WORK}");
        assert_eq!(budget.check(), Err(FallbackReason::WorkLimit), "{WORK}");
    }
}
