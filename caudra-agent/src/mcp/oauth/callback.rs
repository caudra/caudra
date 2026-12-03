use caudra_config::mcp::{DEFAULT_CALLBACK_HOSTNAME, DEFAULT_CALLBACK_PATH};
use futures_lite::AsyncWriteExt;
use sha2::{Digest, Sha256};
use smol::net::TcpListener;

use super::redirect::{RedirectError, read_redirect};
use crate::mcp::config::OauthClientConfig;

const PREFERRED_PORT: u16 = 19876;
const SERVER_ID_BYTES: usize = 8;
const MAX_HEADER_SIZE: usize = 8192;
const SUCCESS_HTML: &str =
    "<html><body><h1>Authentication successful</h1><p>You can close this tab.</p></body></html>";
const ERROR_HTML: &str =
    "<html><body><h1>Authentication failed</h1><p>Please try again.</p></body></html>";

#[derive(Debug, PartialEq)]
pub struct CallbackResult {
    pub code: String,
    /// RFC 9207 `iss`, naming the authorization server that sent the code.
    pub issuer: Option<String>,
}

/// The redirect URI a sign-in finished by pasting uses: the one a listener
/// on the preferred or configured port would advertise, with no listener.
pub fn paste_redirect_uri(client: Option<&OauthClientConfig>) -> String {
    redirect_uri(
        client
            .and_then(|c| c.callback_hostname.as_deref())
            .unwrap_or(DEFAULT_CALLBACK_HOSTNAME),
        client
            .and_then(|c| c.callback_port)
            .unwrap_or(PREFERRED_PORT),
        client
            .and_then(|c| c.callback_path.as_deref())
            .unwrap_or(DEFAULT_CALLBACK_PATH),
    )
}

/// `shared` with a path of its own for the MCP server `name` at `url`, so a
/// code meant for another server's sign-in misses it.
pub(super) fn server_redirect_uri(shared: &str, name: &str, url: &str) -> String {
    let digest = Sha256::new()
        .chain_update(name)
        .chain_update([0u8])
        .chain_update(url)
        .finalize();
    let id: String = digest[..SERVER_ID_BYTES]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{shared}/{id}")
}

fn redirect_uri(hostname: &str, port: u16, path: &str) -> String {
    format!("http://{hostname}:{port}{path}")
}

pub struct CallbackServer {
    pub port: u16,
    hostname: String,
    path: String,
    listener: TcpListener,
}

impl CallbackServer {
    /// `port` pins the loopback listener so the redirect URI can be
    /// pre-registered with the authorization server. Without it, fall back to
    /// `PREFERRED_PORT`, then to any free port. `path`/`hostname` override the
    /// advertised redirect URI; binding stays on 127.0.0.1, which `localhost`
    /// (and 127.0.0.1 itself) resolves to.
    pub async fn bind(
        port: Option<u16>,
        path: Option<&str>,
        hostname: Option<&str>,
    ) -> Result<Self, String> {
        let requested = port.unwrap_or(PREFERRED_PORT);
        let listener = match TcpListener::bind(("127.0.0.1", requested)).await {
            Ok(l) => l,
            Err(_) if port.is_none() => TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|e| format!("failed to bind callback server: {e}"))?,
            Err(e) => return Err(format!("failed to bind callback port {requested}: {e}")),
        };
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let path = path.unwrap_or(DEFAULT_CALLBACK_PATH).to_string();
        let hostname = hostname.unwrap_or(DEFAULT_CALLBACK_HOSTNAME).to_string();
        Ok(Self {
            port,
            hostname,
            path,
            listener,
        })
    }

    pub fn redirect_uri(&self) -> String {
        redirect_uri(&self.hostname, self.port, &self.path)
    }

    /// Answers requests until one is the redirect of the sign-in `state`
    /// names, to `expected` on this listener, read like a pasted one. Only an
    /// error of that sign-in ends the wait without a code.
    pub async fn wait_for_callback(
        self,
        expected: &str,
        state: &str,
    ) -> Result<CallbackResult, String> {
        let origin = redirect_uri(&self.hostname, self.port, "");
        loop {
            let (mut stream, _) = self
                .listener
                .accept()
                .await
                .map_err(|e| format!("accept failed: {e}"))?;

            let mut buf = Vec::with_capacity(1024);
            let mut tmp = [0u8; 1024];
            loop {
                let n = futures_lite::AsyncReadExt::read(&mut stream, &mut tmp)
                    .await
                    .map_err(|e| format!("read failed: {e}"))?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if buf.len() >= MAX_HEADER_SIZE || buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let request = String::from_utf8_lossy(&buf);

            let Some(target) = request
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
            else {
                continue;
            };

            match read_redirect(&format!("{origin}{target}"), expected, state) {
                Ok(result) => {
                    let _ = respond(&mut stream, 200, SUCCESS_HTML).await;
                    return Ok(result);
                }
                Err(denied @ RedirectError::Denied(_)) => {
                    let _ = respond(&mut stream, 400, ERROR_HTML).await;
                    return Err(denied.to_string());
                }
                Err(RedirectError::Elsewhere { .. }) => {
                    let _ = respond(&mut stream, 404, "Not Found").await;
                }
                Err(RedirectError::StateMismatch) => {
                    let _ = respond(&mut stream, 403, "State mismatch").await;
                }
                Err(error) => {
                    let _ = respond(&mut stream, 400, &error.to_string()).await;
                }
            }
        }
    }
}

