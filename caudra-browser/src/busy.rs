//! A tab whose page's main thread runs script and answers nothing else. Chromium queues nearly
//! every DevTools call behind that thread, but runs `Debugger.pause` through a V8 interrupt, so
//! a pause lands even inside `while (true) {}`. It shows where the script is, and while V8 holds
//! the page paused it answers every call queued meanwhile, of any session.

use std::future::Future;
use std::mem;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time;

use crate::network::StackFrame;
use crate::performance;
use crate::tabs::Browser;
use crate::wire::Owner;
use crate::{BrowserError, CdpError};

/// How long a call on a tab may go unanswered before the tab is checked for a stuck page.
pub const BUSY_AFTER: Duration = Duration::from_secs(5);
/// How long a page that is not stuck takes at most to answer [`PROBE`].
pub const PROBE_DEADLINE: Duration = Duration::from_secs(1);
/// How long a pause takes at most to land in a page that runs script.
pub const PAUSE_DEADLINE: Duration = Duration::from_secs(2);
const MAX_BUSY_FRAMES: usize = 8;
const PROBE: &str = "0";
const PAUSE_SCRIPT: &str = "Debugger.pause";
pub(crate) const RESUME_SCRIPT: &str = "Debugger.resume";
const PAUSED: &str = "Debugger.paused";
const RESUMED: &str = "Debugger.resumed";
const ANONYMOUS: &str = "(anonymous)";
pub const BUSY_IN_SCRIPT: &str =
    "the page's main thread is running script and answers nothing else";
pub const BUSY_OUTSIDE_SCRIPT: &str = "the page's main thread is busy outside script, such as in layout, garbage collection or a native call, and answers nothing; browser.wait_for waits it out";
pub const BUSY_REMEDY: &str = "browser.wait_for waits it out, capture_start with kind cpu records it, and browser.stop_script ends it";

/// One frame of the script a stuck page runs, in its original file where a source map covers it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BusyFrame {
    pub function: String,
    pub file: String,
    pub line: u32,
    pub column: u32,
    pub mapped: bool,
}

/// Why a tab's page answers nothing.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Busy {
    /// Running script, these frames innermost first.
    #[error("{BUSY_IN_SCRIPT}; it runs {}; {BUSY_REMEDY}", listed(.0))]
    InScript(Vec<BusyFrame>),
    #[error("{BUSY_OUTSIDE_SCRIPT}")]
    OutsideScript,
}

impl Busy {
    /// What `measure` answers of it beside its captures, and `wait_for` once its time ran out.
    pub(crate) fn described(&self) -> Value {
        let frames = match self {
            Self::InScript(frames) => frames.as_slice(),
            Self::OutsideScript => &[],
        };
        json!({ "error": self.to_string(), "frames": frames })
    }
}

fn listed(frames: &[BusyFrame]) -> String {
    frames
        .iter()
        .map(|frame| {
            format!(
                "{} ({}:{}:{})",
                frame.function, frame.file, frame.line, frame.column
            )
        })
        .collect::<Vec<_>>()
        .join(" < ")
}

/// The pauses of a tab's page: the one Caudra asked for and the holds that keep it, or one that
/// another client, such as the user's DevTools, made and only it resumes.
#[derive(Default)]
pub(crate) struct Pause {
    /// Whether a `Debugger.pause` Caudra sent has not landed yet.
    requested: bool,
    waiters: Vec<oneshot::Sender<Landed>>,
    /// The pause Caudra's holds keep, while any does.
    held: Option<Landed>,
    holders: usize,
    /// Counts the pauses Caudra held, so that a hold of one the page left lets go of nothing.
    pauses: u64,
    elsewhere: bool,
}

/// A pause Caudra asked for that landed: its call frames, and which of the tab's pauses it is.
#[derive(Clone)]
struct Landed {
    frames: Arc<Value>,
    pause: u64,
}

