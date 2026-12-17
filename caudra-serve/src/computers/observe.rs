//! The accessibility calls of a session's `computer` module: `observe` lists the active window's
//! elements with a screenshot they point into, `act` sends input to an element's center once it
//! is found again exactly as observed, and `wait_for` waits for one element to show. The image's
//! helper reads the elements over AT-SPI as the image's user. Input only ever goes through the
//! VNC session, behind the same control checks as a click: AT-SPI actions run in another process,
//! which a takeover cannot cut off, so none is used.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::tools::native::computer::wire::{
    ActReply, ActResult, AgentRequest, DEFAULT_WAIT_SECS, ElementOp, ElementReply, FoundReply,
    InputReply, MAX_WAIT_SECS, MIN_WAIT_SECS, MarksReply, ObserveReply, PreviewReply, WaitForReply,
};
use caudra_browser::marks;
use caudra_computer::backend::Command;
use caudra_computer::desktop::a11y::{
    self, A11yError, Guard, HELPER_TIMEOUT, MAX_HELPER_BYTES, MAX_LABEL_CHARS, Observation, Tree,
};
use caudra_computer::desktop::control::AgentCursor;
use caudra_computer::desktop::input::{self, Button, Input};
use caudra_computer::desktop::shots::DEFAULT_MAX_DIMENSION;
use caudra_computer::desktop::{Act, DesktopError, DesktopTarget, Desktops, Observed, keys};
use caudra_computer::registry::Computers;
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde_json::{Value, json};
use tokio::task::spawn_blocking;
use tokio::time::{self, Instant};

use super::desktop::{bounded_run, on_display, screenshot_reply};
use super::{ComputerRefusal, ComputerService};

const CLICK: &str = "click";
const DOUBLE_CLICK: &str = "doubleClick";
const DOUBLE: u8 = 2;
/// How long `wait_for` first waits between reads of the window, growing by half each time up to
/// [`LONGEST_POLL`], and never past its timeout.
const FIRST_POLL: Duration = Duration::from_millis(250);
const LONGEST_POLL: Duration = Duration::from_secs(2);
const POLL_GROWTH_NUMERATOR: u32 = 3;
const POLL_GROWTH_DENOMINATOR: u32 = 2;
pub(super) const TYPE_NEEDS_TEXT: &str = "act with op type needs text to type";
pub(super) const TEXT_NEEDS_TYPE: &str = "act takes text only with op type";
pub(super) const EFFECT_UNKNOWN: &str =
    "the input was sent, but the screen could not be read afterwards to tell what it changed";
pub(super) const WAIT_TIMED_OUT: &str = "no single matching element showed before the timeout";
pub(super) const WAIT_WINDOW_CHANGED: &str =
    "another application's window became active before a matching element showed";

/// Answers `observe`, `act` and `wait_for` of agent `session`, whose input the user taking the
/// desktop since `control` refuses.
pub(super) async fn answer(
    service: &ComputerService,
    request: AgentRequest,
    expected: Option<ComputerId>,
    control: Option<u64>,
    session: &str,
) -> Result<Value, ComputerRefusal> {
    let computers = service.computers().await?;
    answered(
        computers,
        service.desktops(),
        request,
        expected,
        control,
        session,
    )
    .await
}

/// Answers an element call of agent `session` on computer `name` as the agent's call does, for
/// tests that drive a real desktop.
#[cfg(debug_assertions)]
pub async fn desktop_element_call(
    computers: Arc<Computers>,
    desktops: &Desktops,
    session: &str,
    request: AgentRequest,
) -> Result<Value, String> {
    answered(computers, desktops, request, None, None, session)
        .await
        .map_err(|error| error.to_string())
}

