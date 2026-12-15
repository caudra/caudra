//! A finished shell command as the tool result the model and the card read, shared by every tool
//! that runs one: the redacted model text with its status line, and the card's streams.

use workcell_shell::ShellExecution;

use crate::secrets::redact::Redactor;
use crate::tools::registry::{ToolExecResult, ToolFailure};
use crate::types::{ShellFilterInfo, ShellOutput, ToolOutput};

/// A command that ran and failed on its own states no reason. Only the time limit makes it a
/// timeout, whatever the command printed.
pub fn shell_result(execution: ShellExecution, redactor: &Redactor) -> ToolExecResult {
    let ShellExecution {
        output,
        model_text,
        filter,
    } = execution;
    let mut output = ShellOutput {
        model_text: redactor.owned(model_text),
        relative_workdir: output.relative_workdir,
        timeout_ms: output.timeout_ms,
        duration_ms: output.duration_ms,
        exit_code: output.exit_code,
        signal: output.signal,
        timed_out: output.timed_out,
        output_limit_exceeded: output.output_limit_exceeded,
        final_sequence: output.final_sequence,
        stdout_utf8_bytes: output.stdout_utf8_bytes,
        stderr_utf8_bytes: output.stderr_utf8_bytes,
        stdout: redactor.owned(output.stdout),
        stderr: redactor.owned(output.stderr),
        stdout_capture_truncated: output.stdout_capture_truncated,
        stderr_capture_truncated: output.stderr_capture_truncated,
        stdout_preview_truncated: output.stdout_preview_truncated,
        stderr_preview_truncated: output.stderr_preview_truncated,
        stdout_redraws_collapsed: output.stdout_redraws_collapsed,
        stderr_redraws_collapsed: output.stderr_redraws_collapsed,
        filter: filter.map(|filter| ShellFilterInfo {
            stages: filter.stages,
            unfiltered_utf8_bytes: filter.unfiltered_utf8_bytes,
            filtered_utf8_bytes: filter.filtered_utf8_bytes,
        }),
    };
    let status = output.status_line();
    output.model_text.push_str("\n\n");
    output.model_text.push_str(&status);
    let model_text = output.model_text.clone();
    let timed_out = output.timed_out;
    let is_error = output.exit_code != Some(0) || timed_out || output.output_limit_exceeded;
    let result = ToolExecResult::from(Ok::<_, String>(ToolOutput::Shell(output)))
        .with_model_output(Some(model_text))
        .with_error(is_error);
    match timed_out {
        true => result.with_failure(ToolFailure::Timeout),
        false => result,
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;
    use workcell_shell::{
        ShellExecution, ShellFilterInfo as WorkcellFilterInfo, ShellOutput as WorkcellOutput,
    };

    use super::shell_result;
    use crate::secrets::redact::Redactor;
    use crate::tools::registry::{ToolExecResult, ToolFailure};
    use crate::types::ToolOutput;

    /// Output that names every failure class, so a result is proven to be placed by the
    /// command's flags rather than by what it printed.
    const MISLEADING_OUTPUT: &str = "cancelled: not found, permission denied, timeout exceeded";
    const FAILING_EXIT_CODE: i32 = 1;
    const BUILD_EXIT_CODE: i32 = 101;
    const RAW: &str = "raw";
    const FILTERED: &str = "filtered\n[filtered: make, progress]";
    const STAGES: [&str; 2] = ["make", "progress"];
    const STDOUT_REDRAWS: u64 = 190;
    const STDERR_REDRAWS: u64 = 2;

    fn workcell_output(exit_code: i32) -> WorkcellOutput {
        WorkcellOutput {
            version: WorkcellOutput::VERSION,
            kind: WorkcellOutput::KIND,
            relative_workdir: ".".into(),
            timeout_ms: 120_000,
            duration_ms: 10,
            exit_code: Some(exit_code),
            signal: None,
            timed_out: false,
            output_limit_exceeded: false,
            final_sequence: 1,
            stdout_utf8_bytes: RAW.len() as u64,
            stderr_utf8_bytes: 0,
            stdout: RAW.into(),
            stderr: String::new(),
            stdout_capture_truncated: false,
            stderr_capture_truncated: false,
            stdout_preview_truncated: false,
            stderr_preview_truncated: false,
            stdout_redraws_collapsed: STDOUT_REDRAWS,
            stderr_redraws_collapsed: STDERR_REDRAWS,
        }
    }

    fn result(
        output: WorkcellOutput,
        model_text: &str,
        filter: Option<WorkcellFilterInfo>,
    ) -> ToolExecResult {
        shell_result(
            ShellExecution {
                output,
                model_text: model_text.to_owned(),
                filter,
            },
            &Redactor::default(),
        )
    }

    #[test]
    fn a_result_keeps_raw_output_and_tells_the_model_the_exit_status() {
        let filter = WorkcellFilterInfo {
            stages: STAGES.map(str::to_owned).to_vec(),
            unfiltered_utf8_bytes: 100,
            filtered_utf8_bytes: 20,
        };

        let success = result(workcell_output(0), FILTERED, Some(filter));
        let failure = result(workcell_output(BUILD_EXIT_CODE), FILTERED, None);

        let expected = format!("{FILTERED}\n\n[shell status: exit code 0]");
        assert!(!success.is_error);
        assert_eq!(success.model_output.as_deref(), Some(expected.as_str()));
        let Some(ToolOutput::Shell(output)) = success.output.ok() else {
            panic!("a shell card");
        };
        assert_eq!(output.stdout, RAW);
        assert_eq!(output.model_text, expected);
        assert_eq!(output.redraws_collapsed(), STDOUT_REDRAWS + STDERR_REDRAWS);
        assert_eq!(output.filter.unwrap().stages, STAGES);
        assert!(failure.is_error);
        assert_eq!(
            failure.model_output,
            Some(format!(
                "{FILTERED}\n\n[shell status: exit code {BUILD_EXIT_CODE}]"
            ))
        );
    }

    #[test_case(0, false, false => (false, None) ; "a_clean_exit")]
    #[test_case(FAILING_EXIT_CODE, false, false => (true, None) ; "a_failed_command_states_no_reason")]
    #[test_case(0, false, true => (true, None) ; "an_exceeded_output_limit_states_no_reason")]
    #[test_case(FAILING_EXIT_CODE, true, false => (true, Some(ToolFailure::Timeout)) ; "a_timed_out_command")]
    fn a_command_fails_by_its_flags(
        exit_code: i32,
        timed_out: bool,
        output_limit_exceeded: bool,
    ) -> (bool, Option<ToolFailure>) {
        let mut output = workcell_output(exit_code);
        output.stdout = MISLEADING_OUTPUT.into();
        output.timed_out = timed_out;
        output.output_limit_exceeded = output_limit_exceeded;

        let result = result(output, MISLEADING_OUTPUT, None);

        (result.is_error, result.failure)
    }
}
