//! Logins at a terminal: prints each challenge, opens the browser, and reads
//! confirmations and pasted redirects from stdin. `caudra auth login` and
//! the TUI's `/login` both run them.

use std::io::{self, Write};
use std::sync::mpsc;
use std::thread;

use tracing::warn;

use super::{
    Answer, CatalogRefresh, Challenge, FinishedLogin, LoginInput, LoginOptions, LoginRequest,
    PastedLines, Subscription, XaiMethod, begin,
};
use crate::AgentError;
use crate::provider_accounts::LoginCredential;
use crate::providers::xai::auth as xai;

const CONTINUE_PROMPT: &str = "Continue? [y/N] ";
const SIGNED_IN: &str = "Authenticated successfully.";
const ANTHROPIC_SIGNED_IN: &str = "Authenticated with Anthropic successfully.";
const ANTHROPIC_PASTE_HINT: &str =
    "If the redirect cannot reach this process, paste the redirect URL or CODE#STATE.";
const XAI_PASTE_HINT: &str =
    "If the redirect cannot reach this process, paste the complete redirect URL below.";
const NO_KEY_AT_TERMINAL: &str = "a terminal login does not read API keys";
const GROK_CLI_FOUND: &str = "Found official Grok CLI credentials in ~/.grok/auth.json.";
const GROK_CLI_PROMPT: &str = "Use them instead of a new xAI OAuth login? [Y/n] ";
const GROK_CLI_STALE: &str = "Existing credentials could not be refreshed. Starting a new login...";
const XAI_METHOD_PROMPT: &str = "Select [1-2]: ";
const INVALID_XAI_METHOD: &str = "invalid xAI login method";

/// Runs `subscription`'s login at this terminal, with a loopback listener
/// for a browser login and pasted lines racing it.
pub fn login(subscription: Subscription) -> Result<LoginCredential, AgentError> {
    let signed_in = signed_in_line(&subscription);
    let request = LoginRequest::Subscription(subscription);
    if let Some(notice) = request.notice() {
        println!("{notice}");
        if !confirm(CONTINUE_PROMPT)? {
            return Err(AgentError::Cancelled);
        }
    }
    let options = LoginOptions {
        loopback: true,
        notice_accepted: true,
    };
    let pending = begin(request, &options)?;
    let answer = present(pending.request(), pending.challenge())?;
    let finished = pending.attempt(answer)?;
    Ok(announce(&signed_in, finished))
}

/// Offers the Grok CLI's own credentials when it has some, then asks for
/// the login method.
pub fn login_xai() -> Result<LoginCredential, AgentError> {
    if let Some(existing) = xai::grok_cli_credentials() {
        println!("{GROK_CLI_FOUND}");
        let answer = prompt(GROK_CLI_PROMPT)?;
        if answer.is_empty() || answer.to_ascii_lowercase().starts_with('y') {
            match xai::adopt(existing) {
                Ok(finished) => return Ok(announce(SIGNED_IN, finished)),
                Err(e) => {
                    warn!(error = %e, "existing Grok CLI credentials could not be refreshed");
                    println!("{GROK_CLI_STALE}");
                }
            }
        }
    }
    login(Subscription::Xai(select_xai_method()?))
}

fn present(request: &LoginRequest, challenge: &Challenge) -> Result<Answer, AgentError> {
    match challenge {
        Challenge::DeviceCode {
            verification_uri,
            user_code,
            ..
        } => {
            println!("Open this URL in your browser:\n\n  {verification_uri}\n");
            println!("Enter code: {user_code}\n");
            if matches!(
                request,
                LoginRequest::Subscription(Subscription::Copilot(_))
            ) {
                open_browser(verification_uri);
            }
            println!("Waiting for authorization...");
            Ok(Answer::Input(LoginInput::Wait))
        }
        Challenge::Paste {
            authorize_url,
            redirect_uri,
            ..
        } => {
            println!("Open this URL in your browser:\n\n  {authorize_url}\n");
            open_browser(authorize_url);
            let (provider, hint) = match request {
                LoginRequest::Subscription(Subscription::Xai(_)) => ("xAI", XAI_PASTE_HINT),
                _ => ("Anthropic", ANTHROPIC_PASTE_HINT),
            };
            println!("Waiting for {provider} OAuth callback on {redirect_uri}...");
            println!("{hint}");
            Ok(Answer::Lines(PastedLines::new(
                spawn_line_reader(),
                |error| eprintln!("Ignored OAuth callback: {error}"),
            )))
        }
        Challenge::ApiKey { .. } => Err(config_error(NO_KEY_AT_TERMINAL)),
    }
}

fn signed_in_line(subscription: &Subscription) -> String {
    match subscription {
        Subscription::Anthropic => ANTHROPIC_SIGNED_IN.into(),
        Subscription::OpenAi | Subscription::Xai(_) => SIGNED_IN.into(),
        Subscription::Copilot(account) => format!(
            "Authenticated with {} ({}).",
            account.identity().display_name(),
            account.host()
        ),
    }
}

fn announce(signed_in: &str, finished: FinishedLogin) -> LoginCredential {
    println!("{signed_in}");
    match finished.catalog {
        Some(CatalogRefresh::Loaded(models)) => {
            println!("Loaded {models} models from your xAI catalog.");
        }
        Some(CatalogRefresh::Fallback) => println!(
            "Login succeeded, but the model catalog could not be refreshed; using the curated fallback."
        ),
        None => {}
    }
    finished.credential
}

fn select_xai_method() -> Result<XaiMethod, AgentError> {
    let default_device = xai::prefer_device();
    println!("xAI login method:");
    if default_device {
        println!("  1. Browser login");
        println!("  2. Device code login (recommended for this session)");
    } else {
        println!("  1. Browser login (default)");
        println!("  2. Device code login (remote/headless)");
    }
    match prompt(XAI_METHOD_PROMPT)?.as_str() {
        "" if default_device => Ok(XaiMethod::Device),
        "" | "1" | "browser" => Ok(XaiMethod::Browser),
        "2" | "device" => Ok(XaiMethod::Device),
        _ => Err(config_error(INVALID_XAI_METHOD)),
    }
}

fn open_browser(url: &str) {
    if let Err(error) = open::that(url) {
        warn!(%error, "failed to open browser");
    }
}

fn confirm(message: &str) -> Result<bool, AgentError> {
    Ok(matches!(
        prompt(message)?.to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn prompt(message: &str) -> Result<String, AgentError> {
    print!("{message}");
    io::stdout()
        .flush()
        .map_err(|error| config_error(format!("prompt: {error}")))?;
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|error| config_error(format!("prompt: {error}")))?;
    Ok(line.trim().to_string())
}

/// Every non-empty line typed on stdin, read on a thread of its own so a
/// wait can race it.
fn spawn_line_reader() -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        loop {
            let mut line = String::new();
            match io::stdin().read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    let pasted = line.trim().to_string();
                    if !pasted.is_empty() && sender.send(pasted).is_err() {
                        return;
                    }
                }
            }
        }
    });
    receiver
}

fn config_error(message: impl Into<String>) -> AgentError {
    AgentError::Config {
        message: message.into(),
    }
}
