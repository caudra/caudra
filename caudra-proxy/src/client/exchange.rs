//! Requests built with the `http` crate, sent through reqwest on Caudra's HTTP runtime, and
//! answered with a body any executor can read as `AsyncRead`/`AsyncBufRead`.

use std::fmt;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use bytes::{Buf, Bytes};
use futures_lite::io::{AsyncBufRead, AsyncRead, AsyncReadExt};
use futures_lite::{Stream, StreamExt, stream};
use http::request::Builder as RequestBuilder;
use reqwest::{Client, ClientBuilder};
use thiserror::Error;

use super::{ClientError, describe, on_runtime};

pub type Response = http::Response<Body>;

const TOO_SLOW: &str = "the response body arrived slower than the transfer's lowest speed";

type Chunks = Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>>;

/// What went wrong on the way to a response, sorted by what a caller does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportErrorKind {
    /// No connection: the name, the route, the TCP connect, or the TLS handshake failed.
    Connect,
    Timeout,
    /// The request could not be built or sent as asked, so sending it again fails the same way.
    InvalidRequest,
    /// The connection failed after it was made.
    Transport,
}

#[derive(Debug, Clone, Error)]
#[error("{message}")]
pub struct TransportError {
    kind: TransportErrorKind,
    message: String,
}

/// A response body read in order, chunk by chunk, from Caudra's HTTP runtime.
pub struct Body {
    chunks: Chunks,
    chunk: Bytes,
}

#[derive(Clone, Debug)]
pub struct HttpClient {
    client: Client,
}

/// A deadline for one request, set as an extension on the `http` request.
#[derive(Clone, Debug)]
struct RequestTimeout(Duration);

pub trait RequestTimeoutExt {
    /// The whole request, from connecting to the last body byte, must finish within `timeout`.
    fn timeout(self, timeout: Duration) -> Self;
}

impl TransportError {
    pub fn new(kind: TransportErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn kind(&self) -> TransportErrorKind {
        self.kind
    }

    pub fn is_timeout(&self) -> bool {
        self.kind == TransportErrorKind::Timeout
    }

    /// Whether the same request may succeed when sent again.
    pub fn is_transient(&self) -> bool {
        self.kind != TransportErrorKind::InvalidRequest
    }
}

impl From<reqwest::Error> for TransportError {
    fn from(error: reqwest::Error) -> Self {
        let kind = if error.is_timeout() {
            TransportErrorKind::Timeout
        } else if error.is_connect() || error.is_dns() {
            TransportErrorKind::Connect
        } else if error.is_builder() {
            TransportErrorKind::InvalidRequest
        } else {
            TransportErrorKind::Transport
        };
        Self::new(kind, describe(error))
    }
}

impl From<ClientError> for TransportError {
    fn from(error: ClientError) -> Self {
        let kind = match error {
            ClientError::Runtime(_) => TransportErrorKind::Transport,
            ClientError::Proxy => TransportErrorKind::InvalidRequest,
            ClientError::NoAddress(_) => TransportErrorKind::Connect,
        };
        Self::new(kind, error.to_string())
    }
}

impl From<TransportError> for io::Error {
    fn from(error: TransportError) -> Self {
        let kind = match error.kind {
            TransportErrorKind::Timeout => io::ErrorKind::TimedOut,
            TransportErrorKind::Connect => io::ErrorKind::ConnectionRefused,
            TransportErrorKind::InvalidRequest => io::ErrorKind::InvalidInput,
            TransportErrorKind::Transport => io::ErrorKind::Other,
        };
        Self::new(kind, error)
    }
}

impl HttpClient {
    pub fn build(builder: ClientBuilder) -> Result<Self, TransportError> {
        Ok(Self {
            client: builder.build()?,
        })
    }

