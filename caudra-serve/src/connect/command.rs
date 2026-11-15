//! What `caudra connect` asks the running server, and the lines it prints.

use std::path::Path;
use std::time::Duration;

use caudra_config::ConnectConfig;
use http::{Method, StatusCode};
use jiff::Timestamp;
use tokio::runtime::Builder;
use url::Url;

use super::api::{CONNECT_DISABLE_PATH, CONNECT_PATH};
use super::{Connect, ConnectLink, ConnectState, ConnectStatus, RelayNetwork};
use crate::client::Client;
use crate::instance::{REQUEST_TIMEOUT, Running};
use crate::{ServeError, qr};

/// Enabling waits for the tunnel on the server, which answers within its
/// own wait.
const ENABLE_TIMEOUT: Duration = Duration::from_secs(20);
/// Forgetting waits for the relay to revoke the device.
const FORGET_TIMEOUT: Duration = Duration::from_secs(40);
const SIGN_IN_LINE: &str =
    "Open this link on another device to sign it in, once, within 5 minutes:";
const LINK_LINE: &str =
    "Run this command where another Caudra process runs to link it, once, within 5 minutes:";
const LINK_COMMAND: &str = "caudra link";
const DISABLED_LINE: &str = "caudra connect is off. The device keeps its name and certificate, and caudra connect turns it on again.";
const FORGOTTEN_LINE: &str =
    "The relay revoked this device, and its keys and certificates are gone.";

/// Turns connect on in the running server, and answers its status, a link
/// that signs a browser in once the browser address has its certificate,
/// with its QR code when `qr_codes`, and a command that links a node.
pub fn connect_enable(running: &Running, qr_codes: bool) -> Result<String, ServeError> {
    let client = Client::new()?;
    let status = client
        .connect(&running.record, Method::POST, CONNECT_PATH, ENABLE_TIMEOUT)
        .map_err(refused)?;
    let mut lines = status_lines(&status);
    let reply = client.login_code(&running.record, REQUEST_TIMEOUT)?;
    match reply.connect {
        Some(link) if link.certified => {
            let url = reply.code.connect_url(&link);
            lines.push_str(&format!("\n{SIGN_IN_LINE}\n{url}"));
            if qr_codes && let Some(code) = qr::terminal(&url) {
                lines.push_str(&format!("\n{code}"));
            }
        }
        Some(link) => lines.push_str(&format!("\n{}", link.waiting_line())),
        None => {}
    }
    if let (ConnectState::Online, Some(host)) = (status.state, &status.host) {
        match client.invite_node(&running.record, REQUEST_TIMEOUT) {
            Ok(invitation) => {
                let connect = invitation.urls.iter().find(|url| {
                    Url::parse(url).is_ok_and(|url| url.host_str() == Some(host.as_str()))
                });
                if let Some(url) = connect {
                    lines.push_str(&format!("\n{LINK_LINE}\n{LINK_COMMAND} '{url}'"));
                }
            }
            Err(error) => tracing::debug!(%error, "no node invitation for the connect address"),
        }
    }
    Ok(lines)
}

/// What `caudra connect status` prints for the running server.
pub fn connect_status(running: &Running) -> Result<String, ServeError> {
    Client::new()?
        .connect(&running.record, Method::GET, CONNECT_PATH, REQUEST_TIMEOUT)
        .map(|status| status_lines(&status))
        .map_err(refused)
}

/// Closes the running server's tunnel, keeping the device.
pub fn connect_disable(running: &Running) -> Result<String, ServeError> {
    Client::new()?
        .connect(
            &running.record,
            Method::POST,
            CONNECT_DISABLE_PATH,
            REQUEST_TIMEOUT,
        )
        .map(|_| DISABLED_LINE.to_owned())
        .map_err(refused)
}

/// Revokes the device through the running server, or with none running,
/// from here over the state in `state` with `config`'s relay.
pub fn connect_forget(
    running: Option<&Running>,
    state: &Path,
    config: ConnectConfig,
) -> Result<String, ServeError> {
    if let Some(running) = running {
        return Client::new()?
            .connect(
                &running.record,
                Method::DELETE,
                CONNECT_PATH,
                FORGET_TIMEOUT,
            )
            .map(|_| FORGOTTEN_LINE.to_owned())
            .map_err(refused);
    }
    let connect = Connect::new(Some(config), RelayNetwork::from_env(), state, None);
    Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(connect.forget())
        .map(|_| FORGOTTEN_LINE.to_owned())
        .map_err(|refusal| ServeError::ConnectRefused {
            reason: refusal.to_string(),
        })
}

