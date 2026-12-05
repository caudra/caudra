//! The transport behind apps' `ctx.http`: the client and runtime automations' `http()` uses, so
//! a request is sent once, follows only same-origin redirects, and meets the same network
//! policy. Apps also read the response headers.

use std::future::ready;
use std::sync::Arc;
use std::time::Duration;

use caudra_agent::apps::{AppTransport, Sending};
use caudra_agent::automation::http::{HttpError, HttpErrorKind};
use caudra_apps::{FailureKind, HostFailure, HttpAnswer, Method as AppMethod, OutboundRequest};
use workcell::net::bytes::Bytes;
use workcell::net::http::{HeaderMap, Method};
use workcell::net::{RedirectScope, RequestSpec};

use crate::automation_http::{
    AutomationHttpClient, Ended, PROCESS_CLIENT, headers, http_error, once, task_failed,
};

struct AppHttp(Arc<AutomationHttpClient>);

/// The transport every session's apps share. `None` when the HTTP runtime cannot start, which
/// leaves `ctx.http` unavailable.
pub fn app_transport() -> Option<Arc<dyn AppTransport>> {
    PROCESS_CLIENT
        .as_ref()
        .map(|(_, client)| Arc::new(AppHttp(Arc::clone(client))) as Arc<dyn AppTransport>)
}

impl AppTransport for AppHttp {
    fn send(&self, request: OutboundRequest, allow_private_network: bool) -> Sending {
        let OutboundRequest {
            method,
            url,
            headers: sent,
            body,
            timeout,
            max_response_bytes,
        } = request;
        let headers = match headers(sent) {
            Ok(headers) => headers,
            Err(error) => return Box::pin(ready(Err(failure(error)))),
        };
        let spec = RequestSpec {
            method: wire(method),
            url,
            body: body.map(Bytes::from),
            redirects: RedirectScope::SameOrigin,
            options: once(headers, timeout, max_response_bytes),
        };
        Box::pin(self.0.start(spec, allow_private_network, settled))
    }
}

fn settled(ended: Ended, timeout: Duration) -> Result<HttpAnswer, HostFailure> {
    match ended {
        Ok(Ok(response)) => Ok(HttpAnswer {
            status: response.status.as_u16(),
            headers: text_headers(&response.headers),
            body: Vec::from(response.body),
            truncated: response.truncated,
        }),
        Ok(Err(error)) => Err(failure(http_error(&error, timeout))),
        Err(error) => Err(failure(task_failed(&error))),
    }
}

/// The headers whose values are text, in the order the server sent them.
fn text_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        })
        .collect()
}

fn failure(error: HttpError) -> HostFailure {
    let kind = match error.kind {
        HttpErrorKind::Timeout => FailureKind::Timeout,
        HttpErrorKind::Transport => FailureKind::Transport,
        HttpErrorKind::Refused => FailureKind::Refused,
        HttpErrorKind::InvalidArgument => FailureKind::InvalidArgument,
    };
    HostFailure::new(kind, error.message)
}

fn wire(method: AppMethod) -> Method {
    match method {
        AppMethod::Get => Method::GET,
        AppMethod::Head => Method::HEAD,
        AppMethod::Post => Method::POST,
        AppMethod::Put => Method::PUT,
        AppMethod::Patch => Method::PATCH,
        AppMethod::Delete => Method::DELETE,
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Ipv4Addr, TcpListener};
    use std::thread;

    use caudra_apps::host::MAX_RESPONSE_BYTES;
    use tokio::runtime::{Builder, Runtime};
    use url::Url;
    use workcell::net::ProxyConfiguration;

    use super::*;

    const ANY_PORT: u16 = 0;
    const TEST_WORKERS: usize = 1;
    const TIMEOUT: Duration = Duration::from_secs(10);
    const HEADER: &str = "x-request-id";
    const HEADER_VALUE: &str = "r-42";
    const BODY: &str = "{\"ok\":true}";
    const OK: u16 = 200;

    fn runtime() -> Runtime {
        Builder::new_multi_thread()
            .worker_threads(TEST_WORKERS)
            .enable_all()
            .build()
            .unwrap()
    }

    fn transport(runtime: &Runtime) -> AppHttp {
        AppHttp(Arc::new(AutomationHttpClient::new(
            runtime.handle().clone(),
            ProxyConfiguration::direct(),
        )))
    }

    fn request(listener: &TcpListener) -> OutboundRequest {
        OutboundRequest {
            method: AppMethod::Get,
            url: Url::parse(&format!("http://{}/status", listener.local_addr().unwrap())).unwrap(),
            headers: Vec::new(),
            body: None,
            timeout: TIMEOUT,
            max_response_bytes: MAX_RESPONSE_BYTES,
        }
    }

    #[test]
    fn an_answer_carries_its_status_headers_and_body() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, ANY_PORT)).unwrap();
        let outbound = request(&listener);
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::from("request line");
            while !line.trim().is_empty() {
                line.clear();
                reader.read_line(&mut line).unwrap();
            }
            write!(
                &stream,
                "HTTP/1.1 {OK} OK\r\n{HEADER}: {HEADER_VALUE}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
                BODY.len()
            )
            .unwrap();
        });
        let runtime = runtime();

        let answer = smol::block_on(transport(&runtime).send(outbound, true)).unwrap();

        server.join().unwrap();
        assert_eq!(answer.status, OK);
        assert_eq!(answer.body, BODY.as_bytes());
        assert!(
            answer
                .headers
                .contains(&(HEADER.to_owned(), HEADER_VALUE.to_owned()))
        );
    }

    #[test]
    fn a_private_address_is_refused_without_the_private_network() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, ANY_PORT)).unwrap();
        let runtime = runtime();

        let refused =
            smol::block_on(transport(&runtime).send(request(&listener), false)).unwrap_err();

        assert_eq!(refused.kind, FailureKind::Refused);
    }
}
