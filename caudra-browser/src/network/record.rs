//! One hop of a request a tab made, as Chromium's network events tell of it: what went out, what
//! came back, how long each part took, and who held the tab when it started.

use serde::Deserialize;
use serde_json::Value;

use crate::child::ChildKind;

/// The initiator stack frames a record keeps, nearest first.
const MAX_INITIATOR_FRAMES: usize = 5;
/// What a record costs beyond its strings, roughly: its fields and their allocations.
const RECORD_OVERHEAD: usize = 512;
/// What each header and stack frame costs beyond its strings.
const ENTRY_OVERHEAD: usize = 48;
const MILLIS_PER_SECOND: f64 = 1000.0;
/// Chromium's value for a timing phase that did not happen.
const NO_PHASE: f64 = -1.0;
const DISK_CACHE: &str = "disk";
const MEMORY_CACHE: &str = "memory";
const PREFETCH_CACHE: &str = "prefetch";

/// HTTP headers as Chromium reports them: one value per name, repeats joined by newlines.
pub(crate) type Headers = Vec<(String, String)>;

/// `value`, a CDP headers object, as [`Headers`].
pub(crate) fn headers(value: &Value) -> Headers {
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, value)| {
            let value = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            (name.clone(), value)
        })
        .collect()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn number(value: &Value) -> Option<u32> {
    value.as_u64().and_then(|number| u32::try_from(number).ok())
}

/// A frame of the script stack that started a request. Lines and columns count from 0.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub(crate) struct StackFrame {
    pub function: String,
    pub url: String,
    pub script: String,
    pub line: u32,
    pub column: u32,
}

/// What started a request: the parser, a script, a preload or another request.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Initiator {
    /// Chromium's `type`, such as `parser` or `script`.
    pub kind: String,
    pub url: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub frames: Vec<StackFrame>,
}

impl Initiator {
    /// `value`, a CDP initiator, with the nearest frames of its stack and of the async stacks
    /// it continues.
    fn of(value: &Value) -> Self {
        let mut frames = Vec::new();
        let mut stack = &value["stack"];
        while stack.is_object() && frames.len() < MAX_INITIATOR_FRAMES {
            frames.extend(
                stack["callFrames"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(MAX_INITIATOR_FRAMES - frames.len())
                    .map(|frame| StackFrame {
                        function: text(&frame["functionName"]),
                        url: text(&frame["url"]),
                        script: text(&frame["scriptId"]),
                        line: number(&frame["lineNumber"]).unwrap_or_default(),
                        column: number(&frame["columnNumber"]).unwrap_or_default(),
                    }),
            );
            stack = &stack["parent"];
        }
        Self {
            kind: text(&value["type"]),
            url: value["url"].as_str().map(str::to_owned),
            line: number(&value["lineNumber"]),
            column: number(&value["columnNumber"]),
            frames,
        }
    }

    fn cost(&self) -> usize {
        self.kind.len()
            + self.url.as_ref().map_or(0, String::len)
            + self
                .frames
                .iter()
                .map(|frame| {
                    ENTRY_OVERHEAD + frame.function.len() + frame.url.len() + frame.script.len()
                })
                .sum::<usize>()
    }
}

/// Chromium's `ResourceTiming`: when the request was issued, in seconds of its monotonic clock,
/// and the start and end of each phase, in milliseconds after that, `-1` for one that did not
/// happen.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResourceTiming {
    request_time: f64,
    dns_start: f64,
    dns_end: f64,
    connect_start: f64,
    connect_end: f64,
    ssl_start: f64,
    ssl_end: f64,
    send_start: f64,
    send_end: f64,
    receive_headers_end: f64,
}

/// How long each phase of a hop took, in milliseconds, as HAR names them; `None` for one that
/// did not happen or is not known.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Phases {
    pub blocked: Option<f64>,
    pub dns: Option<f64>,
    pub connect: Option<f64>,
    pub ssl: Option<f64>,
    pub send: Option<f64>,
    pub wait: Option<f64>,
    pub receive: Option<f64>,
}

