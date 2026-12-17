use caudra_serve::{MailLink, serve_holder_browser};
use caudra_storage::paths;
use color_eyre::Result;
use color_eyre::eyre::Context;

use crate::cmd::acp::Served;

pub(super) fn bind(served: &Served) -> Result<Option<MailLink>> {
    serve_holder_browser(
        served.storage.clone(),
        served.browser.executable.clone(),
        paths::cache_dir().context("resolve the cache directory")?,
    );
    Ok(served
        .peer_host
        .as_deref()
        .and_then(|host| MailLink::for_session_holder(&served.storage, host)))
}
