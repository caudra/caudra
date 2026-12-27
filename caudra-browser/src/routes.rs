//! What `route` adds to a tab: each request whose URL matches a route's pattern, and whose method
//! matches its method when it names one, is blocked, answered with the agent's own response, or
//! held back a while before it goes on. Routes pause requests through the same interception as
//! the tab's policies, which decide first, so a request a policy blocks stays blocked. A route
//! stays until the agent removes it, it matched its `times` requests, or the tab closes: the
//! user taking the tab over keeps it, and the tab list shows it.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::BrowserError;
use crate::network::Mark;
use crate::policy::BLOCKED_BY_CLIENT;

pub const MAX_ROUTES: usize = 20;
pub const MAX_PATTERN_CHARS: usize = 2048;
pub const MAX_BODY_BYTES: usize = 256 * 1024;
pub const MAX_HEADERS: usize = 64;
pub const MAX_DELAY_MS: u64 = 60_000;
const DEFAULT_STATUS: u16 = 200;
const STATUSES: RangeInclusive<u16> = 200..=599;
const ROUTE_PREFIX: &str = "rt_";
const ANY_RUN: u8 = b'*';
const ANY_ONE: u8 = b'?';
const ESCAPE: u8 = b'\\';
/// The characters of an HTTP token besides letters and digits, which header names and methods
/// take (RFC 9110).
const TOKEN_MARKS: &[u8] = b"!#$%&'*+-.^_`|~";
pub(crate) const CONTINUE_REQUEST: &str = "Fetch.continueRequest";
pub(crate) const FAIL_REQUEST: &str = "Fetch.failRequest";
const FULFILL_REQUEST: &str = "Fetch.fulfillRequest";
/// What the network log says of a request a route changed, before the route's id.
pub const ROUTE_BLOCKED: &str = "blocked by agent route";
pub const ROUTE_FULFILLED: &str = "fulfilled by agent route";
pub const BAD_PATTERN: &str = "url takes a pattern of the whole request URL, up to 2048 characters, where * matches any run of characters, ? one character and \\ escapes the next, such as \"*://api.example.com/*\"";
pub const BAD_METHOD: &str = "method takes an HTTP method, such as GET or POST";
pub const ONE_EFFECT: &str = "route takes exactly one of block: true, fulfill and delay_ms";
pub const BAD_STATUS: &str = "fulfill's status takes an HTTP status from 200 to 599";
pub const BAD_HEADER: &str = "fulfill's headers take up to 64 names made of letters, digits and !#$%&'*+-.^_`|~, each with a value on one line";
pub const BODY_TOO_LARGE: &str = "fulfill's body takes up to 262144 bytes";
pub const BAD_DELAY: &str = "delay_ms takes from 1 to 60000 milliseconds";
pub const BAD_TIMES: &str =
    "times takes how many requests the route matches before it goes, at least 1";
pub const TOO_MANY_ROUTES: &str = "a tab takes up to 20 routes; remove one with unroute first";
pub const NO_SUCH_ROUTE: &str = "the tab has no such route; status lists its routes";
pub const ONE_REMOVAL: &str = "unroute takes route or all: true";

/// Numbers routes across every browser, so no two routes of this process share an id.
static ROUTES: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RouteError {
    #[error("{BAD_PATTERN}")]
    Pattern,
    #[error("{BAD_METHOD}")]
    Method,
    #[error("{ONE_EFFECT}")]
    Effect,
    #[error("{BAD_STATUS}")]
    Status,
    #[error("{BAD_HEADER}")]
    Header,
    #[error("{BODY_TOO_LARGE}")]
    Body,
    #[error("{BAD_DELAY}")]
    Delay,
    #[error("{BAD_TIMES}")]
    Times,
    #[error("{TOO_MANY_ROUTES}")]
    Full,
    #[error("{NO_SUCH_ROUTE}")]
    Missing,
    #[error("{ONE_REMOVAL}")]
    Removal,
}

impl From<RouteError> for BrowserError {
    fn from(error: RouteError) -> Self {
        Self::Refused(error.to_string())
    }
}

