//! This machine's glab login, read on demand and never saved or logged.

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::process::Command;
use std::time::Duration;

use caudra_terminal_host::bounded_process::{self, ProcessError};

use super::{OAUTH_FIELD, TOKEN_FIELD};
use crate::IntegrationError;
use crate::connection::{Credential, Host, Secret};

pub(super) const GLAB: &str = "glab";
const CONFIG_GET: [&str; 2] = ["config", "get"];
const HOST_FLAG: &str = "--host";
const TOKEN_KEY: &str = "token";
const OAUTH_KEY: &str = "is_oauth2";
const OAUTH_SET: &str = "true";
/// Checking the login makes glab refresh an expired OAuth token first.
const STATUS_ARGS: [&str; 3] = ["auth", "status", "--hostname"];
const PROMPT_VAR: &str = "GLAB_NO_PROMPT";
const PROMPT_OFF: &str = "true";
const TIMEOUT: Duration = Duration::from_secs(10);
const NO_GLAB: &str = "The glab command is not installed on the machine running the server";

/// The token `glab config get token` prints for `host`, marked as OAuth
/// when glab signed in through OAuth.
pub(super) fn glab_credential(
    program: &OsStr,
    host: &Host,
) -> Result<Credential, IntegrationError> {
    let oauth = config(program, host, OAUTH_KEY)? == OAUTH_SET;
    if oauth {
        run(
            program,
            &[STATUS_ARGS.as_slice(), &[host.as_str()]].concat(),
        )?;
    }
    let token = config(program, host, TOKEN_KEY)?;
    if token.is_empty() {
        return Err(IntegrationError::Unauthorized(format!(
            "The glab command is not signed in to {host}, so run glab auth login --hostname {host}"
        )));
    }
    let mut fields = vec![(TOKEN_FIELD.to_owned(), Secret::new(token))];
    if oauth {
        fields.push((OAUTH_FIELD.to_owned(), Secret::new(OAUTH_SET.to_owned())));
    }
    Ok(Credential::new(fields.into_iter().collect()))
}

/// What glab holds for `key` on `host`, empty when it holds nothing.
fn config(program: &OsStr, host: &Host, key: &str) -> Result<String, IntegrationError> {
    let args = [CONFIG_GET.as_slice(), &[key, HOST_FLAG, host.as_str()]].concat();
    let finished = run(program, &args)?;
    if !finished.status.success() {
        return Ok(String::new());
    }
    Ok(String::from_utf8(finished.stdout)
        .unwrap_or_default()
        .trim()
        .to_owned())
}

fn run(program: &OsStr, args: &[&str]) -> Result<bounded_process::Finished, IntegrationError> {
    let mut command = Command::new(program);
    command.args(args).env(PROMPT_VAR, PROMPT_OFF);
    bounded_process::run(&mut command, TIMEOUT).map_err(|error| match error {
        ProcessError::Spawn(spawn) if spawn.kind() == ErrorKind::NotFound => {
            IntegrationError::Unsupported(NO_GLAB.to_owned())
        }
        other => IntegrationError::Failed(format!("The glab command did not answer: {other}")),
    })
}
