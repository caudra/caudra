//! Captures: files the agent records of a tab over time, such as a HAR file, a CPU profile, a
//! trace or a heap snapshot. Each browser keeps its own in a private directory it empties as it
//! starts, never linked into a project, for [`TTL`] at most and within a byte quota for all of
//! them together. A project sees only its own captures, and a takeover of a tab cancels the ones
//! still recording it.

mod session;
mod spool;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::time;
use tokio_util::sync::CancellationToken;

pub use session::CaptureSession;
pub use spool::Spool;

use crate::tabs::{now_millis, remove_directory};
use crate::{BrowserError, CdpError};

/// What every capture id starts with, which tells it apart from a download's guid.
pub const CAPTURE_PREFIX: &str = "cap_";
pub const NO_CAPTURE: &str = "no capture of this project has that id";
pub const NOT_READY: &str =
    "the capture has no file yet; browser.capture_status(capture) says how it stands";
pub const OVER_QUOTA: &str =
    "the capture outgrew the space the browser keeps for captures, so it was deleted";
pub const ENDED: &str = "the capture ended before it was written";
pub const CANCELLED_BY_AGENT: &str = "browser.capture_cancel cancelled it";
pub const TAKEN_OVER: &str = "the user took the tab over";
pub const TAB_CLOSED: &str = "the tab closed";
/// How long a browser keeps a capture from its start.
pub const TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// The most bytes a browser keeps of all its captures together.
pub const DEFAULT_QUOTA: u64 = 2 * 1024 * 1024 * 1024;
pub const WAITING: &str = "waiting";
pub const STOP_IT_FIRST: &str = "stop it with browser.capture_stop(capture) first";
pub const ONE_TRACE: &str = "a browser records one trace at a time";
pub const NOT_RECORDED: &str = "capture_stop stops a capture that records until stopped, such as a cpu one, and this one was written whole";
const MIB: u64 = 1024 * 1024;
const SUFFIX_BYTES: usize = 6;
const PART_EXTENSION: &str = "part";
const STATUS_FIELD: &str = "status";
#[cfg(unix)]
const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CaptureError {
    #[error("{NO_CAPTURE}: {0}")]
    Missing(String),
    #[error("{NOT_READY}: {0}")]
    NotReady(String),
    #[error("{OVER_QUOTA} ({} MiB)", .quota / MIB)]
    OverQuota { quota: u64 },
    /// It was cancelled or failed while its recorder still wrote it.
    #[error("{ENDED}: {0}")]
    Ended(String),
    #[error("the tab already records capture {0} of this kind; {STOP_IT_FIRST}")]
    Busy(String),
    #[error("the browser already records trace {0} of this project; {ONE_TRACE}; {STOP_IT_FIRST}")]
    Tracing(String),
    #[error("the browser already records a trace for another project; {ONE_TRACE}")]
    TracingElsewhere,
    #[error("{NOT_RECORDED}: {0}")]
    NotRecorded(String),
    #[error("could not write the capture: {0}")]
    Io(String),
    #[error(transparent)]
    Cdp(#[from] CdpError),
}

impl From<CaptureError> for BrowserError {
    fn from(error: CaptureError) -> Self {
        match error {
            CaptureError::Cdp(error) => Self::Cdp(error),
            error => Self::Refused(error.to_string()),
        }
    }
}

impl From<io::Error> for CaptureError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// What a capture records, which names the extension of its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureKind {
    Har,
    /// A response body too large to answer inline.
    Body,
    Cpu,
    Trace,
    HeapSampling,
    HeapSnapshot,
    Coverage,
}

