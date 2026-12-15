//! Shell tool orchestration.
//!
//! Execution is a small state machine with two independent completion conditions: the direct child
//! must have an exit status and both output pipes must close. Descendants can inherit pipes after the
//! child exits, so conflating these conditions can hang forever or discard trailing output.

use crate::{
    capture::{OutputCapture, OutputFilter},
    output::{COMBINED_OUTPUT_BYTES, OUTPUT_CHANNEL_CAPACITY, read_stream},
    permission::{MAX_COMMAND_BYTES, ShellPermissionPolicy},
    process::{
        SharedShellLauncher, ShellLauncher, exit_signal, platform_command, terminate_and_reap,
        terminate_residual_group,
    },
    progress::{ProgressPump, ShellProgressSink, receive_failure},
    types::{PreparedShell, ShellExecution, ShellInput, ShellOutput, ShellStream},
    workdir,
};
use std::{
    ffi::OsString,
    fmt,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, mpsc};
use tokio_util::sync::CancellationToken;
use workcell_tool_contract::shell_env::command_environment;

const SHELL_CONCURRENCY: usize = 4;
const HOME_VARIABLE: &str = "HOME";

/// Resolved name and value pairs a group adds to every command, on top of the fixed allowlist.
pub type ShellEnvironment = Arc<[(String, OsString)]>;
// After child completion, allow trailing pipe data to reset this grace window before treating open
// pipes as evidence of residual descendants.
const PIPE_CLOSE_GRACE: Duration = Duration::from_millis(100);
fn concurrency() -> &'static Arc<Semaphore> {
    // The process-wide gate bounds aggregate process, pipe, and progress memory across tool groups.
    static SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEMAPHORE.get_or_init(|| Arc::new(Semaphore::new(SHELL_CONCURRENCY)))
}

#[derive(Clone, Debug)]
pub struct ShellToolGroup {
    root: PathBuf,
    policy: ShellPermissionPolicy,
    confined: bool,
    process_gate: bool,
    output_filter: bool,
    environment: ShellEnvironment,
    launcher: SharedShellLauncher,
}
#[derive(Debug)]
pub struct ShellBuildError;
impl fmt::Display for ShellBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("shell base cwd must be an existing directory")
    }
}
impl std::error::Error for ShellBuildError {}

/// A shell request refused before any process started, typed by cause so a caller never has to
/// parse the message to tell a workdir outside the root from one that does not exist.
#[derive(Debug, thiserror::Error)]
pub enum ShellPreparationError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    OutsideRoot(String),
    #[error("{0}")]
    NotFound(String),
}

impl ShellPreparationError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "shell_preparation_failed",
            Self::OutsideRoot(_) => "path_outside_root",
            Self::NotFound(_) => "not_found",
        }
    }
}

impl ShellToolGroup {
    pub async fn new(root: impl AsRef<Path>) -> Result<Self, ShellBuildError> {
        Self::with_policy(root, ShellPermissionPolicy::restricted()).await
    }

    pub async fn with_policy(
        root: impl AsRef<Path>,
        policy: ShellPermissionPolicy,
    ) -> Result<Self, ShellBuildError> {
        Self::build(root.as_ref(), policy, true).await
    }

    /// Construct a host-managed group where `base_cwd` only anchors relative workdirs.
    ///
    /// Absolute and outside-the-base workdirs are accepted, so the host is responsible for
    /// authorizing the prepared workdir and scopes. Permission policy stays fail-closed at
    /// [`ShellPermissionPolicy::restricted`].
    pub async fn new_unconfined(base_cwd: impl AsRef<Path>) -> Result<Self, ShellBuildError> {
        Self::build(
            base_cwd.as_ref(),
            ShellPermissionPolicy::restricted(),
            false,
        )
        .await
    }

    async fn build(
        root: &Path,
        policy: ShellPermissionPolicy,
        confined: bool,
    ) -> Result<Self, ShellBuildError> {
        let root = workdir::canonicalize(root)
            .await
            .map_err(|_| ShellBuildError)?;
        if !tokio::fs::metadata(&root)
            .await
            .map_err(|_| ShellBuildError)?
            .is_dir()
        {
            return Err(ShellBuildError);
        }
        Ok(Self {
            root,
            policy,
            confined,
            process_gate: true,
            output_filter: true,
            environment: Arc::from([]),
            launcher: Arc::new(ShellLauncher::from_host().await),
        })
    }