/// The response a `fulfill` route answers with, as the agent writes it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fulfill {
    #[serde(default)]
    pub status: Option<u16>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RouteAction {
    Block,
    Fulfill,
    Delay,
}

/// What a route does to a request it matches, checked.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Block,
    Fulfill {
        status: u16,
        headers: Vec<(String, String)>,
        /// The body, base64-encoded as `Fetch.fulfillRequest` takes it.
        body: String,
    },
    Delay(Duration),
}

/// A route of a tab, as the tab list and `route`'s answer show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteSummary {
    pub id: String,
    /// The URL pattern it matches.
    pub url: String,
    pub method: Option<String>,
    pub action: RouteAction,
    /// How many more requests it matches before it goes, `None` for every one.
    pub remaining: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    id: String,
    url: String,
    method: Option<String>,
    effect: Effect,
    remaining: Option<u32>,
}

/// Which routes `unroute` removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal {
    One(String),
    All,
}

/// A tab's routes, oldest first.
#[derive(Debug, Default)]
pub(crate) struct Routes(Vec<Route>);

/// How a request paused at the request stage is answered.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Answer {
    /// The `Fetch` call that answers it now.
    Now(&'static str, Value),
    /// Let go on after the delay.
    Later(Duration),
}

/// What a route did to a request.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Applied {
    pub route: String,
    pub answer: Answer,
    pub mark: Mark,
    /// Whether the route counted the request against its `times`, which the tab list shows.
    pub counted: bool,
    /// Whether that was its last, so it is gone.
    pub spent: bool,
}

impl Effect {
    /// The effect of exactly one of `block`, `fulfill` and `delay_ms`, checked.
    pub fn of(
        block: bool,
        fulfill: Option<Fulfill>,
        delay_ms: Option<u64>,
    ) -> Result<Self, RouteError> {
        match (block, fulfill, delay_ms) {
            (true, None, None) => Ok(Self::Block),
            (false, Some(fulfill), None) => Self::fulfilled(fulfill),
            (false, None, Some(delay_ms)) => match (1..=MAX_DELAY_MS).contains(&delay_ms) {
                true => Ok(Self::Delay(Duration::from_millis(delay_ms))),
                false => Err(RouteError::Delay),
            },
            _ => Err(RouteError::Effect),
        }
    }

    fn fulfilled(fulfill: Fulfill) -> Result<Self, RouteError> {
        let status = fulfill.status.unwrap_or(DEFAULT_STATUS);
        if !STATUSES.contains(&status) {
            return Err(RouteError::Status);
        }
        let headers_fit = fulfill.headers.len() <= MAX_HEADERS
            && fulfill
                .headers
                .iter()
                .all(|(name, value)| is_token(name) && is_header_value(value));
        if !headers_fit {
            return Err(RouteError::Header);
        }
        if fulfill.body.len() > MAX_BODY_BYTES {
            return Err(RouteError::Body);
        }
        Ok(Self::Fulfill {
            status,
            headers: fulfill.headers.into_iter().collect(),
            body: STANDARD.encode(fulfill.body),
        })
    }

    fn action(&self) -> RouteAction {
        match self {
            Self::Block => RouteAction::Block,
            Self::Fulfill { .. } => RouteAction::Fulfill,
            Self::Delay(_) => RouteAction::Delay,
        }
    }
}

impl Route {
    /// A route of requests whose URL matches pattern `url` and, when it names one, whose method is
    /// `method`, which does `effect` to `times` of them or to every one.
    pub fn new(
        url: String,
        method: Option<String>,
        effect: Effect,
        times: Option<u32>,
    ) -> Result<Self, RouteError> {
        if !is_pattern(&url) {
            return Err(RouteError::Pattern);
        }
        let method = method
            .map(|method| match is_token(&method) {
                true => Ok(method.to_ascii_uppercase()),
                false => Err(RouteError::Method),
            })
            .transpose()?;
        if times == Some(0) {
            return Err(RouteError::Times);
        }
        Ok(Self {
            id: format!(
                "{ROUTE_PREFIX}{}",
                ROUTES.fetch_add(1, Ordering::Relaxed) + 1
            ),
            url,
            method,
            effect,
            remaining: times,
        })
    }