impl CaptureKind {
    /// The extension of the file, as Chrome's DevTools names what it saves.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Har => "har",
            Self::Body => "body",
            Self::Cpu => "cpuprofile",
            Self::Trace => "json",
            Self::Coverage => "coverage.json",
            Self::HeapSampling => "heapprofile",
            Self::HeapSnapshot => "heapsnapshot",
        }
    }

    /// Whether the capture records until it is stopped, rather than being written whole. A tab
    /// records one such capture of each kind at a time, and a browser one trace, since Chromium
    /// traces the whole browser at once.
    pub fn recorded(self) -> bool {
        matches!(
            self,
            Self::Cpu | Self::Trace | Self::HeapSampling | Self::Coverage
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CaptureState {
    Recording,
    /// Recording stopped, and the file is still being written.
    Finishing,
    Ready,
    Failed {
        reason: String,
    },
    Cancelled {
        reason: String,
    },
}

impl CaptureState {
    /// Whether the capture still records or writes its file.
    pub fn active(&self) -> bool {
        matches!(self, Self::Recording | Self::Finishing)
    }
}

/// A capture as the agent hears of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureInfo {
    pub capture: String,
    pub kind: CaptureKind,
    pub tab: String,
    /// The session whose agent started it.
    pub session: Option<String>,
    #[serde(flatten)]
    pub state: CaptureState,
    /// The bytes written so far, which count against the quota; none once it is gone.
    pub bytes: u64,
    /// When it started, in milliseconds since the Unix epoch.
    pub created: u64,
    /// What it found, once it is ready; `status` leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<Value>,
}

/// The file of a ready capture, which the agent copies on the same machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedFile {
    pub capture: String,
    pub kind: CaptureKind,
    pub path: PathBuf,
}

/// Whose a capture is: a tab of a project, as the user's takeovers of it stood when the agent of
/// a session started it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    pub project: String,
    pub tab: String,
    pub takeovers: u64,
    pub session: Option<String>,
    /// The incognito browser context of the tab, whose captures go with it.
    pub incognito: Option<String>,
}

struct Capture {
    subject: Subject,
    kind: CaptureKind,
    state: CaptureState,
    created: u64,
    bytes: u64,
    summary: Option<Value>,
    /// Fired once anything but its recorder ends it, which stops the recording.
    ended: CancellationToken,
    /// Fired once the agent stops it, which has its recorder write the file.
    stopped: CancellationToken,
}

impl Capture {
    fn info(&self, id: &str, summary: bool) -> CaptureInfo {
        CaptureInfo {
            capture: id.to_owned(),
            kind: self.kind,
            tab: self.subject.tab.clone(),
            session: self.subject.session.clone(),
            state: self.state.clone(),
            bytes: self.bytes,
            created: self.created,
            summary: self.summary.clone().filter(|_| summary),
        }
    }
}

#[derive(Default)]
struct Kept {
    captures: HashMap<String, Capture>,
    /// The bytes of every capture together.
    used: u64,
}

impl Kept {
    /// Capture `id` of project `project`: another project's is as missing as one that never was.
    fn of(&mut self, id: &str, project: &str) -> Result<&mut Capture, CaptureError> {
        self.captures
            .get_mut(id)
            .filter(|capture| capture.subject.project == project)
            .ok_or_else(|| CaptureError::Missing(id.to_owned()))
    }

    /// Ends capture `id` in `state`, which frees its bytes and stops its recording.
    fn end(&mut self, id: &str, state: CaptureState) {
        if let Some(capture) = self.captures.get_mut(id) {
            self.used -= capture.bytes;
            capture.bytes = 0;
            capture.state = state;
            capture.summary = None;
            capture.ended.cancel();
        }
    }
}

/// One browser's captures.
pub struct Captures {
    directory: PathBuf,
    quota: AtomicU64,
    kept: Mutex<Kept>,
    /// Bumped whenever a capture changes state, which wakes the calls waiting for one to finish.
    changed: watch::Sender<u64>,
}

impl Captures {
    pub(crate) fn new(directory: PathBuf, quota: u64) -> Self {
        Self {
            directory,
            quota: AtomicU64::new(quota),
            kept: Mutex::default(),
            changed: watch::Sender::new(0),
        }
    }

    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn set_quota(&self, bytes: u64) {
        self.quota.store(bytes, Ordering::Relaxed);
    }

    /// Deletes what an earlier run of the browser captured, and makes the directory again, which
    /// only its owner may enter.
    pub(crate) fn reset(&self) -> io::Result<()> {
        remove_directory(&self.directory)?;
        let mut builder = DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(PRIVATE_DIRECTORY_MODE);
        builder.create(&self.directory)
    }

    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Where capture `id` is written while it records.
    fn part(&self, id: &str) -> PathBuf {
        self.directory.join(format!("{id}.{PART_EXTENSION}"))
    }

    /// Where capture `id` is once it is ready.
    fn ready(&self, id: &str, kind: CaptureKind) -> PathBuf {
        self.directory.join(format!("{id}.{}", kind.extension()))
    }

    fn changed(&self) {
        self.changed.send_modify(|generation| *generation += 1);
    }

