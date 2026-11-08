use std::time::{Duration, Instant};

use crate::FallbackReason;

const MAX_SYNTAX_BYTES: usize = 1024 * 1024;
const MAX_LINE_BYTES: usize = 4096;
const MAX_AVG_LINE_BYTES: usize = 300;
const MAX_TREE_NODES: usize = 300_000;
const MAX_MATCH_NODES: usize = 60_000;
const MAX_WORK: usize = 8_000_000;
const DEADLINE_STRIDE: usize = 1024;
const DIFF_DEADLINE: Duration = Duration::from_millis(500);
pub(super) const PARSE_DEADLINE: Duration = Duration::from_millis(150);

pub(crate) struct Budget {
    pub tree_nodes: usize,
    pub match_nodes: usize,
    pub clock: Option<Instant>,
    pub nodes: usize,
    steps: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            tree_nodes: MAX_TREE_NODES,
            match_nodes: MAX_MATCH_NODES,
            clock: Some(Instant::now()),
            nodes: 0,
            steps: 0,
        }
    }
}

impl Budget {
    #[cfg(any(test, feature = "test-support"))]
    pub fn deterministic() -> Self {
        Self {
            clock: None,
            ..Self::default()
        }
    }

    pub fn check(&mut self) -> Result<(), FallbackReason> {
        self.steps += 1;
        if self.steps > MAX_WORK {
            return Err(FallbackReason::WorkLimit);
        }
        if self.steps.is_multiple_of(DEADLINE_STRIDE) {
            self.deadline()?;
        }
        Ok(())
    }

    pub fn deadline(&self) -> Result<(), FallbackReason> {
        if self
            .clock
            .is_some_and(|start| start.elapsed() >= DIFF_DEADLINE)
        {
            return Err(FallbackReason::DiffDeadline);
        }
        Ok(())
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

    use super::{Budget, MAX_LINE_BYTES, MAX_SYNTAX_BYTES};
    use crate::FallbackReason;

    const GATE: &str = "the gate must report the limiting resource";

    #[test_case("a\n".repeat(MAX_SYNTAX_BYTES), FallbackReason::FileTooLarge; "bytes")]
    #[test_case("x".repeat(MAX_LINE_BYTES + 1), FallbackReason::LineTooLong; "line")]
    #[test_case("x".repeat(301), FallbackReason::Minified; "average")]
    fn rejects_unaffordable_input(text: String, reason: FallbackReason) {
        assert_eq!(Budget::deterministic().gate(&text), Err(reason), "{GATE}");
    }
}