    fn matches(&self, url: &str, method: &str) -> bool {
        self.method
            .as_ref()
            .is_none_or(|wanted| wanted.eq_ignore_ascii_case(method))
            && matches(&self.url, url)
    }

    fn summary(&self) -> RouteSummary {
        RouteSummary {
            id: self.id.clone(),
            url: self.url.clone(),
            method: self.method.clone(),
            action: self.effect.action(),
            remaining: self.remaining,
        }
    }

    /// How this route answers paused request `request_id`, and what the network log says of it.
    fn answer(&self, request_id: &Value) -> (Answer, Mark) {
        match &self.effect {
            Effect::Block => (
                Answer::Now(
                    FAIL_REQUEST,
                    json!({ "requestId": request_id, "errorReason": BLOCKED_BY_CLIENT }),
                ),
                Mark::Blocked(format!("{ROUTE_BLOCKED} {}", self.id)),
            ),
            Effect::Fulfill {
                status,
                headers,
                body,
            } => {
                let headers: Vec<Value> = headers
                    .iter()
                    .map(|(name, value)| json!({ "name": name, "value": value }))
                    .collect();
                (
                    Answer::Now(
                        FULFILL_REQUEST,
                        json!({
                            "requestId": request_id,
                            "responseCode": status,
                            "responseHeaders": headers,
                            "body": body,
                        }),
                    ),
                    Mark::Routed(format!("{ROUTE_FULFILLED} {} with {status}", self.id)),
                )
            }
            Effect::Delay(delay) => (
                Answer::Later(*delay),
                Mark::Routed(format!(
                    "delayed {} ms by agent route {}",
                    delay.as_millis(),
                    self.id
                )),
            ),
        }
    }
}

impl Removal {
    pub fn of(route: Option<String>, all: bool) -> Result<Self, RouteError> {
        match (route, all) {
            (Some(route), false) => Ok(Self::One(route)),
            (None, true) => Ok(Self::All),
            _ => Err(RouteError::Removal),
        }
    }

    /// Whether this removes route `route`.
    pub(crate) fn takes(&self, route: &str) -> bool {
        match self {
            Self::One(id) => id == route,
            Self::All => true,
        }
    }
}

impl Routes {
    /// Adds `route`, answered with its id.
    pub(crate) fn add(&mut self, route: Route) -> Result<String, RouteError> {
        if self.0.len() >= MAX_ROUTES {
            return Err(RouteError::Full);
        }
        let id = route.id.clone();
        self.0.push(route);
        Ok(id)
    }

    pub(crate) fn remove(&mut self, removal: &Removal) -> Result<(), RouteError> {
        let before = self.0.len();
        self.0.retain(|route| !removal.takes(&route.id));
        match (removal, self.0.len() < before) {
            (Removal::One(_), false) => Err(RouteError::Missing),
            _ => Ok(()),
        }
    }

    pub(crate) fn summaries(&self) -> Vec<RouteSummary> {
        self.0.iter().map(Route::summary).collect()
    }

    /// The URL patterns of the routes, each once.
    pub(crate) fn patterns(&self) -> Vec<String> {
        let mut patterns: Vec<String> = Vec::new();
        for route in &self.0 {
            if !patterns.contains(&route.url) {
                patterns.push(route.url.clone());
            }
        }
        patterns
    }

    /// What the newest route that matches `url` and `method` does to paused request
    /// `request_id`, counting it against the route's `times`.
    pub(crate) fn apply(&mut self, url: &str, method: &str, request_id: &Value) -> Option<Applied> {
        let index = self
            .0
            .iter()
            .rposition(|route| route.matches(url, method))?;
        let route = &mut self.0[index];
        let (answer, mark) = route.answer(request_id);
        let counted = route.remaining.is_some();
        route.remaining = route.remaining.map(|left| left.saturating_sub(1));
        let spent = route.remaining == Some(0);
        let route = match spent {
            true => self.0.remove(index).id,
            false => route.id.clone(),
        };
        Some(Applied {
            route,
            answer,
            mark,
            counted,
            spent,
        })
    }
}