/// The part from `start` to `end`, when both happened.
fn phase(start: f64, end: f64) -> Option<f64> {
    (start > NO_PHASE && end >= start).then(|| rounded(end - start))
}

/// `millis` to a tenth of a millisecond.
pub(crate) fn rounded(millis: f64) -> f64 {
    (millis * 10.0).round() / 10.0
}

/// What came back for a hop.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Response {
    pub status: u16,
    pub status_text: String,
    pub mime: String,
    /// Such as `h2` or `http/1.1`.
    pub protocol: Option<String>,
    pub remote_ip: Option<String>,
    pub remote_port: Option<u16>,
    pub from_disk_cache: bool,
    pub from_prefetch_cache: bool,
    pub from_service_worker: bool,
    pub headers: Headers,
    pub timing: Option<ResourceTiming>,
}

impl Response {
    /// `value`, a CDP `Response`.
    pub(crate) fn of(value: &Value) -> Self {
        Self {
            status: value["status"]
                .as_u64()
                .and_then(|status| u16::try_from(status).ok())
                .unwrap_or_default(),
            status_text: text(&value["statusText"]),
            mime: text(&value["mimeType"]),
            protocol: value["protocol"].as_str().map(str::to_owned),
            remote_ip: value["remoteIPAddress"].as_str().map(str::to_owned),
            remote_port: value["remotePort"]
                .as_u64()
                .and_then(|port| u16::try_from(port).ok()),
            from_disk_cache: value["fromDiskCache"].as_bool().unwrap_or_default(),
            from_prefetch_cache: value["fromPrefetchCache"].as_bool().unwrap_or_default(),
            from_service_worker: value["fromServiceWorker"].as_bool().unwrap_or_default(),
            headers: headers(&value["headers"]),
            timing: serde_json::from_value(value["timing"].clone()).ok(),
        }
    }

    fn cost(&self) -> usize {
        self.status_text.len()
            + self.mime.len()
            + self.protocol.as_ref().map_or(0, String::len)
            + self.remote_ip.as_ref().map_or(0, String::len)
            + headers_cost(&self.headers)
    }
}

pub(crate) fn headers_cost(headers: &Headers) -> usize {
    headers
        .iter()
        .map(|(name, value)| ENTRY_OVERHEAD + name.len() + value.len())
        .sum()
}

/// Where the tab stood when a request started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Stamp {
    /// The page of the tab, counted from its first: a main-frame document request starts the
    /// next.
    pub page: u64,
    /// Whether the user held the tab, which keeps the hop from the agent for good.
    pub user_held: bool,
    /// Whether the request paused at the tab's interception, for its policies or an agent
    /// route's pattern.
    pub intercepted: bool,
}

/// One hop of a request: a redirect starts another under the same Chromium request id.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NetworkRecord {
    /// Numbers the tab's hops from 1, the id the agent knows the hop by.
    pub seq: u64,
    /// Chromium's request id, which every hop of a redirect chain shares.
    pub request_id: String,
    pub loader: String,
    pub stamp: Stamp,
    /// The hop this one follows as a redirect.
    pub redirect_of: Option<u64>,
    /// The hop this one's redirect started.
    pub redirected_to: Option<u64>,
    pub method: String,
    pub url: String,
    /// Chromium's resource type, such as `Document`, `Script` or `Fetch`.
    pub resource: Option<String>,
    pub request_headers: Headers,
    /// The headers that went out, from `requestWillBeSentExtraInfo`, cookies included.
    pub sent_headers: Option<Headers>,
    pub post_data: Option<String>,
    pub has_post_data: bool,
    pub initiator: Initiator,
    /// Chromium's `renderBlockingBehavior`, such as `Blocking`.
    pub render_blocking: Option<String>,
    /// When it started, in seconds since the Unix epoch.
    pub wall_time: f64,
    /// When it started, in seconds of Chromium's monotonic clock.
    pub started: f64,
    pub response: Option<Response>,
    /// The headers that came in, from `responseReceivedExtraInfo`, `Set-Cookie` included.
    pub received_headers: Option<Headers>,
    /// When it finished or failed, in seconds of Chromium's monotonic clock.
    pub ended: Option<f64>,
    pub finished: bool,
    /// Bytes received over the network, headers included.
    pub transfer: Option<u64>,
    /// Bytes of the body once decoded.
    pub decoded: u64,
    pub failed: Option<String>,
    /// Why a policy, an agent route or Chromium blocked it.
    pub blocked: Option<String>,
    /// What an agent route did to it, which answered or delayed it.
    pub routed: Option<String>,
    pub from_memory_cache: bool,
    /// The worker or frame of another site that made it, `None` for the page.
    pub target: Option<ChildKind>,
    /// The session of the worker or frame that holds its response body, `None` for the tab's own.
    pub session: Option<String>,
    /// What the record costs the tab's budget.
    pub cost: usize,
}

