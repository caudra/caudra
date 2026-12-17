//! The desktop calls of a session's `computer` module: screenshots, and pointer and keyboard
//! input over the computer's VNC session, which take screenshot pixels and refuse a screenshot
//! the screen no longer matches, and the clipboard through `xclip` as the image's user.

use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::tools::native::computer::wire::{
    AgentRequest, ClipboardReply, HoldState, MAX_CLIPBOARD_BYTES, PointerButton, ScreenshotReply,
};
use caudra_computer::backend::{Command, ExecEvent, ExecSpec, ProcessSpec};
use caudra_computer::desktop::control::{AgentCursor, GuestWrite, HoldEnd, HoldError};
use caudra_computer::desktop::input::{self, Button, Point};
use caudra_computer::desktop::{DesktopError, DesktopTarget, keys};
use caudra_computer::registry::{Computers, RegistryError};
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde_json::{Value, json};
use tokio::time;

use super::agent::{Running, started_run};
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
const CLICK: &str = "click";
const DOUBLE_CLICK: &str = "doubleClick";
const MOVE: &str = "move";
const DRAG: &str = "drag";
const SCROLL: &str = "scroll";
pub(super) const CLIPBOARD_NUL: &str = "clipboard text cannot hold a NUL character";

/// Answers one of the desktop calls, whose input the user taking the desktop since `control`
/// refuses.
pub(super) async fn answer(
    service: &ComputerService,
    request: AgentRequest,
    expected: Option<ComputerId>,
    control: Option<u64>,
) -> Result<Value, ComputerRefusal> {
    let name = match request.computer() {
        Some(name) => name.to_owned(),
        None => return Err(not_a_desktop_call(&request)),
    };
    let computers = service.computers().await?;
    let target = computers.desktop(&name, expected.as_ref()).await?;
    let desktops = service.desktops();
    let mut aimed = None;
    let mut aim = |id: &str| {
        let aim = desktops.aim(&target, id)?;
        aimed = Some(aim.geometry().clone());
        Ok::<_, ComputerRefusal>(aim)
    };
    let pointed = |point: Point, action: &'static str| {
        Some(AgentCursor {
            x: point.0,
            y: point.1,
            action,
        })
    };
    let (inputs, cursor) = match request {
        AgentRequest::Screenshot { max_dimension, .. } => {
            let shot = desktops.screenshot(&target, max_dimension).await?;
            return Ok(json!(ScreenshotReply {
                png: STANDARD.encode(&shot.png),
                width: shot.width,
                height: shot.height,
                screenshot_id: shot.id,
            }));
        }
        AgentRequest::Desktop { .. } => {
            let geometry = desktops.geometry(&target).await?;
            return Ok(json!({
                "computer": target.computer.to_string(),
                "width": geometry.width,
                "height": geometry.height,
            }));
        }
        AgentRequest::Clipboard { text, .. } => {
            let claim = desktops
                .controls()
                .claim(target.computer, control)
                .map_err(DesktopError::from)?;
            let answer = match text {
                Some(text) => {
                    let write = claim.guest_write().map_err(DesktopError::from)?;
                    set_clipboard(computers, &name, &target, expected, text, &write).await?
                }
                // A read the user took the desktop during still ran `xclip -o` in the guest,
                // and its text is dropped below.
                None => json!(read_clipboard(computers, &name, &target, expected).await?),
            };
            return match claim.lost() {
                true => Err(DesktopError::TookControl.into()),
                false => Ok(answer),
            };
        }
        AgentRequest::Click {
            x,
            y,
            screenshot_id,
            button,
            ..
        } => {
            let point = aim(&screenshot_id)?.point(x, y)?;
            (
                input::click(point, button_of(button), 1),
                pointed(point, CLICK),
            )
        }
        AgentRequest::DoubleClick {
            x,
            y,
            screenshot_id,
            button,
            ..
        } => {
            let point = aim(&screenshot_id)?.point(x, y)?;
            (
                input::click(point, button_of(button), DOUBLE),
                pointed(point, DOUBLE_CLICK),
            )
        }
        AgentRequest::Move {
            x,
            y,
            screenshot_id,
            ..
        } => {
            let point = aim(&screenshot_id)?.point(x, y)?;
            (input::moved(point), pointed(point, MOVE))
        }
        AgentRequest::Drag {
            x,
            y,
            to_x,
            to_y,
            screenshot_id,
            button,
            ..
        } => {
            let aim = aim(&screenshot_id)?;
            let to = aim.point(to_x, to_y)?;
            (
                input::drag(aim.point(x, y)?, to, button_of(button)),
                pointed(to, DRAG),
            )
        }
        AgentRequest::Scroll {
            x,
            y,
            screenshot_id,
            dx,
            dy,
            ..
        } => {
            let point = aim(&screenshot_id)?.point(x, y)?;
            (input::scroll(point, dx, dy), pointed(point, SCROLL))
        }
        AgentRequest::Type { text, .. } => (keys::typed(&text).map_err(desktop_error)?, None),
        AgentRequest::Key { keys: pressed, .. } => {
            (keys::combos(&pressed).map_err(desktop_error)?, None)
        }
        other => return Err(not_a_desktop_call(&other)),
    };
    let sent = inputs.len();
    desktops
        .send(&target, inputs, aimed, control, cursor)
        .await?;
    Ok(json!({ "sent": sent }))
}