    /// Starts a capture of kind `kind` for `subject`, recording into a file only its owner may
    /// read, through the spool it answers with. A tab that still records a capture of a
    /// [`CaptureKind::recorded`] kind starts no second one, and a browser that still records or
    /// writes a trace no second trace: the active trace is the browser's tracing lease, which
    /// every way its capture ends gives back.
    pub fn start(
        self: &Arc<Self>,
        subject: Subject,
        kind: CaptureKind,
    ) -> Result<Spool, CaptureError> {
        self.sweep(now());
        let id = new_id()?;
        let mut kept = self.kept();
        if kind == CaptureKind::Trace
            && let Some((tracing, capture)) = kept
                .captures
                .iter()
                .find(|(_, capture)| capture.kind == CaptureKind::Trace && capture.state.active())
        {
            return Err(match capture.subject.project == subject.project {
                true => CaptureError::Tracing(tracing.clone()),
                false => CaptureError::TracingElsewhere,
            });
        }
        if kind.recorded()
            && let Some((busy, _)) = kept.captures.iter().find(|(_, capture)| {
                capture.kind == kind && capture.state.active() && capture.subject.tab == subject.tab
            })
        {
            return Err(CaptureError::Busy(busy.clone()));
        }
        let file = private_file(&self.part(&id))?;
        let (ended, stopped) = (CancellationToken::new(), CancellationToken::new());
        kept.captures.insert(
            id.clone(),
            Capture {
                subject,
                kind,
                state: CaptureState::Recording,
                created: now(),
                bytes: 0,
                summary: None,
                ended: ended.clone(),
                stopped: stopped.clone(),
            },
        );
        drop(kept);
        self.changed();
        Ok(Spool::new(Arc::clone(self), id, file, ended, stopped))
    }

    /// Stops capture `id` of project `project` while it records, which moves it on to finishing
    /// and has its recorder write the file. One that stopped already stays as it is.
    pub fn stop(&self, id: &str, project: &str) -> Result<(), CaptureError> {
        self.sweep(now());
        let mut kept = self.kept();
        let capture = kept.of(id, project)?;
        if !capture.kind.recorded() {
            return Err(CaptureError::NotRecorded(id.to_owned()));
        }
        if capture.state != CaptureState::Recording {
            return Ok(());
        }
        capture.state = CaptureState::Finishing;
        capture.stopped.cancel();
        drop(kept);
        self.changed();
        Ok(())
    }

    /// The tab capture `id` of project `project` records.
    pub fn tab_of(&self, id: &str, project: &str) -> Result<String, CaptureError> {
        Ok(self.kept().of(id, project)?.subject.tab.clone())
    }

    /// Project `project`'s captures, oldest first, without their summaries.
    pub fn listed(&self, project: &str) -> Vec<CaptureInfo> {
        self.of_project(project, false)
    }

    /// Project `project`'s captures, oldest first, with the summaries of the ready ones, as the
    /// user's list shows them.
    pub fn reported(&self, project: &str) -> Vec<CaptureInfo> {
        self.of_project(project, true)
    }

    fn of_project(&self, project: &str, summaries: bool) -> Vec<CaptureInfo> {
        self.sweep(now());
        let mut listed: Vec<CaptureInfo> = self
            .kept()
            .captures
            .iter()
            .filter(|(_, capture)| capture.subject.project == project)
            .map(|(id, capture)| capture.info(id, summaries))
            .collect();
        listed.sort_by(|a, b| (a.created, &a.capture).cmp(&(b.created, &b.capture)));
        listed
    }

    /// Whether capture `id` is project `project`'s.
    pub fn holds(&self, id: &str, project: &str) -> bool {
        self.sweep(now());
        self.kept().of(id, project).is_ok()
    }

    /// Capture `id` of project `project`, with its summary once it is ready.
    pub fn status(&self, id: &str, project: &str) -> Result<CaptureInfo, CaptureError> {
        self.sweep(now());
        Ok(self.kept().of(id, project)?.info(id, true))
    }