/// Whether `url` matches `pattern` whole, as `Fetch.enable`'s `urlPattern` matches: `*` any run
/// of characters, `?` one, and `\` makes the next character plain.
pub(crate) fn matches(pattern: &str, url: &str) -> bool {
    let (pattern, url) = (pattern.as_bytes(), url.as_bytes());
    let (mut at, mut read) = (0, 0);
    let mut backtrack: Option<(usize, usize)> = None;
    while read < url.len() {
        let step = match pattern.get(at) {
            Some(&ANY_RUN) => {
                backtrack = Some((at + 1, read));
                at += 1;
                continue;
            }
            Some(&ANY_ONE) => Some(1),
            Some(&ESCAPE) => (pattern.get(at + 1) == Some(&url[read])).then_some(2),
            Some(&plain) => (plain == url[read]).then_some(1),
            None => None,
        };
        match (step, backtrack) {
            (Some(width), _) => {
                at += width;
                read += 1;
            }
            (None, Some((after_run, from))) => {
                at = after_run;
                read = from + 1;
                backtrack = Some((after_run, from + 1));
            }
            (None, None) => return false,
        }
    }
    pattern[at..].iter().all(|byte| *byte == ANY_RUN)
}

/// Whether `pattern` is one `route` takes: up to [`MAX_PATTERN_CHARS`] characters on one line,
/// without a `\` that escapes nothing.
fn is_pattern(pattern: &str) -> bool {
    let trailing_escapes = pattern
        .bytes()
        .rev()
        .take_while(|byte| *byte == ESCAPE)
        .count();
    !pattern.is_empty()
        && pattern.chars().count() <= MAX_PATTERN_CHARS
        && !pattern.chars().any(char::is_control)
        && trailing_escapes % 2 == 0
}

fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || TOKEN_MARKS.contains(&byte))
}