impl Pause {
    /// Takes in `method` of the tab's session, and answers whether to resume the page: a pause
    /// Caudra asked for that nobody waits for any more, as one that landed after its deadline.
    pub(crate) fn on_event(&mut self, method: &str, params: &Value) -> bool {
        match method {
            PAUSED if self.requested => {
                self.requested = false;
                self.pauses += 1;
                let landed = Landed {
                    frames: Arc::new(params["callFrames"].clone()),
                    pause: self.pauses,
                };
                let accepted = self
                    .waiters
                    .drain(..)
                    .filter_map(|waiter| waiter.send(landed.clone()).ok())
                    .count();
                if accepted == 0 {
                    return true;
                }
                self.holders = accepted;
                self.held = Some(landed);
                false
            }
            PAUSED => {
                self.elsewhere = true;
                false
            }
            RESUMED => {
                self.elsewhere = false;
                self.held = None;
                self.holders = 0;
                false
            }
            _ => false,
        }
    }

    /// Joins the pause Caudra's holds keep, if any does.
    fn join(&mut self) -> Option<Landed> {
        let landed = self.held.clone()?;
        self.holders += 1;
        Some(landed)
    }

    /// Waits on `waiter` for a pause, and answers whether to send `Debugger.pause`: none went yet.
    fn ask(&mut self, waiter: oneshot::Sender<Landed>) -> bool {
        self.waiters.retain(|waiter| !waiter.is_closed());
        self.waiters.push(waiter);
        !mem::replace(&mut self.requested, true)
    }

    /// Lets go of one hold of pause `pause`, and answers whether that was the last one keeping
    /// the page paused.
    fn release(&mut self, pause: u64) -> bool {
        if self.held.as_ref().is_none_or(|held| held.pause != pause) {
            return false;
        }
        self.holders -= 1;
        let last = self.holders == 0;
        if last {
            self.held = None;
        }
        last
    }
}

/// A pause of a tab's page Caudra keeps until dropped. Every call queued for the page's main
/// thread is answered meanwhile, except those that wait for the page's own work, such as a
/// promise or a timer.
pub(crate) struct Held<'a> {
    browser: &'a Browser,
    tab: String,
    landed: Landed,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.browser.release_pause(&self.tab, self.landed.pause);
    }
}

enum Asked {
    Joined(Landed),
    Elsewhere,
    /// Waiting on the tab's session, which `Debugger.pause` goes to when it is true.
    Waiting(String, bool),
}

/// The wait for a pause, which lets go of the hold the pause gave it when it landed just as the
/// wait ended or the waiter went: else the page would stay paused.
struct PauseWait<'a> {
    browser: &'a Browser,
    tab: &'a str,
    paused: Option<oneshot::Receiver<Landed>>,
}

impl Drop for PauseWait<'_> {
    fn drop(&mut self) {
        if let Some(mut paused) = self.paused.take() {
            paused.close();
            if let Ok(landed) = paused.try_recv() {
                self.browser.release_pause(self.tab, landed.pause);
            }
        }
    }
}