fn status_lines(status: &ConnectStatus) -> String {
    let relay = status.relay.as_deref().unwrap_or_default();
    let address = status
        .host
        .as_ref()
        .map(|host| {
            ConnectLink {
                host: host.clone(),
                certified: false,
            }
            .url()
        })
        .unwrap_or_default();
    let mut lines = match status.state {
        ConnectState::Unavailable => super::UNAVAILABLE.trim_end().to_owned(),
        ConnectState::Off => "caudra connect is off.".to_owned(),
        ConnectState::Registering => format!("caudra connect is registering with {relay}."),
        ConnectState::Connecting => format!("caudra connect is dialling {relay} for {address}."),
        ConnectState::Online => format!("caudra connect is online at {address}."),
    };
    if status.host.is_some() {
        match status
            .certificate_valid_until
            .and_then(|until| Timestamp::from_millisecond(i64::try_from(until).ok()?).ok())
        {
            Some(until) => lines.push_str(&format!("\nIts certificate is valid until {until}.")),
            None => lines
                .push_str("\nBrowsers wait for its certificate. Linked nodes reach it meanwhile."),
        }
    }
    if let Some(error) = &status.tunnel_error {
        lines.push_str(&format!("\nTunnel error: {error}"));
    }
    if let Some(error) = &status.certificate_error {
        lines.push_str(&format!("\nCertificate error: {error}"));
    }
    lines
}

/// The reason the server's connect answered, as the error to print.
fn refused(error: ServeError) -> ServeError {
    match error {
        ServeError::Refused { status, said, .. }
            if status == StatusCode::CONFLICT || status == StatusCode::BAD_GATEWAY =>
        {
            ServeError::ConnectRefused { reason: said }
        }
        error => error,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::Router;
    use caudra_config::config_file::{CONFIG_FILE, load_global_config};
    use caudra_config::connect::set_connect_enabled;
    use test_case::test_case;
    use tokio::runtime::Builder;
    use tokio_util::sync::CancellationToken;

    use super::{
        Connect, ConnectState, ConnectStatus, FORGOTTEN_LINE, RelayNetwork, connect_forget,
        status_lines,
    };
    use crate::connect::store::private_state;

    const HOST: &str = "quiet-otter-7f3k.d.caudra.net";
    const RELAY: &str = "https://relay.caudra.net/";
    const VALID_UNTIL: u64 = 1_806_537_600_000;
    const CERTIFICATE_LINE: &str = "Its certificate is valid until 2027-04-01T00:00:00Z.";
    const WAITING_LINE: &str = "Browsers wait for its certificate.";

    fn status(state: ConnectState, until: Option<u64>) -> ConnectStatus {
        ConnectStatus {
            state,
            relay: Some(RELAY.to_owned()),
            host: Some(HOST.to_owned()),
            certificate_valid_until: until,
            tunnel_error: None,
            certificate_error: None,
        }
    }

    #[test_case(ConnectState::Online, Some(VALID_UNTIL), "online at https://quiet-otter-7f3k.d.caudra.net.", CERTIFICATE_LINE ; "online_with_a_certificate")]
    #[test_case(ConnectState::Connecting, None, "dialling https://relay.caudra.net/", WAITING_LINE ; "waiting_for_its_certificate")]
    fn status_names_the_address_and_its_certificate(
        state: ConnectState,
        until: Option<u64>,
        said: &str,
        certificate: &str,
    ) {
        let lines = status_lines(&status(state, until));

        assert!(lines.contains(said), "{lines}");
        assert!(lines.contains(certificate), "{lines}");
    }

    #[test]
    fn offline_forget_disables_connect_before_the_next_server_starts() {
        let state = private_state();
        let config_path = state.path().join(CONFIG_FILE);
        set_connect_enabled(&config_path, true).unwrap();
        let load = || {
            load_global_config(&config_path)
                .unwrap()
                .settings
                .into_config(false)
                .unwrap()
                .connect
        };
        assert!(load().enabled);
        assert_eq!(
            connect_forget(None, state.path(), load()).unwrap(),
            FORGOTTEN_LINE
        );
        let saved = load();
        assert!(!saved.enabled);
        let restarted = Arc::new(Connect::new(
            Some(saved),
            RelayNetwork::default(),
            state.path(),
            None,
        ));
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        restarted.serve(
            Router::new(),
            CancellationToken::new(),
            runtime.handle().clone(),
        );
        assert!(restarted.running().is_none());
        assert!(restarted.store.device().unwrap().is_none());
        assert_eq!(restarted.status().state, ConnectState::Off);
    }
}
