//! Code execution orchestration.
//!
//! One tool call is one check and one run in a fresh guest restored from the group's image, so no
//! state crosses calls. The guest imports nothing but the clock, a seeded random source and the
//! `console` printer.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(feature = "mcp")]
use rmcp::model::{CallToolResult, ContentBlock, Tool};
#[cfg(feature = "mcp")]
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use workcell_js_runtime::{
    Category, Checker, Error as RuntimeError, Image, Limits, Phase, PhaseSink, RunOptions, Runtime,
    SourceKind, State, Stop, SyncHost, Termination,
};

#[cfg(feature = "mcp")]
use crate::catalog::{self, TOOL_NAME};
use crate::types::{
    CodeException, CodeExecution, CodeInput, CodeOutput, MAX_CODE_BYTES, MAX_TIMEOUT_SECS, Outcome,
    PreparedCode,
};

const PRELUDE: &str = include_str!("prelude.js");
/// What the checker knows the guest defines beyond the ES2022 lib.
const DECLARATIONS: &str = "declare const console: {\n  log(...values: unknown[]): void;\n  info(...values: unknown[]): void;\n  debug(...values: unknown[]): void;\n  warn(...values: unknown[]): void;\n  error(...values: unknown[]): void;\n};\n";
/// Checked once at startup so the declarations snapshot is ready for the first call.
const WARM_SNIPPET: &str = "return 0;";
const PRINT: &str = "print";
const STDERR: &str = "stderr";
/// Bytes retained per stream for the returned head. Capture is bounded independently of the value.
const STREAM_CAPTURE_BYTES: usize = 256 * 1024;
/// Runs at once; each holds a guest of up to the runtime's default memory limit.
const MAX_CONCURRENT_RUNS: usize = 4;
const ERROR_NAME: &str = "Error";
const NEVER_SETTLES: &str =
    "the snippet awaits a promise nothing will settle, so it can never finish";
const RUN_FAILED: &str = "The interpreter failed and the run was discarded. Retry once; if it repeats, simplify the snippet.";
const NO_OUTPUT: &str = "Code executed and produced no output.";
#[cfg(feature = "mcp")]
const CANCELLED: &str = "Code execution cancelled";
const BYTES_PER_MIB: usize = 1024 * 1024;
const MILLIS_PER_SECOND: u64 = 1_000;

/// Startup configuration. Everything here is operator-chosen and unreachable from tool input.
#[derive(Clone, Copy, Debug)]
pub struct CodeConfiguration {
    /// Type check each snippet as TypeScript before running it. Off, snippets are plain
    /// JavaScript and TypeScript is never loaded.
    pub type_check: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodeBuildError {
    Runtime,
    Checker,
}

impl fmt::Display for CodeBuildError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Runtime => "the JavaScript runtime of the code tool could not start",
            Self::Checker => "the TypeScript checker of the code tool could not start",
        })
    }
}

impl std::error::Error for CodeBuildError {}

pub struct CodeToolGroup {
    image: Image,
    /// `None` when type checking is off.
    checker: Option<&'static Checker>,
    runs: Semaphore,
}

impl fmt::Debug for CodeToolGroup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CodeToolGroup")
            .field("type_check", &self.checker.is_some())
            .finish_non_exhaustive()
    }
}

/// Why a snippet never ran.
struct Refusal {
    outcome: Outcome,
    diagnostic: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Interrupt {
    Cancelled,
    TimedOut,
}

impl CodeToolGroup {
    /// Compiles the runtime and, with type checking on, loads TypeScript, so a broken build fails
    /// at startup rather than on the first call.
    pub async fn new(configuration: CodeConfiguration) -> Result<Self, CodeBuildError> {
        let runtime = Runtime::shared()
            .await
            .map_err(|_| CodeBuildError::Runtime)?;
        let image = blocking(move || Image::prepare(&runtime, PRELUDE, Limits::default()))
            .await
            .ok_or(CodeBuildError::Runtime)?
            .map_err(|_| CodeBuildError::Runtime)?;
        let checker = match configuration.type_check {
            true => Some(warmed_checker().await.ok_or(CodeBuildError::Checker)?),
            false => None,
        };
        Ok(Self {
            image,
            checker,
            runs: Semaphore::new(MAX_CONCURRENT_RUNS),
        })
    }

    #[must_use]
    #[cfg(feature = "mcp")]
    pub fn catalog(&self) -> Vec<Tool> {
        catalog::catalog()
    }

