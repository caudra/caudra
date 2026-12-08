//! `ctx.http` for app tools. [`check`] reads the guest's request and holds it to `meta.uses`
//! before anything is sent; [`perform`] resolves its secrets through the host, sends it, and
//! answers the guest with the secrets hidden.

use std::collections::{BTreeMap, HashSet};
use std::ops::RangeInclusive;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use url::Url;

use crate::engine::{Effect, ErrorKind, ToolError};
use crate::host::{
    AppHost, FailureKind, HostFailure, HttpAnswer, MAX_HTTP_TIMEOUT, MAX_REQUEST_BODY_BYTES,
    MAX_RESPONSE_BYTES, Method, OutboundRequest, Redactor,
};
use crate::meta::Uses;

const HTTP: &str = "http";
const HTTPS: &str = "https";
const AUTHORIZATION: &str = "Authorization";
const CONTENT_TYPE: &str = "Content-Type";
const JSON_MEDIA_TYPE: &str = "application/json";
const BEARER_PREFIX: &str = "Bearer ";
/// The `tchar`s of RFC 9110 besides ASCII letters and digits.
const TOKEN_SYMBOLS: &[u8] = b"!#$%&'*+-.^_`|~";
const TAB: u8 = b'\t';
const VISIBLE_ASCII: RangeInclusive<u8> = b' '..=b'~';
const HEADER_JOIN: &str = ", ";

pub const UNDECLARED_ORIGIN: &str = "ctx.http may reach only the origins in meta.uses.http, not";
pub const UNDECLARED_SECRET: &str = "ctx.http may send only the secrets in meta.uses.secrets, not";
pub const READ_ONLY_METHOD: &str = "a read-only tool may send only GET and HEAD requests, not";
pub const NOT_AN_HTTP_URL: &str = "is not an http or https URL";
pub const INVALID_HEADER_NAME: &str = "is not a valid header name";
pub const INVALID_HEADER_VALUE: &str = "must hold visible ASCII characters, spaces and tabs only";
pub const DUPLICATE_HEADER: &str = "is set more than once";
pub const PAYLOAD_CONFLICT: &str = "ctx.http takes json or body, not both";
pub const BODY_TOO_LARGE: &str = "the request body is over its limit of";
pub const INVALID_TIMEOUT: &str = "timeout must be a positive number of seconds up to";
pub const UNSET_SECRET: &str = "is unset or empty";
pub const INVALID_QUERY: &str = "query values must be strings, numbers or booleans";
pub const URL_CREDENTIALS: &str =
    "ctx.http refuses a URL with a user name or password; send credentials as declared secrets";

/// The request as the guest wrote it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestRequest {
    #[serde(default = "default_method")]
    method: Method,
    url: String,
    #[serde(default)]
    query: BTreeMap<String, Value>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    json: Option<Value>,
    body: Option<String>,
    /// A secret sent as `Authorization: Bearer <value>`.
    bearer: Option<String>,
    /// Header names, each with the secret whose value it carries.
    #[serde(default)]
    secret_headers: BTreeMap<String, String>,
    /// Seconds.
    timeout: Option<f64>,
}

