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
    MAX_WAIT_SECS, MIN_WAIT_SECS, MarksReply, OUTSIDE_RUN_APPS, ObserveReply, PreviewReply,
    ScreenshotReply, WaitForReply, in_apps,
};
use caudra_browser::codrive::RunControl;
use caudra_browser::marks;
use caudra_computer::backend::Command;
use caudra_computer::desktop::a11y::{
    self, A11yError, DISABLED, EDITABLE, Element, Guard, HELPER_TIMEOUT, MAX_HELPER_BYTES,
    MAX_LABEL_CHARS, Shown, TERMINAL_ROLE, Tree, Window,
};
use caudra_computer::desktop::control::AgentCursor;
use caudra_computer::desktop::input::{self, Button, Input};
use caudra_computer::desktop::screen::Geometry;
use caudra_computer::desktop::shots::DEFAULT_MAX_DIMENSION;
use caudra_computer::desktop::{
    Act, AfterShot, DesktopError, DesktopTarget, Desktops, Effect, Observed, Screenshot,
    SendFailure, Serial, Viewing, keys,
};
use caudra_computer::registry::Computers;
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde_json::{Value, json};
use tokio::task::spawn_blocking;
use tokio::time::{self, Instant};

use super::agent::Caller;
use super::codrive::{CoDrives, Permit};
use super::desktop::{bounded_run, input_reply, on_display};
use super::windows::{Listed, WindowReads, after_shot, landed, shot_reply};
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
/// The shell that starts the helper with nothing of the guest's environment but what reaching
/// the desktop and its accessibility bus needs.
const SHELL: &str = "/bin/sh";
const SHELL_SCRIPT_FLAG: &str = "-c";
/// Runs the program named by `$0` in that environment with the arguments after it. The program
/// and its arguments go as arguments, so no part of them is read as the script.
const HELPER_SCRIPT: &str = r#"exec /usr/bin/env -i PATH=/usr/bin:/bin HOME="$HOME" DISPLAY="$DISPLAY" XAUTHORITY="$XAUTHORITY" XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" DBUS_SESSION_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS" "$0" "$@""#;
const HELPER_TIMED_OUT: &str = "it did not finish in time";
pub(super) const HELPER_EXITED: &str = "it exited with code";
pub(super) const HELPER_NO_CODE: &str = "it ended without an exit code";
const NO_IMAGE_TO_MARK: &str = "the screenshot came without an image to draw on";
pub(super) const TYPE_NEEDS_TEXT: &str = "act with op type needs text to type";
pub(super) const TEXT_NEEDS_TYPE: &str = "act takes text only with op type";
pub(super) const KEY_NEEDS_COMBOS: &str = "act with op key needs the combos to press";
pub(super) const ELEMENT_DISABLED: &str =
    "the element is disabled, so it takes no input. Observe again once it is enabled.";
pub(super) const NOT_EDITABLE: &str =
    "act with op type needs an editable element or a terminal. Click this element instead.";
pub(super) const EFFECT_UNKNOWN: &str =
    "the input was sent, but the screen could not be read afterwards to tell what it changed";
pub(super) const TOOK_CONTROL_MID_INPUT: &str = "the user took control of the desktop while the input went out, so some of it may have reached the desktop. Take a new screenshot.";
pub(super) const MAYBE_SENT: &str = "Some of the input may have reached the desktop.";
pub(super) const FOCUS_MISSED: &str =
    "the element was clicked, but the keyboard focus did not reach it, so nothing was typed";
pub(super) const NOT_FOCUSED: &str =
    "the element no longer holds the keyboard focus, so nothing was typed. Observe again.";
pub(super) const TYPING_STOPPED: &str = "the element was clicked, but typing stopped:";
pub(super) const WAIT_TIMED_OUT: &str = "no single matching element showed before the timeout";
pub(super) const WAIT_WINDOW_CHANGED: &str =
    "another window became active before a matching element showed";
pub(super) const WAIT_TOOK_CONTROL: &str =
    "the user took control of the desktop, so the wait stopped";
pub(super) const WAIT_CUT: &str = "the window's elements were still cut short when the wait ran out, so one match could not be told from several. Observe a narrower window or use a screenshot.";

