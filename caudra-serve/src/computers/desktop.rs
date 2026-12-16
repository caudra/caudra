//! The desktop calls of a session's `computer` module: screenshots, and pointer and keyboard
//! input over the computer's VNC session, which take screenshot pixels and refuse a screenshot
//! the screen no longer matches, and the clipboard through `xclip` as the image's user.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::tools::native::computer::wire::{
    AgentRequest, ClipboardReply, MAX_CLIPBOARD_BYTES, PointerButton, ScreenshotReply,
};
use caudra_computer::backend::{Command, ExecEvent, ExecSpec, ProcessSpec};
use caudra_computer::desktop::input::{self, Button, Point};
use caudra_computer::desktop::{DesktopTarget, keys};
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

/// Answers one of the desktop calls.
pub(super) async fn answer(
    service: &ComputerService,
    request: AgentRequest,
    expected: Option<ComputerId>,
) -> Result<Value, ComputerRefusal> {
    let name = match request.computer() {
        Some(name) => name.to_owned(),
        None => return Err(not_a_desktop_call(&request)),
    };
    let target = service
        .computers()
        .await?
        .desktop(&name, expected.as_ref())
        .await?;
    let desktops = service.desktops();
    let point = |id: &str, x: u32, y: u32| desktops.point(&target, id, x, y);
    let inputs = match request {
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
            return clipboard(service, &name, &target, expected, text).await;
        }
        AgentRequest::Click {
            x,
            y,
            screenshot_id,
            button,
            ..
        } => input::click(point(&screenshot_id, x, y)?, button_of(button), 1),
        AgentRequest::DoubleClick {
            x,
            y,
            screenshot_id,
            button,
            ..
        } => input::click(point(&screenshot_id, x, y)?, button_of(button), DOUBLE),
        AgentRequest::Move {
            x,
            y,
            screenshot_id,
            ..
        } => input::moved(point(&screenshot_id, x, y)?),
        AgentRequest::Drag {
            x,
            y,
            to_x,
            to_y,
            screenshot_id,
            button,
            ..
        } => {
            let from: Point = point(&screenshot_id, x, y)?;
            input::drag(from, point(&screenshot_id, to_x, to_y)?, button_of(button))
        }
        AgentRequest::Scroll {
            x,
            y,
            screenshot_id,
            dx,
            dy,
            ..
        } => input::scroll(point(&screenshot_id, x, y)?, dx, dy),
        AgentRequest::Type { text, .. } => keys::typed(&text).map_err(desktop_error)?,
        AgentRequest::Key { keys: pressed, .. } => keys::combos(&pressed).map_err(desktop_error)?,
        other => return Err(not_a_desktop_call(&other)),
    };
    let sent = inputs.len();
    desktops.send(&target, inputs).await?;
    Ok(json!({ "sent": sent }))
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

/// Sets the clipboard to `text`, or reads it when `text` is unset, with `xclip` on the
/// desktop's display as the image's user.
async fn clipboard(
    service: &ComputerService,
    name: &str,
    target: &DesktopTarget,
    expected: Option<ComputerId>,
    text: Option<String>,
) -> Result<Value, ComputerRefusal> {
    let mut env = vec![(DISPLAY_VAR.to_owned(), target.display())];
    if let Some(home) = &target.home {
        env.push((
            XAUTHORITY_VAR.to_owned(),
            format!("{home}/{XAUTHORITY_FILE}"),
        ));
    }
    let script = match &text {
        Some(text) if text.len() > MAX_CLIPBOARD_BYTES => {
            return Err(ComputerRefusal::ClipboardTooLarge(text.len()));
        }
        Some(text) => {
            env.push((CLIPBOARD_VAR.to_owned(), text.clone()));
            SET_CLIPBOARD
        }
        None => GET_CLIPBOARD,
    };
    let spec = ExecSpec {
        command: Command::Shell(script.to_owned()),
        process: ProcessSpec {
            cwd: None,
            env,
            user: None,
        },
        timeout: Some(CLIPBOARD_TIMEOUT),
    };
    let computers = service.computers().await?;
    let (stdout, code) = bounded_run(computers, name.to_owned(), spec, expected).await?;
    match (text, code) {
        (Some(text), Some(0)) => Ok(json!({ "bytes": text.len() })),
        (Some(_), code) => Err(ComputerRefusal::Clipboard(match code {
            Some(code) => format!("xclip exited with {code}"),
            None => "xclip ended without an exit code".to_owned(),
        })),
        (None, _) => {
            let truncated = stdout.len() > MAX_CLIPBOARD_BYTES;
            let kept = &stdout[..stdout.len().min(MAX_CLIPBOARD_BYTES)];
            let text = match std::str::from_utf8(kept) {
                Ok(text) => text.to_owned(),
                Err(error) if truncated && error.error_len().is_none() => {
                    String::from_utf8_lossy(&kept[..error.valid_up_to()]).into_owned()
                }
                Err(_) => String::from_utf8_lossy(kept).into_owned(),
            };
            Ok(json!(ClipboardReply { text, truncated }))
        }
    }
}

/// Runs `spec` for at most [`CLIPBOARD_TIMEOUT`], keeping one byte more of its output than a
/// clipboard answers, and killing it once it wrote that much.
async fn bounded_run(
    computers: Arc<Computers>,
    name: String,
    spec: ExecSpec,
    expected: Option<ComputerId>,
) -> Result<(Vec<u8>, Option<i32>), ComputerRefusal> {
    let mut run = Running(Some(started_run(computers, name, spec, expected).await?));
    let mut stdout = Vec::new();
    let mut code = None;
    let read = time::timeout(CLIPBOARD_TIMEOUT, async {
        while stdout.len() <= MAX_CLIPBOARD_BYTES
            && let Some(event) = run.next().await.map_err(RegistryError::Backend)?
        {
            match event {
                ExecEvent::Stdout(chunk) => stdout.extend_from_slice(&chunk),
                ExecEvent::Stderr(_) => {}
                ExecEvent::Exited(exited) => code = Some(exited),
            }
        }
        Ok::<_, ComputerRefusal>(())
    })
    .await;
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
    stdout.truncate(MAX_CLIPBOARD_BYTES + 1);
    Ok((stdout, code))
}