    /// Sends `request` and answers once the response head arrived. The body streams as it is read.
    pub async fn send<T: Into<reqwest::Body>>(
        &self,
        request: http::Request<T>,
    ) -> Result<Response, TransportError> {
        let timeout = request
            .extensions()
            .get::<RequestTimeout>()
            .map(|timeout| timeout.0);
        let mut request = reqwest::Request::try_from(request)?;
        *request.timeout_mut() = timeout;
        let client = self.client.clone();
        on_runtime(async move { client.execute(request).await.map(into_response) })
            .await?
            .map_err(TransportError::from)
    }

    /// [`Self::send`] for a caller outside any async runtime.
    pub fn send_blocking<T: Into<reqwest::Body>>(
        &self,
        request: http::Request<T>,
    ) -> Result<Response, TransportError> {
        futures_lite::future::block_on(self.send(request))
    }
}

impl RequestTimeoutExt for RequestBuilder {
    fn timeout(self, timeout: Duration) -> Self {
        self.extension(RequestTimeout(timeout))
    }
}

impl Body {
    pub fn from_bytes(bytes: impl Into<Bytes>) -> Self {
        Self::from_chunks(stream::once(Ok(bytes.into())))
    }

    pub fn from_chunks(chunks: impl Stream<Item = io::Result<Bytes>> + Send + 'static) -> Self {
        Self {
            chunks: Box::pin(chunks),
            chunk: Bytes::new(),
        }
    }

    /// Fails the read once a `window` passes with fewer than `bytes` arriving in it, the way
    /// curl's low-speed limit does. Only arriving bytes are checked, so the client's read
    /// timeout must end a body that sends nothing at all.
    pub fn with_low_speed_limit(self, bytes: u64, window: Duration) -> Self {
        let mut window_start = Instant::now();
        let mut received = 0;
        let chunks = self.chunks.map(move |chunk| {
            let chunk = chunk?;
            received += chunk.len() as u64;
            if window_start.elapsed() >= window {
                if received < bytes {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, TOO_SLOW));
                }
                window_start = Instant::now();
                received = 0;
            }
            Ok(chunk)
        });
        Self {
            chunks: Box::pin(chunks),
            chunk: self.chunk,
        }
    }

    pub async fn read_all(&mut self) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.read_to_end(&mut bytes).await?;
        Ok(bytes)
    }

    /// The body as text, with any invalid UTF-8 replaced.
    pub async fn text(&mut self) -> io::Result<String> {
        Ok(String::from_utf8_lossy(&self.read_all().await?).into_owned())
    }
}

impl fmt::Debug for Body {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Body").finish_non_exhaustive()
    }
}

impl AsyncBufRead for Body {
    fn poll_fill_buf(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        let this = self.get_mut();
        while this.chunk.is_empty() {
            match ready!(this.chunks.poll_next(context)) {
                Some(Ok(chunk)) => this.chunk = chunk,
                Some(Err(error)) => return Poll::Ready(Err(error)),
                None => break,
            }
        }
        Poll::Ready(Ok(&this.chunk))
    }

    fn consume(self: Pin<&mut Self>, amount: usize) {
        self.get_mut().chunk.advance(amount);
    }
}

/// Blocks the calling thread, for a caller outside any async runtime.
impl io::Read for Body {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        futures_lite::future::block_on(AsyncReadExt::read(self, buffer))
    }
}

impl AsyncRead for Body {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let available = ready!(self.as_mut().poll_fill_buf(context))?;
        let read = available.len().min(buffer.len());
        buffer[..read].copy_from_slice(&available[..read]);
        self.consume(read);
        Poll::Ready(Ok(read))
    }
}