/// Answers `observe`, `act` and `wait_for` of `caller`, whose input the user taking the desktop
/// since its control generation refuses, and the co-drive's admission checks again once it holds
/// the desktop's input.
pub(super) async fn answer(
    service: &ComputerService,
    request: AgentRequest,
    caller: Caller<'_>,
) -> Result<Value, ComputerRefusal> {
    let computers = service.computers().await?;
    answered(
        computers,
        service.desktops(),
        service.windows(),
        Some(service.codrives()),
        request,
        caller,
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
    let caller = Caller {
        expected: None,
        boot: None,
        control: None,
        lease: None,
        session,
        permit: None,
        apps: None,
    };
    answered(computers, desktops, &Arc::default(), None, request, caller)
        .await
        .map_err(|error| error.to_string())
}

async fn answered(
    computers: Arc<Computers>,
    desktops: &Desktops,
    windows: &Arc<WindowReads>,
    codrives: Option<&CoDrives>,
    request: AgentRequest,
    caller: Caller<'_>,
) -> Result<Value, ComputerRefusal> {
    let Caller {
        expected,
        boot,
        control,
        lease,
        session,
        permit,
        apps,
    } = caller;
    let Some(name) = request.computer().map(str::to_owned) else {
        return Err(not_an_element_call(&request));
    };
    let target = computers.desktop_at(&name, expected.as_ref(), boot).await?;
    let helper = Helper {
        computers,
        name: &name,
        target: &target,
        expected,
        boot,
    };
    match request {
        AgentRequest::Observe {
            max_dimension,
            marks,
            run,
            ..
        } => {
            let flight = windows.start(helper.listed());
            let windows_unavailable = flight.is_none();
            let (tree, reason) = match helper.tree().await {
                Ok(tree) => {
                    let reason = tree.moved.then(|| a11y::Stale::Moving.to_string());
                    (tree, reason)
                }
                Err(ComputerRefusal::Desktop(DesktopError::A11y(error))) => {
                    (Tree::default(), Some(error.to_string()))
                }
                Err(refusal) => return Err(refusal),
            };
            let observed = desktops
                .observe(&target, session, max_dimension, marks, &tree)
                .await?;
            let marked = match marks {
                true => Some(marked(desktops, &observed).await),
                false => None,
            };
            let Observed {
                id,
                screenshot,
                elements,
            } = observed;
            let titled: Option<Vec<u32>> = apps.map(|_| {
                let window = tree.window.as_ref();
                let shown = window.filter(|_| in_apps(apps, tree.app.as_deref()));
                shown.map(|window| window.pid).into_iter().collect()
            });
            let viewing = Viewing {
                session,
                run: run.as_deref(),
                advance: true,
                compact: false,
                titled: titled.as_deref(),
            };
            let listing = landed(flight).await;
            let screenshot = shot_reply(desktops, &target, screenshot, listing, viewing);
            let run = run.and_then(|reader| codrives?.control(target.computer, &reader, lease));
            let shown = Showing {
                id,
                elements,
                screenshot,
            };
            Ok(json!(ObserveReply {
                windows_unavailable,
                ..observed_reply(shown, &tree, reason, marked, run)
            }))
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
            let (screenshot, started) = after_shot(windows, helper.listed(), max);
            let sending = Sending {
                desktops,
                target: &target,
                session,
                ticket: control,
                permit,
                apps,
            };
            let Acted {
                mut reply,
                shot,
                pid,
            } = act(&helper, sending, asked, screenshot).await?;
            if let (Some(shot), Some(input)) = (shot, reply.input.as_mut()) {
                let titled: Option<Vec<u32>> = apps.map(|_| pid.into_iter().collect());
                let viewing = Viewing {
                    session,
                    run: None,
                    advance: true,
                    compact: true,
                    titled: titled.as_deref(),
                };
                let listing = landed(started.take()).await;
                input.screenshot = Some(shot_reply(desktops, &target, shot, listing, viewing));
            }
            Ok(json!(reply))
        }
        AgentRequest::WaitFor {
            role,
            label,
            timeout_sec,
            ..
        } => {
            let geometry = desktops.geometry(&target).await?;
            let controls = desktops.controls();
            let generation = controls.generation(target.computer);
            let wait = Wait {
                role: &role,
                label: &label,
                timeout_sec,
                geometry,
            };
            let taken = || controls.generation(target.computer) != generation;
            Ok(json!(wait_for(|| helper.tree(), taken, wait).await?))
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
    boot: Option<u64>,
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
        .desktop_at(name, expected.as_ref(), boot)
        .await?;
    let desktops = service.desktops();
    let observation = desktops.observation(&target, session, observation)?;
    let guard = observation.guard(element)?;
    planned(*op, text.as_deref(), guard)?;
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
    boot: Option<u64>,
}

impl Helper<'_> {
    /// The computer whose windows the helper lists.
    fn listed(&self) -> Listed {
        Listed {
            computers: Arc::clone(&self.computers),
            name: self.name.to_owned(),
            target: self.target.clone(),
            expected: self.expected,
            boot: self.boot,
        }
    }

    /// The active window's elements as the helper reads them now, within
    /// [`HELPER_TIMEOUT`] and [`MAX_HELPER_BYTES`] of output. The helper runs isolated from
    /// the guest's environment, which could otherwise load code into it.
    async fn tree(&self) -> Result<Tree, ComputerRefusal> {
        let program = self.target.a11y.clone().ok_or(A11yError::NoHelper)?;
        let spec = on_display(self.target, helper_command(program, &[]), HELPER_TIMEOUT);
        let computers = Arc::clone(&self.computers);
        let ran = bounded_run(
            computers,
            self.name,
            spec,
            self.expected,
            self.boot,
            None,
            MAX_HELPER_BYTES,
        )
        .await?;
        let (stdout, code) = ran.ok_or_else(|| A11yError::Helper(HELPER_TIMED_OUT.to_owned()))?;
        let tree = match code {
            Some(0) => a11y::parse(&stdout),
            Some(code) => Err(A11yError::Helper(format!("{HELPER_EXITED} {code}"))),
            None => Err(A11yError::Helper(HELPER_NO_CODE.to_owned())),
        };
        Ok(tree?)
    }
}

/// Why a run scoped to `apps` may send no input to computer `name` now: the active window, read
/// afresh, belongs to none of them, or cannot be read. Once it may, the process of that window,
/// none with no `apps`.
pub(super) async fn outside_apps(
    computers: Arc<Computers>,
    name: &str,
    target: &DesktopTarget,
    expected: Option<ComputerId>,
    boot: Option<u64>,
    apps: Option<&[String]>,
) -> Result<Option<u32>, String> {
    if apps.is_none() {
        return Ok(None);
    }
    let helper = Helper {
        computers,
        name,
        target,
        expected,
        boot,
    };
    match helper.tree().await {
        Ok(tree) if in_apps(apps, tree.app.as_deref()) => Ok(tree.window.map(|window| window.pid)),
        Ok(_) => Err(OUTSIDE_RUN_APPS.to_owned()),
        Err(refusal) => Err(refusal.to_string()),
    }
}

/// The command that runs helper `program` with `args` in a controlled environment.
pub(super) fn helper_command(program: String, args: &[&str]) -> Command {
    let mut argv = vec![
        SHELL.to_owned(),
        SHELL_SCRIPT_FLAG.to_owned(),
        HELPER_SCRIPT.to_owned(),
        program,
    ];
    argv.extend(args.iter().map(|arg| (*arg).to_owned()));
    Command::Argv(argv)
}

/// An observation as the agent is shown it: its id, its elements, and its screenshot.
struct Showing {
    id: String,
    elements: Vec<Shown>,
    screenshot: ScreenshotReply,
}

fn observed_reply(
    observed: Showing,
    tree: &Tree,
    reason: Option<String>,
    marked: Option<Result<MarksReply, String>>,
    run: Option<RunControl>,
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
            shell: shown.shell,
            text: shown.text,
            field: shown.field,
        })
        .collect();
    ObserveReply {
        observation: observed.id,
        window: tree.window.as_ref().map(|window| window.title.clone()),
        app: tree.app.clone(),
        screenshot_only: elements.is_empty(),
        elements,
        truncated: tree.truncated,
        reason,
        screenshot: observed.screenshot,
        marks,
        marks_error,
        run,
        windows_unavailable: false,
    }
}

