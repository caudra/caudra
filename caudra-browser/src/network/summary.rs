//! What a set of hops adds up to, in a few lines the agent reads before any row: statuses,
//! failures, the slowest, bytes by type, cache hits, repeated requests and render-blocking ones.

use std::collections::{BTreeMap, HashMap};

use serde::Serialize;

use super::NetworkRecord;
use super::inspect::shown_url;

const MAX_FAILURES: usize = 10;
const MAX_SLOWEST: usize = 5;
const MAX_DUPLICATES: usize = 10;
const MAX_RENDER_BLOCKING: usize = 10;
const FAILED: &str = "failed";
const PENDING: &str = "pending";
const OTHER_TYPE: &str = "Other";
const STATUS_CLASSES: [&str; 6] = ["0xx", "1xx", "2xx", "3xx", "4xx", "5xx"];
const FIRST_ERROR_STATUS: u16 = 400;
const STATUS_CLASS: u16 = 100;
/// Chromium's `renderBlockingBehavior` values of a request the page waits for before it renders.
const RENDER_BLOCKING: &[&str] = &["Blocking", "InBodyParserBlocking"];

#[derive(Debug, Serialize, PartialEq)]
pub(crate) struct Failure {
    id: u64,
    url: String,
    reason: String,
}

#[derive(Debug, Serialize, PartialEq)]
pub(crate) struct Slow {
    id: u64,
    url: String,
    ms: f64,
}

#[derive(Debug, Serialize, PartialEq)]
pub(crate) struct Duplicate {
    method: String,
    url: String,
    count: usize,
}

#[derive(Debug, Serialize, PartialEq)]
pub(crate) struct Blocking {
    id: u64,
    url: String,
}

#[derive(Debug, Serialize, PartialEq)]
pub(crate) struct Summary {
    requests: usize,
    /// Hops by status class, such as `2xx`, and those that `failed` or are still `pending`.
    status: BTreeMap<&'static str, usize>,
    /// Hops that failed or answered 400 or more, the first [`MAX_FAILURES`].
    failures: Vec<Failure>,
    slowest: Vec<Slow>,
    /// Bytes received over the network, by Chromium's resource type.
    bytes_by_type: BTreeMap<String, u64>,
    cached: usize,
    blocked: usize,
    /// The same method and URL asked for more than once.
    duplicates: Vec<Duplicate>,
    render_blocking: Vec<Blocking>,
}