/// A checked request waiting for its turn, its secrets named but not read.
pub(crate) struct Pending {
    method: Method,
    url: Url,
    origin: String,
    headers: Vec<(String, String)>,
    /// Header name, secret name, and what precedes the value.
    secret_headers: Vec<(String, String, &'static str)>,
    body: Option<Vec<u8>>,
    timeout: Duration,
}

/// Why a request was refused before it was sent.
pub(crate) enum Refusal {
    /// Ends the call: the request oversteps what the app declared or what the tool may do.
    Stop(ErrorKind, String),
    /// The tool may catch it.
    Invalid(String),
}

/// What sending a request came to: its effect, and the guest's settlement.
pub(crate) struct Performed {
    pub(crate) effect: Effect,
    pub(crate) settlement: Result<String, String>,
    /// Ends the call instead of settling it.
    pub(crate) halt: Option<ToolError>,
}

const fn default_method() -> Method {
    Method::Get
}

/// Reads and checks `request`: every stop before any failure the tool could catch, so no `catch`
/// hides a request the app may not make.
pub(crate) fn check(request: Value, uses: &Uses, read_only: bool) -> Result<Pending, Refusal> {
    let request: GuestRequest =
        serde_json::from_value(request).map_err(|error| Refusal::Invalid(error.to_string()))?;
    let mut url = Url::parse(&request.url)
        .ok()
        .filter(|url| matches!(url.scheme(), HTTP | HTTPS))
        .ok_or_else(|| Refusal::Invalid(format!("{:?} {NOT_AN_HTTP_URL}", request.url)))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Refusal::Invalid(URL_CREDENTIALS.to_owned()));
    }
    let origin = url.origin().ascii_serialization();
    if !uses.http.contains(&origin) {
        return Err(Refusal::Stop(
            ErrorKind::Capability,
            format!("{UNDECLARED_ORIGIN} {origin}"),
        ));
    }
    let secret_headers: Vec<(String, String, &'static str)> = request
        .secret_headers
        .iter()
        .map(|(header, secret)| (header.clone(), secret.clone(), ""))
        .chain(
            request
                .bearer
                .iter()
                .map(|secret| (AUTHORIZATION.to_owned(), secret.clone(), BEARER_PREFIX)),
        )
        .collect();
    if let Some((_, secret, _)) = secret_headers
        .iter()
        .find(|(_, secret, _)| !uses.secrets.contains(secret))
    {
        return Err(Refusal::Stop(
            ErrorKind::Capability,
            format!("{UNDECLARED_SECRET} {secret}"),
        ));
    }
    if read_only && !request.method.is_safe() {
        return Err(Refusal::Stop(
            ErrorKind::ReadOnly,
            format!("{READ_ONLY_METHOD} {}", request.method.as_str()),
        ));
    }
    check_headers(&request.headers, &secret_headers)?;
    let json_body = request.json.is_some();
    let body = match (request.json, request.body) {
        (Some(_), Some(_)) => return Err(Refusal::Invalid(PAYLOAD_CONFLICT.to_owned())),
        (Some(json), None) => Some(json.to_string().into_bytes()),
        (None, body) => body.map(String::into_bytes),
    };
    if body
        .as_ref()
        .is_some_and(|body| body.len() > MAX_REQUEST_BODY_BYTES)
    {
        return Err(Refusal::Invalid(format!(
            "{BODY_TOO_LARGE} {MAX_REQUEST_BODY_BYTES} bytes"
        )));
    }
    let mut headers: Vec<(String, String)> = request.headers.into_iter().collect();
    if json_body
        && !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(CONTENT_TYPE))
    {
        headers.push((CONTENT_TYPE.to_owned(), JSON_MEDIA_TYPE.to_owned()));
    }
    if !request.query.is_empty() {
        let pairs = request
            .query
            .iter()
            .map(|(name, value)| query_value(value).map(|value| (name, value)))
            .collect::<Result<Vec<_>, _>>()?;
        url.query_pairs_mut().extend_pairs(pairs);
    }
    Ok(Pending {
        method: request.method,
        url,
        origin,
        headers,
        secret_headers,
        body,
        timeout: timeout(request.timeout)?,
    })
}

pub(crate) fn query_value(value: &Value) -> Result<String, Refusal> {
    match value {
        Value::String(text) => Ok(text.clone()),
        Value::Number(number) => Ok(number.to_string()),
        Value::Bool(flag) => Ok(flag.to_string()),
        _ => Err(Refusal::Invalid(INVALID_QUERY.to_owned())),
    }
}

pub(crate) fn timeout(seconds: Option<f64>) -> Result<Duration, Refusal> {
    let Some(seconds) = seconds else {
        return Ok(MAX_HTTP_TIMEOUT);
    };
    Duration::try_from_secs_f64(seconds)
        .ok()
        .filter(|timeout| !timeout.is_zero() && *timeout <= MAX_HTTP_TIMEOUT)
        .ok_or_else(|| {
            Refusal::Invalid(format!("{INVALID_TIMEOUT} {}", MAX_HTTP_TIMEOUT.as_secs()))
        })
}