async fn answered(
    computers: Arc<Computers>,
    desktops: &Desktops,
    request: AgentRequest,
    expected: Option<ComputerId>,
    control: Option<u64>,
    session: &str,
) -> Result<Value, ComputerRefusal> {
    let Some(name) = request.computer().map(str::to_owned) else {
        return Err(not_an_element_call(&request));
    };
    let target = computers.desktop(&name, expected.as_ref()).await?;
    let helper = Helper {
        computers,
        name: &name,
        target: &target,
        expected,
    };
    match request {
        AgentRequest::Observe {
            max_dimension,
            marks,
            ..
        } => {
            let tree = match helper.tree().await {
                Err(ComputerRefusal::Desktop(DesktopError::A11y(A11yError::NoHelper))) => Tree {
                    window: None,
                    elements: Vec::new(),
                    truncated: false,
                },
                tree => tree?,
            };
            let observed = desktops
                .observe(&target, session, max_dimension, marks, &tree)
                .await?;
            let marked = match marks {
                true => Some(marked(desktops, &observed).await),
                false => None,
            };
            Ok(json!(observed_reply(observed, &tree, marked)))
        }
        AgentRequest::Act {
            observation,
            element,
            op,
            text,
            screenshot,
            ..
        } => {
            let asked = Asked {
                observation: &observation,
                element: &element,
                op,
                text: text.as_deref(),
            };
            let max = screenshot.then_some(DEFAULT_MAX_DIMENSION);
            Ok(json!(
                act(desktops, &helper, session, asked, control, max).await?
            ))
        }
        AgentRequest::WaitFor {
            role,
            label,
            timeout_sec,
            ..
        } => {
            let read = || helper.tree();
            Ok(json!(wait_for(read, &role, &label, timeout_sec).await?))
        }
        other => Err(not_an_element_call(&other)),
    }
}

/// What the approval card of `act` shows: the screen around the element's center in the
/// observation's screenshot, with a marker, and the keys it types.
pub(super) async fn preview(
    service: &ComputerService,
    request: &AgentRequest,
    expected: Option<ComputerId>,
    session: &str,
) -> Result<PreviewReply, ComputerRefusal> {
    let AgentRequest::Act {
        name,
        observation,
        element,
        op,
        text,
        ..
    } = request
    else {
        return Err(not_an_element_call(request));
    };
    let target = service
        .computers()
        .await?
        .desktop(name, expected.as_ref())
        .await?;
    let desktops = service.desktops();
    let observation = desktops.observation(&target, session, observation)?;
    let guard = observation.guard(element)?;
    inputs(*op, text.as_deref(), guard)?;
    let aim = desktops.aim(&target, session, &observation.screenshot)?;
    let png = desktops.preview(&aim, vec![guard.center]).await?;
    let keys = match text {
        Some(text) => Some(keys::spelled_text(text).map_err(DesktopError::from)?),
        None => None,
    };
    Ok(PreviewReply {
        png: Some(STANDARD.encode(png)),
        keys,
    })
}

/// The image's accessibility helper in computer `name`, run on its desktop.
struct Helper<'a> {
    computers: Arc<Computers>,
    name: &'a str,
    target: &'a DesktopTarget,
    expected: Option<ComputerId>,
}

impl Helper<'_> {
    /// The active window's elements as the helper reads them now, within
    /// [`HELPER_TIMEOUT`] and [`MAX_HELPER_BYTES`] of output.
    async fn tree(&self) -> Result<Tree, ComputerRefusal> {
        let program = self.target.a11y.clone().ok_or(A11yError::NoHelper)?;
        let spec = on_display(self.target, Command::Argv(vec![program]), HELPER_TIMEOUT);
        let computers = Arc::clone(&self.computers);
        let ran = bounded_run(
            computers,
            self.name,
            spec,
            self.expected,
            None,
            MAX_HELPER_BYTES,
            HELPER_TIMEOUT,
        )
        .await?;
        let (stdout, code) = ran.ok_or_else(|| {
            A11yError::Helper(format!(
                "it did not finish in {} seconds",
                HELPER_TIMEOUT.as_secs()
            ))
        })?;
        let tree = match code {
            Some(0) => a11y::parse(&stdout),
            Some(code) => Err(A11yError::Helper(format!("it exited with {code}"))),
            None => Err(A11yError::Helper(
                "it ended without an exit code".to_owned(),
            )),
        };
        Ok(tree?)
    }
}

fn observed_reply(
    observed: Observed,
    tree: &Tree,
    marked: Option<Result<MarksReply, String>>,
) -> ObserveReply {
    let (marks, marks_error) = match marked {
        Some(Ok(marks)) => (Some(marks), None),
        Some(Err(error)) => (None, Some(error)),
        None => (None, None),
    };
    let elements: Vec<ElementReply> = observed
        .elements
        .into_iter()
        .map(|shown| ElementReply {
            id: shown.id,
            role: shown.role,
            label: shown.label,
            center: [shown.center.0, shown.center.1],
            states: shown.states.into_iter().map(str::to_owned).collect(),
            text: shown.text,
        })
        .collect();
    ObserveReply {
        observation: observed.id,
        window: tree.window.as_ref().map(|window| window.title.clone()),
        screenshot_only: elements.is_empty(),
        elements,
        truncated: tree.truncated,
        screenshot: screenshot_reply(observed.screenshot),
        marks,
        marks_error,
    }
}