impl NetworkRecord {
    /// The hop `params` of `Network.requestWillBeSent` starts, numbered `seq`.
    pub(crate) fn sent(seq: u64, params: &Value, stamp: Stamp, redirect_of: Option<u64>) -> Self {
        let request = &params["request"];
        let mut record = Self {
            seq,
            request_id: text(&params["requestId"]),
            loader: text(&params["loaderId"]),
            stamp,
            redirect_of,
            redirected_to: None,
            method: text(&request["method"]),
            url: text(&request["url"]),
            resource: params["type"].as_str().map(str::to_owned),
            request_headers: headers(&request["headers"]),
            sent_headers: None,
            post_data: request["postData"].as_str().map(str::to_owned),
            has_post_data: request["hasPostData"].as_bool().unwrap_or_default(),
            initiator: Initiator::of(&params["initiator"]),
            render_blocking: params["renderBlockingBehavior"].as_str().map(str::to_owned),
            wall_time: params["wallTime"].as_f64().unwrap_or_default(),
            started: params["timestamp"].as_f64().unwrap_or_default(),
            response: None,
            received_headers: None,
            ended: None,
            finished: false,
            transfer: None,
            decoded: 0,
            failed: None,
            blocked: None,
            routed: None,
            from_memory_cache: false,
            target: None,
            session: None,
            cost: 0,
        };
        record.cost = record.estimate();
        record
    }

    /// Roughly how many bytes the record holds.
    pub(crate) fn estimate(&self) -> usize {
        RECORD_OVERHEAD
            + self.request_id.len()
            + self.loader.len()
            + self.method.len()
            + self.url.len()
            + self.resource.as_ref().map_or(0, String::len)
            + headers_cost(&self.request_headers)
            + self.sent_headers.as_ref().map_or(0, headers_cost)
            + self.post_data.as_ref().map_or(0, String::len)
            + self.initiator.cost()
            + self.render_blocking.as_ref().map_or(0, String::len)
            + self.response.as_ref().map_or(0, Response::cost)
            + self.received_headers.as_ref().map_or(0, headers_cost)
            + self.failed.as_ref().map_or(0, String::len)
            + self.blocked.as_ref().map_or(0, String::len)
            + self.routed.as_ref().map_or(0, String::len)
            + self.session.as_ref().map_or(0, String::len)
    }

    pub(crate) fn status(&self) -> Option<u16> {
        self.response.as_ref().map(|response| response.status)
    }

    pub(crate) fn mime(&self) -> Option<&str> {
        self.response
            .as_ref()
            .map(|response| response.mime.as_str())
            .filter(|mime| !mime.is_empty())
    }

    /// The headers that went out: the ones the network stack sent, else the ones the page set.
    pub(crate) fn request_headers(&self) -> &Headers {
        self.sent_headers.as_ref().unwrap_or(&self.request_headers)
    }