impl Browser {
    /// Pauses tab `tab`'s page and keeps it paused until the answer is dropped. `None` when no
    /// pause landed within [`PAUSE_DEADLINE`]: the page runs no script, or is paused by another
    /// client or by a dialog.
    pub(crate) async fn hold_paused(&self, tab: &str) -> Option<Held<'_>> {
        if self.dialog_open(tab) {
            return None;
        }
        let (waiter, paused) = oneshot::channel();
        let asked = self.with_tab(tab, |entry| {
            if let Some(landed) = entry.pause.join() {
                return Asked::Joined(landed);
            }
            if entry.pause.elsewhere {
                return Asked::Elsewhere;
            }
            let send = entry.pause.ask(waiter);
            Asked::Waiting(entry.session.clone(), send)
        })?;
        let landed = match asked {
            Asked::Joined(landed) => landed,
            Asked::Elsewhere => return None,
            Asked::Waiting(session, send) => {
                let mut wait = PauseWait {
                    browser: self,
                    tab,
                    paused: Some(paused),
                };
                if send {
                    self.cdp.notify(PAUSE_SCRIPT, json!({}), Some(&session));
                }
                let landed = time::timeout(PAUSE_DEADLINE, wait.paused.as_mut()?).await;
                let landed = landed.ok()?.ok()?;
                wait.paused = None;
                landed
            }
        };
        Some(Held {
            browser: self,
            tab: tab.to_owned(),
            landed,
        })
    }

    /// Lets go of one of Caudra's holds of pause `pause` of tab `tab`'s page, and resumes it
    /// after the last one.
    fn release_pause(&self, tab: &str, pause: u64) {
        let session = self
            .with_tab(tab, |entry| {
                entry.pause.release(pause).then(|| entry.session.clone())
            })
            .flatten();
        if let Some(session) = session {
            self.cdp.notify(RESUME_SCRIPT, json!({}), Some(&session));
        }
    }

    /// Runs `work` on tab `tab`, holding the page paused for the rest of it when it is still
    /// unanswered after [`BUSY_AFTER`] while the page runs script, so that calls queued behind a
    /// stuck page are answered.
    pub(crate) async fn while_held<T>(&self, tab: &str, work: impl Future<Output = T>) -> T {
        tokio::pin!(work);
        let joined = self.join_hold(tab);
        if joined.is_none() {
            tokio::select! {
                done = &mut work => return done,
                () = time::sleep(BUSY_AFTER) => {}
            }
        }
        let held = match joined {
            Some(held) => Some(held),
            None if self.answers(tab).await => None,
            None => self.hold_paused(tab).await,
        };
        let done = work.await;
        drop(held);
        done
    }

    /// Why tab `tab`'s page answers nothing, once it answered nothing for [`BUSY_AFTER`], with
    /// the hold that keeps it paused when it runs script; never while it answers.
    pub(crate) async fn stuck(&self, tab: &str) -> (Busy, Option<Held<'_>>) {
        loop {
            time::sleep(BUSY_AFTER).await;
            if let Some(stuck) = self.diagnose(tab).await {
                return stuck;
            }
        }
    }

    /// Why tab `tab`'s page answers nothing, with the hold that keeps it paused when it runs
    /// script, or `None` while it answers, the user holds the tab, a dialog holds it, or another
    /// client paused it.
    pub(crate) async fn diagnose(&self, tab: &str) -> Option<(Busy, Option<Held<'_>>)> {
        if self.owner(tab) == Some(Owner::User) || self.answers(tab).await {
            return None;
        }
        match self.hold_paused(tab).await {
            Some(held) => {
                let frames = self.busy_frames(tab, &held).await;
                Some((Busy::InScript(frames), Some(held)))
            }
            None if self.dialog_open(tab) || self.paused_elsewhere(tab) => None,
            None => Some((Busy::OutsideScript, None)),
        }
    }

    /// Whether tab `tab`'s page answers a call within [`PROBE_DEADLINE`], or need not: a dialog
    /// or another client's pause holds it, or the tab went.
    async fn answers(&self, tab: &str) -> bool {
        let Ok(session) = self.session_of(tab) else {
            return true;
        };
        if self.dialog_open(tab) || self.paused_elsewhere(tab) {
            return true;
        }
        let probe = self.cdp.call_within(
            "Runtime.evaluate",
            json!({ "expression": PROBE }),
            Some(&session),
            PROBE_DEADLINE,
        );
        !matches!(probe.await, Err(CdpError::Timeout(_)))
    }

    /// Ends the script tab `tab`'s page runs, and answers whether the page answers again.
    pub(crate) async fn stop_script(&self, tab: &str) -> Result<Value, BrowserError> {
        let session = self.session_of(tab)?;
        self.cdp
            .call_within(
                "Runtime.terminateExecution",
                json!({}),
                Some(&session),
                PAUSE_DEADLINE,
            )
            .await?;
        Ok(json!({ "tab": tab, "answers": self.answers(tab).await }))
    }

    fn join_hold(&self, tab: &str) -> Option<Held<'_>> {
        let landed = self.with_tab(tab, |entry| entry.pause.join()).flatten()?;
        Some(Held {
            browser: self,
            tab: tab.to_owned(),
            landed,
        })
    }

    fn paused_elsewhere(&self, tab: &str) -> bool {
        self.with_tab(tab, |entry| entry.pause.elsewhere)
            .unwrap_or(false)
    }

    /// The innermost [`MAX_BUSY_FRAMES`] frames of `held`, mapped through tab `tab`'s source maps
    /// while the page stays paused, since reading a map may need its main thread.
    async fn busy_frames(&self, tab: &str, held: &Held<'_>) -> Vec<BusyFrame> {
        let frames: Vec<StackFrame> = held
            .landed
            .frames
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .take(MAX_BUSY_FRAMES)
            .map(|frame| self.stack_frame(tab, frame))
            .collect();
        let mapped = (0..frames.len()).collect();
        let places = performance::places(self, Some(tab), &frames, mapped).await;
        frames
            .into_iter()
            .zip(places)
            .map(|(frame, place)| BusyFrame {
                function: Some(frame.function)
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| ANONYMOUS.to_owned()),
                file: place.file,
                line: place.line,
                column: place.column,
                mapped: place.mapped,
            })
            .collect()
    }

    /// `frame`, one of a pause's call frames, as a stack frame of tab `tab`'s scripts.
    fn stack_frame(&self, tab: &str, frame: &Value) -> StackFrame {
        let script = frame["location"]["scriptId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let url = self
            .with_tab(tab, |entry| entry.sources.script(&script))
            .flatten()
            .map(|script| script.url)
            .unwrap_or_default();
        StackFrame {
            function: frame["functionName"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            url,
            script,
            line: number(&frame["location"]["lineNumber"]),
            column: number(&frame["location"]["columnNumber"]),
        }
    }
}

fn number(value: &Value) -> u32 {
    value
        .as_u64()
        .and_then(|number| u32::try_from(number).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const FUNCTION: &str = "burnFor";
    const FILE: &str = "src/hot.ts";
    const LINE: u32 = 3;
    const COLUMN: u32 = 7;

    fn paused() -> Value {
        json!({ "callFrames": [{ "functionName": FUNCTION }] })
    }

    fn requested(pause: &mut Pause) -> oneshot::Receiver<Landed> {
        let (waiter, landed) = oneshot::channel();
        pause.ask(waiter);
        landed
    }

    #[test_case(true, false ; "a_pause_a_waiter_takes_is_held")]
    #[test_case(false, true ; "a_pause_nobody_waits_for_is_resumed")]
    fn a_requested_pause_lands(waited: bool, resumed: bool) {
        let mut pause = Pause::default();
        let landed = requested(&mut pause);
        let landed = waited.then_some(landed);

        assert_eq!(pause.on_event(PAUSED, &paused()), resumed);
        assert_eq!(pause.held.is_some(), waited);
        drop(landed);
    }

    #[test]
    fn a_pause_another_client_made_is_never_resumed() {
        let mut pause = Pause::default();

        assert!(!pause.on_event(PAUSED, &paused()));
        assert!(pause.elsewhere);
        assert!(pause.join().is_none());
        assert!(!pause.release(pause.pauses));
        assert!(!pause.on_event(RESUMED, &json!({})));
        assert!(!pause.elsewhere);
    }

    #[test]
    fn only_the_first_waiter_sends_a_pause() {
        let mut pause = Pause::default();
        let (first, _first) = oneshot::channel();
        let (second, _second) = oneshot::channel();

        assert_eq!((pause.ask(first), pause.ask(second)), (true, false));
    }

    #[test]
    fn the_last_hold_resumes_the_page() {
        let mut pause = Pause::default();
        let mut first = requested(&mut pause);
        let mut second = requested(&mut pause);
        pause.on_event(PAUSED, &paused());
        let landed = first.try_recv().unwrap();
        second.try_recv().unwrap();
        pause.join().unwrap();

        let released: Vec<bool> = (0..3).map(|_| pause.release(landed.pause)).collect();

        assert_eq!(released, [false, false, true]);
        assert!(pause.join().is_none());
    }

    #[test]
    fn a_hold_of_a_pause_the_page_left_keeps_the_next_one() {
        let mut pause = Pause::default();
        let mut earlier = requested(&mut pause);
        pause.on_event(PAUSED, &paused());
        let earlier = earlier.try_recv().unwrap();
        pause.on_event(RESUMED, &json!({}));
        let mut later = requested(&mut pause);
        pause.on_event(PAUSED, &paused());
        let later = later.try_recv().unwrap();

        assert!(!pause.release(earlier.pause));
        assert!(pause.release(later.pause));
    }

    #[test]
    fn a_page_stuck_in_script_names_its_frames() {
        let busy = Busy::InScript(vec![BusyFrame {
            function: FUNCTION.to_owned(),
            file: FILE.to_owned(),
            line: LINE,
            column: COLUMN,
            mapped: true,
        }]);

        assert_eq!(
            busy.to_string(),
            format!("{BUSY_IN_SCRIPT}; it runs {FUNCTION} ({FILE}:{LINE}:{COLUMN}); {BUSY_REMEDY}")
        );
    }

    #[test]
    fn a_page_busy_outside_script_says_so() {
        assert_eq!(Busy::OutsideScript.to_string(), BUSY_OUTSIDE_SCRIPT);
    }
}