/// The observation's screenshot with each element's box and number drawn on a copy, which never
/// becomes a screenshot input is compared with.
async fn marked(desktops: &Desktops, observed: &Observed) -> Result<MarksReply, String> {
    let png = observed
        .screenshot
        .png
        .clone()
        .ok_or_else(|| NO_IMAGE_TO_MARK.to_owned())?;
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

/// The input an `act` sends: the click at the element's center with how the viewer shows the
/// agent's pointer, none when it types into the focused element, and the keys it types once
/// the element holds the focus.
struct Planned {
    click: Option<(Vec<Input>, &'static str)>,
    keys: Option<Vec<Input>>,
}

/// Sends `asked` to its element's center once the observation still holds, the element is
/// found again exactly as observed in the same window, uncovered, and the screen around its
/// center still looks as the observation's screenshot showed it. Anything else refuses it
/// before any input, as `stale_before_input`; nothing ever falls back to a click elsewhere.
/// The desktop's input stays held from reading the element again until the last key, and
/// `type` types only once the click gave the element the focus, and only into an element the
/// fresh read finds editable. `type_focused` and `key` send no click, and type or press only
/// when the fresh read finds the element holding the focus already.
async fn act(
    helper: &Helper<'_>,
    sending: Sending<'_>,
    asked: Asked<'_>,
    screenshot: Option<AfterShot>,
) -> Result<Acted, ComputerRefusal> {
    let Sending {
        desktops, session, ..
    } = sending;
    let observation = match desktops.observation(helper.target, session, asked.observation) {
        Ok(observation) => observation,
        Err(error @ DesktopError::A11y(A11yError::Expired(_) | A11yError::Superseded(_))) => {
            return Ok(stale(error.to_string()).into());
        }
        Err(error) => return Err(error.into()),
    };
    let guard = observation.guard(asked.element)?.clone();
    let Planned { click, keys } = planned(asked.op, asked.text, &guard)?;
    let sending = Sending {
        ticket: sending.ticket.or(Some(observation.control)),
        ..sending
    };
    let serial = desktops.serialize(helper.target).await;
    if let Some(permit) = sending.permit {
        permit.recheck()?;
    }
    let aim = match desktops.aim(helper.target, session, &observation.screenshot) {
        Ok(aim) => aim,
        Err(error @ DesktopError::Shot(_)) => return Ok(stale(error.to_string()).into()),
        Err(error) => return Err(error.into()),
    };
    let fresh = match helper.tree().await {
        Ok(fresh) => fresh,
        Err(error) => return Ok(stale(error.to_string()).into()),
    };
    if let Err(why) =
        a11y::resolve(&guard, observation.window, &fresh).and_then(|()| match types(asked.op) {
            true => a11y::writable(&guard, observation.window, &fresh),
            false => Ok(()),
        })
    {
        return Ok(stale(why.to_string()).into());
    }
    if !in_apps(sending.apps, fresh.app.as_deref()) {
        return Ok(stale(OUTSIDE_RUN_APPS.to_owned()).into());
    }
    let pid = fresh.window.as_ref().map(|window| window.pid);
    let Some((click, action)) = click else {
        if !a11y::focused(&guard, observation.window, &fresh) {
            return Ok(stale(NOT_FOCUSED.to_owned()).into());
        }
        let keys = keys.unwrap_or_default();
        let typed = keys.len();
        let act = Act {
            inputs: keys,
            aim: Some(aim),
            targets: vec![guard.center],
            cursor: None,
        };
        return match sending.send(&serial, act, screenshot).await {
            Ok(effect) => Ok(Acted::with(effect, pid, |effect| sent(effect, typed))),
            Err(failure) => first_send_failed(failure).map(Acted::from),
        };
    };
    let (x, y) = guard.center;
    let clicked = click.len();
    let act = Act {
        inputs: click,
        aim: Some(aim),
        targets: vec![guard.center],
        cursor: Some(AgentCursor { x, y, action }),
    };
    let (click_shot, typing_shot) = match keys {
        None => (screenshot, None),
        Some(_) => (None, screenshot),
    };
    let effect = match sending.send(&serial, act, click_shot).await {
        Ok(effect) => effect,
        Err(failure) => return first_send_failed(failure).map(Acted::from),
    };
    let Some(keys) = keys else {
        return Ok(Acted::with(effect, pid, |effect| sent(effect, clicked)));
    };
    let now = helper.tree().await.ok();
    let Some(now) = now.filter(|now| a11y::focused(&guard, observation.window, now)) else {
        return Ok(unknown(FOCUS_MISSED.to_owned(), effect, clicked).into());
    };
    if !in_apps(sending.apps, now.app.as_deref()) {
        return Ok(unknown(OUTSIDE_RUN_APPS.to_owned(), effect, clicked).into());
    }
    let pid = now.window.as_ref().map(|window| window.pid);
    let typed = keys.len();
    match sending
        .send(&serial, Act::untargeted(keys), typing_shot)
        .await
    {
        Ok(typing) => Ok(Acted::with(typing, pid, |typing| {
            sent(both(effect, typing), clicked + typed)
        })),
        Err(failure) => {
            let reason = format!("{TYPING_STOPPED} {}", failure_reason(&failure));
            Ok(unknown(reason, effect, clicked).into())
        }
    }
}

/// How an `act` ended, with the screenshot its input asked for, which the answer shows with the
/// windows once the desktop's input is free again, and the process of the window it went to.
struct Acted {
    reply: ActReply,
    shot: Option<Screenshot>,
    pid: Option<u32>,
}

impl From<ActReply> for Acted {
    fn from(reply: ActReply) -> Self {
        Self {
            reply,
            shot: None,
            pid: None,
        }
    }
}

impl Acted {
    /// The answer `reply` gives once input went to a window of process `pid` with `effect`,
    /// whose screenshot is kept aside.
    fn with(mut effect: Effect, pid: Option<u32>, reply: impl FnOnce(Effect) -> ActReply) -> Self {
        let shot = effect.screenshot.take();
        Self {
            reply: reply(effect),
            shot,
            pid,
        }
    }
}

/// How one `act` sends its input: as agent `session`, under control generation `ticket`, under
/// the co-drive's `permit`, which each send uses up unless the desktop refused it unsent, and
/// only into a window of the run's `apps`.
#[derive(Clone, Copy)]
struct Sending<'a> {
    desktops: &'a Desktops,
    target: &'a DesktopTarget,
    session: &'a str,
    ticket: Option<u64>,
    permit: Option<&'a Permit<'a>>,
    apps: Option<&'a [String]>,
}

impl Sending<'_> {
    async fn send(
        &self,
        serial: &Serial,
        act: Act,
        screenshot: Option<AfterShot>,
    ) -> Result<Effect, SendFailure> {
        let send = self.desktops.send_serialized(
            serial,
            self.target,
            self.session,
            act,
            self.ticket,
            screenshot,
        );
        match self.permit {
            Some(permit) => permit.sending(send).await,
            None => send.await,
        }
    }
}

