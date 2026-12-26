//! The desktop calls of a session's `computer` module: screenshots, and pointer and keyboard
//! input over the computer's VNC session, which take screenshot pixels and refuse a screenshot
//! the screen no longer matches, and the clipboard through `xclip` as the image's user.

use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::tools::native::computer::wire::{
    AgentRequest, ClipboardReply, ControlReply, HoldState, InputReply, MAX_CLIPBOARD_BYTES,
    PointerButton, PreviewReply, ScreenshotReply,
};
use caudra_browser::codrive::RunEvent;
use caudra_computer::backend::{Command, ExecEvent, ExecSpec, ProcessSpec};
use caudra_computer::desktop::control::{
    AgentCursor, Control, GuestWrite, HoldEnd, HoldError, Owner,
};
use caudra_computer::desktop::input::{self, Button, Input, Point};
use caudra_computer::desktop::shots::DEFAULT_MAX_DIMENSION;
use caudra_computer::desktop::{
    Act, DesktopError, DesktopTarget, Desktops, Effect, Screenshot, Viewing, keys,
};
use caudra_computer::registry::{Computers, RegistryError};
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde_json::{Value, json};
use tokio::pin;
use tokio::time::{self, Instant};

use super::agent::{Caller, Running, started_run};
use super::observe;
use super::windows::{Listed, after_shot, landed, shot_reply};
use super::{ComputerRefusal, ComputerService};

const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(10);
const CLIPBOARD_VAR: &str = "CAUDRA_CLIPBOARD";
pub(super) const SET_CLIPBOARD: &str =
    r#"printf %s "$CAUDRA_CLIPBOARD" | xclip -selection clipboard -i >/dev/null 2>&1"#;
/// An empty clipboard makes `xclip` fail, which reads as no text.
pub(super) const GET_CLIPBOARD: &str = "xclip -selection clipboard -o 2>/dev/null; true";
const DISPLAY_VAR: &str = "DISPLAY";
const XAUTHORITY_VAR: &str = "XAUTHORITY";
const XAUTHORITY_FILE: &str = ".Xauthority";
const DOUBLE: u8 = 2;
/// How long one `await_hand_back` call waits before answering that the hold still waits.
const HAND_BACK_SLICE: Duration = Duration::from_secs(30);
/// How long one `await_control` call waits before answering that the user has not taken the
/// desktop.
const CONTROL_SLICE: Duration = Duration::from_secs(30);
/// Why a desktop call waiting for approval was withdrawn.
pub(super) const WITHDRAWN_USER_HOLDS: &str =
    "The user holds the desktop. Ask for it with handoff, which waits until they hand it back.";
pub(super) const WITHDRAWN_TOOK_CONTROL: &str = "The user took control of the desktop while this call waited for approval, so it was not made. Take a new screenshot once they hand it back.";
pub(super) const WITHDRAWN_STOPPED: &str =
    "The computer stopped while this call waited for approval, so it was not made.";
const CLICK: &str = "click";
const DOUBLE_CLICK: &str = "doubleClick";
const MOVE: &str = "move";
const DRAG: &str = "drag";
const SCROLL: &str = "scroll";
pub(super) const CLIPBOARD_NUL: &str = "clipboard text cannot hold a NUL character";
pub(super) const CLIPBOARD_NOT_HELD: &str =
    "The desktop's clipboard works only while you control the desktop.";
pub(super) const RESIZE_NOT_HELD: &str = "Take over the desktop to change its size.";

