//! Problem records: the shape of a memory note about a problem that keeps
//! coming back. Its first line names the problem, then the recommendation that
//! stands now and the hypothesis behind it, then one line per attempt:
//!
//! ```text
//! # Problem: the release build drops the web UI
//! Current recommendation: build with WEB_UI=1 and check the stamp.
//! Hypothesis: the stamp check skips a dist built from other sources.
//!
//! ## Attempts
//! - 2026-11-02 · ses_…/main/itm_… · rebuilt dist · stale dist · fixed · still missing · CI only
//! ```
//!
//! Each attempt has seven fields: date, reference, change, rationale,
//! predicted, observed and context. Lines in the attempts section that are
//! not bullets summarize older attempts. Only notes that declare themselves
//! problem records are checked.

const HEADING: &str = "# Problem";
const TITLE_SEPARATOR: char = ':';
const RECOMMENDATION: &str = "Current recommendation:";
const HYPOTHESIS: &str = "Hypothesis:";
const ATTEMPTS: &str = "## Attempts";
const SECTION: &str = "## ";
const ATTEMPT_BULLET: &str = "- ";
const FIELD_SEPARATOR: char = '\u{b7}';
const ATTEMPT_FIELDS: usize = 7;
pub const MALFORMED_PROBLEM: &str = "a problem record needs a current recommendation, a hypothesis, \
     and attempt lines of seven fields";

/// Whether `body` declares itself a problem record.
pub fn is_problem(body: &str) -> bool {
    let first = body
        .trim_start()
        .lines()
        .next()
        .unwrap_or_default()
        .trim_end();
    first == HEADING
        || first
            .strip_prefix(HEADING)
            .is_some_and(|rest| rest.starts_with(TITLE_SEPARATOR))
}

/// The attempts a problem record lists, `None` for any other note.
pub fn attempts(body: &str) -> Option<usize> {
    is_problem(body).then(|| attempt_lines(body).count())
}

/// Checks a note that declares itself a problem record: the recommendation
/// comes before the hypothesis, both before the attempts, and every attempt
/// has its seven fields. Any other note passes.
pub fn check(body: &str) -> Result<(), &'static str> {
    if !is_problem(body) {
        return Ok(());
    }
    let position = |prefix: &str| {
        body.lines()
            .position(|line| line.trim_start().starts_with(prefix))
    };
    let filled = |prefix: &str| {
        body.lines().any(|line| {
            line.trim_start()
                .strip_prefix(prefix)
                .is_some_and(|rest| !rest.trim().is_empty())
        })
    };
    let ordered = match (
        position(RECOMMENDATION),
        position(HYPOTHESIS),
        position(ATTEMPTS),
    ) {
        (Some(recommendation), Some(hypothesis), Some(attempts)) => {
            recommendation < hypothesis && hypothesis < attempts
        }
        _ => false,
    };
    let mut attempts = attempt_lines(body).peekable();
    let complete = attempts.peek().is_some()
        && attempts.all(|line| {
            let fields: Vec<&str> = line.split(FIELD_SEPARATOR).map(str::trim).collect();
            fields.len() == ATTEMPT_FIELDS && fields.iter().all(|field| !field.is_empty())
        });
    (ordered && filled(RECOMMENDATION) && filled(HYPOTHESIS) && complete)
        .then_some(())
        .ok_or(MALFORMED_PROBLEM)
}

/// The text of each attempt bullet, up to the next section.
fn attempt_lines(body: &str) -> impl Iterator<Item = &str> {
    body.lines()
        .map(str::trim)
        .skip_while(|line| *line != ATTEMPTS)
        .skip(1)
        .take_while(|line| !line.starts_with(SECTION))
        .filter_map(|line| line.strip_prefix(ATTEMPT_BULLET))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const RECORD: &str = "# Problem: the release build drops the web UI
Current recommendation: build with WEB_UI=1 and check the stamp.
Hypothesis: the stamp check skips a dist built from other sources.

## Attempts
Two earlier attempts in October rebuilt the dist by hand; neither held.
- 2026-11-02 · ses_a/main/itm_1 · rebuilt dist · stale dist · fixed · still missing · CI only
- 2026-11-09 · ses_b/main/itm_2 · stamped dist · stamp mismatch · fixed · fixed · local and CI
";

    fn without(line_start: &str) -> String {
        RECORD
            .lines()
            .filter(|line| !line.starts_with(line_start))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_complete_record_passes_and_counts_its_attempts() {
        assert_eq!(check(RECORD), Ok(()));
        assert_eq!(attempts(RECORD), Some(2));
    }

    #[test_case("# Release\nRun make release." ; "an_ordinary_note")]
    #[test_case("# Problems with the proxy\nNO_PROXY is read once." ; "a_title_that_only_starts_alike")]
    fn a_note_that_is_no_problem_record_passes(body: &str) {
        assert_eq!(check(body), Ok(()));
        assert_eq!(attempts(body), None);
    }

    #[test_case(&without(RECOMMENDATION) ; "no_recommendation")]
    #[test_case(&without(HYPOTHESIS) ; "no_hypothesis")]
    #[test_case(&without(ATTEMPT_BULLET) ; "no_attempt")]
    #[test_case(&RECORD.replace(" · CI only", "") ; "an_attempt_missing_a_field")]
    #[test_case(&RECORD.replace("fixed · still", " · still") ; "an_empty_field")]
    #[test_case(&format!("{}\n{RECOMMENDATION} later", without(RECOMMENDATION)) ; "recommendation_below_the_attempts")]
    #[test_case(&RECORD.replace("Current recommendation: build with WEB_UI=1 and check the stamp.", RECOMMENDATION) ; "an_empty_recommendation")]
    fn a_malformed_record_is_refused(body: &str) {
        assert_eq!(check(body), Err(MALFORMED_PROBLEM));
    }

    #[test]
    fn attempts_end_at_the_next_section() {
        let body = format!("{RECORD}\n## Related\n- a · b · c · d · e · f · g\n");
        assert_eq!(attempts(&body), Some(2));
    }
}