pub(super) fn stale(reason: String) -> ActReply {
    ActReply {
        result: ActResult::StaleBeforeInput,
        reason: Some(reason),
        input: None,
    }
}

/// The answer once the first send of an `act` failed: refused before any input, or stopped once
/// some may have gone out.
fn first_send_failed(failure: SendFailure) -> Result<ActReply, ComputerRefusal> {
    if failure.maybe_sent {
        return Ok(ActReply {
            result: ActResult::SentEffectUnknown,
            reason: Some(failure_reason(&failure)),
            input: None,
        });
    }
    match failure.error {
        error @ (DesktopError::TargetChanged(_)
        | DesktopError::Animating(_)
        | DesktopError::ScreenChanged
        | DesktopError::Unsettled
        | DesktopError::Shot(_)) => Ok(stale(error.to_string())),
        error => Err(error.into()),
    }
}

/// Why a send failed, saying when some of its input may have gone out.
fn failure_reason(failure: &SendFailure) -> String {
    match (&failure.error, failure.maybe_sent) {
        (DesktopError::TookControl, true) => TOOK_CONTROL_MID_INPUT.to_owned(),
        (error, true) => format!("{error}. {MAYBE_SENT}"),
        (error, false) => error.to_string(),
    }
}

/// How the input ended once `sent` inputs went out with `effect`. A caret-sized change answers
/// `unchanged` with the note as its reason, so the agent looks before trying again.
fn sent(effect: Effect, sent: usize) -> ActReply {
    let (result, reason) = match (effect.settled, effect.changed, effect.note) {
        (true, Some(true), _) => (ActResult::Changed, None),
        (true, Some(false), _) => (ActResult::Unchanged, None),
        (true, None, Some(note)) => (ActResult::Unchanged, Some(note)),
        _ => (ActResult::SentEffectUnknown, Some(EFFECT_UNKNOWN)),
    };
    ActReply {
        reason: reason.map(str::to_owned),
        result,
        input: Some(input_reply(effect, sent)),
    }
}

fn unknown(reason: String, effect: Effect, sent: usize) -> ActReply {
    ActReply {
        result: ActResult::SentEffectUnknown,
        reason: Some(reason),
        input: Some(input_reply(effect, sent)),
    }
}

/// What a click and the typing after it did together.
fn both(click: Effect, typing: Effect) -> Effect {
    let changed = match (click.changed, typing.changed) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    };
    let unknown = |effect: &Effect| effect.changed.is_none() && effect.note.is_none();
    let note = match changed {
        None if !unknown(&click) && !unknown(&typing) => typing.note.or(click.note),
        _ => None,
    };
    Effect {
        changed,
        changed_near: click.changed_near,
        note,
        settled: click.settled && typing.settled,
        screenshot: typing.screenshot,
        screenshot_error: typing.screenshot_error,
    }
}