impl Summary {
    pub(crate) fn of(hops: &[&NetworkRecord]) -> Self {
        let mut status = BTreeMap::new();
        let mut bytes_by_type: BTreeMap<String, u64> = BTreeMap::new();
        let mut repeats: HashMap<(&str, String), usize> = HashMap::new();
        for hop in hops {
            let class = match (&hop.failed, hop.status()) {
                (Some(_), _) => FAILED,
                (None, Some(code)) => STATUS_CLASSES
                    .get(usize::from(code / STATUS_CLASS))
                    .copied()
                    .unwrap_or(FAILED),
                (None, None) => PENDING,
            };
            *status.entry(class).or_default() += 1;
            let kind = hop
                .resource
                .clone()
                .unwrap_or_else(|| OTHER_TYPE.to_owned());
            *bytes_by_type.entry(kind).or_default() += hop.transfer.unwrap_or_default();
            *repeats
                .entry((hop.method.as_str(), shown_url(&hop.url)))
                .or_default() += 1;
        }
        let failures = hops
            .iter()
            .filter_map(|hop| {
                let reason = match (&hop.blocked, &hop.failed, hop.status()) {
                    (Some(blocked), _, _) => blocked.clone(),
                    (None, Some(failed), _) => failed.clone(),
                    (None, None, Some(code)) if code >= FIRST_ERROR_STATUS => {
                        format!("HTTP {code}")
                    }
                    _ => return None,
                };
                Some(Failure {
                    id: hop.seq,
                    url: shown_url(&hop.url),
                    reason,
                })
            })
            .take(MAX_FAILURES)
            .collect();
        let mut timed: Vec<(&NetworkRecord, f64)> = hops
            .iter()
            .filter_map(|hop| Some((*hop, hop.duration()?)))
            .collect();
        timed.sort_by(|a, b| b.1.total_cmp(&a.1));
        let mut duplicates: Vec<Duplicate> = repeats
            .into_iter()
            .filter(|(_, count)| *count > 1)
            .map(|((method, url), count)| Duplicate {
                method: method.to_owned(),
                url,
                count,
            })
            .collect();
        duplicates.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.url.cmp(&b.url)));
        duplicates.truncate(MAX_DUPLICATES);
        Self {
            requests: hops.len(),
            status,
            failures,
            slowest: timed
                .into_iter()
                .take(MAX_SLOWEST)
                .map(|(hop, ms)| Slow {
                    id: hop.seq,
                    url: shown_url(&hop.url),
                    ms,
                })
                .collect(),
            bytes_by_type,
            cached: hops.iter().filter(|hop| hop.cached().is_some()).count(),
            blocked: hops.iter().filter(|hop| hop.blocked.is_some()).count(),
            duplicates,
            render_blocking: hops
                .iter()
                .filter(|hop| {
                    hop.render_blocking
                        .as_deref()
                        .is_some_and(|behavior| RENDER_BLOCKING.contains(&behavior))
                })
                .take(MAX_RENDER_BLOCKING)
                .map(|hop| Blocking {
                    id: hop.seq,
                    url: shown_url(&hop.url),
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::record::{Response, Stamp};
    use super::*;

    fn hop(seq: u64, url: &str, status: Option<u16>, millis: f64) -> NetworkRecord {
        let mut record = NetworkRecord::sent(
            seq,
            &json!({ "requestId": format!("r{seq}"), "type": "Fetch", "timestamp": 1.0,
                "request": { "method": "GET", "url": url } }),
            Stamp::default(),
            None,
        );
        record.response = status.map(|status| Response {
            status,
            ..Response::default()
        });
        record.ended = Some(1.0 + millis / 1000.0);
        record.transfer = Some(100);
        record
    }

    #[test]
    fn a_summary_adds_up_statuses_failures_and_repeats() {
        let mut failed = hop(4, "https://h/gone", None, 5.0);
        failed.failed = Some("net::ERR_FAILED".to_owned());
        let mut blocking = hop(5, "https://h/app.css?token=s3cret", Some(200), 1.0);
        blocking.render_blocking = Some("Blocking".to_owned());
        blocking.resource = Some("Stylesheet".to_owned());
        let hops = [
            hop(1, "https://h/a", Some(200), 30.0),
            hop(2, "https://h/a", Some(200), 10.0),
            hop(3, "https://h/missing", Some(404), 20.0),
            failed,
            blocking,
        ];
        let refs: Vec<&NetworkRecord> = hops.iter().collect();

        let summary = serde_json::to_value(Summary::of(&refs)).unwrap();

        assert_eq!(
            summary["status"],
            json!({ "2xx": 3, "4xx": 1, "failed": 1 })
        );
        assert_eq!(
            summary["failures"],
            json!([
                { "id": 3, "url": "https://h/missing", "reason": "HTTP 404" },
                { "id": 4, "url": "https://h/gone", "reason": "net::ERR_FAILED" },
            ])
        );
        let slowest: Vec<&Value> = summary["slowest"]
            .as_array()
            .unwrap()
            .iter()
            .map(|slow| &slow["id"])
            .collect();
        assert_eq!(
            slowest,
            [&json!(1), &json!(3), &json!(2), &json!(4), &json!(5)]
        );
        assert_eq!(
            summary["duplicates"],
            json!([{ "method": "GET", "url": "https://h/a", "count": 2 }])
        );
        assert_eq!(
            summary["render_blocking"],
            json!([{ "id": 5, "url": "https://h/app.css?token=<redacted, 6 chars>" }])
        );
        assert_eq!(
            summary["bytes_by_type"],
            json!({ "Fetch": 400, "Stylesheet": 100 })
        );
    }
}