    #[cfg(feature = "mcp")]
    pub async fn dispatch(
        &self,
        name: &str,
        arguments: Value,
        cancellation: CancellationToken,
    ) -> Option<Result<CallToolResult, rmcp::ErrorData>> {
        if name != TOOL_NAME {
            // Returning `None` lets an application compose this group with other MCP tool groups.
            return None;
        }
        let input = match serde_json::from_value::<CodeInput>(arguments) {
            Ok(input) => input,
            Err(error) => {
                return Some(Ok(tool_error(format!(
                    "Invalid arguments for tool {TOOL_NAME}: {error}"
                ))));
            }
        };
        Some(Ok(match self.execute(input, cancellation).await {
            Ok(Some(execution)) => result_content(execution),
            Ok(None) => tool_error(CANCELLED),
            Err(error) => tool_error(error),
        }))
    }

    /// Validates and binds one snippet without running it.
    pub fn prepare(&self, input: CodeInput) -> Result<PreparedCode, String> {
        if input.code.trim().is_empty() {
            return Err("Invalid arguments: code must not be empty".into());
        }
        if input.code.len() > MAX_CODE_BYTES {
            return Err(format!(
                "Invalid arguments: code must not exceed {MAX_CODE_BYTES} UTF-8 bytes"
            ));
        }
        let timeout_ms = input.timeout_ms()?;
        Ok(PreparedCode {
            code: input.code,
            timeout_ms,
        })
    }

    /// Executes one validated snippet without involving MCP.
    pub async fn execute(
        &self,
        input: CodeInput,
        cancellation: CancellationToken,
    ) -> Result<Option<CodeExecution>, String> {
        self.execute_prepared(self.prepare(input)?, cancellation)
            .await
    }

    /// Executes a prepared snippet exactly once without revalidating its source or limits.
    /// `None` when it was cancelled.
    pub async fn execute_prepared(
        &self,
        prepared: PreparedCode,
        cancellation: CancellationToken,
    ) -> Result<Option<CodeExecution>, String> {
        let PreparedCode { code, timeout_ms } = prepared;
        let started = Instant::now();
        let _permit = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Ok(None),
            permit = self.runs.acquire() => permit.map_err(|_| RUN_FAILED.to_owned())?,
        };
        let javascript = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Ok(None),
            javascript = self.javascript(code) => javascript,
        };
        let mut output = match javascript {
            Ok(javascript) => match self.run(javascript, timeout_ms, &cancellation).await {
                Some(output) => output,
                None => return Ok(None),
            },
            Err(refusal) => CodeOutput {
                diagnostic: Some(refusal.diagnostic),
                ..self.output(refusal.outcome, timeout_ms)
            },
        };
        output.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        Ok(Some(execution(output)))
    }

    fn output(&self, outcome: Outcome, timeout_ms: u64) -> CodeOutput {
        CodeOutput::new(outcome, timeout_ms, 0, self.checker.is_some())
    }

    /// The snippet as JavaScript the guest compiles, or why it cannot run.
    async fn javascript(&self, code: String) -> Result<String, Refusal> {
        let Some(checker) = self.checker else {
            let image = self.image.clone();
            let checked =
                blocking(move || image.check_syntax(&code, SourceKind::Body).map(|()| code))
                    .await
                    .ok_or_else(|| unavailable(RUN_FAILED.to_owned()))?;
            return checked.map_err(|error| match error {
                RuntimeError::Syntax(error) => rejected(error.to_string()),
                error => unavailable(error.to_string()),
            });
        };
        let checked = blocking(move || checker.check_and_strip(DECLARATIONS, &code, &quiet()))
            .await
            .ok_or_else(|| unavailable(RUN_FAILED.to_owned()))?
            .map_err(|error| unavailable(error.to_string()))?;
        let errors: Vec<String> = checked
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.category == Category::Error)
            .map(ToString::to_string)
            .collect();
        match checked.javascript {
            Some(javascript) if errors.is_empty() => Ok(javascript),
            _ => Err(rejected(errors.join("\n"))),
        }
    }

    /// Runs `javascript` in a fresh guest until it settles, its timeout passes, or `cancellation`
    /// fires. `None` when it was cancelled.
    async fn run(
        &self,
        javascript: String,
        timeout_ms: u64,
        cancellation: &CancellationToken,
    ) -> Option<CodeOutput> {
        let streams = Arc::new(Mutex::new(Streams::default()));
        let start_unix_ms = now_unix_ms();
        let options = RunOptions {
            seed: start_unix_ms,
            start_unix_ms,
        };
        let mut output = self.output(Outcome::Completed, timeout_ms);
        let Ok(mut run) = self
            .image
            .instantiate(options, printer(Arc::clone(&streams)))
        else {
            output.outcome = Outcome::Unavailable;
            output.diagnostic = Some(RUN_FAILED.to_owned());
            return Some(output);
        };
        let stop = run.stop_handle();
        // The closure owns the run, so its printer lets go of the streams once it returns.
        let mut task = tokio::task::spawn_blocking(move || {
            run.start(&javascript).map(|progress| progress.state)
        });
        let deadline = tokio::time::sleep(Duration::from_millis(timeout_ms));
        tokio::pin!(deadline);
        let mut interrupted = None;
        let joined = loop {
            tokio::select! {
                biased;
                joined = &mut task => break joined,
                () = cancellation.cancelled(), if interrupted.is_none() => {
                    stop.stop();
                    interrupted = Some(Interrupt::Cancelled);
                }
                () = &mut deadline, if interrupted.is_none() => {
                    stop.stop();
                    interrupted = Some(Interrupt::TimedOut);
                }
            }
        };
        if interrupted == Some(Interrupt::Cancelled) {
            return None;
        }
        match joined {
            Ok(Ok(state)) => settle(&mut output, state),
            Ok(Err(_)) | Err(_) => {
                output.outcome = Outcome::Unavailable;
                output.diagnostic = Some(RUN_FAILED.to_owned());
            }
        }
        let streams = Arc::into_inner(streams)
            .map(|streams| streams.into_inner().unwrap_or_else(PoisonError::into_inner))
            .unwrap_or_default();
        output.stdout = streams.stdout.text;
        output.stdout_truncated = streams.stdout.truncated;
        output.stdout_utf8_bytes = streams.stdout.bytes;
        output.stderr = streams.stderr.text;
        output.stderr_truncated = streams.stderr.truncated;
        output.stderr_utf8_bytes = streams.stderr.bytes;
        Some(output)
    }
}