/// The observation's screenshot with each element's box and number drawn on a copy, which never
/// becomes a screenshot input is compared with.
async fn marked(desktops: &Desktops, observed: &Observed) -> Result<MarksReply, String> {
    let png = observed
        .screenshot
        .png
        .clone()
        .ok_or_else(|| "the screenshot came without an image to draw on".to_owned())?;
    let width = i64::from(observed.screenshot.width);
    let boxes: Vec<(String, [i64; 4])> = observed
        .elements
        .iter()
        .map(|shown| (shown.id.clone(), shown.area.map(i64::from)))
        .collect();
    let encoding = desktops.encoding().await;
    let drawn = spawn_blocking(move || {
        let _encoding = encoding;
        marks::draw(&png, width, &boxes)
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())?;
    Ok(MarksReply {
        mime: drawn.mime,
        data: drawn.data,
    })
}

/// The element an `act` names and what it does there.
struct Asked<'a> {
    observation: &'a str,
    element: &'a str,
    op: ElementOp,
    text: Option<&'a str>,
}

/// Sends `asked` to its element's center once the observation still holds, the element is
/// found again exactly as observed in the same window, uncovered, and the screen around its
/// center still looks as the observation's screenshot showed it. Anything else refuses it
/// before any input, as `stale_before_input`; nothing ever falls back to a click elsewhere.
async fn act(
    desktops: &Desktops,
    helper: &Helper<'_>,
    session: &str,
    asked: Asked<'_>,
    control: Option<u64>,
    screenshot: Option<u32>,
) -> Result<ActReply, ComputerRefusal> {
    let stale = |reason: String| ActReply {
        result: ActResult::StaleBeforeInput,
        reason: Some(reason),
        input: None,
    };
    let observation: Observation =
        match desktops.observation(helper.target, session, asked.observation) {
            Ok(observation) => observation,
            Err(error @ DesktopError::A11y(A11yError::Expired(_) | A11yError::Superseded(_))) => {
                return Ok(stale(error.to_string()));
            }
            Err(error) => return Err(error.into()),
        };
    let guard = observation.guard(asked.element)?.clone();
    let (inputs, action) = inputs(asked.op, asked.text, &guard)?;
    let aim = match desktops.aim(helper.target, session, &observation.screenshot) {
        Ok(aim) => aim,
        Err(error @ DesktopError::Shot(_)) => return Ok(stale(error.to_string())),
        Err(error) => return Err(error.into()),
    };
    let fresh = match helper.tree().await {
        Ok(fresh) => fresh,
        Err(error) => return Ok(stale(error.to_string())),
    };
    if let Err(why) = a11y::resolve(&guard, observation.window, &fresh) {
        return Ok(stale(why.to_string()));
    }
    let (x, y) = guard.center;
    let sent = inputs.len();
    let act = Act {
        inputs,
        aim: Some(aim),
        targets: vec![guard.center],
        cursor: Some(AgentCursor { x, y, action }),
    };
    match desktops
        .send(helper.target, session, act, control, screenshot)
        .await
    {
        Ok(effect) => {
            let result = match (effect.settled, effect.changed) {
                (true, Some(true)) => ActResult::Changed,
                (true, Some(false)) => ActResult::Unchanged,
                _ => ActResult::SentEffectUnknown,
            };
            Ok(ActReply {
                reason: (result == ActResult::SentEffectUnknown).then(|| EFFECT_UNKNOWN.to_owned()),
                result,
                input: Some(InputReply {
                    sent,
                    changed: effect.changed,
                    changed_near: effect.changed_near,
                    settled: effect.settled,
                    screenshot: effect.screenshot.map(screenshot_reply),
                    screenshot_error: effect.screenshot_error,
                }),
            })
        }
        Err(
            error @ (DesktopError::TargetChanged(_)
            | DesktopError::Animating(_)
            | DesktopError::ScreenChanged
            | DesktopError::Unsettled
            | DesktopError::Shot(_)),
        ) => Ok(stale(error.to_string())),
        Err(
            error @ (DesktopError::TookControl
            | DesktopError::UserHolds
            | DesktopError::Repeated
            | DesktopError::Unreachable(_)
            | DesktopError::Hold(_)
            | DesktopError::Key(_)
            | DesktopError::A11y(_)),
        ) => Err(error.into()),
        Err(error) => Ok(ActReply {
            result: ActResult::SentEffectUnknown,
            reason: Some(error.to_string()),
            input: None,
        }),
    }
}