    /// Enables or disables declarative filtering of the model-facing rendering.
    ///
    /// Filtering only changes the rendering. The structured result always
    /// carries the unfiltered capture, so disabling this cannot reveal output
    /// that was otherwise withheld, and enabling it cannot hide output a caller
    /// could not still read.
    #[must_use]
    pub const fn with_output_filter(mut self, enabled: bool) -> Self {
        self.output_filter = enabled;
        self
    }

    /// Runs commands without the process-wide concurrency gate, for a host that bounds
    /// concurrency itself.
    #[must_use]
    pub const fn with_host_admission(mut self) -> Self {
        self.process_gate = false;
        self
    }

    /// Adds these resolved variables to every command this group executes, on top of the fixed
    /// allowlist, for a host whose commands need context from its own environment.
    ///
    /// The host resolves values; the group forwards them unchanged. Names that decide which Bash
    /// runs or how it starts are dropped even when present, because the policy's startup
    /// assumptions hold only in their absence.
    #[must_use]
    pub fn with_environment(mut self, environment: ShellEnvironment) -> Self {
        self.environment = environment;
        self
    }

    pub fn authorize_prepared(&self, prepared: &PreparedShell) -> Result<(), String> {
        prepared.policy_decision().result()
    }

    /// Validate, inspect, and apply immutable policy without starting a process.
    pub async fn prepare(&self, input: ShellInput) -> Result<PreparedShell, ShellPreparationError> {
        validate_command(&input.command).map_err(ShellPreparationError::Invalid)?;
        let timeout_ms = input.timeout_ms().map_err(ShellPreparationError::Invalid)?;
        self.bind(input.command, timeout_ms, input.workdir.as_deref())
            .await
    }

    async fn bind(
        &self,
        command: String,
        timeout_ms: u64,
        requested_workdir: Option<&str>,
    ) -> Result<PreparedShell, ShellPreparationError> {
        let requested_workdir = requested_workdir.unwrap_or(".");
        let workdir = if self.confined {
            workdir::resolve(&self.root, requested_workdir).await?
        } else {
            workdir::resolve_unconfined(&self.root, requested_workdir).await?
        };
        let (analysis, bash_program, policy_decision) = self
            .policy
            .prepare(&command, self.command_home().as_deref());
        Ok(PreparedShell::new(
            command,
            timeout_ms,
            (analysis, bash_program),
            policy_decision,
            workdir,
            self.output_filter,
            Arc::clone(&self.launcher),
        ))
    }

    /// The `HOME` a command starts with, read the way its launch reads it, so a
    /// leading `~` is decoded to the directory Bash will name.
    fn command_home(&self) -> Option<String> {
        command_environment(&self.environment, |name| std::env::var_os(name))
            .into_iter()
            .find_map(|(name, value)| (name == HOME_VARIABLE).then_some(value))?
            .into_string()
            .ok()
            .filter(|home| Path::new(home).is_absolute())
    }

