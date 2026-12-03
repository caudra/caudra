use futures_lite::{AsyncBufReadExt, StreamExt, io::BufReader};
use smol::Unblock;

use super::callback::CallbackResult;
use super::redirect::{RedirectError, read_redirect};

const PASTE_HINT: &str = "Paste the full redirect URL:";

/// Reads pasted lines until one is the sign-in's redirect. A line that is not
/// asks for another; an error the server sent for this sign-in ends it.
pub(crate) async fn wait_for_paste(
    redirect_uri: &str,
    state: &str,
) -> Result<CallbackResult, String> {
    // If the callback server wins the race, the Unblock stdin thread is dropped
    // mid-read and may swallow one buffered line. Fine here: this only runs in the
    // CLI flow, which exits right after authentication completes.
    let mut lines = BufReader::new(Unblock::new(std::io::stdin())).lines();

    while let Some(line) = lines.next().await {
        let line = line.map_err(|e| format!("stdin read failed: {e}"))?;
        if line.trim().is_empty() {
            continue;
        }
        match read_redirect(&line, redirect_uri, state) {
            Ok(result) => return Ok(result),
            Err(RedirectError::Denied(reason)) => return Err(format!("OAuth error: {reason}")),
            Err(error) => eprintln!("{error}\n{PASTE_HINT}"),
        }
    }

    Err("stdin closed before a redirect URL was pasted".into())
}