/// Answers the calls that hand the desktop to the user and wait for it back. `session` is the
/// one that waits, which each call needs.
pub(super) async fn hold(
    service: &ComputerService,
    request: AgentRequest,
    expected: Option<ComputerId>,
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
        .desktop(&name, expected.as_ref())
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

/// Sets the clipboard of the desktop to `text` with `xclip` as the image's user, killing it once
/// the user's input stops waiting for `write`.
async fn set_clipboard(
    computers: Arc<Computers>,
    name: &str,
    target: &DesktopTarget,
    expected: Option<ComputerId>,
    text: String,
    write: &GuestWrite,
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
    let (_, code) = bounded_run(computers, name.to_owned(), spec, expected, Some(write)).await?;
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
) -> Result<ClipboardReply, ComputerRefusal> {
    let spec = xclip(target, GET_CLIPBOARD);
    let (stdout, _) = bounded_run(computers, name.to_owned(), spec, expected, None).await?;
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
    read_clipboard(computers, name, &target, None)
        .await
        .map_err(|error| error.to_string())
}

/// Runs `script` on the desktop's display for at most [`CLIPBOARD_TIMEOUT`].
fn xclip(target: &DesktopTarget, script: &str) -> ExecSpec {
    let mut env = vec![(DISPLAY_VAR.to_owned(), target.display())];
    if let Some(home) = &target.home {
        env.push((
            XAUTHORITY_VAR.to_owned(),
            format!("{home}/{XAUTHORITY_FILE}"),
        ));
    }
    ExecSpec {
        command: Command::Shell(script.to_owned()),
        process: ProcessSpec {
            cwd: None,
            env,
            user: None,
        },
        timeout: Some(CLIPBOARD_TIMEOUT),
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

/// Runs `spec` for at most [`CLIPBOARD_TIMEOUT`], keeping at most one byte more of its output
/// than a clipboard answers, and killing it once it wrote that much or the user's input stopped
/// waiting for `write`.
async fn bounded_run(
    computers: Arc<Computers>,
    name: String,
    spec: ExecSpec,
    expected: Option<ComputerId>,
    write: Option<&GuestWrite>,
) -> Result<(Vec<u8>, Option<i32>), ComputerRefusal> {
    let mut run = Running(Some(started_run(computers, name, spec, expected).await?));
    let mut stdout = Vec::new();
    let mut code = None;
    let cut = async {
        match write {
            Some(write) => write.cut().await,
            None => pending().await,
        }
    };
    let reading = time::timeout(CLIPBOARD_TIMEOUT, async {
        while stdout.len() <= MAX_CLIPBOARD_BYTES
            && let Some(event) = run.next().await.map_err(RegistryError::Backend)?
        {
            match event {
                ExecEvent::Stdout(chunk) => {
                    let room = MAX_CLIPBOARD_BYTES + 1 - stdout.len();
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
        return Err(ComputerRefusal::Clipboard(format!(
            "xclip did not finish in {} seconds",
            CLIPBOARD_TIMEOUT.as_secs()
        )));
    };
    read?;
    match stdout.len() > MAX_CLIPBOARD_BYTES {
        true => run.kill().await,
        false => run.ended(),
    }
    Ok((stdout, code))
}