    /// Execute after a native host has authorized the prepared scopes.
    ///
    /// ```compile_fail
    /// use tokio_util::sync::CancellationToken;
    /// use workcell_shell::{PreparedShell, ShellToolGroup};
    ///
    /// async fn execute_twice(group: &ShellToolGroup, prepared: PreparedShell) {
    ///     let _ = group.execute_prepared(prepared, CancellationToken::new(), None).await;
    ///     let _ = group.execute_prepared(prepared, CancellationToken::new(), None).await;
    /// }
    /// ```
    pub async fn execute_prepared(
        &self,
        prepared: PreparedShell,
        cancellation: CancellationToken,
        progress: Option<Arc<dyn ShellProgressSink>>,
    ) -> Result<Option<ShellExecution>, String> {
        let (command_text, timeout_ms, workdir, analysis, output_filter, launcher) =
            prepared.into_execution_parts();
        let launcher = launcher.as_ref().as_ref().map_err(ToString::to_string)?;
        let relative_workdir = workdir.relative().to_owned();
        let mut progress = progress.map(ProgressPump::start);
        // Queue admission remains cancellable; holding the permit through final progress drain keeps
        // all per-execution resources inside the global concurrency budget.
        let _permit = if self.process_gate {
            tokio::select! {
                permit = concurrency().clone().acquire_owned() => Some(permit.map_err(|_| "Shell concurrency gate is unavailable".to_owned())?),
                () = cancellation.cancelled() => return Ok(None),
            }
        } else {
            None
        };
        let started = Instant::now();
        let mut command = platform_command(launcher, &command_text, &self.environment);
        command
            .current_dir(workdir.canonical())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        tokio::select! {
            biased;
            () = cancellation.cancelled() => return Ok(None),
            result = async {
                workdir::revalidate(&workdir).await?;
                launcher.revalidate().await.map_err(|error| error.to_string())
            } => result?,
        }
        if cancellation.is_cancelled() {
            return Ok(None);
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("Failed to start shell: {e}"))?;
        let pid = child.id();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Failed to capture stdout".to_owned())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "Failed to capture stderr".to_owned())?;
        let (sender, mut receiver) = mpsc::channel(OUTPUT_CHANNEL_CAPACITY);
        let stdout_task = tokio::spawn(read_stream(stdout, ShellStream::Stdout, sender.clone()));
        let stderr_task = tokio::spawn(read_stream(stderr, ShellStream::Stderr, sender));
        let mut capture = OutputCapture::default();
        let mut total_bytes = 0_u64;
        let mut sequence = 0_u64;
        let mut stdout_utf8_bytes = 0_u64;
        let mut stderr_utf8_bytes = 0_u64;
        let mut timed_out = false;
        let mut output_limit_exceeded = false;
        let mut status = None;
        let mut pipes_closed = false;
        let mut pipe_close_deadline = None;
        let timeout = tokio::time::sleep(Duration::from_millis(timeout_ms));
        tokio::pin!(timeout);
        loop {
            // Biased ordering makes cancellation/progress failure/timeout win over fresh output when
            // several branches become ready together. Output cannot postpone a lifecycle decision.
            tokio::select! {biased;
             ()=cancellation.cancelled()=>{terminate_and_reap(&mut child,pid).await?;stdout_task.abort();stderr_task.abort();if let Some(progress)=progress{progress.task.abort();}return Ok(None);}
             error=receive_failure(&mut progress),if progress.is_some()=>{terminate_and_reap(&mut child,pid).await?;stdout_task.abort();stderr_task.abort();if let Some(progress)=progress{progress.task.abort();}return Err(error);}
             ()=&mut timeout,if !timed_out&&(status.is_none()||!pipes_closed)=>{timed_out=true;status=terminate_and_reap(&mut child,pid).await?.or(status);pipe_close_deadline=Some(tokio::time::Instant::now()+PIPE_CLOSE_GRACE);}
             result=child.wait(),if status.is_none()=>{status=Some(result.map_err(|e|format!("Failed to wait for shell: {e}"))?);pipe_close_deadline=Some(tokio::time::Instant::now()+PIPE_CLOSE_GRACE);}
              // An exited child does not imply EOF: descendants may still own pipe handles.
              ()=wait_for_pipe_deadline(pipe_close_deadline),if status.is_some()&&!pipes_closed=>{terminate_residual_group(pid).await;stdout_task.abort();stderr_task.abort();pipes_closed=true;}
             event=receiver.recv(),if !pipes_closed=>match event {
                 Some(event) => {
                     if status.is_some() {
                         pipe_close_deadline=Some(tokio::time::Instant::now()+PIPE_CLOSE_GRACE);
                     }
                      total_bytes=total_bytes.saturating_add(event.raw_bytes as u64);
                      // Enforce the budget on pre-decoding bytes across both streams. Tail capture is
                      // separately bounded, but without this limit a command could stream forever.
                      if total_bytes>COMBINED_OUTPUT_BYTES&&!output_limit_exceeded {
                         output_limit_exceeded=true;
                         status=terminate_and_reap(&mut child,pid).await?.or(status);
                         pipe_close_deadline=Some(tokio::time::Instant::now()+PIPE_CLOSE_GRACE);
                     }
                      if event.text.is_empty() { continue; }
                      sequence=sequence.saturating_add(1);
                      let utf8_bytes=u64::try_from(event.text.len()).unwrap_or(u64::MAX);
                      match event.stream {
                          ShellStream::Stdout=>stdout_utf8_bytes=stdout_utf8_bytes.saturating_add(utf8_bytes),
                          ShellStream::Stderr=>stderr_utf8_bytes=stderr_utf8_bytes.saturating_add(utf8_bytes)
                      }
                      if let Some(p)=&progress&&let Err(e)=p.enqueue(sequence,event.stream,&event.text) {
                         terminate_and_reap(&mut child,pid).await?;
                         stdout_task.abort(); stderr_task.abort(); p.task.abort(); return Err(e);
                     }
                     capture.push(event.stream,&event.text);
                 },
                 None=>pipes_closed=true
             }
            }
            if status.is_some() && pipes_closed {
                // Both state-machine terminal conditions are required before producing a result.
                break;
            }
        }
        let _ = stdout_task.await;
        let _ = stderr_task.await;
        if let Some(progress) = progress {
            // Drain accepted progress before exposing the final result to preserve observable order.
            progress.finish().await?;
        }
        let exit_code = status.as_ref().and_then(ExitStatus::code);
        let captured = capture.finish(
            exit_code,
            OutputFilter::for_command(&analysis, output_filter),
        );
        let output = ShellOutput {
            version: ShellOutput::VERSION,
            kind: ShellOutput::KIND,
            relative_workdir,
            timeout_ms,
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            exit_code,
            signal: status.as_ref().and_then(exit_signal),
            timed_out,
            output_limit_exceeded,
            final_sequence: sequence,
            stdout_utf8_bytes,
            stderr_utf8_bytes,
            stdout: captured.stdout,
            stderr: captured.stderr,
            stdout_capture_truncated: captured.stdout_capture_truncated,
            stderr_capture_truncated: captured.stderr_capture_truncated,
            stdout_preview_truncated: captured.stdout_preview_truncated,
            stderr_preview_truncated: captured.stderr_preview_truncated,
            stdout_redraws_collapsed: captured.stdout_redraws_collapsed,
            stderr_redraws_collapsed: captured.stderr_redraws_collapsed,
        };
        Ok(Some(ShellExecution {
            output,
            model_text: captured.model_text,
            filter: captured.filter,
        }))
    }