fn into_response(response: reqwest::Response) -> Response {
    let status = response.status();
    let version = response.version();
    let headers = response.headers().clone();
    let chunks = on_runtime(response.bytes_stream()).map(|chunk| match chunk {
        Ok(Ok(chunk)) => Ok(chunk),
        Ok(Err(error)) => Err(TransportError::from(error).into()),
        Err(error) => Err(TransportError::from(error).into()),
    });
    let mut answer = http::Response::new(Body::from_chunks(chunks));
    *answer.status_mut() = status;
    *answer.version_mut() = version;
    *answer.headers_mut() = headers;
    answer
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{SocketAddr, TcpListener};
    use std::thread::{self, JoinHandle};

    use futures_lite::future::block_on;
    use futures_lite::io::AsyncBufReadExt;
    use futures_lite::stream::iter;
    use http::Request;
    use test_case::test_case;

    use super::*;
    use crate::ProxyRoute;
    use crate::client::builder;

    const IO_TIMEOUT: Duration = Duration::from_secs(5);
    const SHORT_TIMEOUT: Duration = Duration::from_millis(200);
    const CHUNKED_ANSWER: &str = "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n6\r\nfirst\n\r\n7\r\nsecond\n\r\n0\r\n\r\n";
    const SILENT_HEAD: &str = "HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\n";
    const LINES: [&str; 2] = ["first", "second"];
    const CHUNK_BYTES: usize = 3;
    /// Three chunks of `CHUNK_BYTES` each.
    const EVEN_CHUNKS: &[u8] = b"012345678";
    const UNSUPPORTED_URL: &str = "ftp://example.test/";

    fn serve_once(answer: &'static str) -> (SocketAddr, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            stream.write_all(answer.as_bytes()).unwrap();
            let mut rest = String::new();
            let _ = reader.read_line(&mut rest);
        });
        (address, handle)
    }

    fn client() -> HttpClient {
        HttpClient::build(builder(&ProxyRoute::default()).unwrap().timeout(IO_TIMEOUT)).unwrap()
    }

    fn get(address: SocketAddr) -> Request<Vec<u8>> {
        Request::get(format!("http://{address}/"))
            .body(Vec::new())
            .unwrap()
    }

    #[test]
    fn streams_a_chunked_body_line_by_line_from_another_executor() {
        let (address, server) = serve_once(CHUNKED_ANSWER);
        let lines: Vec<String> = block_on(async {
            let response = client().send(get(address)).await.unwrap();
            response.into_body().lines().try_collect().await.unwrap()
        });
        assert_eq!(lines, LINES);
        server.join().unwrap();
    }

    #[test]
    fn a_request_timeout_ends_a_stalled_body_read_as_timed_out() {
        let (address, server) = serve_once(SILENT_HEAD);
        let request = Request::get(format!("http://{address}/"))
            .timeout(SHORT_TIMEOUT)
            .body(Vec::new())
            .unwrap();
        let read = block_on(async {
            let mut response = client().send(request).await.unwrap();
            response.body_mut().read_all().await
        });
        assert_eq!(read.unwrap_err().kind(), io::ErrorKind::TimedOut);
        server.join().unwrap();
    }

    #[test]
    fn a_refused_connection_classifies_as_connect() {
        let address = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let error = client().send_blocking(get(address)).unwrap_err();
        assert_eq!(error.kind(), TransportErrorKind::Connect);
        assert!(error.is_transient());
    }

    #[test]
    fn a_request_reqwest_cannot_send_is_not_transient() {
        let request = Request::get(UNSUPPORTED_URL).body(Vec::new()).unwrap();
        let error = client().send_blocking(request).unwrap_err();
        assert_eq!(error.kind(), TransportErrorKind::InvalidRequest);
        assert!(!error.is_transient());
    }

    #[test_case(CHUNK_BYTES as u64, true; "a_window_that_meets_the_speed")]
    #[test_case(CHUNK_BYTES as u64 + 1, false; "a_window_below_the_speed")]
    fn the_low_speed_limit_fails_only_a_slow_window(lowest: u64, fits: bool) {
        let chunks = iter(
            EVEN_CHUNKS
                .chunks(CHUNK_BYTES)
                .map(|chunk| Ok(Bytes::from_static(chunk))),
        );
        let mut body = Body::from_chunks(chunks).with_low_speed_limit(lowest, Duration::ZERO);
        let read = block_on(body.read_all()).map_err(|error| error.kind());
        assert_eq!(
            read,
            if fits {
                Ok(EVEN_CHUNKS.to_vec())
            } else {
                Err(io::ErrorKind::TimedOut)
            }
        );
    }
}