/// Header names are tokens set once in any case, and literal values are visible ASCII.
pub(crate) fn check_headers(
    headers: &BTreeMap<String, String>,
    secret_headers: &[(String, String, &'static str)],
) -> Result<(), Refusal> {
    let mut names = HashSet::new();
    for name in headers
        .keys()
        .chain(secret_headers.iter().map(|(name, _, _)| name))
    {
        if !is_token(name) {
            return Err(Refusal::Invalid(format!("{name:?} {INVALID_HEADER_NAME}")));
        }
        if !names.insert(name.to_ascii_lowercase()) {
            return Err(Refusal::Invalid(format!(
                "header {name} {DUPLICATE_HEADER}"
            )));
        }
    }
    match headers.iter().find(|(_, value)| !is_header_value(value)) {
        Some((name, _)) => Err(Refusal::Invalid(format!(
            "header {name} {INVALID_HEADER_VALUE}"
        ))),
        None => Ok(()),
    }
}

/// Resolves the request's secrets into the call's `redactor`, sends the request within
/// `time_left`, and answers the guest with every secret the call resolved so far hidden: in the
/// body, the parsed JSON, the headers and error messages.
pub(crate) fn perform(
    pending: Pending,
    host: &dyn AppHost,
    time_left: Duration,
    redactor: &mut Redactor,
) -> Performed {
    let Pending {
        method,
        url,
        origin,
        mut headers,
        secret_headers,
        body,
        timeout,
    } = pending;
    let path = url.path().to_owned();
    let mut answered = Ok(());
    for (header, name, prefix) in secret_headers {
        match host.secret(&name) {
            Ok(secret) if !secret.expose().is_empty() && is_header_value(secret.expose()) => {
                headers.push((header, format!("{prefix}{}", secret.expose())));
                redactor.add(&name, &secret);
            }
            Ok(_) => {
                answered = Err(HostFailure::new(
                    FailureKind::Refused,
                    format!("{name} {UNSET_SECRET} or not a header value"),
                ));
                break;
            }
            Err(failure) => {
                answered = Err(failure);
                break;
            }
        }
    }
    let answer = answered.and_then(|()| {
        host.send(OutboundRequest {
            method,
            url,
            headers,
            body,
            timeout: timeout.min(time_left),
            max_response_bytes: MAX_RESPONSE_BYTES + redactor.longest(),
        })
    });
    let (status, error) = match &answer {
        Ok(answer) => (Some(answer.status), None),
        Err(failure) => (None, Some(failure.kind)),
    };
    Performed {
        effect: Effect::Http {
            method,
            origin,
            path,
            status,
            error,
        },
        settlement: settle(answer, redactor),
        halt: None,
    }
}

/// The guest's settlement of a request that answered or failed, every secret hidden.
pub(crate) fn settle(
    answer: Result<HttpAnswer, HostFailure>,
    redactor: &Redactor,
) -> Result<String, String> {
    match answer {
        Ok(answer) => Ok(response_json(answer, redactor).to_string()),
        Err(failure) => Err(failed(&failure, redactor)),
    }
}

/// A failure as the guest's promise rejects with it, its message hidden.
pub(crate) fn failed(failure: &HostFailure, redactor: &Redactor) -> String {
    json!({ "kind": failure.kind, "message": redactor.text(&failure.message) }).to_string()
}

/// `{status, headers, text, json?}`, every representation hidden after it is decoded: a JSON body
/// is parsed, hidden, and its `text` serialized from the hidden value; any other body is hidden
/// as text and only then cut to [`MAX_RESPONSE_BYTES`]. Header names are lower-cased and hidden,
/// repeated values joined.
pub(crate) fn response_json(answer: HttpAnswer, redactor: &Redactor) -> Value {
    let cut = answer.truncated || answer.body.len() > MAX_RESPONSE_BYTES;
    let decoded = String::from_utf8_lossy(&answer.body);
    let parsed = (!cut)
        .then(|| serde_json::from_str::<Value>(&decoded).ok())
        .flatten()
        .map(|parsed| redactor.value(parsed));
    let text = match &parsed {
        Some(parsed) => parsed.to_string(),
        None => {
            let decoded = match answer.truncated {
                true => redactor.without_partial_tail(&decoded),
                false => &decoded,
            };
            let mut text = redactor.text(decoded);
            text.truncate(text.floor_char_boundary(MAX_RESPONSE_BYTES));
            text
        }
    };
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    for (name, value) in answer.headers {
        let value = redactor.text(&value);
        headers
            .entry(redactor.lowered(&name.to_ascii_lowercase()))
            .and_modify(|joined| {
                joined.push_str(HEADER_JOIN);
                joined.push_str(&value);
            })
            .or_insert(value);
    }
    let headers: Map<String, Value> = headers
        .into_iter()
        .map(|(name, value)| (name, Value::String(value)))
        .collect();
    let mut reply = json!({
        "status": answer.status,
        "headers": headers,
        "text": text,
    });
    if let Some(parsed) = parsed {
        reply["json"] = parsed;
    }
    reply
}

fn is_token(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || TOKEN_SYMBOLS.contains(&byte))
}

fn is_header_value(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte == TAB || VISIBLE_ASCII.contains(&byte))
}