/// Answers one of the desktop calls of `caller`, whose input the user taking the desktop since
/// its control generation refuses, and the co-drive's admission and the run's apps check again
/// once it holds the desktop's input.
pub(super) async fn answer(
    service: &ComputerService,
    request: AgentRequest,
    caller: Caller<'_>,
) -> Result<Value, ComputerRefusal> {
    let Caller {
        expected,
        boot,
        control,
        session,
        permit,
        apps,
        ..
    } = caller;
    let name = match request.computer() {
        Some(name) => name.to_owned(),
        None => return Err(not_a_desktop_call(&request)),
    };
    let computers = service.computers().await?;
    let target = computers.desktop_at(&name, expected.as_ref(), boot).await?;
    let desktops = service.desktops();
    match request {
        AgentRequest::Screenshot {
            max_dimension,
            fresh,
            reask,
            ..
        } => {
            let listed = Listed {
                computers,
                name,
                target: target.clone(),
                expected,
                boot,
            };
            let flight = match reask {
                true => None,
                false => service.windows().start(listed),
            };
            let shot = desktops
                .screenshot(&target, session, max_dimension, fresh)
                .await?;
            let listing = landed(flight).await;
            let titled = apps.map(|_| Vec::new());
            let viewing = Viewing {
                session,
                run: None,
                advance: true,
                compact: false,
                titled: titled.as_deref(),
            };
            Ok(json!(shot_reply(desktops, &target, shot, listing, viewing)))
        }
        AgentRequest::Desktop { .. } => {
            let geometry = desktops.geometry(&target).await?;
            Ok(json!({
                "computer": target.computer.to_string(),
                "width": geometry.width,
                "height": geometry.height,
            }))
        }
        AgentRequest::Clipboard { text, .. } => {
            if let Some(permit) = permit {
                permit.recheck()?;
                permit.mark_sent();
            }
            let claim = desktops
                .controls()
                .claim(target.computer, control)
                .map_err(DesktopError::from)?;
            let answer = match text {
                Some(text) => {
                    let write = claim.guest_write().map_err(DesktopError::from)?;
                    set_clipboard(
                        computers,
                        &name,
                        &target,
                        expected,
                        boot,
                        text,
                        Some(&write),
                    )
                    .await?
                }
                // A read the user took the desktop during still ran `xclip -o` in the guest,
                // and its text is dropped below.
                None => json!(read_clipboard(computers, &name, &target, expected, boot).await?),
            };
            match claim.lost() {
                true => Err(DesktopError::TookControl.into()),
                false => Ok(answer),
            }
        }
        request => {
            let (act, screenshot) = act(desktops, &target, session, &request)?;
            let sent = act.inputs.len();
            let max = screenshot.then_some(DEFAULT_MAX_DIMENSION);
            let serial = desktops.serialize(&target).await;
            if let Some(permit) = permit {
                permit.recheck()?;
            }
            let pid = match observe::outside_apps(
                Arc::clone(&computers),
                &name,
                &target,
                expected,
                boot,
                apps,
            )
            .await
            {
                Ok(pid) => pid,
                Err(reason) => return Ok(json!(observe::stale(reason))),
            };
            let listed = Listed {
                computers,
                name,
                target: target.clone(),
                expected,
                boot,
            };
            let (screenshot, started) = after_shot(service.windows(), listed, max);
            let send =
                desktops.send_serialized(&serial, &target, session, act, control, screenshot);
            let mut effect = match permit {
                Some(permit) => permit.sending(send).await,
                None => send.await,
            }
            .map_err(|failure| failure.error)?;
            drop(serial);
            let shot = effect.screenshot.take();
            let mut reply = input_reply(effect, sent);
            if let Some(shot) = shot {
                let titled: Option<Vec<u32>> = apps.map(|_| pid.into_iter().collect());
                let viewing = Viewing {
                    session,
                    run: None,
                    advance: true,
                    compact: true,
                    titled: titled.as_deref(),
                };
                let listing = landed(started.take()).await;
                reply.screenshot = Some(shot_reply(desktops, &target, shot, listing, viewing));
            }
            Ok(json!(reply))
        }
    }
}

