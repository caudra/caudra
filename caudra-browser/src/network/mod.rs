//! A tab's network log: every hop of every request since the tab opened, its page's and those of
//! its dedicated workers and frames of other sites, kept within a byte budget across navigations,
//! which the agent's `network`, `request` and `har` calls read. Hops recorded while the user held
//! the tab never reach the agent, and secrets reach it masked.

mod answer;
mod har;
mod inspect;
mod record;
pub(crate) mod redact;
mod summary;

use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::child::ChildKind;
pub(crate) use inspect::Secrets;
pub(crate) use record::{NetworkRecord, StackFrame};

use record::{Headers, Response, Stamp, headers, headers_cost};

/// What a tab keeps of its requests, headers and pending joins included, before it forgets the
/// oldest.
const MAX_LOG_BYTES: usize = 8 * 1024 * 1024;
/// The most hops a tab keeps, however small.
const MAX_RECORDS: usize = 5000;
/// ExtraInfo events a tab keeps while their hop has not arrived; Chromium may never send it.
const MAX_PENDING: usize = 256;
/// What `Network.enable` lets Chromium keep of a tab's response bodies, for `request` and `har`
/// to read after the page used them. Chromium's own defaults differ by version and platform;
/// these keep one body up to [`MAX_RESOURCE_BUFFER`] readable while capping what a tab holds in
/// the renderer.
const MAX_TOTAL_BUFFER: u64 = 64 * 1024 * 1024;
const MAX_RESOURCE_BUFFER: u64 = 16 * 1024 * 1024;
const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 500;
const DOCUMENT: &str = "Document";
const NET_BLOCKED_BY_CLIENT: &str = "net::ERR_BLOCKED_BY_CLIENT";
const STATUS_CLASS: u16 = 100;
const HTTP_OK: u16 = 200;
pub const NO_REQUEST: &str = "this tab has no request with that id; browser.network lists them";

/// The parameters of a tab's `Network.enable`.
pub(crate) fn enable_params() -> Value {
    json!({ "maxTotalBufferSize": MAX_TOTAL_BUFFER, "maxResourceBufferSize": MAX_RESOURCE_BUFFER })
}

/// A class of status, or failure, that `network` filters on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StatusClass {
    #[serde(rename = "1xx")]
    Informational,
    #[serde(rename = "2xx")]
    Success,
    #[serde(rename = "3xx")]
    Redirection,
    #[serde(rename = "4xx")]
    ClientError,
    #[serde(rename = "5xx")]
    ServerError,
    #[serde(rename = "failed")]
    Failed,
}

/// A status code, or a class of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StatusFilter {
    Code(u16),
    Class(StatusClass),
}

impl StatusFilter {
    fn admits(self, record: &NetworkRecord) -> bool {
        let status = record.status();
        match self {
            Self::Code(code) => status == Some(code),
            Self::Class(StatusClass::Failed) => record.failed.is_some(),
            Self::Class(class) => {
                let first = match class {
                    StatusClass::Informational => 1,
                    StatusClass::Success => 2,
                    StatusClass::Redirection => 3,
                    StatusClass::ClientError => 4,
                    StatusClass::ServerError | StatusClass::Failed => 5,
                };
                status.is_some_and(|status| status / STATUS_CLASS == first)
            }
        }
    }
}

/// Which hops `network` and `har` take: each field left out takes them all. Unknown fields are
/// refused, so a misspelt one never widens the answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Filter {
    /// Part of the URL as the agent sees it, secrets masked.
    pub url: Option<String>,
    /// Chromium's resource type, such as `Fetch` or `Script`. Case does not matter.
    #[serde(rename = "type")]
    pub resource: Option<String>,
    pub status: Option<StatusFilter>,
    pub method: Option<String>,
    pub failed: Option<bool>,
    /// Only hops after this id.
    pub since: Option<u64>,
    /// Hops of earlier pages of the tab too, not only of the one it shows.
    pub all_pages: bool,
    /// The most hops to answer with: [`DEFAULT_LIMIT`] for `network` by default, at most
    /// [`MAX_LIMIT`].
    pub limit: Option<usize>,
}