/// The input `op` sends at `guard`'s center, refused for an element that takes no input and,
/// for `type`, for one that is neither editable nor a terminal.
fn planned(op: ElementOp, text: Option<&str>, guard: &Guard) -> Result<Planned, ComputerRefusal> {
    let at = guard.center;
    let refused = |message: &str| ComputerRefusal::Request {
        status: StatusCode::BAD_REQUEST,
        message: message.to_owned(),
    };
    let clicking = |click: Vec<Input>, action| Planned {
        click: Some((click, action)),
        keys: None,
    };
    let typed = |text: &str| keys::typed(text).map_err(DesktopError::from);
    let planned = match (op, text) {
        (ElementOp::Type | ElementOp::TypeFocused, None) => return Err(refused(TYPE_NEEDS_TEXT)),
        (ElementOp::Key, None) => return Err(refused(KEY_NEEDS_COMBOS)),
        (ElementOp::Key, Some(combos)) => Planned {
            click: None,
            keys: Some(keys::combos(combos).map_err(DesktopError::from)?),
        },
        (ElementOp::Type, Some(text)) => Planned {
            click: Some((input::click(at, Button::Left, 1), CLICK)),
            keys: Some(typed(text)?),
        },
        (ElementOp::TypeFocused, Some(text)) => Planned {
            click: None,
            keys: Some(typed(text)?),
        },
        (_, Some(_)) => return Err(refused(TEXT_NEEDS_TYPE)),
        (ElementOp::DoubleClick, None) => {
            clicking(input::click(at, Button::Left, DOUBLE), DOUBLE_CLICK)
        }
        (ElementOp::RightClick, None) => clicking(input::click(at, Button::Right, 1), CLICK),
        (ElementOp::Click, None) => clicking(input::click(at, Button::Left, 1), CLICK),
    };
    if guard.has(DISABLED) {
        return Err(refused(ELEMENT_DISABLED));
    }
    if types(op) && !(guard.has(EDITABLE) || guard.role == TERMINAL_ROLE) {
        return Err(refused(NOT_EDITABLE));
    }
    Ok(planned)
}

fn types(op: ElementOp) -> bool {
    matches!(op, ElementOp::Type | ElementOp::TypeFocused)
}

/// What `wait_for` waits for: an element of `role` named `label` whose center is on a screen of
/// `geometry`, for at most `timeout_sec`.
struct Wait<'a> {
    role: &'a str,
    label: &'a str,
    timeout_sec: Option<u64>,
    geometry: Geometry,
}

/// Reads the active window with `read` until exactly one uncovered element of the role, named
/// the label, shows on the screen, waiting longer between reads each time. The first window
/// read is the one waited in, and the wait stops once another window is active, unless it is a
/// dialog of that one, and once `taken` tells the user took the desktop. A read cut short finds
/// nothing, since it cannot tell one match from several, and the wait goes on.
async fn wait_for<Read: Future<Output = Result<Tree, ComputerRefusal>>>(
    mut read: impl FnMut() -> Read,
    taken: impl Fn() -> bool,
    wait: Wait<'_>,
) -> Result<WaitForReply, ComputerRefusal> {
    let seconds = wait.timeout_sec.unwrap_or(DEFAULT_WAIT_SECS);
    if !(MIN_WAIT_SECS..=MAX_WAIT_SECS).contains(&seconds) {
        return Err(ComputerRefusal::Request {
            status: StatusCode::BAD_REQUEST,
            message: format!(
                "timeout_sec must be from {MIN_WAIT_SECS} to {MAX_WAIT_SECS} seconds, not {seconds}"
            ),
        });
    }
    let label = a11y::line(wait.label, MAX_LABEL_CHARS);
    let started = Instant::now();
    let deadline = started + Duration::from_secs(seconds);
    let waited = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let wanted = |element: &&Element| {
        let (x, y) = element.bounds.center();
        !element.covered
            && element.role == wait.role
            && element.name == label
            && (0..i64::from(wait.geometry.width)).contains(&x)
            && (0..i64::from(wait.geometry.height)).contains(&y)
    };
    let mut cut = false;
    let polled = time::timeout_at(deadline, async {
        let mut pause = FIRST_POLL;
        let mut baseline: Option<Window> = None;
        while Instant::now() < deadline {
            if taken() {
                return Ok(Err(WAIT_TOOK_CONTROL));
            }
            let tree = read().await?;
            if taken() {
                return Ok(Err(WAIT_TOOK_CONTROL));
            }
            if let Some(window) = &tree.window {
                match &baseline {
                    None => baseline = Some(window.clone()),
                    Some(base) if !same_or_dialog(base, window) => {
                        return Ok(Err(WAIT_WINDOW_CHANGED));
                    }
                    Some(_) => {}
                }
            }
            cut = tree.truncated;
            let mut matching = tree.elements.iter().filter(wanted);
            if let (false, Some(found), None) = (cut, matching.next(), matching.next()) {
                return Ok(Ok(FoundReply {
                    role: found.role.clone(),
                    label: found.name.clone(),
                    window: tree.window.as_ref().map(|window| window.title.clone()),
                }));
            }
            time::sleep_until((Instant::now() + pause).min(deadline)).await;
            pause = (pause * POLL_GROWTH_NUMERATOR / POLL_GROWTH_DENOMINATOR).min(LONGEST_POLL);
        }
        Ok(Err(WAIT_TIMED_OUT))
    })
    .await;
    let ran_out = if cut { WAIT_CUT } else { WAIT_TIMED_OUT };
    let (found, reason) = match polled {
        Ok(Ok(Ok(found))) => (Some(found), None),
        Ok(Ok(Err(WAIT_TIMED_OUT))) | Err(_) => (None, Some(ran_out)),
        Ok(Ok(Err(reason))) => (None, Some(reason)),
        Ok(Err(refusal)) => return Err(refusal),
    };
    Ok(WaitForReply {
        found,
        reason: reason.map(str::to_owned),
        waited_ms: waited(),
    })
}