    pub async fn execute(
        &self,
        input: ShellInput,
        cancellation: CancellationToken,
        progress: Option<Arc<dyn ShellProgressSink>>,
    ) -> Result<Option<ShellExecution>, String> {
        let prepared = self
            .prepare(input)
            .await
            .map_err(|error| error.to_string())?;
        self.authorize_prepared(&prepared)?;
        self.execute_prepared(prepared, cancellation, progress)
            .await
    }
}

fn validate_command(command: &str) -> Result<(), String> {
    if command.trim().is_empty() {
        return Err("Invalid arguments: command must not be empty".into());
    }
    if command.len() > MAX_COMMAND_BYTES {
        return Err(format!(
            "Invalid arguments for tool shell: command is {} UTF-8 bytes; maximum is {MAX_COMMAND_BYTES}. Split the operation into smaller shell calls",
            command.len()
        ));
    }
    Ok(())
}

async fn wait_for_pipe_deadline(deadline: Option<tokio::time::Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline).await
    } else {
        std::future::pending().await
    }
}

impl PreparedShell {
    /// Taken before execution consumes the prepared shell.
    #[must_use]
    pub fn output_filter(&self) -> OutputFilter {
        OutputFilter::for_command(self.analysis(), self.output_filter_enabled())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        DEFAULT_TIMEOUT_MS, DEFAULT_TIMEOUT_SECS, MAX_TIMEOUT_MS, MAX_TIMEOUT_SECS,
        MILLIS_PER_SECOND,
    };
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingProgress {
        chunks: Mutex<Vec<crate::ShellProgressChunk>>,
    }

    #[async_trait::async_trait]
    impl ShellProgressSink for RecordingProgress {
        async fn publish(&self, chunk: crate::ShellProgressChunk) -> Result<(), String> {
            self.chunks.lock().unwrap().push(chunk);
            Ok(())
        }
    }

    const PREPARED_TIMEOUT_SECS: u64 = 321;
    const HOURS_LONG_TIMEOUT_SECS: u64 = 10_800;
    #[cfg(unix)]
    const SHELL_PREPARATION_FAILED_CODE: &str = "shell_preparation_failed";
    #[cfg(unix)]
    const PATH_OUTSIDE_ROOT_CODE: &str = "path_outside_root";
    #[cfg(unix)]
    const NOT_FOUND_CODE: &str = "not_found";