impl Filter {
    fn admits(&self, record: &NetworkRecord) -> bool {
        let matches = |wanted: &Option<String>, value: Option<&str>| {
            wanted
                .as_ref()
                .is_none_or(|wanted| value.is_some_and(|value| value.eq_ignore_ascii_case(wanted)))
        };
        matches(&self.resource, record.resource.as_deref())
            && matches(&self.method, Some(&record.method))
            && self
                .failed
                .is_none_or(|failed| failed == record.failed.is_some())
            && self.status.is_none_or(|status| status.admits(record))
            && self.url.as_ref().is_none_or(|part| {
                redact::url(&record.url)
                    .0
                    .to_lowercase()
                    .contains(&part.to_lowercase())
            })
    }
}

/// What the tab's interception did to a request, which the log keeps with its hop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Mark {
    /// A policy or an agent route blocked it, for this reason.
    Blocked(String),
    /// An agent route answered or delayed it, as this says.
    Routed(String),
}

impl Mark {
    fn cost(&self) -> usize {
        match self {
            Self::Blocked(text) | Self::Routed(text) => text.len(),
        }
    }

    fn apply(self, record: &mut NetworkRecord) {
        record.stamp.intercepted = true;
        match self {
            Self::Blocked(reason) => record.blocked = Some(reason),
            Self::Routed(note) => record.routed = Some(note),
        }
    }
}

/// Where the tab stands as an event arrives.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Seen<'a> {
    /// The tab's main frame, whose document requests start a page.
    pub main_frame: &'a str,
    pub user_held: bool,
    pub intercepted: bool,
    /// The worker or frame of another site whose session told of it, `None` for the tab's own.
    pub from: Option<(ChildKind, &'a str)>,
}

impl Seen<'_> {
    /// The session that holds the body of a response the event tells of.
    fn holder(&self) -> Option<String> {
        self.from.map(|(_, session)| session.to_owned())
    }
}

/// A response the tab already loaded, which `Network.getResponseBody` can read again.
pub(crate) struct Loaded {
    pub request: String,
    pub mime: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Sent,
    Received,
}

/// An ExtraInfo event: the headers that went out or came in for a hop, which Chromium sends
/// before or after the hop's own event, or never.
#[derive(Debug, Clone, PartialEq)]
struct Extra {
    request_id: String,
    side: Side,
    headers: Headers,
    /// The status the headers came with.
    status: Option<u16>,
}

impl Extra {
    fn of(side: Side, params: &Value) -> Self {
        Self {
            request_id: params["requestId"].as_str().unwrap_or_default().to_owned(),
            side,
            headers: headers(&params["headers"]),
            status: params["statusCode"]
                .as_u64()
                .and_then(|status| u16::try_from(status).ok()),
        }
    }

    fn cost(&self) -> usize {
        self.request_id.len() + headers_cost(&self.headers)
    }

    /// Whether `record` still lacks what this brings.
    fn fits(&self, record: &NetworkRecord) -> bool {
        match self.side {
            Side::Sent => record.sent_headers.is_none(),
            Side::Received => {
                record.received_headers.is_none()
                    && record
                        .status()
                        .is_none_or(|status| Some(status) == self.status)
            }
        }
    }

    fn apply(self, record: &mut NetworkRecord) {
        match self.side {
            Side::Sent => record.sent_headers = Some(self.headers),
            Side::Received => record.received_headers = Some(self.headers),
        }
    }
}

/// The hops a query takes, oldest first, and what it leaves out.
pub(crate) struct Selection<'a> {
    pub hops: Vec<&'a NetworkRecord>,
    /// Whether more hops matched than `hops` holds.
    pub more: bool,
    /// The hops of the pages asked about that the user's hold keeps from the agent, whatever
    /// else the filter asks.
    pub hidden: usize,
    /// Every hop the filter takes on the pages asked about, wherever `since` starts.
    pub matched: Vec<&'a NetworkRecord>,
}

#[derive(Debug, Default)]
pub(crate) struct NetworkLog {
    records: VecDeque<NetworkRecord>,
    /// The newest hop of each Chromium request id.
    latest: HashMap<String, u64>,
    pending: VecDeque<Extra>,
    /// What the tab's interception did to requests before Chromium told of them.
    marks: VecDeque<(String, Mark)>,
    last_seq: u64,
    page: u64,
    cost: usize,
    dropped: u64,
}