    /// [`Self::status`] of capture `id` once it stopped finishing, which the call waits `within`
    /// at most for: else answered with `status: "waiting"` beside it.
    pub async fn settled(
        &self,
        id: &str,
        project: &str,
        within: Duration,
    ) -> Result<Value, CaptureError> {
        let mut changes = self.changed.subscribe();
        let deadline = time::Instant::now() + within;
        loop {
            let info = self.status(id, project)?;
            if info.state != CaptureState::Finishing {
                return Ok(json!(info));
            }
            if time::timeout_at(deadline, changes.changed()).await.is_err() {
                let mut waiting = json!(info);
                waiting[STATUS_FIELD] = json!(WAITING);
                return Ok(waiting);
            }
        }
    }

    /// Cancels capture `id` of project `project` and deletes what it wrote, a ready one's file
    /// too. One that ended already stays as it ended.
    pub fn cancel(&self, id: &str, project: &str) -> Result<CaptureInfo, CaptureError> {
        self.sweep(now());
        let mut kept = self.kept();
        let capture = kept.of(id, project)?;
        let kind = capture.kind;
        let has_file = capture.state.active() || capture.state == CaptureState::Ready;
        if has_file {
            let reason = CANCELLED_BY_AGENT.to_owned();
            kept.end(id, CaptureState::Cancelled { reason });
        }
        let info = kept.of(id, project)?.info(id, false);
        drop(kept);
        if has_file {
            self.delete(id, kind);
            self.changed();
        }
        Ok(info)
    }

    /// The file of ready capture `id` of project `project`.
    pub fn file(&self, id: &str, project: &str) -> Result<CapturedFile, CaptureError> {
        self.sweep(now());
        let mut kept = self.kept();
        let capture = kept.of(id, project)?;
        match capture.state {
            CaptureState::Ready => Ok(CapturedFile {
                capture: id.to_owned(),
                kind: capture.kind,
                path: self.ready(id, capture.kind),
            }),
            _ => Err(CaptureError::NotReady(id.to_owned())),
        }
    }

    /// Cancels the captures still recording tab `tab` that started before the user's
    /// `takeovers`-th takeover of it.
    pub(crate) fn overtaken(&self, tab: &str, takeovers: u64) {
        self.cancel_where(TAKEN_OVER, |subject| {
            subject.tab == tab && subject.takeovers < takeovers
        });
    }

    /// Cancels the captures still recording tab `tab`, which closed.
    pub(crate) fn closed(&self, tab: &str) {
        self.cancel_where(TAB_CLOSED, |subject| subject.tab == tab);
    }

    fn cancel_where(&self, reason: &str, ends: impl Fn(&Subject) -> bool) {
        let ended: Vec<(String, CaptureKind)> = {
            let mut kept = self.kept();
            let ended: Vec<_> = kept
                .captures
                .iter()
                .filter(|(_, capture)| capture.state.active() && ends(&capture.subject))
                .map(|(id, capture)| (id.clone(), capture.kind))
                .collect();
            for (id, _) in &ended {
                let reason = reason.to_owned();
                kept.end(id, CaptureState::Cancelled { reason });
            }
            ended
        };
        if ended.is_empty() {
            return;
        }
        for (id, kind) in &ended {
            tracing::info!(capture = id, reason, "a capture was cancelled");
            self.delete(id, *kind);
        }
        self.changed();
    }

    /// Forgets the captures that started [`TTL`] or longer before `now`, in milliseconds since
    /// the Unix epoch, and deletes their files.
    fn sweep(&self, now: u64) {
        let ttl = TTL.as_millis() as u64;
        self.forget_where(|capture| capture.created.saturating_add(ttl) <= now);
    }

    /// Forgets the captures of tabs of incognito browser context `context`, which went, and
    /// deletes their files, as it deletes its downloads.
    pub(crate) fn context_gone(&self, context: &str) {
        self.forget_where(|capture| capture.subject.incognito.as_deref() == Some(context));
    }

    fn forget_where(&self, forgets: impl Fn(&Capture) -> bool) {
        let expired: Vec<(String, Capture)> = {
            let mut kept = self.kept();
            let expired: Vec<_> = kept
                .captures
                .extract_if(|_, capture| forgets(capture))
                .collect();
            for (_, capture) in &expired {
                kept.used -= capture.bytes;
                capture.ended.cancel();
            }
            expired
        };
        if expired.is_empty() {
            return;
        }
        for (id, capture) in &expired {
            self.delete(id, capture.kind);
        }
        self.changed();
    }