/// The input pointer or key call `request` of agent `session` sends, aimed into its screenshot,
/// and whether it asks for a screenshot once the input settled.
fn act(
    desktops: &Desktops,
    target: &DesktopTarget,
    session: &str,
    request: &AgentRequest,
) -> Result<(Act, bool), ComputerRefusal> {
    let aimed = |id: &str,
                 points: &[(u32, u32)],
                 action: &'static str,
                 inputs: &dyn Fn(&[Point]) -> Vec<Input>| {
        let aim = desktops.aim(target, session, id)?;
        let targets = points
            .iter()
            .map(|&(x, y)| aim.point(x, y))
            .collect::<Result<Vec<Point>, _>>()?;
        Ok::<_, ComputerRefusal>(Act {
            inputs: inputs(&targets),
            aim: Some(aim),
            cursor: targets.last().map(|&(x, y)| AgentCursor { x, y, action }),
            targets,
        })
    };
    Ok(match request {
        AgentRequest::Click {
            x,
            y,
            screenshot_id,
            button,
            screenshot,
            ..
        } => {
            let click = |at: &[Point]| input::click(at[0], button_of(*button), 1);
            (
                aimed(screenshot_id, &[(*x, *y)], CLICK, &click)?,
                *screenshot,
            )
        }
        AgentRequest::DoubleClick {
            x,
            y,
            screenshot_id,
            button,
            screenshot,
            ..
        } => {
            let click = |at: &[Point]| input::click(at[0], button_of(*button), DOUBLE);
            (
                aimed(screenshot_id, &[(*x, *y)], DOUBLE_CLICK, &click)?,
                *screenshot,
            )
        }
        AgentRequest::Move {
            x,
            y,
            screenshot_id,
            screenshot,
            ..
        } => {
            let moved = |at: &[Point]| input::moved(at[0]);
            (
                aimed(screenshot_id, &[(*x, *y)], MOVE, &moved)?,
                *screenshot,
            )
        }
        AgentRequest::Drag {
            x,
            y,
            to_x,
            to_y,
            screenshot_id,
            button,
            screenshot,
            ..
        } => {
            let drag = |at: &[Point]| input::drag(at[0], at[1], button_of(*button));
            let ends = [(*x, *y), (*to_x, *to_y)];
            (aimed(screenshot_id, &ends, DRAG, &drag)?, *screenshot)
        }
        AgentRequest::Scroll {
            x,
            y,
            screenshot_id,
            dx,
            dy,
            screenshot,
            ..
        } => {
            let scroll = |at: &[Point]| input::scroll(at[0], *dx, *dy);
            (
                aimed(screenshot_id, &[(*x, *y)], SCROLL, &scroll)?,
                *screenshot,
            )
        }
        AgentRequest::Type {
            text, screenshot, ..
        } => (
            Act::untargeted(keys::typed(text).map_err(desktop_error)?),
            *screenshot,
        ),
        AgentRequest::Key {
            keys: pressed,
            screenshot,
            ..
        } => (
            Act::untargeted(keys::combos(pressed).map_err(desktop_error)?),
            *screenshot,
        ),
        other => return Err(not_a_desktop_call(other)),
    })
}

/// Answers what the approval card of agent `session`'s desktop input `request` shows: the screen
/// around its target in its screenshot, with a marker, or the keys it presses.
pub(super) async fn preview(
    service: &ComputerService,
    request: AgentRequest,
    expected: Option<ComputerId>,
    boot: Option<u64>,
    session: &str,
) -> Result<Value, ComputerRefusal> {
    let reply = match &request {
        AgentRequest::Act { .. } => {
            observe::preview(service, &request, expected, boot, session).await?
        }
        AgentRequest::Type { text, .. } => PreviewReply {
            png: None,
            keys: Some(keys::spelled_text(text).map_err(desktop_error)?),
        },
        AgentRequest::Key { keys: pressed, .. } => PreviewReply {
            png: None,
            keys: Some(keys::spelled_combos(pressed).map_err(desktop_error)?),
        },
        pointed => {
            let name = pointed
                .computer()
                .ok_or_else(|| not_a_desktop_call(pointed))?;
            let target = service
                .computers()
                .await?
                .desktop_at(name, expected.as_ref(), boot)
                .await?;
            let desktops = service.desktops();
            let (act, _) = act(desktops, &target, session, pointed)?;
            let aim = act.aim.ok_or_else(|| not_a_desktop_call(pointed))?;
            let png = desktops.preview(&aim, act.targets).await?;
            PreviewReply {
                png: Some(STANDARD.encode(png)),
                keys: None,
            }
        }
    };
    Ok(json!(reply))
}