impl NetworkLog {
    /// Takes in network event `method` of the tab.
    pub(crate) fn on_event(&mut self, method: &str, params: &Value, seen: Seen<'_>) {
        let Some(id) = params["requestId"].as_str() else {
            return;
        };
        match method {
            "Network.requestWillBeSent" => self.sent(id, params, seen),
            "Network.requestWillBeSentExtraInfo" => self.extra(Extra::of(Side::Sent, params)),
            "Network.responseReceivedExtraInfo" => self.extra(Extra::of(Side::Received, params)),
            "Network.responseReceived" => self.update(id, |record| {
                record.response = Some(Response::of(&params["response"]));
                record.session = seen.holder();
            }),
            "Network.requestServedFromCache" => {
                self.update(id, |record| record.from_memory_cache = true);
            }
            "Network.dataReceived" => {
                let length = params["dataLength"].as_u64().unwrap_or_default();
                if let Some(record) = self.latest(id).and_then(|seq| self.record_mut(seq)) {
                    record.decoded += length;
                }
            }
            "Network.loadingFinished" => self.update(id, |record| {
                record.finished = true;
                record.session = seen.holder();
                record.ended = params["timestamp"].as_f64();
                record.transfer = params["encodedDataLength"]
                    .as_f64()
                    .map(|bytes| bytes as u64);
            }),
            "Network.loadingFailed" => self.update(id, |record| {
                let error = params["errorText"].as_str().unwrap_or_default();
                record.ended = params["timestamp"].as_f64();
                record.failed = Some(error.to_owned());
                let reason = params["blockedReason"]
                    .as_str()
                    .or((error == NET_BLOCKED_BY_CLIENT).then_some(error));
                if let Some(reason) = reason
                    && record.blocked.is_none()
                {
                    record.blocked = Some(reason.to_owned());
                }
            }),
            _ => {}
        }
    }

    /// The tab's interception did `mark` to request `id`: its hop under way, or the next to
    /// start, since Chromium may tell of the pause before the request.
    pub(crate) fn mark(&mut self, id: &str, mark: Mark) {
        let under_way = self.latest(id).filter(|seq| {
            self.record(*seq)
                .is_some_and(|record| record.response.is_none() && record.ended.is_none())
        });
        match under_way {
            Some(seq) => self.update_hop(seq, |record| mark.apply(record)),
            None => {
                self.cost += id.len() + mark.cost();
                self.marks.push_back((id.to_owned(), mark));
                while self.marks.len() > MAX_PENDING
                    && let Some((id, mark)) = self.marks.pop_front()
                {
                    self.cost -= id.len() + mark.cost();
                }
                self.trim();
            }
        }
    }

    /// The newest hop to `url` that loaded whole with status 200.
    pub(crate) fn loaded(&self, url: &str) -> Option<Loaded> {
        self.records
            .iter()
            .rev()
            .find(|record| record.url == url)
            .filter(|record| record.finished && record.redirected_to.is_none())
            .filter(|record| record.failed.is_none() && record.status() == Some(HTTP_OK))
            .map(|record| Loaded {
                request: record.request_id.clone(),
                mime: record.mime().map(str::to_owned),
            })
    }

    /// Hop `seq`, unless the user held the tab when it started.
    pub(crate) fn visible(&self, seq: u64) -> Option<&NetworkRecord> {
        self.record(seq).filter(|record| !record.stamp.user_held)
    }

    /// Hops the log forgot to stay within its budget.
    pub(crate) fn dropped(&self) -> u64 {
        self.dropped
    }

