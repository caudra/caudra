//! Turning a command's captured output into the text a model reads.
//!
//! Any host that runs a shell command and wants its output rendered the way the
//! `shell` tool renders it feeds the decoded streams to an [`OutputCapture`] and
//! finishes it with the [`OutputFilter`] chosen from the command's analysis.

use crate::{
    output::{FALLBACK_PREVIEW_BYTES, RenderedStream, Tail},
    types::{ShellCommandAnalysis, ShellFilterInfo, ShellStream},
};
use workcell_output_filter::{Rule as FilterRule, collapse_progress_lines, strip_escape_sequences};

/// Name reported for the command-independent escape reduction.
const ESCAPE_STAGE: &str = "escapes";

/// Name reported for the command-independent progress reduction.
const PROGRESS_STAGE: &str = "progress";

/// The reductions chosen for one command.
///
/// A corpus rule is only used for a request that resolves to exactly one
/// classified command scope. In a pipeline the captured output belongs to the
/// last stage rather than the program a rule names, and in a chain it belongs
/// to several programs at once, so applying a single rule would describe output
/// it did not produce.
#[derive(Clone, Copy)]
pub struct OutputFilter {
    enabled: bool,
    rule: Option<&'static FilterRule>,
}

impl OutputFilter {
    #[must_use]
    pub fn for_command(analysis: &ShellCommandAnalysis, enabled: bool) -> Self {
        let rule = match analysis.scopes.as_slice() {
            [scope] if enabled && !analysis.opaque => {
                workcell_output_filter::builtin().find(&scope.normalized)
            }
            _ => None,
        };
        Self { enabled, rule }
    }

    /// Reduces what a command has printed so far the way its final result will
    /// be reduced. With no exit code yet, a rule never collapses the output to a
    /// success message and keeps both ends of a long one.
    #[must_use]
    pub fn apply(&self, text: &str) -> String {
        if !self.enabled {
            return text.to_owned();
        }
        filtered_rendering(self.rule, text, "", None, text)
            .map_or_else(|| text.to_owned(), |(candidate, _)| candidate)
    }
}

/// The retained windows of a command's two streams, rendered as a terminal
/// would show them.
#[derive(Default)]
pub struct OutputCapture {
    stdout: Tail,
    stderr: Tail,
}

/// A finished capture: the bounded previews, what was lost to bounds and
/// rendering, and the model-facing text.
#[derive(Debug)]
pub struct CapturedOutput {
    pub stdout: String,
    pub stderr: String,
    pub stdout_capture_truncated: bool,
    pub stderr_capture_truncated: bool,
    pub stdout_preview_truncated: bool,
    pub stderr_preview_truncated: bool,
    pub stdout_redraws_collapsed: u64,
    pub stderr_redraws_collapsed: u64,
    pub model_text: String,
    pub filter: Option<ShellFilterInfo>,
}

impl OutputCapture {
    pub fn push(&mut self, stream: ShellStream, text: &str) {
        match stream {
            ShellStream::Stdout => self.stdout.push(text),
            ShellStream::Stderr => self.stderr.push(text),
        }
    }

    /// The rendered windows of stdout and stderr, which
    /// [`OutputCapture::from_rendered`] finishes as this capture would finish.
    #[must_use]
    pub fn into_rendered(mut self) -> (RenderedStream, RenderedStream) {
        self.stdout.finish();
        self.stderr.finish();
        (self.stdout.rendered(), self.stderr.rendered())
    }