/// Answers at once when the user holds computer `name`'s desktop or it no longer runs, else once
/// the user took it past control generation `control` or it stopped, or after [`CONTROL_SLICE`]
/// that neither happened.
pub(super) async fn await_control(
    service: &ComputerService,
    name: &str,
    expected: Option<ComputerId>,
    boot: Option<u64>,
    control: u64,
) -> Result<Value, ComputerRefusal> {
    let found = match service.computers().await {
        Ok(computers) => computers
            .desktop_at(name, expected.as_ref(), boot)
            .await
            .map_err(ComputerRefusal::from),
        Err(refusal) => Err(refusal),
    };
    let computer = match found {
        Ok(target) => target.computer,
        Err(refusal) => {
            return Ok(json!(ControlReply {
                took_control: Some(refusal.to_string()),
            }));
        }
    };
    let mut watched = service.desktops().controls().watch(computer);
    let closed = watched.borrow().closed;
    let moved = time::timeout(
        CONTROL_SLICE,
        watched.wait_for(|now| {
            now.generation != control || now.owner == Owner::User || now.closed != closed
        }),
    )
    .await;
    let took_control = match moved {
        Ok(Ok(now)) if now.closed != closed => Some(WITHDRAWN_STOPPED),
        Ok(Ok(now)) if now.generation == control => Some(WITHDRAWN_USER_HOLDS),
        Ok(Ok(_)) => Some(WITHDRAWN_TOOK_CONTROL),
        Ok(Err(_)) => Some(WITHDRAWN_STOPPED),
        Err(_) => None,
    };
    Ok(json!(ControlReply {
        took_control: took_control.map(str::to_owned),
    }))
}

pub(super) fn screenshot_reply(shot: Screenshot) -> ScreenshotReply {
    ScreenshotReply {
        png: shot.png.map(|png| STANDARD.encode(png)),
        unchanged_since: shot.unchanged_since,
        width: shot.width,
        height: shot.height,
        screenshot_id: shot.id,
        desktop: None,
        windows_error: None,
    }
}

/// The input's report once `sent` inputs went out with `effect`.
pub(super) fn input_reply(effect: Effect, sent: usize) -> InputReply {
    InputReply {
        sent,
        changed: effect.changed,
        changed_near: effect.changed_near,
        note: effect.note.map(str::to_owned),
        settled: effect.settled,
        screenshot: effect.screenshot.map(screenshot_reply),
        screenshot_error: effect.screenshot_error,
    }
}

/// Answers the calls that hand the desktop to the user and wait for it back. `session` is the
/// one that waits, which each call needs.
pub(super) async fn hold(
    service: &ComputerService,
    request: AgentRequest,
    expected: Option<ComputerId>,
    boot: Option<u64>,
    session: Option<String>,
) -> Result<Value, ComputerRefusal> {
    let name = match request.computer() {
        Some(name) => name.to_owned(),
        None => return Err(not_a_desktop_call(&request)),
    };
    let session = session
        .filter(|session| !session.is_empty())
        .ok_or(DesktopError::Hold(HoldError::NeedsSession))?;
    let computer = service
        .computers()
        .await?
        .desktop_at(&name, expected.as_ref(), boot)
        .await?
        .computer;
    let controls = service.desktops().controls();
    let ended = |hold, end: Option<HoldEnd>| match end {
        None => HoldState::Waiting { hold },
        Some(HoldEnd::HandedBack(note)) => HoldState::HandedBack { note },
        Some(HoldEnd::Stopped) => HoldState::Stopped,
        Some(HoldEnd::Forgotten) => HoldState::Forgotten,
        Some(HoldEnd::Closed) => HoldState::Closed,
    };
    let state = match request {
        AgentRequest::Handoff { reason, hold, .. } => {
            let hold = controls
                .handoff(computer, &session, reason, hold)
                .map_err(DesktopError::from)?;
            let end = controls
                .await_hand_back(computer, &session, hold, Duration::ZERO)
                .await
                .map_err(DesktopError::from)?;
            ended(hold, end)
        }
        AgentRequest::AwaitHandBack { hold, .. } => {
            let end = controls
                .await_hand_back(computer, &session, hold, HAND_BACK_SLICE)
                .await
                .map_err(DesktopError::from)?;
            ended(hold, end)
        }
        AgentRequest::ForgetWait { hold, .. } => {
            controls
                .forget_wait(computer, &session, hold)
                .map_err(DesktopError::from)?;
            HoldState::Forgotten
        }
        other => return Err(not_a_desktop_call(&other)),
    };
    Ok(json!(state))
}