/// The input `op` sends at `guard`'s center, and how the viewer shows the agent's pointer.
fn inputs(
    op: ElementOp,
    text: Option<&str>,
    guard: &Guard,
) -> Result<(Vec<Input>, &'static str), ComputerRefusal> {
    let at = guard.center;
    let refused = |message: &str| ComputerRefusal::Request {
        status: StatusCode::BAD_REQUEST,
        message: message.to_owned(),
    };
    match (op, text) {
        (ElementOp::Type, None) => Err(refused(TYPE_NEEDS_TEXT)),
        (ElementOp::Type, Some(text)) => {
            let mut inputs = input::click(at, Button::Left, 1);
            inputs.extend(keys::typed(text).map_err(DesktopError::from)?);
            Ok((inputs, CLICK))
        }
        (_, Some(_)) => Err(refused(TEXT_NEEDS_TYPE)),
        (ElementOp::Click, None) => Ok((input::click(at, Button::Left, 1), CLICK)),
        (ElementOp::DoubleClick, None) => {
            Ok((input::click(at, Button::Left, DOUBLE), DOUBLE_CLICK))
        }
        (ElementOp::RightClick, None) => Ok((input::click(at, Button::Right, 1), CLICK)),
    }
}

/// Reads the active window with `read` until exactly one uncovered element of `role` is named
/// `label`, for at most `timeout_sec`, waiting longer between reads each time. It stops early
/// once another application's window is active without one.
async fn wait_for<Read: Future<Output = Result<Tree, ComputerRefusal>>>(
    mut read: impl FnMut() -> Read,
    role: &str,
    label: &str,
    timeout_sec: Option<u64>,
) -> Result<WaitForReply, ComputerRefusal> {
    let seconds = timeout_sec.unwrap_or(DEFAULT_WAIT_SECS);
    if !(MIN_WAIT_SECS..=MAX_WAIT_SECS).contains(&seconds) {
        return Err(ComputerRefusal::Request {
            status: StatusCode::BAD_REQUEST,
            message: format!(
                "timeout_sec must be from {MIN_WAIT_SECS} to {MAX_WAIT_SECS} seconds, not {seconds}"
            ),
        });
    }
    let label = a11y::line(label, MAX_LABEL_CHARS);
    let started = Instant::now();
    let deadline = started + Duration::from_secs(seconds);
    let waited = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let polled = time::timeout_at(deadline, async {
        let mut pause = FIRST_POLL;
        let mut first = None;
        while Instant::now() < deadline {
            let tree = read().await?;
            let mut matching = tree.elements.iter().filter(|element| {
                !element.covered && element.role == role && element.name == label
            });
            if let (Some(found), None) = (matching.next(), matching.next()) {
                return Ok(Ok(FoundReply {
                    role: found.role.clone(),
                    label: found.name.clone(),
                    window: tree.window.as_ref().map(|window| window.title.clone()),
                }));
            }
            let pid = tree.window.as_ref().map(|window| window.pid);
            if *first.get_or_insert(pid) != pid {
                return Ok(Err(WAIT_WINDOW_CHANGED));
            }
            time::sleep_until((Instant::now() + pause).min(deadline)).await;
            pause = (pause * POLL_GROWTH_NUMERATOR / POLL_GROWTH_DENOMINATOR).min(LONGEST_POLL);
        }
        Ok(Err(WAIT_TIMED_OUT))
    })
    .await;
    let (found, reason) = match polled {
        Ok(Ok(Ok(found))) => (Some(found), None),
        Ok(Ok(Err(reason))) => (None, Some(reason)),
        Ok(Err(refusal)) => return Err(refusal),
        Err(_) => (None, Some(WAIT_TIMED_OUT)),
    };
    Ok(WaitForReply {
        found,
        reason: reason.map(str::to_owned),
        waited_ms: waited(),
    })
}