/// Whether `window` is `base`, or a dialog its application opened for it.
fn same_or_dialog(base: &Window, window: &Window) -> bool {
    window.xid == base.xid || (window.pid == base.pid && window.transient_for == Some(base.xid))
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
    #[cfg(unix)]
    use std::fs::{self, Permissions};
    use std::future::{Ready, ready};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(unix)]
    use std::process::Command as Process;
    use std::rc::Rc;

    use caudra_agent::tools::native::computer::wire::{ActResult, ElementOp};
    use caudra_computer::backend::Command;
    use caudra_computer::desktop::a11y::{
        Bounds, DISABLED, EDITABLE, Element, Guard, Native, TERMINAL_ROLE, Window,
    };
    use caudra_computer::desktop::screen::Geometry;
    use caudra_computer::desktop::windows::WINDOWS_FLAG;
    use caudra_computer::desktop::{CARET_SIZED, DesktopError, Effect, SendFailure};
    use http::StatusCode;
    #[cfg(unix)]
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::time::Instant;

    use super::{
        ComputerRefusal, EFFECT_UNKNOWN, ELEMENT_DISABLED, FIRST_POLL, HELPER_SCRIPT,
        MAX_WAIT_SECS, NOT_EDITABLE, SHELL, TOOK_CONTROL_MID_INPUT, Tree, WAIT_CUT, WAIT_TIMED_OUT,
        WAIT_TOOK_CONTROL, WAIT_WINDOW_CHANGED, Wait, both, first_send_failed, helper_command,
        planned, sent, wait_for,
    };

    const ROLE: &str = "push button";
    const ECHO_SCRIPT_NAME: &str = "caudra-a11y";
    const ECHO_SCRIPT: &str =
        "#!/bin/sh\nfor argument in \"$@\"; do printf '%s\\n' \"$argument\"; done\n";
    const EXECUTABLE: u32 = 0o755;
    const SPACED_ARGUMENT: &str = "two words";
    const BUS: &str = ":1.2";
    const ACCESSIBLE_PATH: &str = "/org/a11y/atspi/accessible/";
    const BUTTON: Bounds = Bounds {
        x: 10,
        y: 10,
        width: 80,
        height: 24,
    };
    const OFF_SCREEN: Bounds = Bounds {
        x: 10,
        y: 900,
        width: 80,
        height: 24,
    };
    const WIDTH: u16 = 1280;
    const HEIGHT: u16 = 800;
    const LABEL: &str = "Save";
    const OTHER_LABEL: &str = "Cancel";
    const EDITOR: u32 = 40;
    const BROWSER: u32 = 41;
    const EDITOR_WINDOW: u64 = 400;
    const SECOND_EDITOR_WINDOW: u64 = 401;
    const TITLE: &str = "Save As";
    const TIMEOUT_SECS: u64 = 3;
    const MILLIS_PER_SEC: u64 = 1000;
    const FINGERPRINT: &str = "0123456789abcdef0123456789abcdef";
    const HELPER: &str = "/usr/local/bin/caudra-a11y; rm -rf /";
    const TYPED: &str = "hello";
    /// The reads of a wait that never matches within [`TIMEOUT_SECS`]: at 0, 250, 625, 1187
    /// and 2031 milliseconds.
    const READS_IN_TIMEOUT: usize = 5;

    fn window(xid: u64, pid: u32, transient_for: Option<u64>) -> Window {
        Window {
            xid,
            pid,
            title: TITLE.to_owned(),
            transient_for,
        }
    }

    fn element(index: usize, label: &str, bounds: Bounds) -> Element {
        let native = |path: usize| Native {
            bus: BUS.to_owned(),
            path: format!("{ACCESSIBLE_PATH}{path}"),
        };
        Element {
            native: native(index + 1),
            toplevel: native(0),
            role: ROLE.to_owned(),
            name: label.to_owned(),
            fingerprint: FINGERPRINT.to_owned(),
            states: Vec::new(),
            bounds,
            covered: false,
            layer: 0,
            shell: false,
            text: None,
        }
    }

    fn in_window(window: Option<Window>, labels: &[&str]) -> Tree {
        Tree {
            window,
            elements: labels
                .iter()
                .enumerate()
                .map(|(index, label)| element(index, label, BUTTON))
                .collect(),
            ..Tree::default()
        }
    }

    fn tree(pid: u32, labels: &[&str]) -> Tree {
        in_window(Some(window(u64::from(pid), pid, None)), labels)
    }

    fn wait(seconds: u64) -> Wait<'static> {
        Wait {
            role: ROLE,
            label: LABEL,
            timeout_sec: Some(seconds),
            geometry: Geometry {
                width: WIDTH,
                height: HEIGHT,
                generation: 0,
                epoch: 0,
            },
        }
    }

    fn never_taken() -> bool {
        false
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

        let waited = wait_for(read, never_taken, wait(TIMEOUT_SECS))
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

        let waited = wait_for(read, never_taken, wait(TIMEOUT_SECS))
            .await
            .unwrap();

        assert_eq!(waited.found, None);
        assert_eq!(waited.reason.as_deref(), Some(WAIT_TIMED_OUT));
        assert_eq!(waited.waited_ms, TIMEOUT_SECS * MILLIS_PER_SEC);
        assert_eq!(count.get(), READS_IN_TIMEOUT);
    }

    #[test_case(tree(BROWSER, &[LABEL]) ; "another_application")]
    #[test_case(in_window(Some(window(SECOND_EDITOR_WINDOW, EDITOR, None)), &[LABEL]) ; "another_window_of_the_same_application")]
    #[test_case(in_window(Some(window(SECOND_EDITOR_WINDOW, BROWSER, Some(EDITOR_WINDOW))), &[LABEL]) ; "another_applications_dialog")]
    #[tokio::test(start_paused = true)]
    async fn a_wait_stops_once_another_window_is_active_before_matching(then: Tree) {
        let first = in_window(Some(window(EDITOR_WINDOW, EDITOR, None)), &[]);
        let (read, count) = reads(vec![first, then]);

        let waited = wait_for(read, never_taken, wait(TIMEOUT_SECS))
            .await
            .unwrap();

        assert_eq!(waited.found, None);
        assert_eq!(waited.reason.as_deref(), Some(WAIT_WINDOW_CHANGED));
        assert_eq!(count.get(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_finds_the_element_in_a_dialog_of_its_window() {
        let first = in_window(Some(window(EDITOR_WINDOW, EDITOR, None)), &[]);
        let dialog = window(SECOND_EDITOR_WINDOW, EDITOR, Some(EDITOR_WINDOW));
        let (read, _) = reads(vec![first, in_window(Some(dialog), &[LABEL])]);

        let waited = wait_for(read, never_taken, wait(TIMEOUT_SECS))
            .await
            .unwrap();

        assert_eq!(waited.found.unwrap().label, LABEL);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_begun_without_an_active_window_waits_in_the_first_one() {
        let (read, _) = reads(vec![in_window(None, &[]), tree(EDITOR, &[LABEL])]);

        let waited = wait_for(read, never_taken, wait(TIMEOUT_SECS))
            .await
            .unwrap();

        assert_eq!(waited.found.unwrap().label, LABEL);
    }

    #[tokio::test(start_paused = true)]
    async fn a_takeover_stops_the_wait() {
        let (read, count) = reads(vec![tree(EDITOR, &[OTHER_LABEL]), tree(EDITOR, &[LABEL])]);
        let taken = {
            let count = Rc::clone(&count);
            move || count.get() > 0
        };

        let waited = wait_for(read, taken, wait(TIMEOUT_SECS)).await.unwrap();

        assert_eq!(waited.found, None);
        assert_eq!(waited.reason.as_deref(), Some(WAIT_TOOK_CONTROL));
        assert_eq!(count.get(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn an_element_off_the_screen_is_never_found() {
        let mut off = tree(EDITOR, &[]);
        off.elements.push(element(0, LABEL, OFF_SCREEN));
        let (read, _) = reads(vec![off]);

        let waited = wait_for(read, never_taken, wait(TIMEOUT_SECS))
            .await
            .unwrap();

        assert_eq!(waited.reason.as_deref(), Some(WAIT_TIMED_OUT));
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_cut_short_to_the_end_claims_no_match() {
        let (read, _) = reads(vec![cut(&[LABEL])]);

        let waited = wait_for(read, never_taken, wait(TIMEOUT_SECS))
            .await
            .unwrap();

        assert_eq!(waited.found, None);
        assert_eq!(waited.reason.as_deref(), Some(WAIT_CUT));
        assert_eq!(waited.waited_ms, TIMEOUT_SECS * MILLIS_PER_SEC);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_goes_on_past_a_read_cut_short() {
        let (read, count) = reads(vec![cut(&[LABEL]), tree(EDITOR, &[LABEL])]);

        let waited = wait_for(read, never_taken, wait(TIMEOUT_SECS))
            .await
            .unwrap();

        assert_eq!(waited.found.unwrap().label, LABEL);
        assert_eq!(count.get(), 2);
    }

    fn cut(labels: &[&str]) -> Tree {
        Tree {
            truncated: true,
            ..tree(EDITOR, labels)
        }
    }

    #[test_case(0 ; "zero")]
    #[test_case(MAX_WAIT_SECS + 1 ; "past_the_longest")]
    #[tokio::test(start_paused = true)]
    async fn a_wait_outside_its_bounds_is_refused_unread(seconds: u64) {
        let (read, count) = reads(vec![tree(EDITOR, &[LABEL])]);

        let refused = wait_for(read, never_taken, wait(seconds)).await;

        assert!(matches!(
            refused,
            Err(ComputerRefusal::Request {
                status: StatusCode::BAD_REQUEST,
                ..
            })
        ));
        assert_eq!(count.get(), 0);
    }

    #[test]
    fn the_helper_runs_by_itself_in_a_controlled_environment() {
        let Command::Argv(argv) = helper_command(HELPER.to_owned(), &[]) else {
            panic!("the helper runs as an argument vector");
        };
        assert_eq!(argv, [SHELL, "-c", HELPER_SCRIPT, HELPER]);
        assert!(HELPER_SCRIPT.starts_with("exec /usr/bin/env -i PATH=/usr/bin:/bin "));
        assert!(!HELPER_SCRIPT.contains("PYTHON"));
    }

    #[cfg(unix)]
    #[test_case(&[] ; "none")]
    #[test_case(&[WINDOWS_FLAG] ; "the_window_list")]
    #[test_case(&[WINDOWS_FLAG, SPACED_ARGUMENT] ; "one_with_a_space")]
    fn the_helper_is_given_the_arguments_it_was_asked_with(args: &[&str]) {
        let folder = TempDir::new().unwrap();
        let script = folder.path().join(ECHO_SCRIPT_NAME);
        fs::write(&script, ECHO_SCRIPT).unwrap();
        fs::set_permissions(&script, Permissions::from_mode(EXECUTABLE)).unwrap();
        let Command::Argv(argv) = helper_command(script.display().to_string(), args) else {
            panic!("the helper runs as an argument vector");
        };

        let ran = Process::new(&argv[0]).args(&argv[1..]).output().unwrap();

        assert!(ran.status.success());
        let given: Vec<String> = String::from_utf8(ran.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(given, args);
    }

    fn guard(role: &str, states: Vec<&'static str>) -> Guard {
        let element = element(0, LABEL, BUTTON);
        Guard {
            id: "e1".to_owned(),
            native: element.native,
            toplevel: element.toplevel,
            role: role.to_owned(),
            fingerprint: element.fingerprint,
            states,
            bounds: BUTTON,
            center: (50, 22),
        }
    }

    #[test_case(ElementOp::Type, Some(TYPED), guard(ROLE, vec![]), NOT_EDITABLE ; "type_into_a_button")]
    #[test_case(ElementOp::Click, None, guard(ROLE, vec![DISABLED]), ELEMENT_DISABLED ; "click_a_disabled_button")]
    #[test_case(ElementOp::Type, Some(TYPED), guard(ROLE, vec![EDITABLE, DISABLED]), ELEMENT_DISABLED ; "type_into_a_disabled_field")]
    #[test_case(ElementOp::TypeFocused, Some(TYPED), guard(ROLE, vec![EDITABLE, DISABLED]), ELEMENT_DISABLED ; "type_focused_into_a_disabled_field")]
    fn input_an_element_cannot_take_is_refused(
        op: ElementOp,
        text: Option<&str>,
        guard: Guard,
        expected: &str,
    ) {
        let refused = planned(op, text, &guard);
        assert!(matches!(
            refused,
            Err(ComputerRefusal::Request { status: StatusCode::BAD_REQUEST, message }) if message == expected
        ));
    }

    #[test_case(guard(ROLE, vec![EDITABLE]) ; "editable")]
    #[test_case(guard(TERMINAL_ROLE, vec![]) ; "terminal")]
    fn typing_clicks_then_types_into_a_field_or_a_terminal(guard: Guard) {
        let planned = planned(ElementOp::Type, Some(TYPED), &guard).unwrap();
        assert!(planned.click.is_some_and(|(click, _)| !click.is_empty()));
        assert!(planned.keys.is_some_and(|keys| !keys.is_empty()));
    }

    #[test]
    fn typing_into_the_focused_element_plans_no_click() {
        let planned = planned(
            ElementOp::TypeFocused,
            Some(TYPED),
            &guard(ROLE, vec![EDITABLE]),
        )
        .unwrap();
        assert!(planned.click.is_none());
        assert!(planned.keys.is_some_and(|keys| !keys.is_empty()));
    }

    #[test]
    fn a_takeover_while_the_input_went_out_says_some_may_have_reached_the_desktop() {
        let failure = SendFailure {
            error: DesktopError::TookControl,
            maybe_sent: true,
        };

        let acted = first_send_failed(failure).unwrap();

        assert_eq!(acted.result, ActResult::SentEffectUnknown);
        assert_eq!(acted.reason.as_deref(), Some(TOOK_CONTROL_MID_INPUT));
    }

    fn effect(changed: Option<bool>, note: Option<&'static str>) -> Effect {
        Effect {
            changed,
            changed_near: None,
            note,
            settled: true,
            screenshot: None,
            screenshot_error: None,
        }
    }

    fn caret() -> Effect {
        effect(None, Some(CARET_SIZED))
    }

    #[test_case(caret(), None, ActResult::Unchanged, Some(CARET_SIZED) ; "a_caret_sized_click")]
    #[test_case(caret(), Some(effect(Some(true), None)), ActResult::Changed, None ; "a_caret_sized_click_then_typing_that_changed_more")]
    #[test_case(caret(), Some(effect(Some(false), None)), ActResult::Unchanged, Some(CARET_SIZED) ; "a_caret_sized_click_then_typing_that_changed_nothing")]
    #[test_case(effect(Some(false), None), Some(caret()), ActResult::Unchanged, Some(CARET_SIZED) ; "a_click_that_changed_nothing_then_caret_sized_typing")]
    #[test_case(effect(None, None), Some(caret()), ActResult::SentEffectUnknown, Some(EFFECT_UNKNOWN) ; "a_click_whose_effect_is_unknown_then_caret_sized_typing")]
    fn an_act_answers_how_it_ended_from_what_its_click_and_typing_changed(
        click: Effect,
        typing: Option<Effect>,
        result: ActResult,
        reason: Option<&str>,
    ) {
        let effect = match typing {
            Some(typing) => both(click, typing),
            None => click,
        };

        let acted = sent(effect, TYPED.len());

        assert_eq!(acted.result, result);
        assert_eq!(acted.reason.as_deref(), reason);
    }

    #[test]
    fn a_refusal_before_any_input_stays_a_refusal() {
        let failure = SendFailure {
            error: DesktopError::UserHolds,
            maybe_sent: false,
        };

        let refused = first_send_failed(failure);

        assert!(matches!(
            refused,
            Err(ComputerRefusal::Desktop(DesktopError::UserHolds))
        ));
    }
}