    #[must_use]
    pub fn from_rendered(stdout: RenderedStream, stderr: RenderedStream) -> Self {
        Self {
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    /// Filtering reads the full retained windows rather than the previews, so
    /// the preview budget is spent on what survived instead of on the raw end
    /// of the stream.
    #[must_use]
    pub fn finish(mut self, exit_code: Option<i32>, filter: OutputFilter) -> CapturedOutput {
        // A stream can end mid-row, either without a trailing newline or with a
        // bar still redrawing when the command exited.
        self.stdout.finish();
        self.stderr.finish();
        let (stdout, stdout_preview_truncated) = self.stdout.preview(FALLBACK_PREVIEW_BYTES / 2);
        let (stderr, stderr_preview_truncated) = self.stderr.preview(FALLBACK_PREVIEW_BYTES / 2);
        let stdout_redraws_collapsed = self.stdout.redraws();
        let stderr_redraws_collapsed = self.stderr.redraws();
        let unfiltered = unfiltered_text(
            &stdout,
            &stderr,
            exit_code,
            stdout_redraws_collapsed.saturating_add(stderr_redraws_collapsed),
        );
        let reduced = filter
            .enabled
            .then(|| {
                filtered_rendering(
                    filter.rule,
                    &self.stdout.text(),
                    &self.stderr.text(),
                    exit_code,
                    &unfiltered,
                )
            })
            .flatten();
        let (model_text, filter) = match reduced {
            Some((candidate, stages)) => {
                let info = ShellFilterInfo {
                    stages,
                    unfiltered_utf8_bytes: unfiltered.len(),
                    filtered_utf8_bytes: candidate.len(),
                };
                (candidate, Some(info))
            }
            None => (unfiltered, None),
        };
        CapturedOutput {
            stdout,
            stderr,
            stdout_capture_truncated: self.stdout.truncated,
            stderr_capture_truncated: self.stderr.truncated,
            stdout_preview_truncated,
            stderr_preview_truncated,
            stdout_redraws_collapsed,
            stderr_redraws_collapsed,
            model_text,
            filter,
        }
    }
}

fn unfiltered_text(stdout: &str, stderr: &str, exit_code: Option<i32>, redraws: u64) -> String {
    // Rendering a redraw stream is faithful but not lossless: the intermediate
    // frames are gone. Saying so costs one line and stops a reader from assuming
    // the command only ever printed the frame it can see.
    let note = if redraws == 0 {
        String::new()
    } else {
        format!("\n[{redraws} progress redraws collapsed]")
    };
    if stdout.is_empty() && stderr.is_empty() {
        format!(
            "Command exited with code {} and produced no output.{note}",
            exit_code.map_or_else(|| "unknown".into(), |v| v.to_string())
        )
    } else {
        format!("stdout tail:\n{stdout}\nstderr tail:\n{stderr}{note}")
    }
}

/// Caps a filtered rendering at the same budget the unfiltered one uses.
///
/// A rule reduces output but does not guarantee a bound, so the rendering is
/// capped independently. The tail is kept for the same reason the capture ring
/// keeps it: failures and summaries appear last.
fn bound_rendering(rendered: &str) -> &str {
    if rendered.len() <= FALLBACK_PREVIEW_BYTES {
        return rendered;
    }
    let start = rendered.len() - FALLBACK_PREVIEW_BYTES;
    let start = (start..rendered.len())
        .find(|index| rendered.is_char_boundary(*index))
        .unwrap_or(rendered.len());
    &rendered[start..]
}

/// The filtered rendering and the stages that changed it, or `None` when
/// filtering would not make `unfiltered` smaller.
///
/// The escape strip runs before rule selection for two reasons. Rule patterns
/// are authored against clean text, so a coloured line silently evades a
/// `strip_lines_matching` that was written to catch it, and the progress
/// collapse compares line shapes, which decoration makes incomparable.
fn filtered_rendering(
    rule: Option<&FilterRule>,
    stdout: &str,
    stderr: &str,
    exit_code: Option<i32>,
    unfiltered: &str,
) -> Option<(String, Vec<String>)> {
    let mut stages: Vec<String> = Vec::new();
    let (stdout, stdout_escapes) = strip_escape_sequences(stdout);
    let (stderr, stderr_escapes) = strip_escape_sequences(stderr);
    if stdout_escapes > 0 || stderr_escapes > 0 {
        stages.push(ESCAPE_STAGE.to_owned());
    }

    let mut consumed_stderr = false;
    let mut body = stdout;
    if let Some(rule) = rule {
        let filtered = rule.apply(&body, &stderr, exit_code);
        // A rule that matched but removed nothing is not announced.
        // Announcing a filter that did not filter would tell a reader to go
        // looking for output that was never dropped.
        if filtered.lossy {
            body = filtered.text;
            consumed_stderr = filtered.consumed_stderr;
            stages.push(rule.name().to_owned());
        }
    }

    let mut rendered = body;
    if !consumed_stderr && !stderr.is_empty() {
        // A rule that describes stdout must not make a diagnostic written to
        // stderr disappear from the rendering.
        if !rendered.is_empty() {
            rendered.push('\n');
        }
        rendered.push_str("stderr tail:\n");
        rendered.push_str(&stderr);
    }

    // Runs last so a rule that already knows the format gets first refusal,
    // and so the collapse sees whatever that rule left behind.
    let (collapsed, removed) = collapse_progress_lines(&rendered);
    if removed > 0 {
        rendered = collapsed;
        stages.push(PROGRESS_STAGE.to_owned());
    }

    if stages.is_empty() || rendered.trim().is_empty() {
        return None;
    }
    // The notice is deliberately terse. It is paid on every filtered result
    // and is compared against the complete capture below, so a verbose
    // notice would stop small reductions from ever being worth taking.
    let candidate = format!(
        "{}\n[filtered: {}]",
        bound_rendering(&rendered),
        stages.join(", ")
    );
    // Filtering exists to reduce what a model reads, and the notice is not
    // free. A rendering that is not smaller than the complete capture is
    // strictly worse than it: it costs more and says less.
    (candidate.len() < unfiltered.len()).then_some((candidate, stages))
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_case::test_case;

    const MAKE_OUTPUT: &str =
        "make[1]: Entering directory '/x'\ngcc -O2 foo.c\nmake[1]: Leaving directory '/x'\n";
    const CARGO_TEST_STDOUT: &str = "running 2 tests\ntest sdk_mode::tests::wire_init ... ok\ntest sdk_mode::tests::wire_result ... ok\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n";
    const CARGO_TEST_STDERR: &str = "warning: future incompatibility\n";

    fn render(command: &str, stdout: &str, stderr: &str, exit_code: Option<i32>) -> String {
        render_with(command, stdout, stderr, exit_code, true)
    }

    fn render_with(
        command: &str,
        stdout: &str,
        stderr: &str,
        exit_code: Option<i32>,
        enabled: bool,
    ) -> String {
        let analysis = crate::permission::analyze_command(command, None);
        let mut capture = OutputCapture::default();
        capture.push(ShellStream::Stdout, stdout);
        capture.push(ShellStream::Stderr, stderr);
        capture
            .finish(exit_code, OutputFilter::for_command(&analysis, enabled))
            .model_text
    }

    #[test]
    fn a_matched_single_scope_is_filtered_and_labelled() {
        let rendered = render("make build", MAKE_OUTPUT, "", Some(0));
        assert!(rendered.starts_with("gcc -O2 foo.c"), "{rendered}");
        assert!(!rendered.contains("Entering directory"), "{rendered}");
        assert!(rendered.contains("[filtered: make]"), "{rendered}");
    }

    #[test]
    fn cargo_test_hides_passing_rows_and_keeps_summary_and_warnings() {
        let rendered = render("cargo test", CARGO_TEST_STDOUT, CARGO_TEST_STDERR, Some(0));
        assert!(!rendered.contains("wire_init"), "{rendered}");
        assert!(!rendered.contains("wire_result"), "{rendered}");
        assert!(rendered.contains("test result: ok. 2 passed"), "{rendered}");
        assert!(
            rendered.contains("warning: future incompatibility"),
            "{rendered}"
        );
        assert!(rendered.contains("[filtered: cargo-test]"), "{rendered}");
    }

    #[test]
    fn filtering_never_returns_a_larger_rendering() {
        // A matched rule that strips nothing, or strips less than the notice
        // costs, must fall back to the complete capture. Otherwise announcing
        // the filter makes the rendering larger than the output it reduced.
        let clean = "gcc -O2 foo.c\n";
        let rendered = render("make build", clean, "", Some(0));
        assert_eq!(rendered, format!("stdout tail:\n{clean}\nstderr tail:\n"));
    }

    #[test_case("make build | cat"; "pipeline")]
    #[test_case("make build && echo done"; "chain")]
    #[test_case("eval \"$CMD\""; "opaque")]
    fn requests_without_one_known_program_get_no_rule(command: &str) {
        let rendered = render(command, MAKE_OUTPUT, "", Some(0));
        assert!(rendered.contains("Entering directory"), "{rendered}");
        assert!(!rendered.contains("[filtered:"), "{rendered}");
    }

    #[test]
    fn disabling_the_filter_restores_the_unfiltered_rendering() {
        let rendered = render_with("make build", MAKE_OUTPUT, "", Some(0), false);
        assert_eq!(
            rendered,
            format!("stdout tail:\n{MAKE_OUTPUT}\nstderr tail:\n")
        );
    }

    #[test]
    fn a_failing_command_is_never_rendered_as_success() {
        // Every line of this capture is stripped by the rule, which would
        // otherwise emit the rule's `on_empty` success message.
        let stripped = "make[1]: Entering directory '/x'\n";
        let rendered = render("make build", stripped, "ld: undefined reference", Some(2));
        assert!(!rendered.contains("make: ok"), "{rendered}");
        assert!(rendered.contains("ld: undefined reference"), "{rendered}");
    }

    #[test]
    fn stderr_survives_a_rule_that_only_describes_stdout() {
        let rendered = render("make build", MAKE_OUTPUT, "warning: deprecated", Some(0));
        assert!(rendered.contains("gcc -O2 foo.c"), "{rendered}");
        assert!(rendered.contains("warning: deprecated"), "{rendered}");
    }

    fn redrawn_build(rows: usize) -> String {
        (0..rows)
            .map(|row| format!("{row:>6}%\r[{:=<60}]\rcompiled unit {row:<70}\n", ""))
            .collect()
    }

    #[test_case(MAKE_OUTPUT.to_owned(), Some(0); "short_output")]
    #[test_case(redrawn_build(20_000), Some(0); "redraws_past_the_window")]
    #[test_case(redrawn_build(10), Some(2); "a_failure")]
    fn a_capture_rendered_elsewhere_finishes_the_same(stdout: String, exit_code: Option<i32>) {
        let filter = OutputFilter::for_command(
            &crate::permission::analyze_command("make build", None),
            true,
        );
        let fill = |capture: &mut OutputCapture| {
            for chunk in stdout.as_bytes().chunks(4_096) {
                capture.push(ShellStream::Stdout, std::str::from_utf8(chunk).unwrap());
            }
            capture.push(ShellStream::Stderr, CARGO_TEST_STDERR);
        };
        let mut direct = OutputCapture::default();
        fill(&mut direct);
        let mut remote = OutputCapture::default();
        fill(&mut remote);

        let (out, err) = remote.into_rendered();
        let expected = direct.finish(exit_code, filter);
        let restored = OutputCapture::from_rendered(out, err).finish(exit_code, filter);

        assert_eq!(format!("{restored:?}"), format!("{expected:?}"));
    }

    #[test_case(true; "filtered")]
    #[test_case(false; "filter_off")]
    fn output_so_far_is_reduced_like_the_final_result(enabled: bool) {
        let analysis = crate::permission::analyze_command("make build", None);
        let reduced = OutputFilter::for_command(&analysis, enabled).apply(MAKE_OUTPUT);
        assert_eq!(
            !reduced.contains("Entering directory"),
            enabled,
            "{reduced}"
        );
        assert_eq!(reduced.contains("[filtered: make]"), enabled, "{reduced}");
    }
}