fn is_header_value(text: &str) -> bool {
    !text
        .chars()
        .any(|character| matches!(character, '\r' | '\n' | '\0'))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const API: &str = "*://api.example.com/*";
    const REQUEST: &str = "interception-job-1.0";

    fn route(url: &str, method: Option<&str>, effect: Effect, times: Option<u32>) -> Route {
        Route::new(url.to_owned(), method.map(str::to_owned), effect, times).unwrap()
    }

    #[test_case(API, "https://api.example.com/users", true ; "run_matches_a_path")]
    #[test_case(API, "https://www.example.com/users", false ; "other_host")]
    #[test_case("https://shop.example/*", "https://shop.example/", true ; "run_matches_nothing")]
    #[test_case("https://shop.example/a?c", "https://shop.example/abc", true ; "question_mark_matches_one")]
    #[test_case("https://shop.example/a?c", "https://shop.example/ac", false ; "question_mark_needs_one")]
    #[test_case("https://shop.example/search\\?q=*", "https://shop.example/search?q=shoes", true ; "escaped_question_mark_is_plain")]
    #[test_case("https://shop.example/search\\?q=*", "https://shop.example/searchXq=shoes", false ; "escaped_question_mark_matches_only_itself")]
    #[test_case("*.json", "https://shop.example/data.json", true ; "suffix")]
    #[test_case("*.json", "https://shop.example/data.json?v=2", false ; "the_whole_url")]
    #[test_case("*a*b*c", "https://x/aaabbbccc", true ; "runs_backtrack")]
    #[test_case("http*://*", "https://shop.example/", true ; "the_policies_pattern")]
    fn patterns_match_as_fetch_enable_does(pattern: &str, url: &str, matched: bool) {
        assert_eq!(matches(pattern, url), matched);
    }

    #[test_case("" ; "empty")]
    #[test_case("https://shop.example/\\" ; "trailing_escape")]
    #[test_case("https://shop.example/\n*" ; "two_lines")]
    fn unreadable_patterns_are_refused(pattern: &str) {
        let refused = Route::new(pattern.to_owned(), None, Effect::Block, None);
        assert_eq!(refused, Err(RouteError::Pattern));
    }

    #[test]
    fn a_pattern_past_its_length_is_refused() {
        let long = format!("https://shop.example/{}", "a".repeat(MAX_PATTERN_CHARS));
        let refused = Route::new(long, None, Effect::Block, None);
        assert_eq!(refused, Err(RouteError::Pattern));
    }

    #[test_case(true, None, None, Ok(RouteAction::Block) ; "block")]
    #[test_case(false, Some(Fulfill::default()), None, Ok(RouteAction::Fulfill) ; "fulfill")]
    #[test_case(false, None, Some(500), Ok(RouteAction::Delay) ; "delay")]
    #[test_case(false, None, None, Err(RouteError::Effect) ; "nothing")]
    #[test_case(true, None, Some(500), Err(RouteError::Effect) ; "block_and_delay")]
    #[test_case(false, Some(Fulfill::default()), Some(500), Err(RouteError::Effect) ; "fulfill_and_delay")]
    #[test_case(false, None, Some(0), Err(RouteError::Delay) ; "no_delay")]
    #[test_case(false, None, Some(MAX_DELAY_MS + 1), Err(RouteError::Delay) ; "delay_past_a_minute")]
    fn a_route_does_exactly_one_thing(
        block: bool,
        fulfill: Option<Fulfill>,
        delay_ms: Option<u64>,
        expected: Result<RouteAction, RouteError>,
    ) {
        assert_eq!(
            Effect::of(block, fulfill, delay_ms).map(|effect| effect.action()),
            expected
        );
    }

    #[test_case(Fulfill { status: Some(199), ..Fulfill::default() }, RouteError::Status ; "informational_status")]
    #[test_case(Fulfill { status: Some(600), ..Fulfill::default() }, RouteError::Status ; "status_past_599")]
    #[test_case(Fulfill { headers: BTreeMap::from([("Bad Name".to_owned(), "x".to_owned())]), ..Fulfill::default() }, RouteError::Header ; "header_name_with_a_space")]
    #[test_case(Fulfill { headers: BTreeMap::from([("X-Split".to_owned(), "a\r\nSet-Cookie: b".to_owned())]), ..Fulfill::default() }, RouteError::Header ; "header_value_on_two_lines")]
    #[test_case(Fulfill { body: "a".repeat(MAX_BODY_BYTES + 1), ..Fulfill::default() }, RouteError::Body ; "body_past_its_cap")]
    fn fulfill_responses_out_of_bounds_are_refused(fulfill: Fulfill, refusal: RouteError) {
        assert_eq!(Effect::of(false, Some(fulfill), None), Err(refusal));
    }

    #[test]
    fn too_many_headers_are_refused() {
        let headers = (0..=MAX_HEADERS)
            .map(|index| (format!("X-Header-{index}"), String::new()))
            .collect();
        let fulfill = Fulfill {
            headers,
            ..Fulfill::default()
        };
        assert_eq!(
            Effect::of(false, Some(fulfill), None),
            Err(RouteError::Header)
        );
    }

    #[test_case(Some("get"), Ok(Some("GET")) ; "uppercased")]
    #[test_case(None, Ok(None) ; "any_method")]
    #[test_case(Some("GE T"), Err(RouteError::Method) ; "with_a_space")]
    #[test_case(Some(""), Err(RouteError::Method) ; "empty")]
    fn methods_are_http_tokens(method: Option<&str>, expected: Result<Option<&str>, RouteError>) {
        let made = Route::new(
            API.to_owned(),
            method.map(str::to_owned),
            Effect::Block,
            None,
        );
        assert_eq!(
            made.as_ref().map(|route| route.method.as_deref()),
            expected.as_ref().map(|method| *method)
        );
    }

    #[test]
    fn no_times_is_refused() {
        let refused = Route::new(API.to_owned(), None, Effect::Block, Some(0));
        assert_eq!(refused, Err(RouteError::Times));
    }

    #[test_case(Some("one".to_owned()), false, Ok(Removal::One("one".to_owned())) ; "one")]
    #[test_case(None, true, Ok(Removal::All) ; "all")]
    #[test_case(None, false, Err(RouteError::Removal) ; "neither")]
    #[test_case(Some("one".to_owned()), true, Err(RouteError::Removal) ; "both")]
    fn unroute_takes_one_route_or_all(
        route: Option<String>,
        all: bool,
        expected: Result<Removal, RouteError>,
    ) {
        assert_eq!(Removal::of(route, all), expected);
    }

    #[test]
    fn a_fulfill_route_answers_with_its_response_in_base64() {
        let fulfill = Fulfill {
            status: Some(503),
            headers: BTreeMap::from([("Content-Type".to_owned(), "text/plain".to_owned())]),
            body: "down".to_owned(),
        };
        let mut routes = Routes::default();
        let id = routes
            .add(route(
                API,
                None,
                Effect::of(false, Some(fulfill), None).unwrap(),
                None,
            ))
            .unwrap();

        let applied = routes
            .apply("https://api.example.com/status", "GET", &json!(REQUEST))
            .unwrap();

        assert_eq!(
            applied.answer,
            Answer::Now(
                FULFILL_REQUEST,
                json!({
                    "requestId": REQUEST,
                    "responseCode": 503,
                    "responseHeaders": [{ "name": "Content-Type", "value": "text/plain" }],
                    "body": STANDARD.encode("down"),
                })
            )
        );
        assert_eq!(
            applied.mark,
            Mark::Routed(format!("{ROUTE_FULFILLED} {id} with 503"))
        );
        assert!(!applied.counted && !applied.spent);
    }

    #[test]
    fn the_newest_matching_route_decides() {
        let mut routes = Routes::default();
        routes.add(route(API, None, Effect::Block, None)).unwrap();
        let newer = routes
            .add(route(
                API,
                Some("POST"),
                Effect::Delay(Duration::from_millis(500)),
                None,
            ))
            .unwrap();
        let url = "https://api.example.com/cart";

        let posted = routes.apply(url, "POST", &json!(REQUEST)).unwrap();
        let got = routes.apply(url, "GET", &json!(REQUEST)).unwrap();

        assert_eq!(
            (posted.route.as_str(), posted.answer),
            (newer.as_str(), Answer::Later(Duration::from_millis(500)))
        );
        assert!(matches!(got.mark, Mark::Blocked(reason) if reason.starts_with(ROUTE_BLOCKED)));
        assert!(
            routes
                .apply("https://elsewhere.example/", "GET", &json!(REQUEST))
                .is_none()
        );
    }

    #[test]
    fn a_route_goes_once_it_matched_its_times() {
        let mut routes = Routes::default();
        routes
            .add(route(API, None, Effect::Block, Some(2)))
            .unwrap();
        let url = "https://api.example.com/";

        let first = routes.apply(url, "GET", &json!(REQUEST)).unwrap();
        let left = routes.summaries()[0].remaining;
        let second = routes.apply(url, "GET", &json!(REQUEST)).unwrap();

        assert_eq!((first.counted, first.spent, left), (true, false, Some(1)));
        assert_eq!((second.counted, second.spent), (true, true));
        assert!(routes.summaries().is_empty());
        assert!(routes.apply(url, "GET", &json!(REQUEST)).is_none());
    }

    #[test]
    fn routes_past_the_cap_are_refused_and_removal_names_a_route() {
        let mut routes = Routes::default();
        for _ in 0..MAX_ROUTES {
            routes.add(route(API, None, Effect::Block, None)).unwrap();
        }

        let refused = routes.add(route(API, None, Effect::Block, None));
        let missing = routes.remove(&Removal::One("rt_none".to_owned()));

        assert_eq!(refused, Err(RouteError::Full));
        assert_eq!(missing, Err(RouteError::Missing));
        assert_eq!(routes.patterns(), [API]);
        assert_eq!(routes.remove(&Removal::All), Ok(()));
        assert!(routes.patterns().is_empty());
    }
}