    /// The headers that came in: the raw ones, else the ones the response reported.
    pub(crate) fn response_headers(&self) -> Option<&Headers> {
        self.received_headers
            .as_ref()
            .or(self.response.as_ref().map(|response| &response.headers))
    }

    /// How long the hop took from its start until it finished or failed, in milliseconds.
    pub(crate) fn duration(&self) -> Option<f64> {
        self.ended
            .map(|ended| rounded((ended - self.started) * MILLIS_PER_SECOND))
    }

    /// Where it came from without the network: `memory`, `disk` or `prefetch`.
    pub(crate) fn cached(&self) -> Option<&'static str> {
        if self.from_memory_cache {
            return Some(MEMORY_CACHE);
        }
        let response = self.response.as_ref()?;
        match (response.from_disk_cache, response.from_prefetch_cache) {
            (true, _) => Some(DISK_CACHE),
            (_, true) => Some(PREFETCH_CACHE),
            _ => None,
        }
    }

    pub(crate) fn served_by_worker(&self) -> bool {
        self.response
            .as_ref()
            .is_some_and(|response| response.from_service_worker)
    }

    /// How long each phase took, once a response with timing came.
    pub(crate) fn phases(&self) -> Option<Phases> {
        let timing = self.response.as_ref()?.timing?;
        let issued = (timing.request_time - self.started) * MILLIS_PER_SECOND;
        let first_start = [timing.dns_start, timing.connect_start, timing.send_start]
            .into_iter()
            .find(|start| *start > NO_PHASE)
            .unwrap_or_default();
        let headers_end = timing.request_time * MILLIS_PER_SECOND + timing.receive_headers_end;
        Some(Phases {
            blocked: Some(rounded((issued + first_start).max(0.0))),
            dns: phase(timing.dns_start, timing.dns_end),
            connect: phase(timing.connect_start, timing.connect_end),
            ssl: phase(timing.ssl_start, timing.ssl_end),
            send: phase(timing.send_start, timing.send_end),
            wait: phase(timing.send_end, timing.receive_headers_end),
            receive: self
                .ended
                .map(|ended| rounded((ended * MILLIS_PER_SECOND - headers_end).max(0.0))),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_initiator_keeps_its_nearest_frames_through_async_parents() {
        let frame = |name: &str| json!({ "functionName": name, "url": "u", "scriptId": "1", "lineNumber": 2, "columnNumber": 3 });
        let initiator = Initiator::of(&json!({
            "type": "script",
            "stack": {
                "callFrames": [frame("a"), frame("b")],
                "parent": { "callFrames": [frame("c"), frame("d"), frame("e"), frame("f")] },
            },
        }));

        let names: Vec<&str> = initiator
            .frames
            .iter()
            .map(|frame| frame.function.as_str())
            .collect();
        assert_eq!(names, ["a", "b", "c", "d", "e"]);
        assert_eq!(initiator.kind, "script");
    }

    #[test]
    fn phases_follow_the_resource_timing() {
        let mut record = NetworkRecord::sent(
            1,
            &json!({ "requestId": "r", "request": { "method": "GET", "url": "https://h/" }, "timestamp": 10.0, "wallTime": 1.0 }),
            Stamp::default(),
            None,
        );
        record.response = Some(Response::of(&json!({
            "status": 200,
            "timing": {
                "requestTime": 10.001, "dnsStart": 1.0, "dnsEnd": 3.0, "connectStart": 3.0,
                "connectEnd": 9.0, "sslStart": 5.0, "sslEnd": 9.0, "sendStart": 9.5, "sendEnd": 10.0,
                "receiveHeadersEnd": 30.0,
            },
        })));
        record.ended = Some(10.05);

        assert_eq!(
            record.phases(),
            Some(Phases {
                blocked: Some(2.0),
                dns: Some(2.0),
                connect: Some(6.0),
                ssl: Some(4.0),
                send: Some(0.5),
                wait: Some(20.0),
                receive: Some(19.0),
            })
        );
        assert_eq!(record.duration(), Some(50.0));
    }
}