fn settle(output: &mut CodeOutput, state: State) {
    match state {
        State::Fulfilled(json) => {
            output.result = json
                .and_then(|json| serde_json::from_str(&json).ok())
                .unwrap_or_default();
        }
        State::Rejected(thrown) => {
            output.outcome = Outcome::Exception;
            output.exception = Some(exception(&thrown));
        }
        State::Pending => {
            output.outcome = Outcome::Exception;
            output.exception = Some(exception(NEVER_SETTLES));
        }
        State::Terminated(Termination::HostCallCap | Termination::Host(_)) => {
            output.outcome = Outcome::Unavailable;
            output.diagnostic = Some(RUN_FAILED.to_owned());
        }
        State::Terminated(termination) => {
            output.outcome = Outcome::Limited;
            output.timed_out =
                matches!(termination, Termination::Cancelled | Termination::WallTime);
            output.memory_exceeded = termination == Termination::MemoryCap;
            output.diagnostic = Some(limit(&termination, output.timeout_ms));
        }
    }
}

fn limit(termination: &Termination, timeout_ms: u64) -> String {
    match termination {
        Termination::PollBudget => {
            "The snippet used up its compute budget and was stopped. Do less work in one call."
                .to_owned()
        }
        Termination::MemoryCap => format!(
            "The snippet needed more than the {} MiB of memory a run may use and was stopped.",
            Limits::default().memory_bytes / BYTES_PER_MIB
        ),
        Termination::StackOverflow => "The snippet recursed too deeply and was stopped.".to_owned(),
        _ => format!(
            "The snippet ran past its {} second timeout and was stopped. Do less work, or raise timeoutSec up to {MAX_TIMEOUT_SECS}.",
            timeout_ms / MILLIS_PER_SECOND
        ),
    }
}

/// `Name: message` as the guest describes what a snippet threw, its stack after it.
fn exception(thrown: &str) -> CodeException {
    let named = thrown.split_once(": ").filter(|(name, _)| {
        !name.is_empty() && name.chars().all(|char| char.is_ascii_alphanumeric())
    });
    let (name, message) = named.unwrap_or((ERROR_NAME, thrown));
    CodeException {
        r#type: name.to_owned(),
        message: message.to_owned(),
    }
}

fn rejected(diagnostic: String) -> Refusal {
    Refusal {
        outcome: Outcome::Rejected,
        diagnostic,
    }
}

fn unavailable(diagnostic: String) -> Refusal {
    Refusal {
        outcome: Outcome::Unavailable,
        diagnostic,
    }
}