    /// Deletes what capture `id` wrote, whether it was ready or not.
    fn delete(&self, id: &str, kind: CaptureKind) {
        for path in [self.part(id), self.ready(id, kind)] {
            if let Err(error) = remove_file(&path) {
                tracing::warn!(%error, capture = id, "could not delete a capture's file");
            }
        }
    }

    /// Counts `bytes` more of capture `id` against the quota. A capture that would outgrow it
    /// fails, freeing what it held.
    fn reserve(&self, id: &str, bytes: u64) -> Result<(), CaptureError> {
        let mut kept = self.kept();
        let used = kept.used;
        let capture = kept
            .captures
            .get_mut(id)
            .filter(|capture| capture.state.active())
            .ok_or_else(|| CaptureError::Ended(id.to_owned()))?;
        let quota = self.quota.load(Ordering::Relaxed);
        if used + bytes > quota {
            let over = CaptureError::OverQuota { quota };
            let reason = over.to_string();
            kept.end(id, CaptureState::Failed { reason });
            drop(kept);
            self.changed();
            return Err(over);
        }
        capture.bytes += bytes;
        kept.used += bytes;
        Ok(())
    }

    /// Moves recording capture `id` on to finishing.
    fn finish(&self, id: &str) -> Result<(), CaptureError> {
        let mut kept = self.kept();
        let capture = kept
            .captures
            .get_mut(id)
            .filter(|capture| capture.state.active())
            .ok_or_else(|| CaptureError::Ended(id.to_owned()))?;
        capture.state = CaptureState::Finishing;
        drop(kept);
        self.changed();
        Ok(())
    }

    /// Makes capture `id`, whose recorder closed its file, ready with `summary`: its file takes
    /// its final name in one step, so nothing ever reads it half written.
    fn publish(&self, id: &str, summary: Option<Value>) -> Result<(), CaptureError> {
        let mut kept = self.kept();
        let capture = kept
            .captures
            .get_mut(id)
            .filter(|capture| capture.state.active())
            .ok_or_else(|| CaptureError::Ended(id.to_owned()))?;
        fs::rename(self.part(id), self.ready(id, capture.kind))?;
        capture.state = CaptureState::Ready;
        capture.summary = summary;
        drop(kept);
        self.changed();
        Ok(())
    }

    /// Fails capture `id` for `reason` while it is still recording or finishing.
    fn fail(&self, id: &str, reason: &str) {
        let mut kept = self.kept();
        if kept
            .captures
            .get(id)
            .is_some_and(|capture| capture.state.active())
        {
            let reason = reason.to_owned();
            kept.end(id, CaptureState::Failed { reason });
            drop(kept);
            self.changed();
        }
    }
}

/// `cap_` and [`SUFFIX_BYTES`] random bytes as hex.
fn new_id() -> Result<String, CaptureError> {
    let mut bytes = [0; SUFFIX_BYTES];
    getrandom::fill(&mut bytes).map_err(|error| CaptureError::Io(error.to_string()))?;
    let mut id = CAPTURE_PREFIX.to_owned();
    for byte in bytes {
        let _ = write!(id, "{byte:02x}");
    }
    Ok(id)
}

fn now() -> u64 {
    u64::try_from(now_millis()).unwrap_or(u64::MAX)
}

/// A new file at `path` only its owner may read or write.
fn private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(PRIVATE_FILE_MODE);
    options.open(path)
}