fn not_an_element_call(request: &AgentRequest) -> ComputerRefusal {
    ComputerRefusal::Request {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        message: format!("{request:?} is not an element call"),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::future::{Ready, ready};
    use std::rc::Rc;

    use caudra_computer::desktop::a11y::{Bounds, Element, Native, Window};
    use http::StatusCode;
    use test_case::test_case;
    use tokio::time::Instant;

    use super::{
        ComputerRefusal, FIRST_POLL, MAX_WAIT_SECS, Tree, WAIT_TIMED_OUT, WAIT_WINDOW_CHANGED,
        wait_for,
    };

    const ROLE: &str = "push button";
    const BUS: &str = ":1.2";
    const ACCESSIBLE_PATH: &str = "/org/a11y/atspi/accessible/";
    const BUTTON: Bounds = Bounds {
        x: 10,
        y: 10,
        width: 80,
        height: 24,
    };
    const LABEL: &str = "Save";
    const OTHER_LABEL: &str = "Cancel";
    const EDITOR: u32 = 40;
    const BROWSER: u32 = 41;
    const TITLE: &str = "Save As";
    const TIMEOUT_SECS: u64 = 3;
    const MILLIS_PER_SEC: u64 = 1000;
    /// The reads of a wait that never matches within [`TIMEOUT_SECS`]: at 0, 250, 625, 1187
    /// and 2031 milliseconds.
    const READS_IN_TIMEOUT: usize = 5;

    fn tree(pid: u32, labels: &[&str]) -> Tree {
        Tree {
            window: Some(Window {
                xid: u64::from(pid),
                pid,
                title: TITLE.to_owned(),
            }),
            elements: labels
                .iter()
                .enumerate()
                .map(|(index, label)| Element {
                    native: Native {
                        bus: BUS.to_owned(),
                        path: format!("{ACCESSIBLE_PATH}{index}"),
                    },
                    role: ROLE.to_owned(),
                    name: (*label).to_owned(),
                    states: Vec::new(),
                    bounds: BUTTON,
                    covered: false,
                    layer: 0,
                    text: None,
                })
                .collect(),
            truncated: false,
        }
    }

    /// Answers `trees` in turn, the last one again once they ran out, counting the reads.
    fn reads(
        trees: Vec<Tree>,
    ) -> (
        impl FnMut() -> Ready<Result<Tree, ComputerRefusal>>,
        Rc<Cell<usize>>,
    ) {
        let count: Rc<Cell<usize>> = Rc::default();
        let counted = Rc::clone(&count);
        let mut trees = VecDeque::from(trees);
        let read = move || {
            counted.set(counted.get() + 1);
            let tree = match trees.len() {
                1 => trees[0].clone(),
                _ => trees.pop_front().unwrap(),
            };
            ready(Ok(tree))
        };
        (read, count)
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_finds_the_element_once_it_shows() {
        let started = Instant::now();
        let (read, count) = reads(vec![tree(EDITOR, &[OTHER_LABEL]), tree(EDITOR, &[LABEL])]);

        let waited = wait_for(read, ROLE, LABEL, Some(TIMEOUT_SECS))
            .await
            .unwrap();

        let found = waited.found.unwrap();
        assert_eq!((found.role.as_str(), found.label.as_str()), (ROLE, LABEL));
        assert_eq!(found.window.as_deref(), Some(TITLE));
        assert_eq!(waited.reason, None);
        assert_eq!(count.get(), 2);
        assert_eq!(started.elapsed(), FIRST_POLL);
    }

    #[test_case(&[LABEL, LABEL] ; "two_alike")]
    #[test_case(&[OTHER_LABEL] ; "another_label")]
    #[tokio::test(start_paused = true)]
    async fn a_wait_without_exactly_one_match_times_out(labels: &[&str]) {
        let (read, count) = reads(vec![tree(EDITOR, labels)]);

        let waited = wait_for(read, ROLE, LABEL, Some(TIMEOUT_SECS))
            .await
            .unwrap();

        assert_eq!(waited.found, None);
        assert_eq!(waited.reason.as_deref(), Some(WAIT_TIMED_OUT));
        assert_eq!(waited.waited_ms, TIMEOUT_SECS * MILLIS_PER_SEC);
        assert_eq!(count.get(), READS_IN_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_stops_once_another_application_is_active() {
        let (read, count) = reads(vec![tree(EDITOR, &[]), tree(BROWSER, &[OTHER_LABEL])]);

        let waited = wait_for(read, ROLE, LABEL, Some(TIMEOUT_SECS))
            .await
            .unwrap();

        assert_eq!(waited.found, None);
        assert_eq!(waited.reason.as_deref(), Some(WAIT_WINDOW_CHANGED));
        assert_eq!(count.get(), 2);
    }

    #[test_case(0 ; "zero")]
    #[test_case(MAX_WAIT_SECS + 1 ; "past_the_longest")]
    #[tokio::test(start_paused = true)]
    async fn a_wait_outside_its_bounds_is_refused_unread(seconds: u64) {
        let (read, count) = reads(vec![tree(EDITOR, &[LABEL])]);

        let refused = wait_for(read, ROLE, LABEL, Some(seconds)).await;

        assert!(matches!(
            refused,
            Err(ComputerRefusal::Request {
                status: StatusCode::BAD_REQUEST,
                ..
            })
        ));
        assert_eq!(count.get(), 0);
    }
}