/// The process's checker with the declarations snapshot loaded.
async fn warmed_checker() -> Option<&'static Checker> {
    let checker = Checker::shared(&|_: Phase| {}).await.ok()?;
    blocking(move || checker.check_and_strip(DECLARATIONS, WARM_SNIPPET, &quiet()))
        .await?
        .ok()?;
    Some(checker)
}

fn quiet() -> Arc<dyn PhaseSink> {
    Arc::new(|_: Phase| {})
}

/// Runs `work` on the blocking pool; `None` if it panicked.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok()
}

#[derive(Default)]
struct Streams {
    stdout: Capture,
    stderr: Capture,
}

/// One console stream: its head up to [`STREAM_CAPTURE_BYTES`] and the bytes written in all.
#[derive(Default)]
struct Capture {
    text: String,
    truncated: bool,
    bytes: u64,
}

impl Capture {
    fn push_line(&mut self, line: &str) {
        for chunk in [line, "\n"] {
            self.bytes = self.bytes.saturating_add(chunk.len() as u64);
            if self.truncated {
                continue;
            }
            let room = STREAM_CAPTURE_BYTES.saturating_sub(self.text.len());
            if chunk.len() <= room {
                self.text.push_str(chunk);
                continue;
            }
            self.truncated = true;
            let mut end = room;
            while !chunk.is_char_boundary(end) {
                end -= 1;
            }
            self.text.push_str(&chunk[..end]);
        }
    }
}

/// Answers the prelude's `console` calls. Any other name ends the run.
fn printer(streams: Arc<Mutex<Streams>>) -> impl SyncHost {
    move |name: &str, args: &str| {
        let refused = || Stop {
            reason: format!("{name} is not a host function"),
        };
        if name != PRINT {
            return Err(refused());
        }
        let (stream, text): (String, String) = serde_json::from_str(args).map_err(|_| refused())?;
        let mut streams = streams.lock().unwrap_or_else(PoisonError::into_inner);
        match stream.as_str() {
            STDERR => streams.stderr.push_line(&text),
            _ => streams.stdout.push_line(&text),
        }
        Ok(String::new())
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(feature = "mcp")]
fn result_content(execution: CodeExecution) -> CallToolResult {
    let structured = serde_json::to_value(&execution.output).expect("code output serializes");
    let content = vec![ContentBlock::text(execution.model_text)];
    let mut result = match execution.output.outcome {
        Outcome::Completed => CallToolResult::success(content),
        _ => CallToolResult::error(content),
    };
    result.structured_content = Some(structured);
    result
}

/// The text block restates the machine-readable envelope for clients that only render text.
fn summary(output: &CodeOutput) -> String {
    let mut lines = Vec::new();
    if !output.stdout.is_empty() {
        lines.push(format!("stdout:\n{}", output.stdout));
    }
    if !output.stderr.is_empty() {
        lines.push(format!("stderr:\n{}", output.stderr));
    }
    match &output.exception {
        Some(exception) => lines.push(format!("threw {}: {}", exception.r#type, exception.message)),
        None if output.outcome == Outcome::Completed => {
            lines.push(format!("result: {}", output.result));
        }
        None => {}
    }
    if let Some(diagnostic) = &output.diagnostic {
        lines.push(diagnostic.clone());
    }
    if lines.is_empty() {
        return NO_OUTPUT.to_owned();
    }
    lines.join("\n")
}

fn execution(output: CodeOutput) -> CodeExecution {
    let model_text = summary(&output);
    CodeExecution { output, model_text }
}

#[cfg(feature = "mcp")]
fn tool_error(error: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(error.into())])
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const WIDE: &str = "é";

    #[test]
    fn a_stream_keeps_its_head_on_a_character_boundary_and_counts_every_byte() {
        let mut capture = Capture::default();
        capture.push_line(&"x".repeat(STREAM_CAPTURE_BYTES - 2));
        capture.push_line(WIDE);
        assert!(capture.truncated);
        assert_eq!(capture.text.len(), STREAM_CAPTURE_BYTES - 1);
        assert_eq!(capture.bytes, (STREAM_CAPTURE_BYTES + WIDE.len()) as u64);
    }

    #[test_case("TypeError: x is not a function", "TypeError", "x is not a function" ; "named")]
    #[test_case("boom", ERROR_NAME, "boom" ; "unnamed")]
    #[test_case("not a name: boom", ERROR_NAME, "not a name: boom" ; "prose_before_a_colon")]
    fn a_thrown_value_reads_as_name_and_message(thrown: &str, name: &str, message: &str) {
        let exception = exception(thrown);
        assert_eq!(
            (exception.r#type.as_str(), exception.message.as_str()),
            (name, message)
        );
    }
}