    /// The id of the newest hop, which a later `since` takes the hops after.
    pub(crate) fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// The hops `filter` takes, at most `limit` of them after its `since`.
    pub(crate) fn select(&self, filter: &Filter, limit: Option<usize>) -> Selection<'_> {
        let in_scope: Vec<&NetworkRecord> = self
            .records
            .iter()
            .filter(|record| filter.all_pages || record.stamp.page == self.page)
            .collect();
        let hidden = in_scope
            .iter()
            .filter(|record| record.stamp.user_held)
            .count();
        let matched: Vec<&NetworkRecord> = in_scope
            .into_iter()
            .filter(|record| !record.stamp.user_held && filter.admits(record))
            .collect();
        let after: Vec<&NetworkRecord> = matched
            .iter()
            .copied()
            .filter(|record| filter.since.is_none_or(|since| record.seq > since))
            .collect();
        let limit = limit.unwrap_or(after.len());
        Selection {
            more: after.len() > limit,
            hops: after.into_iter().take(limit).collect(),
            hidden,
            matched,
        }
    }

    fn latest(&self, id: &str) -> Option<u64> {
        self.latest.get(id).copied()
    }

    fn index(&self, seq: u64) -> Option<usize> {
        let first = self.records.front()?.seq;
        usize::try_from(seq.checked_sub(first)?)
            .ok()
            .filter(|index| *index < self.records.len())
    }

    fn record(&self, seq: u64) -> Option<&NetworkRecord> {
        self.records.get(self.index(seq)?)
    }

    fn record_mut(&mut self, seq: u64) -> Option<&mut NetworkRecord> {
        let index = self.index(seq)?;
        self.records.get_mut(index)
    }

    /// Changes the newest hop of request `id`.
    fn update(&mut self, id: &str, change: impl FnOnce(&mut NetworkRecord)) {
        if let Some(seq) = self.latest(id) {
            self.update_hop(seq, change);
        }
    }

    /// Changes hop `seq`, keeping the log's cost of it up to date.
    fn update_hop(&mut self, seq: u64, change: impl FnOnce(&mut NetworkRecord)) {
        let Some(record) = self.record_mut(seq) else {
            return;
        };
        let before = record.cost;
        change(record);
        record.cost = record.estimate();
        let after = record.cost;
        self.cost = self.cost - before + after;
        self.trim();
    }

    /// A hop starts: the first of request `id`, or the next after a redirect, which ends the one
    /// before. A main-frame document request starts a page.
    fn sent(&mut self, id: &str, params: &Value, seen: Seen<'_>) {
        let seq = self.last_seq + 1;
        let redirect = &params["redirectResponse"];
        let previous = self.latest(id).filter(|_| redirect.is_object());
        if let Some(previous) = previous {
            self.update_hop(previous, |record| {
                record.response = Some(Response::of(redirect));
                record.ended = params["timestamp"].as_f64();
                record.finished = true;
                record.transfer = redirect["encodedDataLength"]
                    .as_f64()
                    .map(|bytes| bytes as u64);
                record.redirected_to = Some(seq);
            });
        }
        if previous.is_none()
            && params["type"] == DOCUMENT
            && params["frameId"].as_str() == Some(seen.main_frame)
        {
            self.page += 1;
        }
        let stamp = Stamp {
            page: self.page,
            user_held: seen.user_held,
            intercepted: seen.intercepted,
        };
        let mut record = NetworkRecord::sent(seq, params, stamp, previous);
        record.target = seen.from.map(|(kind, _)| kind);
        record.session = seen.holder();
        for side in [Side::Sent, Side::Received] {
            let waiting = self.pending.iter().position(|extra| {
                extra.request_id == id && extra.side == side && extra.fits(&record)
            });
            if let Some(extra) = waiting.and_then(|index| self.pending.remove(index)) {
                self.cost -= extra.cost();
                extra.apply(&mut record);
            }
        }
        if let Some(index) = self.marks.iter().position(|(marked, _)| marked == id)
            && let Some((id, mark)) = self.marks.remove(index)
        {
            self.cost -= id.len() + mark.cost();
            mark.apply(&mut record);
        }
        record.cost = record.estimate();
        self.cost += record.cost;
        self.last_seq = seq;
        self.latest.insert(id.to_owned(), seq);
        self.records.push_back(record);
        self.trim();
    }

    /// Joins `extra` to the earliest hop of its request that lacks it, or keeps it until that
    /// hop arrives.
    fn extra(&mut self, extra: Extra) {
        let mut chain = Vec::new();
        let mut at = self.latest(&extra.request_id);
        while let Some(record) = at.and_then(|seq| self.record(seq)) {
            chain.push(record);
            at = record.redirect_of;
        }
        match chain.into_iter().rev().find(|record| extra.fits(record)) {
            Some(record) => {
                let seq = record.seq;
                self.update_hop(seq, |record| extra.apply(record));
            }
            None => {
                self.cost += extra.cost();
                self.pending.push_back(extra);
                while self.pending.len() > MAX_PENDING
                    && let Some(forgotten) = self.pending.pop_front()
                {
                    self.cost -= forgotten.cost();
                }
                self.trim();
            }
        }
    }

    /// Forgets the oldest hops while the log is over its budget.
    fn trim(&mut self) {
        while self.records.len() > MAX_RECORDS
            || (self.cost > MAX_LOG_BYTES && !self.records.is_empty())
        {
            let Some(record) = self.records.pop_front() else {
                return;
            };
            self.cost -= record.cost;
            self.dropped += 1;
            if self.latest.get(&record.request_id) == Some(&record.seq) {
                self.latest.remove(&record.request_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const FRAME: &str = "F1";
    const SITE: &str = "https://shop.example";
    const ROUTED: &str = "fulfilled by agent route rt_1 with 200";
    const CHILD_SESSION: &str = "S2";

    fn seen() -> Seen<'static> {
        Seen {
            main_frame: FRAME,
            user_held: false,
            intercepted: false,
            from: None,
        }
    }

    fn told_by(from: Option<ChildKind>) -> Seen<'static> {
        Seen {
            from: from.map(|kind| (kind, CHILD_SESSION)),
            ..seen()
        }
    }

    fn sent(id: &str, url: &str) -> Value {
        json!({
            "requestId": id, "loaderId": "L1", "frameId": FRAME, "type": "Fetch",
            "request": { "method": "GET", "url": url, "headers": { "Accept": "*/*" } },
            "initiator": { "type": "script" }, "timestamp": 1.0, "wallTime": 1_700_000_000.0,
        })
    }

    fn document(id: &str, url: &str) -> Value {
        let mut params = sent(id, url);
        params["type"] = json!(DOCUMENT);
        params
    }

    fn redirected(id: &str, url: &str, status: u16) -> Value {
        let mut params = sent(id, url);
        params["redirectResponse"] = json!({ "status": status, "headers": { "Location": url } });
        params["timestamp"] = json!(1.5);
        params
    }

    fn responded(id: &str, status: u16) -> Value {
        json!({ "requestId": id, "response": { "status": status, "mimeType": "application/json", "headers": {} } })
    }

    fn sent_extra(id: &str, cookie: &str) -> Value {
        json!({ "requestId": id, "headers": { "Cookie": cookie } })
    }

    fn received_extra(id: &str, status: u16, cookie: &str) -> Value {
        json!({ "requestId": id, "statusCode": status, "headers": { "Set-Cookie": cookie } })
    }

    fn header<'a>(headers: Option<&'a Headers>, name: &str) -> Option<&'a str> {
        headers?
            .iter()
            .find(|(named, _)| named == name)
            .map(|(_, value)| value.as_str())
    }

    #[derive(Debug, Clone, Copy)]
    enum Order {
        ExtraFirst,
        ExtraLast,
    }

    #[test_case(Order::ExtraFirst ; "extra_info_before_its_hop")]
    #[test_case(Order::ExtraLast ; "extra_info_after_its_hop")]
    fn extra_info_joins_its_hop_in_either_order(order: Order) {
        let mut log = NetworkLog::default();
        let events = [
            ("Network.requestWillBeSent", sent("r1", SITE)),
            ("Network.responseReceived", responded("r1", 200)),
        ];
        let extras = [
            (
                "Network.requestWillBeSentExtraInfo",
                sent_extra("r1", "a=1"),
            ),
            (
                "Network.responseReceivedExtraInfo",
                received_extra("r1", 200, "b=2"),
            ),
        ];
        let ordered: Vec<_> = match order {
            Order::ExtraFirst => extras.iter().chain(&events).collect(),
            Order::ExtraLast => events.iter().chain(&extras).collect(),
        };
        for (method, params) in ordered {
            log.on_event(method, params, seen());
        }

        let record = log.visible(1).unwrap();
        assert_eq!(header(record.sent_headers.as_ref(), "Cookie"), Some("a=1"));
        assert_eq!(header(record.response_headers(), "Set-Cookie"), Some("b=2"));
        assert!(log.pending.is_empty());
    }

    #[test]
    fn a_hop_without_extra_info_keeps_its_own_headers() {
        let mut log = NetworkLog::default();
        log.on_event("Network.requestWillBeSent", &sent("r1", SITE), seen());

        let record = log.visible(1).unwrap();
        assert_eq!(record.sent_headers, None);
        assert_eq!(
            header(Some(record.request_headers()), "Accept"),
            Some("*/*")
        );
    }

    #[test]
    fn a_redirect_chain_numbers_each_hop_and_links_them() {
        let mut log = NetworkLog::default();
        log.on_event("Network.requestWillBeSent", &sent("r1", SITE), seen());
        log.on_event(
            "Network.responseReceivedExtraInfo",
            &received_extra("r1", 302, "first=1"),
            seen(),
        );
        log.on_event(
            "Network.requestWillBeSent",
            &redirected("r1", &format!("{SITE}/next"), 302),
            seen(),
        );
        log.on_event("Network.responseReceived", &responded("r1", 200), seen());
        log.on_event(
            "Network.responseReceivedExtraInfo",
            &received_extra("r1", 200, "second=2"),
            seen(),
        );

        let (first, second) = (log.visible(1).unwrap(), log.visible(2).unwrap());
        assert_eq!((first.status(), second.status()), (Some(302), Some(200)));
        assert_eq!(
            (first.redirected_to, second.redirect_of),
            (Some(2), Some(1))
        );
        assert!(first.finished);
        assert_eq!(first.duration(), Some(500.0));
        assert_eq!(
            header(first.response_headers(), "Set-Cookie"),
            Some("first=1")
        );
        assert_eq!(
            header(second.response_headers(), "Set-Cookie"),
            Some("second=2")
        );
    }

    #[test]
    fn a_late_extra_info_of_a_redirect_joins_the_hop_it_belongs_to() {
        let mut log = NetworkLog::default();
        log.on_event("Network.requestWillBeSent", &sent("r1", SITE), seen());
        log.on_event(
            "Network.requestWillBeSent",
            &redirected("r1", &format!("{SITE}/next"), 302),
            seen(),
        );
        log.on_event(
            "Network.responseReceivedExtraInfo",
            &received_extra("r1", 302, "first=1"),
            seen(),
        );

        assert_eq!(
            header(log.visible(1).unwrap().response_headers(), "Set-Cookie"),
            Some("first=1")
        );
        assert_eq!(log.visible(2).unwrap().received_headers, None);
    }

    #[test]
    fn the_budget_forgets_the_oldest_hops_and_counts_them() {
        let mut log = NetworkLog::default();
        let long = format!("{SITE}/{}", "x".repeat(64 * 1024));
        let total = MAX_LOG_BYTES / (64 * 1024) + 10;
        for index in 0..total {
            log.on_event(
                "Network.requestWillBeSent",
                &sent(&format!("r{index}"), &long),
                seen(),
            );
        }

        assert!(log.cost <= MAX_LOG_BYTES, "{}", log.cost);
        assert!(log.dropped() > 0);
        assert_eq!(log.records.len() as u64 + log.dropped(), total as u64);
        assert!(log.visible(1).is_none());
        assert!(log.visible(total as u64).is_some());
        assert_eq!(
            log.cost,
            log.records.iter().map(|record| record.cost).sum::<usize>()
        );
    }

    #[test]
    fn unmatched_extra_info_counts_against_the_budget_and_is_capped() {
        let mut log = NetworkLog::default();
        for index in 0..MAX_PENDING + 5 {
            log.on_event(
                "Network.requestWillBeSentExtraInfo",
                &sent_extra(&format!("r{index}"), "a=1"),
                seen(),
            );
        }

        assert_eq!(log.pending.len(), MAX_PENDING);
        assert_eq!(log.cost, log.pending.iter().map(Extra::cost).sum::<usize>());
    }

    fn filled() -> NetworkLog {
        let mut log = NetworkLog::default();
        log.on_event("Network.requestWillBeSent", &document("d1", SITE), seen());
        log.on_event("Network.responseReceived", &responded("d1", 200), seen());
        for (index, status) in [200, 404, 500, 201].into_iter().enumerate() {
            let id = format!("f{index}");
            log.on_event(
                "Network.requestWillBeSent",
                &sent(&id, &format!("{SITE}/api/{index}?token=t{index}")),
                seen(),
            );
            log.on_event("Network.responseReceived", &responded(&id, status), seen());
        }
        log.on_event(
            "Network.requestWillBeSent",
            &sent("gone", &format!("{SITE}/gone")),
            seen(),
        );
        log.on_event(
            "Network.loadingFailed",
            &json!({ "requestId": "gone", "errorText": "net::ERR_FAILED", "timestamp": 2.0 }),
            seen(),
        );
        log
    }

    fn ids(selection: &Selection<'_>) -> Vec<u64> {
        selection.hops.iter().map(|record| record.seq).collect()
    }

    #[test_case(Filter { status: Some(StatusFilter::Class(StatusClass::ClientError)), ..Filter::default() }, &[3] ; "client_errors")]
    #[test_case(Filter { status: Some(StatusFilter::Class(StatusClass::Success)), ..Filter::default() }, &[1, 2, 5] ; "successes")]
    #[test_case(Filter { status: Some(StatusFilter::Code(500)), ..Filter::default() }, &[4] ; "one_code")]
    #[test_case(Filter { status: Some(StatusFilter::Class(StatusClass::Failed)), ..Filter::default() }, &[6] ; "failed_status")]
    #[test_case(Filter { failed: Some(true), ..Filter::default() }, &[6] ; "failed")]
    #[test_case(Filter { resource: Some("document".to_owned()), ..Filter::default() }, &[1] ; "type_in_any_case")]
    #[test_case(Filter { method: Some("post".to_owned()), ..Filter::default() }, &[] ; "method")]
    #[test_case(Filter { url: Some("/API/2".to_owned()), ..Filter::default() }, &[4] ; "url_part")]
    #[test_case(Filter { url: Some("token=t2".to_owned()), ..Filter::default() }, &[] ; "url_never_matches_a_secret")]
    fn a_filter_takes_the_hops_it_names(filter: Filter, expected: &[u64]) {
        let log = filled();

        assert_eq!(ids(&log.select(&filter, None)), expected);
    }

    #[test]
    fn a_cursor_pages_through_the_hops() {
        let log = filled();
        let mut seen_ids = Vec::new();
        let mut since = None;
        loop {
            let filter = Filter {
                since,
                ..Filter::default()
            };
            let selection = log.select(&filter, Some(2));
            seen_ids.extend(ids(&selection));
            since = selection.hops.last().map(|record| record.seq);
            if !selection.more {
                break;
            }
        }

        assert_eq!(seen_ids, [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn a_navigation_starts_a_page_and_the_older_ones_stay() {
        let mut log = filled();
        log.on_event(
            "Network.requestWillBeSent",
            &document("d2", &format!("{SITE}/next")),
            seen(),
        );

        let current = log.select(&Filter::default(), None);
        let every = log.select(
            &Filter {
                all_pages: true,
                ..Filter::default()
            },
            None,
        );
        assert_eq!(ids(&current), [7]);
        assert_eq!(every.hops.len(), 7);
    }

    #[test]
    fn hops_the_user_held_the_tab_for_are_counted_but_never_shown() {
        let mut log = NetworkLog::default();
        let held = Seen {
            user_held: true,
            ..seen()
        };
        log.on_event("Network.requestWillBeSent", &document("d1", SITE), seen());
        log.on_event(
            "Network.requestWillBeSent",
            &sent("u1", &format!("{SITE}/inbox")),
            held,
        );

        let selection = log.select(
            &Filter {
                url: Some("nothing-matches".to_owned()),
                ..Filter::default()
            },
            None,
        );
        assert!(log.visible(2).is_none());
        assert_eq!((selection.hops.len(), selection.hidden), (0, 1));
    }

    #[test]
    fn a_blocked_request_keeps_the_policys_reason() {
        let mut log = NetworkLog::default();
        log.on_event("Network.requestWillBeSent", &sent("r1", SITE), seen());
        log.mark("r1", Mark::Blocked("EasyList: /ads/".to_owned()));
        log.on_event(
            "Network.loadingFailed",
            &json!({ "requestId": "r1", "errorText": NET_BLOCKED_BY_CLIENT, "timestamp": 2.0 }),
            seen(),
        );

        let record = log.visible(1).unwrap();
        assert_eq!(record.blocked.as_deref(), Some("EasyList: /ads/"));
        assert_eq!(record.failed.as_deref(), Some(NET_BLOCKED_BY_CLIENT));
    }

    #[test]
    fn a_block_told_before_its_request_joins_it() {
        let mut log = NetworkLog::default();
        log.mark("r1", Mark::Blocked("EasyList: /ads/".to_owned()));
        log.on_event("Network.requestWillBeSent", &sent("r1", SITE), seen());

        assert_eq!(
            log.visible(1).unwrap().blocked.as_deref(),
            Some("EasyList: /ads/")
        );
        assert!(log.marks.is_empty());
        assert_eq!(log.cost, log.visible(1).unwrap().cost);
    }

    #[test_case(true ; "told_before_its_request")]
    #[test_case(false ; "told_after_its_request")]
    fn a_routed_request_keeps_what_the_route_did(before: bool) {
        let mut log = NetworkLog::default();
        let mark = || Mark::Routed(ROUTED.to_owned());
        if before {
            log.mark("r1", mark());
        }
        log.on_event("Network.requestWillBeSent", &sent("r1", SITE), seen());
        if !before {
            log.mark("r1", mark());
        }

        let record = log.visible(1).unwrap();
        assert_eq!(
            (
                record.routed.as_deref(),
                record.blocked.as_deref(),
                record.stamp.intercepted
            ),
            (Some(ROUTED), None, true)
        );
        assert_eq!(log.cost, record.cost);
    }

    #[test]
    fn the_newest_whole_response_to_a_url_is_loaded() {
        let mut log = filled();
        log.on_event(
            "Network.loadingFinished",
            &json!({ "requestId": "d1", "timestamp": 2.0, "encodedDataLength": 10 }),
            seen(),
        );

        assert_eq!(
            log.loaded(SITE).map(|loaded| loaded.request),
            Some("d1".to_owned())
        );
        assert!(log.loaded(&format!("{SITE}/gone")).is_none());
    }

    #[test_case(Some(ChildKind::Worker), Some(ChildKind::Worker) ; "a_workers_own_request")]
    #[test_case(Some(ChildKind::Frame), Some(ChildKind::Frame) ; "a_frames_own_request")]
    #[test_case(None, Some(ChildKind::Worker) ; "a_workers_script_the_page_requested")]
    #[test_case(None, None ; "the_pages_request")]
    fn a_hop_names_who_made_it_and_whose_session_holds_its_body(
        sent_by: Option<ChildKind>,
        finished_in: Option<ChildKind>,
    ) {
        let mut log = NetworkLog::default();
        log.on_event(
            "Network.requestWillBeSent",
            &sent("r1", SITE),
            told_by(sent_by),
        );
        log.on_event("Network.responseReceived", &responded("r1", 200), seen());
        log.on_event(
            "Network.loadingFinished",
            &json!({ "requestId": "r1", "timestamp": 2.0, "encodedDataLength": 10 }),
            told_by(finished_in),
        );

        let record = log.visible(1).unwrap();
        assert_eq!(record.target, sent_by);
        assert_eq!(
            record.session.as_deref(),
            finished_in.map(|_| CHILD_SESSION)
        );
        assert_eq!(log.cost, record.cost);
    }

    #[test_case(json!({ "status": "4xx", "all_pages": true, "limit": 5 }), Filter { status: Some(StatusFilter::Class(StatusClass::ClientError)), all_pages: true, limit: Some(5), ..Filter::default() } ; "class")]
    #[test_case(json!({ "status": 404, "type": "Fetch" }), Filter { status: Some(StatusFilter::Code(404)), resource: Some("Fetch".to_owned()), ..Filter::default() } ; "code_and_type")]
    fn filters_parse_as_the_agent_writes_them(value: Value, expected: Filter) {
        assert_eq!(serde_json::from_value::<Filter>(value).unwrap(), expected);
    }
}