/// Ends what `session` holds of a computer's desktop and `request` gives back: its wait for the
/// desktop, or its run that drives it. `None` when it holds nothing there. A session may give back
/// the desktop of a computer it may no longer use, since nobody else can drive it until then.
pub(super) async fn give_back(
    service: &ComputerService,
    request: &AgentRequest,
    expected: Option<ComputerId>,
    session: &str,
    lease: Option<u64>,
) -> Result<Option<Value>, ComputerRefusal> {
    let (AgentRequest::ForgetWait { name, .. }
    | AgentRequest::Drive {
        name,
        event: RunEvent::End { .. },
    }) = request
    else {
        return Ok(None);
    };
    let named = match expected {
        Some(computer) => Some(computer),
        None => service.computers().await?.id_of(name).await?,
    };
    let Some(computer) = named else {
        return Ok(None);
    };
    let controls = service.desktops().controls();
    let codrives = service.codrives();
    let waits = controls
        .holds()
        .borrow()
        .get(&computer)
        .is_some_and(|held| held.session == session);
    match request {
        AgentRequest::ForgetWait { hold, .. } if waits => {
            controls
                .forget_wait(computer, session, *hold)
                .map_err(DesktopError::from)?;
            Ok(Some(json!(HoldState::Forgotten)))
        }
        AgentRequest::Drive { event, .. }
            if codrives.driver(computer).as_deref() == Some(session) =>
        {
            codrives.on_run(computer, Some(session.to_owned()), lease, event.clone())?;
            Ok(Some(json!({ "computer": name })))
        }
        _ => Ok(None),
    }
}

fn button_of(button: PointerButton) -> Button {
    match button {
        PointerButton::Left => Button::Left,
        PointerButton::Middle => Button::Middle,
        PointerButton::Right => Button::Right,
    }
}

fn desktop_error(error: keys::KeyError) -> ComputerRefusal {
    ComputerRefusal::Desktop(error.into())
}

fn not_a_desktop_call(request: &AgentRequest) -> ComputerRefusal {
    ComputerRefusal::Request {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        message: format!("{request:?} is not a desktop call"),
    }
}

/// Reads the desktop's clipboard, or sets it to `text`, for the user of a viewer while they hold
/// the desktop at `generation`, the one the viewer was shown. Losing it since ends the call. A
/// write starts in the guest only while they hold it, and their hand-back waits for it to end.
pub(super) async fn user_clipboard(
    service: &ComputerService,
    computer: ComputerId,
    boot: Option<u64>,
    generation: u64,
    text: Option<String>,
) -> Result<ClipboardReply, ComputerRefusal> {
    let not_held = || ComputerRefusal::Request {
        status: StatusCode::CONFLICT,
        message: CLIPBOARD_NOT_HELD.to_owned(),
    };
    let held =
        move |control: &Control| control.owner == Owner::User && control.generation == generation;
    let mut control = service.desktops().controls().watch(computer);
    if !held(&control.borrow_and_update()) {
        return Err(not_held());
    }
    let call = async {
        let (computers, name, target) = named_desktop(service, computer, boot, not_held).await?;
        match text {
            Some(text) => {
                let write = service
                    .desktops()
                    .controls()
                    .user_write(computer, generation)
                    .ok_or_else(not_held)?;
                set_clipboard(
                    computers,
                    &name,
                    &target,
                    Some(computer),
                    boot,
                    text,
                    Some(&write),
                )
                .await?;
                Ok(ClipboardReply {
                    text: String::new(),
                    truncated: false,
                })
            }
            None => read_clipboard(computers, &name, &target, Some(computer), boot).await,
        }
    };
    tokio::select! {
        biased;
        _ = control.wait_for(|control| !held(control)) => Err(not_held()),
        answer = call => answer,
    }
}

/// Gives computer `computer`'s desktop a `width` by `height` screen for the user of a viewer while
/// they hold it at `generation`, the one the viewer was shown.
pub(super) async fn user_resize(
    service: &ComputerService,
    computer: ComputerId,
    boot: Option<u64>,
    generation: u64,
    (width, height): (u16, u16),
) -> Result<(), ComputerRefusal> {
    let not_held = || ComputerRefusal::Request {
        status: StatusCode::CONFLICT,
        message: RESIZE_NOT_HELD.to_owned(),
    };
    let desktops = service.desktops();
    let fence = desktops
        .controls()
        .user_input(computer, false)
        .filter(|fence| {
            fence
                .standing()
                .is_some_and(|control| control.generation == generation)
        })
        .ok_or_else(not_held)?;
    let (_, _, target) = named_desktop(service, computer, boot, not_held).await?;
    let serial = desktops.serialize(&target).await;
    Ok(desktops
        .resize(&serial, &target, width, height, fence)
        .await?)
}