    #[test_case::test_case(true; "filtered")]
    #[test_case::test_case(false; "filter_off")]
    #[tokio::test]
    async fn prepared_output_filter_follows_the_group_switch(enabled: bool) {
        let root = tempfile::tempdir().unwrap();
        let group = ShellToolGroup::new(root.path())
            .await
            .unwrap()
            .with_output_filter(enabled);
        let prepared = group
            .prepare(ShellInput {
                command: "make build".into(),
                timeout_sec: None,
                workdir: None,
            })
            .await
            .unwrap();
        let reduced = prepared.output_filter().apply(
            "make[1]: Entering directory '/x'\ngcc -O2 foo.c\nmake[1]: Leaving directory '/x'\n",
        );
        assert_eq!(reduced.contains("[filtered: make]"), enabled, "{reduced}");
    }

    #[tokio::test]
    async fn native_prepare_exposes_scopes_and_does_not_execute() {
        let root = tempfile::tempdir().unwrap();
        let group = ShellToolGroup::new(root.path()).await.unwrap();
        let marker = root.path().join("not-created");
        let prepared = group
            .prepare(ShellInput {
                command: format!("printf prepared > '{}'", marker.display()),
                timeout_sec: None,
                workdir: None,
            })
            .await
            .unwrap();

        assert_eq!(prepared.workdir(), root.path().canonicalize().unwrap());
        assert_eq!(prepared.relative_workdir(), ".");
        assert_eq!(prepared.timeout_ms(), DEFAULT_TIMEOUT_MS);
        assert!(prepared.output_filter_enabled());
        assert_eq!(prepared.analysis().scopes.len(), 1);
        assert_eq!(prepared.analysis().scopes[0].permission, "printf *");
        assert!(!prepared.policy_decision().is_allowed());
        assert!(prepared.policy_decision().denial_reason().is_some());
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn prepared_execution_binds_timeout_workdir_policy_and_progress() {
        let root = tempfile::tempdir().unwrap();
        let workdir = root.path().join("bound");
        std::fs::create_dir(&workdir).unwrap();
        let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
            .await
            .unwrap();
        let prepared = group
            .prepare(ShellInput {
                command: "printf bound".into(),
                timeout_sec: Some(PREPARED_TIMEOUT_SECS),
                workdir: Some("bound".into()),
            })
            .await
            .unwrap();
        assert_eq!(
            prepared.timeout_ms(),
            PREPARED_TIMEOUT_SECS * MILLIS_PER_SECOND
        );
        assert_eq!(prepared.workdir(), workdir.canonicalize().unwrap());
        assert_eq!(prepared.relative_workdir(), "bound");
        assert!(prepared.policy_decision().is_allowed());
        let progress = Arc::new(RecordingProgress::default());

        let execution = group
            .execute_prepared(prepared, CancellationToken::new(), Some(progress.clone()))
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            execution.output.timeout_ms,
            PREPARED_TIMEOUT_SECS * MILLIS_PER_SECOND
        );
        assert_eq!(execution.output.relative_workdir, "bound");
        assert_eq!(execution.output.stdout, "bound");
        let chunks = progress.chunks.lock().unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].text, "bound");
    }

    #[tokio::test]
    async fn an_omitted_timeout_defaults_and_an_asked_one_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
            .await
            .unwrap();
        for (requested, expected) in [
            (None, DEFAULT_TIMEOUT_MS),
            (Some(1), MILLIS_PER_SECOND),
            (
                Some(HOURS_LONG_TIMEOUT_SECS),
                HOURS_LONG_TIMEOUT_SECS * MILLIS_PER_SECOND,
            ),
            (Some(MAX_TIMEOUT_SECS), MAX_TIMEOUT_MS),
        ] {
            let prepared = group
                .prepare(ShellInput {
                    command: "printf bounded".into(),
                    timeout_sec: requested,
                    workdir: None,
                })
                .await
                .unwrap();
            assert_eq!(prepared.timeout_ms(), expected, "{requested:?}");
        }
    }

    /// Zero is refused with anything above the maximum, and the refusal names the range and the
    /// default so the caller can correct the call without guessing.
    #[tokio::test]
    async fn a_timeout_outside_the_range_is_refused_with_its_value_and_the_bounds() {
        let root = tempfile::tempdir().unwrap();
        let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
            .await
            .unwrap();
        for requested in [0, MAX_TIMEOUT_SECS + 1] {
            let error = group
                .prepare(ShellInput {
                    command: "printf refused".into(),
                    timeout_sec: Some(requested),
                    workdir: None,
                })
                .await
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(&format!("timeoutSec is {requested} seconds")),
                "{error}"
            );
            assert!(
                error.contains(&format!("between 1 and {MAX_TIMEOUT_SECS}")),
                "{error}"
            );
            assert!(
                error.contains(&format!("{DEFAULT_TIMEOUT_SECS} second default")),
                "{error}"
            );
        }
    }

    #[tokio::test]
    async fn cancellation_before_prepared_spawn_has_no_side_effect() {
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("cancelled");
        let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
            .await
            .unwrap();
        let prepared = group
            .prepare(ShellInput {
                command: format!("printf ran > '{}'", marker.display()),
                timeout_sec: None,
                workdir: None,
            })
            .await
            .unwrap();
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        assert!(
            group
                .execute_prepared(prepared, cancellation, None)
                .await
                .unwrap()
                .is_none()
        );
        assert!(!marker.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_refused_workdir_carries_the_code_of_its_cause() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("file.txt"), "").unwrap();
        symlink(outside.path(), root.path().join("escape")).unwrap();
        let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
            .await
            .unwrap();
        for (workdir, code) in [
            ("..", PATH_OUTSIDE_ROOT_CODE),
            ("escape", PATH_OUTSIDE_ROOT_CODE),
            ("missing", NOT_FOUND_CODE),
            ("file.txt", SHELL_PREPARATION_FAILED_CODE),
        ] {
            let error = group
                .prepare(ShellInput {
                    command: "printf refused".into(),
                    timeout_sec: None,
                    workdir: Some(workdir.into()),
                })
                .await
                .unwrap_err();
            assert_eq!(error.code(), code, "{workdir}: {error}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn prepared_workdir_rejects_symlink_retarget_before_spawn() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        let link = root.path().join("work");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        symlink(&first, &link).unwrap();
        let marker = root.path().join("must-not-run");
        let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
            .await
            .unwrap();
        let prepared = group
            .prepare(ShellInput {
                command: format!("printf ran > '{}'", marker.display()),
                timeout_sec: None,
                workdir: Some("work".into()),
            })
            .await
            .unwrap();
        std::fs::remove_file(&link).unwrap();
        symlink(&second, &link).unwrap();

        let error = group
            .execute_prepared(prepared, CancellationToken::new(), None)
            .await
            .unwrap_err();

        assert_eq!(error, workdir::STALE_WORKDIR_ERROR);
        assert!(!marker.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn prepared_workdir_rejects_same_path_directory_replacement() {
        let root = tempfile::tempdir().unwrap();
        let selected = root.path().join("selected");
        let original = root.path().join("original");
        std::fs::create_dir(&selected).unwrap();
        let marker = root.path().join("must-not-run");
        let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
            .await
            .unwrap();
        let prepared = group
            .prepare(ShellInput {
                command: format!("printf ran > '{}'", marker.display()),
                timeout_sec: None,
                workdir: Some("selected".into()),
            })
            .await
            .unwrap();
        std::fs::rename(&selected, &original).unwrap();
        std::fs::create_dir(&selected).unwrap();

        let error = group
            .execute_prepared(prepared, CancellationToken::new(), None)
            .await
            .unwrap_err();

        assert_eq!(error, workdir::STALE_WORKDIR_ERROR);
        assert!(!marker.exists());
    }
    #[tokio::test]
    async fn unconfined_native_prepare_accepts_absolute_and_outside_workdirs() {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("base");
        let outside = temporary.path().join("outside");
        std::fs::create_dir(&base).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let group = ShellToolGroup::new_unconfined(&base).await.unwrap();

        let absolute = group
            .prepare(ShellInput {
                command: "pwd".into(),
                timeout_sec: None,
                workdir: Some(outside.to_string_lossy().into_owned()),
            })
            .await
            .unwrap();
        assert_eq!(absolute.workdir(), outside.canonicalize().unwrap());
        assert_eq!(
            absolute.relative_workdir(),
            outside.canonicalize().unwrap().to_string_lossy()
        );

        let relative = group
            .prepare(ShellInput {
                command: "pwd".into(),
                timeout_sec: None,
                workdir: Some("../outside".into()),
            })
            .await
            .unwrap();
        assert_eq!(relative.workdir(), outside.canonicalize().unwrap());
    }
    #[tokio::test]
    async fn trusted_native_execution_uses_host_authorization_instead_of_workcell_policy() {
        let root = tempfile::tempdir().unwrap();
        let group = ShellToolGroup::new(root.path()).await.unwrap();
        let prepared = group
            .prepare(ShellInput {
                command: "printf native".into(),
                timeout_sec: None,
                workdir: None,
            })
            .await
            .unwrap();

        let execution = group
            .execute_prepared(prepared, CancellationToken::new(), None)
            .await
            .unwrap()
            .expect("not cancelled");

        assert_eq!(execution.output.stdout, "native");
        assert_eq!(execution.model_text, "stdout tail:\nnative\nstderr tail:\n");
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn output_limit_terminates_command_and_reports_cause() {
        let root = tempfile::tempdir().unwrap();
        let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
            .await
            .unwrap();
        let command = format!("yes x | head -c {}", COMBINED_OUTPUT_BYTES + 1_048_576);
        let output = run_with_deadline(&group, &command, DEFAULT_TIMEOUT_MS).await;

        assert!(output.output_limit_exceeded);
        assert!(!output.timed_out);
        assert!(output.final_sequence > 0);
    }
    #[tokio::test]
    async fn a_command_past_its_deadline_times_out() {
        let root = tempfile::tempdir().unwrap();
        let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
            .await
            .unwrap();
        assert!(run_with_deadline(&group, "sleep 2", 10).await.timed_out);
    }

    /// Binds a millisecond deadline, the one unit fine enough to time a command out without
    /// slowing the suite by a second per case.
    async fn run_with_deadline(
        group: &ShellToolGroup,
        command: &str,
        timeout_ms: u64,
    ) -> ShellOutput {
        let prepared = group
            .bind(command.to_owned(), timeout_ms, None)
            .await
            .unwrap();
        group
            .execute_prepared(prepared, CancellationToken::new(), None)
            .await
            .unwrap()
            .unwrap()
            .output
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_descendant() {
        let root = tempfile::tempdir().unwrap();
        let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
            .await
            .unwrap();
        let sentinel = root.path().join("descendant-survived");
        let command = format!(
            "(trap '' TERM; sleep 10; printf survived > '{}') & wait",
            sentinel.display()
        );
        assert!(run_with_deadline(&group, &command, 20).await.timed_out);
        assert!(!sentinel.exists());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!sentinel.exists());
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn closed_pipes_do_not_bypass_timeout() {
        let root = tempfile::tempdir().unwrap();
        let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
            .await
            .unwrap();
        let sentinel = root.path().join("late-sentinel");
        let command = format!(
            "exec 1>&- 2>&-; sleep 1; printf late > '{}'",
            sentinel.display()
        );
        assert!(run_with_deadline(&group, &command, 20).await.timed_out);
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert!(!sentinel.exists());
    }

    /// Each command reports on a FIFO, then holds until the test creates the release marker, so
    /// all of them must be running at once before any can finish.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn host_admission_runs_past_the_process_gate() {
        const COMMANDS: usize = SHELL_CONCURRENCY + 1;
        const COMMAND_TIMEOUT_MS: u64 = 30_000;
        const ALL_STARTED_WITHIN: Duration = Duration::from_secs(20);
        let root = tempfile::tempdir().unwrap();
        let started = root.path().join("started.fifo");
        let release = root.path().join("release");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&started)
                .status()
                .unwrap()
                .success()
        );
        let group = ShellToolGroup::with_policy(root.path(), ShellPermissionPolicy::yolo())
            .await
            .unwrap()
            .with_host_admission();
        let command = format!(
            "echo x > '{}'; while [ ! -e '{}' ]; do sleep 0.01; done",
            started.display(),
            release.display()
        );
        let runs: Vec<_> = (0..COMMANDS)
            .map(|_| {
                let group = group.clone();
                let command = command.clone();
                tokio::spawn(async move {
                    run_with_deadline(&group, &command, COMMAND_TIMEOUT_MS).await
                })
            })
            .collect();
        let mut reader = tokio::task::spawn_blocking(move || {
            let mut reported = 0;
            while reported < COMMANDS {
                reported += std::fs::read_to_string(&started).unwrap().lines().count();
            }
        });
        let all_started = tokio::time::timeout(ALL_STARTED_WITHIN, &mut reader).await;
        std::fs::write(&release, "").unwrap();
        let all_started = match all_started {
            Ok(joined) => joined.map(|()| true),
            Err(_) => reader.await.map(|()| false),
        };
        assert!(
            all_started.unwrap(),
            "every command starts before any is released"
        );
        for run in runs {
            assert_eq!(run.await.unwrap().exit_code, Some(0));
        }
    }
}