/// Deletes the file at `path`. Nothing there is nothing to do.
fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const PROJECT: &str = "p1";
    const OTHER_PROJECT: &str = "p2";
    const TAB: &str = "tab_lab";
    const OTHER_TAB: &str = "tab_docs";
    const SESSION: &str = "s1";
    const CHUNK: &[u8] = b"{\"nodes\":[]}";
    const QUOTA: u64 = 16;
    const HALF: [u8; 8] = [0; 8];
    const QUARTER: [u8; 4] = [0; 4];

    fn captures(directory: &TempDir, quota: u64) -> Arc<Captures> {
        let captures = Arc::new(Captures::new(directory.path().join("captures"), quota));
        captures.reset().unwrap();
        captures
    }

    fn subject(project: &str, tab: &str, takeovers: u64) -> Subject {
        Subject {
            project: project.to_owned(),
            tab: tab.to_owned(),
            takeovers,
            session: Some(SESSION.to_owned()),
            incognito: None,
        }
    }

    fn state(captures: &Captures, id: &str) -> CaptureState {
        captures.status(id, PROJECT).unwrap().state
    }

    fn cancelled(reason: &str) -> CaptureState {
        CaptureState::Cancelled {
            reason: reason.to_owned(),
        }
    }

    #[test]
    fn a_capture_takes_its_final_name_only_once_published() {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let mut spool = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::Cpu)
            .unwrap();
        let id = spool.id().to_owned();
        let ready = captures.ready(&id, CaptureKind::Cpu);
        spool.write(CHUNK).unwrap();

        let unpublished = (ready.exists(), captures.file(&id, PROJECT));
        spool.publish(Some(json!({ "samples": 1 }))).unwrap();

        assert_eq!(
            unpublished,
            (false, Err(CaptureError::NotReady(id.clone())))
        );
        assert_eq!(captures.file(&id, PROJECT).unwrap().path, ready);
        assert_eq!(fs::read(&ready).unwrap(), CHUNK);
        assert!(!captures.part(&id).exists());
        let info = captures.status(&id, PROJECT).unwrap();
        assert_eq!(
            (info.state, info.bytes, info.summary),
            (
                CaptureState::Ready,
                CHUNK.len() as u64,
                Some(json!({ "samples": 1 }))
            )
        );
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_may_read_the_captures() {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let spool = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::Trace)
            .unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;

        assert_eq!(mode(&captures.directory), PRIVATE_DIRECTORY_MODE);
        assert_eq!(mode(&captures.part(spool.id())), PRIVATE_FILE_MODE);
    }

    #[test]
    fn a_capture_past_the_quota_is_deleted_and_frees_what_it_held() {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, QUOTA);
        let mut first = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::HeapSnapshot)
            .unwrap();
        let mut second = captures
            .start(subject(PROJECT, OTHER_TAB, 0), CaptureKind::HeapSnapshot)
            .unwrap();
        first.write(&HALF).unwrap();
        second.write(&QUARTER).unwrap();

        let over = second.write(&HALF);

        assert_eq!(over, Err(CaptureError::OverQuota { quota: QUOTA }));
        assert!(!captures.part(second.id()).exists());
        let info = captures.status(second.id(), PROJECT).unwrap();
        assert_eq!(
            (info.state, info.bytes),
            (
                CaptureState::Failed {
                    reason: CaptureError::OverQuota { quota: QUOTA }.to_string()
                },
                0
            )
        );
        assert_eq!(first.write(&HALF), Ok(()));
    }

    #[test]
    fn a_capture_expires_a_day_after_it_started() {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let mut spool = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::Har)
            .unwrap();
        let id = spool.id().to_owned();
        spool.write(CHUNK).unwrap();
        spool.publish(None).unwrap();
        let created = captures.status(&id, PROJECT).unwrap().created;
        let ttl = TTL.as_millis() as u64;

        captures.sweep(created + ttl - 1);
        let kept = captures.holds(&id, PROJECT);
        captures.sweep(created + ttl);

        assert!(kept);
        assert_eq!(
            captures.status(&id, PROJECT),
            Err(CaptureError::Missing(id.clone()))
        );
        assert!(!captures.ready(&id, CaptureKind::Har).exists());
        assert_eq!(captures.kept().used, 0);
    }

    #[test]
    fn an_incognito_tabs_captures_go_with_its_context() {
        const CONTEXT: &str = "incognito-1";
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let ready = |incognito: Option<&str>| {
            let subject = Subject {
                incognito: incognito.map(str::to_owned),
                ..subject(PROJECT, TAB, 0)
            };
            let mut spool = captures.start(subject, CaptureKind::Har).unwrap();
            spool.write(CHUNK).unwrap();
            let id = spool.id().to_owned();
            spool.publish(None).unwrap();
            id
        };
        let (private, kept) = (ready(Some(CONTEXT)), ready(None));

        captures.context_gone(CONTEXT);

        assert_eq!(
            captures.status(&private, PROJECT),
            Err(CaptureError::Missing(private.clone()))
        );
        assert!(!captures.ready(&private, CaptureKind::Har).exists());
        assert!(captures.holds(&kept, PROJECT));
    }

    #[test_case(|captures, id| captures.status(id, OTHER_PROJECT).map(drop) ; "status")]
    #[test_case(|captures, id| captures.cancel(id, OTHER_PROJECT).map(drop) ; "cancel")]
    #[test_case(|captures, id| captures.file(id, OTHER_PROJECT).map(drop) ; "save")]
    fn another_project_finds_no_capture_of_this_one(
        ask: fn(&Captures, &str) -> Result<(), CaptureError>,
    ) {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let spool = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::Cpu)
            .unwrap();
        let id = spool.id().to_owned();
        spool.publish(None).unwrap();

        let asked = ask(&captures, &id);

        assert_eq!(asked, Err(CaptureError::Missing(id.clone())));
        assert!(captures.listed(OTHER_PROJECT).is_empty());
        assert!(captures.reported(OTHER_PROJECT).is_empty());
        assert_eq!(state(&captures, &id), CaptureState::Ready);
    }

    #[test]
    fn only_the_users_list_carries_the_summaries() {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let spool = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::Har)
            .unwrap();
        let summary = json!({ "entries": 3 });
        spool.publish(Some(summary.clone())).unwrap();

        let summaries = |listed: Vec<CaptureInfo>| -> Vec<Option<Value>> {
            listed.into_iter().map(|info| info.summary).collect()
        };

        assert_eq!(summaries(captures.listed(PROJECT)), [None]);
        assert_eq!(summaries(captures.reported(PROJECT)), [Some(summary)]);
    }

    #[test]
    fn a_takeover_cancels_the_tabs_recordings_from_before_it() {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let start = |tab, takeovers| {
            captures
                .start(subject(PROJECT, tab, takeovers), CaptureKind::Har)
                .unwrap()
        };
        let before = start(TAB, 0);
        let published = start(TAB, 0);
        let ready = published.id().to_owned();
        published.publish(None).unwrap();
        let since = start(TAB, 1);
        let elsewhere = start(OTHER_TAB, 0);

        captures.overtaken(TAB, 1);

        assert_eq!(state(&captures, before.id()), cancelled(TAKEN_OVER));
        assert!(before.ended().is_cancelled());
        assert!(!captures.part(before.id()).exists());
        assert_eq!(state(&captures, &ready), CaptureState::Ready);
        assert_eq!(state(&captures, since.id()), CaptureState::Recording);
        assert_eq!(state(&captures, elsewhere.id()), CaptureState::Recording);
    }

    #[test]
    fn a_closed_tab_cancels_its_recordings() {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let spool = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::Trace)
            .unwrap();

        captures.closed(TAB);

        assert_eq!(state(&captures, spool.id()), cancelled(TAB_CLOSED));
    }

    #[test]
    fn a_cancelled_recording_writes_no_more() {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let mut spool = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::Trace)
            .unwrap();
        let id = spool.id().to_owned();
        spool.write(CHUNK).unwrap();

        let info = captures.cancel(&id, PROJECT).unwrap();
        let written = spool.write(CHUNK);

        assert_eq!(info.state, cancelled(CANCELLED_BY_AGENT));
        assert_eq!(written, Err(CaptureError::Ended(id.clone())));
        assert!(!captures.part(&id).exists());
        assert_eq!(captures.kept().used, 0);
    }

    #[test]
    fn cancelling_a_ready_capture_deletes_its_file() {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let mut spool = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::HeapSnapshot)
            .unwrap();
        let id = spool.id().to_owned();
        spool.write(CHUNK).unwrap();
        spool.publish(None).unwrap();

        captures.cancel(&id, PROJECT).unwrap();

        assert_eq!(state(&captures, &id), cancelled(CANCELLED_BY_AGENT));
        assert!(!captures.ready(&id, CaptureKind::HeapSnapshot).exists());
    }

    #[test]
    fn a_spool_dropped_unpublished_fails_its_capture_and_deletes_its_file() {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let mut spool = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::Cpu)
            .unwrap();
        let id = spool.id().to_owned();
        spool.write(CHUNK).unwrap();

        drop(spool);

        assert_eq!(
            state(&captures, &id),
            CaptureState::Failed {
                reason: ENDED.to_owned()
            }
        );
        assert!(!captures.part(&id).exists());
        assert_eq!(captures.kept().used, 0);
    }

    #[test_case(CaptureKind::Cpu, TAB, true ; "a_second_recording_of_the_tab")]
    #[test_case(CaptureKind::Cpu, OTHER_TAB, false ; "another_tab")]
    #[test_case(CaptureKind::Trace, TAB, false ; "another_kind")]
    #[test_case(CaptureKind::Har, TAB, false ; "a_capture_written_whole")]
    fn a_tab_records_one_capture_of_each_kind_at_a_time(kind: CaptureKind, tab: &str, busy: bool) {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let first = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::Cpu)
            .unwrap();

        let second = captures.start(subject(PROJECT, tab, 0), kind);

        assert_eq!(
            second.as_ref().err(),
            busy.then(|| CaptureError::Busy(first.id().to_owned()))
                .as_ref()
        );
    }

    #[test_case(PROJECT, true ; "another_tab_of_the_project_learns_which")]
    #[test_case(OTHER_PROJECT, false ; "another_project_learns_none")]
    fn a_browser_records_one_trace_at_a_time(project: &str, named: bool) {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let first = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::Trace)
            .unwrap();
        captures.stop(first.id(), PROJECT).unwrap();

        let second = captures.start(subject(project, OTHER_TAB, 0), CaptureKind::Trace);

        let refused = match named {
            true => CaptureError::Tracing(first.id().to_owned()),
            false => CaptureError::TracingElsewhere,
        };
        assert_eq!(second.err(), Some(refused));
    }

    #[test_case(|captures, spool| { captures.cancel(spool.id(), PROJECT).unwrap(); Some(spool) } ; "a_cancel")]
    #[test_case(|captures, spool| { captures.overtaken(TAB, 1); Some(spool) } ; "a_takeover")]
    #[test_case(|captures, spool| { captures.closed(TAB); Some(spool) } ; "a_closed_tab")]
    #[test_case(|_, spool| { spool.publish(None).unwrap(); None } ; "a_written_file")]
    #[test_case(|_, spool| { spool.fail(ENDED); None } ; "a_failure")]
    #[test_case(|_, spool| { drop(spool); None } ; "a_recorder_that_went")]
    fn every_end_of_a_trace_frees_the_browser_for_another(
        end: fn(&Captures, Spool) -> Option<Spool>,
    ) {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let spool = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::Trace)
            .unwrap();
        captures.stop(spool.id(), PROJECT).unwrap();

        let _kept = end(&captures, spool);

        assert!(
            captures
                .start(subject(OTHER_PROJECT, OTHER_TAB, 0), CaptureKind::Trace)
                .is_ok()
        );
    }

    #[test]
    fn a_stopped_recording_finishes_and_frees_the_tab_for_another_once_ready() {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let spool = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::Cpu)
            .unwrap();
        let id = spool.id().to_owned();

        captures.stop(&id, PROJECT).unwrap();

        assert_eq!(state(&captures, &id), CaptureState::Finishing);
        assert!(spool.stopped().is_cancelled());
        assert!(!spool.ended().is_cancelled());
        spool.publish(None).unwrap();
        assert_eq!(captures.stop(&id, PROJECT), Ok(()));
        assert_eq!(state(&captures, &id), CaptureState::Ready);
        assert!(
            captures
                .start(subject(PROJECT, TAB, 0), CaptureKind::Cpu)
                .is_ok()
        );
    }

    #[test]
    fn a_capture_written_whole_is_never_stopped() {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let spool = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::Har)
            .unwrap();
        let id = spool.id().to_owned();

        assert_eq!(
            captures.stop(&id, PROJECT),
            Err(CaptureError::NotRecorded(id.clone()))
        );
        assert_eq!(
            captures.stop(&id, OTHER_PROJECT),
            Err(CaptureError::Missing(id.clone()))
        );
    }

    #[tokio::test]
    async fn a_finishing_capture_answers_waiting_until_it_is_ready() {
        let directory = TempDir::new().unwrap();
        let captures = captures(&directory, DEFAULT_QUOTA);
        let spool = captures
            .start(subject(PROJECT, TAB, 0), CaptureKind::Trace)
            .unwrap();
        let id = spool.id().to_owned();
        spool.finishing().unwrap();

        let finishing = captures.settled(&id, PROJECT, Duration::ZERO).await;
        spool.publish(None).unwrap();
        let ready = captures.settled(&id, PROJECT, Duration::ZERO).await;

        let finishing = finishing.unwrap();
        assert_eq!(
            (&finishing["state"], &finishing[STATUS_FIELD]),
            (&json!("finishing"), &json!(WAITING))
        );
        let ready = ready.unwrap();
        assert_eq!(
            (&ready["state"], &ready[STATUS_FIELD]),
            (&json!("ready"), &Value::Null)
        );
    }
}