/// Computer `computer`'s registry, name and desktop, refused as `gone` says once it is no longer
/// there.
async fn named_desktop(
    service: &ComputerService,
    computer: ComputerId,
    boot: Option<u64>,
    gone: impl FnOnce() -> ComputerRefusal,
) -> Result<(Arc<Computers>, String, DesktopTarget), ComputerRefusal> {
    let computers = service.computers().await?;
    let name = computers
        .list()
        .await?
        .into_iter()
        .find(|listed| listed.record.id == computer)
        .map(|listed| listed.record.name)
        .ok_or_else(gone)?;
    let target = computers.desktop_at(&name, Some(&computer), boot).await?;
    Ok((computers, name, target))
}

/// Sets the clipboard of the desktop to `text` with `xclip` as the image's user, killing it once
/// the user's input stops waiting for the agent's `write`.
async fn set_clipboard(
    computers: Arc<Computers>,
    name: &str,
    target: &DesktopTarget,
    expected: Option<ComputerId>,
    boot: Option<u64>,
    text: String,
    write: Option<&GuestWrite>,
) -> Result<Value, ComputerRefusal> {
    if text.len() > MAX_CLIPBOARD_BYTES {
        return Err(ComputerRefusal::ClipboardTooLarge(text.len()));
    }
    if text.contains('\0') {
        return Err(ComputerRefusal::Request {
            status: StatusCode::BAD_REQUEST,
            message: CLIPBOARD_NUL.to_owned(),
        });
    }
    let mut spec = xclip(target, SET_CLIPBOARD);
    spec.process
        .env
        .push((CLIPBOARD_VAR.to_owned(), text.clone()));
    let (_, code) = xclip_ran(computers, name, spec, expected, boot, write).await?;
    match code {
        Some(0) => Ok(json!({ "bytes": text.len() })),
        Some(code) => Err(ComputerRefusal::Clipboard(format!(
            "xclip exited with {code}"
        ))),
        None => Err(ComputerRefusal::Clipboard(
            "xclip ended without an exit code".to_owned(),
        )),
    }
}

/// Reads the clipboard of the desktop with `xclip` as the image's user.
async fn read_clipboard(
    computers: Arc<Computers>,
    name: &str,
    target: &DesktopTarget,
    expected: Option<ComputerId>,
    boot: Option<u64>,
) -> Result<ClipboardReply, ComputerRefusal> {
    let spec = xclip(target, GET_CLIPBOARD);
    let (stdout, _) = xclip_ran(computers, name, spec, expected, boot, None).await?;
    Ok(clipboard_text(&stdout))
}

/// Reads computer `name`'s clipboard as the agent's `clipboard` call does, for tests that drive a
/// real desktop.
#[cfg(debug_assertions)]
pub async fn desktop_clipboard(
    computers: Arc<Computers>,
    name: &str,
) -> Result<ClipboardReply, String> {
    let target = computers
        .desktop(name, None)
        .await
        .map_err(|error| error.to_string())?;
    read_clipboard(computers, name, &target, None, None)
        .await
        .map_err(|error| error.to_string())
}

/// Runs `script` on the desktop's display for at most [`CLIPBOARD_TIMEOUT`].
fn xclip(target: &DesktopTarget, script: &str) -> ExecSpec {
    on_display(target, Command::Shell(script.to_owned()), CLIPBOARD_TIMEOUT)
}

/// Runs `spec` as [`bounded_run`] does for the clipboard, failing once it runs past
/// [`CLIPBOARD_TIMEOUT`].
async fn xclip_ran(
    computers: Arc<Computers>,
    name: &str,
    spec: ExecSpec,
    expected: Option<ComputerId>,
    boot: Option<u64>,
    write: Option<&GuestWrite>,
) -> Result<(Vec<u8>, Option<i32>), ComputerRefusal> {
    let limit = MAX_CLIPBOARD_BYTES;
    bounded_run(computers, name, spec, expected, boot, write, limit)
        .await?
        .ok_or_else(|| {
            ComputerRefusal::Clipboard(format!(
                "xclip did not finish in {} seconds",
                CLIPBOARD_TIMEOUT.as_secs()
            ))
        })
}