async fn respond(
    stream: &mut smol::net::TcpStream,
    status: u16,
    body: &str,
) -> Result<(), std::io::Error> {
    let status_text = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Error",
    };
    let response = format!(
        "HTTP/1.1 {status} {status_text}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_redirect_uri_follows_the_client_config() {
        assert_eq!(
            paste_redirect_uri(None),
            format!("http://127.0.0.1:{PREFERRED_PORT}{DEFAULT_CALLBACK_PATH}")
        );
        let client = OauthClientConfig {
            client_id: "client".into(),
            client_secret: None,
            callback_port: Some(8080),
            callback_path: Some("/callback".into()),
            callback_hostname: Some("localhost".into()),
        };
        assert_eq!(
            paste_redirect_uri(Some(&client)),
            "http://localhost:8080/callback"
        );
    }

    #[test]
    fn each_server_gets_a_callback_path_of_its_own() {
        let shared = paste_redirect_uri(None);
        let own = server_redirect_uri(&shared, "srv", "https://mcp.example.com/mcp");

        assert!(own.starts_with(&format!("{shared}/")), "{own}");
        assert_eq!(
            own,
            server_redirect_uri(&shared, "srv", "https://mcp.example.com/mcp")
        );
        assert_ne!(
            own,
            server_redirect_uri(&shared, "other", "https://mcp.example.com/mcp")
        );
        assert_ne!(
            own,
            server_redirect_uri(&shared, "srv", "https://mcp.example.com/other")
        );
    }

    #[test]
    fn callback_receives_code() {
        smol::block_on(async {
            let server = CallbackServer::bind(None, None, None).await.unwrap();
            let port = server.port;

            let expected = server.redirect_uri();
            let handle =
                smol::spawn(async move { server.wait_for_callback(&expected, "test-state").await });

            let mut stream = smol::net::TcpStream::connect(format!("127.0.0.1:{port}"))
                .await
                .unwrap();
            let req = format!(
                "GET {DEFAULT_CALLBACK_PATH}?code=auth-code&state=test-state&iss=https%3A%2F%2Fauth.example.com HTTP/1.1\r\nHost: localhost\r\n\r\n"
            );
            stream.write_all(req.as_bytes()).await.unwrap();

            let result = handle.await.unwrap();
            assert_eq!(result.code, "auth-code");
            assert_eq!(result.issuer.as_deref(), Some("https://auth.example.com"));
        });
    }

    #[test]
    fn callback_receives_code_on_custom_path() {
        smol::block_on(async {
            let server = CallbackServer::bind(None, Some("/callback"), None)
                .await
                .unwrap();
            let port = server.port;

            let expected = server.redirect_uri();
            let handle =
                smol::spawn(async move { server.wait_for_callback(&expected, "test-state").await });

            let mut stream = smol::net::TcpStream::connect(format!("127.0.0.1:{port}"))
                .await
                .unwrap();
            let req =
                "GET /callback?code=auth-code&state=test-state HTTP/1.1\r\nHost: localhost\r\n\r\n";
            stream.write_all(req.as_bytes()).await.unwrap();

            let result = handle.await.unwrap();
            assert_eq!(result.code, "auth-code");
        });
    }

    #[test]
    fn bind_pins_requested_port() {
        smol::block_on(async {
            let probe = smol::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let port = probe.local_addr().unwrap().port();
            drop(probe);

            let server = CallbackServer::bind(Some(port), Some("/callback"), None)
                .await
                .unwrap();
            assert_eq!(server.port, port);
            assert_eq!(
                server.redirect_uri(),
                format!("http://127.0.0.1:{port}/callback")
            );
        });
    }

    #[test]
    fn bind_advertises_custom_hostname() {
        smol::block_on(async {
            let server = CallbackServer::bind(None, None, Some("localhost"))
                .await
                .unwrap();
            assert_eq!(
                server.redirect_uri(),
                format!("http://localhost:{}{DEFAULT_CALLBACK_PATH}", server.port)
            );
        });
    }

    #[test]
    fn bind_defaults_to_stock_path() {
        smol::block_on(async {
            let server = CallbackServer::bind(None, None, None).await.unwrap();
            assert_eq!(
                server.redirect_uri(),
                format!("http://127.0.0.1:{}{DEFAULT_CALLBACK_PATH}", server.port)
            );
        });
    }

    #[test]
    fn bind_pinned_port_in_use_is_error() {
        smol::block_on(async {
            let listener = smol::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let port = listener.local_addr().unwrap().port();

            let err = CallbackServer::bind(Some(port), None, None)
                .await
                .err()
                .unwrap();
            assert!(err.contains("failed to bind callback port"));
        });
    }
}