/// Runs `command` as the image's user on the desktop's display, for at most `timeout`.
pub(super) fn on_display(target: &DesktopTarget, command: Command, timeout: Duration) -> ExecSpec {
    let mut env = vec![(DISPLAY_VAR.to_owned(), target.display())];
    if let Some(home) = &target.home {
        env.push((
            XAUTHORITY_VAR.to_owned(),
            format!("{home}/{XAUTHORITY_FILE}"),
        ));
    }
    ExecSpec {
        command,
        process: ProcessSpec {
            cwd: None,
            env,
            user: None,
        },
        timeout: Some(timeout),
    }
}

/// The text of clipboard output `read`, at most [`MAX_CLIPBOARD_BYTES`] once its invalid UTF-8
/// is replaced, and truncated when `read` held more or the replacing grew it past that.
fn clipboard_text(read: &[u8]) -> ClipboardReply {
    let mut truncated = read.len() > MAX_CLIPBOARD_BYTES;
    let mut kept = &read[..read.len().min(MAX_CLIPBOARD_BYTES)];
    if truncated
        && let Err(error) = std::str::from_utf8(kept)
        && error.error_len().is_none()
    {
        kept = &kept[..error.valid_up_to()];
    }
    let mut text = String::from_utf8_lossy(kept).into_owned();
    if text.len() > MAX_CLIPBOARD_BYTES {
        text.truncate(text.floor_char_boundary(MAX_CLIPBOARD_BYTES));
        truncated = true;
    }
    ClipboardReply { text, truncated }
}

/// Starts and runs `spec` within its timeout, keeping at most one byte more of its
/// output than `limit`, and killing it once it wrote that much or the user's input stopped waiting
/// for `write`. `None` when it ran past `timeout`, a run that started too late included, which the
/// start then ends.
pub(super) async fn bounded_run(
    computers: Arc<Computers>,
    name: &str,
    spec: ExecSpec,
    expected: Option<ComputerId>,
    boot: Option<u64>,
    write: Option<&GuestWrite>,
    limit: usize,
) -> Result<Option<(Vec<u8>, Option<i32>)>, ComputerRefusal> {
    let deadline = Instant::now() + spec.timeout.unwrap_or_default();
    let cut = async {
        match write {
            Some(write) => write.cut().await,
            None => pending().await,
        }
    };
    pin!(cut);
    let starting = time::timeout_at(
        deadline,
        started_run(
            computers,
            name.to_owned(),
            spec,
            expected,
            boot,
            write.map(GuestWrite::fence),
            None,
        ),
    );
    let started = tokio::select! {
        biased;
        () = &mut cut => return Err(DesktopError::TookControl.into()),
        started = starting => match started {
            Ok(started) => started?,
            Err(_) => return Ok(None),
        },
    };
    let mut run = Running(Some(started));
    let mut stdout = Vec::new();
    let mut code = None;
    let reading = time::timeout_at(deadline, async {
        while stdout.len() <= limit
            && let Some(event) = run.next().await.map_err(RegistryError::Backend)?
        {
            match event {
                ExecEvent::Stdout(chunk) => {
                    let room = limit + 1 - stdout.len();
                    stdout.extend_from_slice(&chunk[..chunk.len().min(room)]);
                }
                ExecEvent::Stderr(_) => {}
                ExecEvent::Exited(exited) => code = Some(exited),
            }
        }
        Ok::<_, ComputerRefusal>(())
    });
    let read = tokio::select! {
        biased;
        () = cut => None,
        read = reading => Some(read),
    };
    let Some(read) = read else {
        run.kill().await;
        return Err(DesktopError::TookControl.into());
    };
    let Ok(read) = read else {
        run.kill().await;
        return Ok(None);
    };
    read?;
    match stdout.len() > limit {
        true => run.kill().await,
        false => run.ended(),
    }
    Ok(Some((stdout, code)))
}
