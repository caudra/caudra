//! The authority's side of abuse handling beyond the registry: counting the events, telling the
//! operator's webhook about each, and how a suspended key hears why. Logs and alerts show an
//! event's detail with any device label redacted, which only the registry keeps.

use std::{
    collections::BTreeMap,
    fmt::Write,
    net::IpAddr,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use caudra_connect::label::redact;
use serde::Serialize;
use thiserror::Error;
#[cfg(test)]
use tokio::sync::watch;
use tokio::{sync::mpsc, time::sleep};
use tracing::{info, warn};
use url::Url;

use crate::{
    metrics::write_metric,
    registry::{AbuseAction, AbuseEvent, AbuseSource},
    throttle::ClientKey,
};

/// Where a suspended device's owner appeals, unless the operator names another address.
pub const DEFAULT_ABUSE_CONTACT: &str = "abuse@caudra.ai";
/// Automatic suspensions in any hour past which the checks only flag devices for review, until
/// an operator runs `caudra-relay issuer abuse resume`.
pub const AUTO_SUSPEND_MAX_PER_HOUR: u32 = 10;
/// Alerts waiting for the webhook; past this, new ones are logged and dropped.
const ALERT_QUEUE: usize = 256;
const ALERT_ATTEMPTS: u32 = 4;
pub const DEFAULT_ALERT_BACKOFF: Duration = Duration::from_secs(2);
const EVENTS_METRIC: &str = "caudra_issuer_abuse_events_total";
const PAUSED_METRIC: &str = "caudra_issuer_auto_suspend_paused";
const PREFIX_SEPARATOR: char = '/';
const IPV4_PREFIX: &str = "32";
const IPV6_PREFIX: &str = "48";

#[derive(Debug, Error, PartialEq, Eq)]
#[error(
    "a banned network is an IPv4 address, optionally /32, or an IPv6 address or /48, such as 2001:db8:1::/48"
)]
pub struct NetworkError;

/// The network a ban names, as registrations record it: an IPv4 address or the IPv6 /48 around
/// an address.
pub fn parse_network(text: &str) -> Result<String, NetworkError> {
    let (address, prefix) = match text.trim().split_once(PREFIX_SEPARATOR) {
        Some((address, prefix)) => (address, Some(prefix)),
        None => (text.trim(), None),
    };
    let ip = address
        .parse::<IpAddr>()
        .map_err(|_| NetworkError)?
        .to_canonical();
    let expected = match ip {
        IpAddr::V4(_) => IPV4_PREFIX,
        IpAddr::V6(_) => IPV6_PREFIX,
    };
    if prefix.is_some_and(|prefix| prefix != expected) {
        return Err(NetworkError);
    }
    Ok(ClientKey::new(ip).site().to_owned())
}

/// The operator's webhook that hears of every abuse event.
#[derive(Debug, Clone)]
pub struct AlertWebhook {
    pub url: Url,
    pub http: reqwest::Client,
    /// The wait before the first retry, doubling for each further one.
    pub backoff: Duration,
}

#[derive(Debug, Clone, Serialize)]
struct Alert {
    event: i64,
    device: String,
    source: &'static str,
    detail: String,
    action: &'static str,
}

pub(crate) struct Abuse {
    events: Mutex<BTreeMap<(AbuseSource, AbuseAction), u64>>,
    paused: AtomicBool,
    alerts: Option<mpsc::Sender<Alert>>,
    /// How many alerts the webhook task finished with, delivered or given up.
    #[cfg(test)]
    delivered: watch::Receiver<u64>,
}

impl Abuse {
    /// Starts the task that posts alerts to `webhook`, if there is one.
    pub fn start(webhook: Option<AlertWebhook>, paused: bool) -> Self {
        #[cfg(test)]
        let (finished, delivered) = {
            let (sender, receiver) = watch::channel(0);
            (
                move || sender.send_modify(|count: &mut u64| *count += 1),
                receiver,
            )
        };
        #[cfg(not(test))]
        let finished = || {};
        let alerts = webhook.map(|webhook| {
            let (sender, receiver) = mpsc::channel(ALERT_QUEUE);
            tokio::spawn(deliver(webhook, receiver, finished));
            sender
        });
        Self {
            events: Mutex::default(),
            paused: AtomicBool::new(paused),
            alerts,
            #[cfg(test)]
            delivered,
        }
    }

    /// Counts `event` and queues its alert, never waiting for the webhook.
    pub fn record(&self, event: &AbuseEvent) {
        *self
            .events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry((event.source, event.action))
            .or_default() += 1;
        info!(
            event = event.id,
            device = event.device_id,
            name = event.name,
            source = event.source.label(),
            action = event.action.label(),
            detail = %redact(&event.detail),
            "abuse event"
        );
        let Some(alerts) = &self.alerts else {
            return;
        };
        let alert = Alert {
            event: event.id,
            device: event.name.clone(),
            source: event.source.label(),
            detail: redact(&event.detail).into_owned(),
            action: event.action.label(),
        };
        if alerts.try_send(alert).is_err() {
            warn!(
                event = event.id,
                "the abuse webhook queue is full, dropping the alert"
            );
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub fn render(&self, text: &mut String) {
        let events = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = writeln!(text, "# TYPE {EVENTS_METRIC} counter");
        for source in AbuseSource::ALL {
            for action in AbuseAction::ALL {
                let count = events.get(&(source, action)).copied().unwrap_or_default();
                let _ = writeln!(
                    text,
                    "{EVENTS_METRIC}{{source=\"{}\",action=\"{}\"}} {count}",
                    source.label(),
                    action.label()
                );
            }
        }
        write_metric(
            text,
            PAUSED_METRIC,
            "gauge",
            u64::from(self.paused.load(Ordering::Relaxed)),
        );
    }

    #[cfg(test)]
    pub async fn delivered(&self, count: u64) {
        let _ = self
            .delivered
            .clone()
            .wait_for(|delivered| *delivered >= count)
            .await;
    }
}

/// Posts each alert to the webhook, retrying with backoff a few times before giving it up, and
/// calls `finished` after each.
async fn deliver(
    webhook: AlertWebhook,
    mut alerts: mpsc::Receiver<Alert>,
    finished: impl Fn() + Send + 'static,
) {
    while let Some(alert) = alerts.recv().await {
        let mut backoff = webhook.backoff;
        for attempt in 1..=ALERT_ATTEMPTS {
            let sent = webhook
                .http
                .post(webhook.url.clone())
                .json(&alert)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status);
            match sent {
                Ok(_) => break,
                Err(error) => {
                    warn!(event = alert.event, attempt, error = %error.without_url(), "the abuse webhook did not take the alert");
                    if attempt < ALERT_ATTEMPTS {
                        sleep(backoff).await;
                        backoff *= 2;
                    }
                }
            }
        }
        finished();
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::parse_network;

    #[test_case("203.0.113.7", Some("203.0.113.7") ; "ipv4")]
    #[test_case("203.0.113.7/32", Some("203.0.113.7") ; "ipv4_slash_32")]
    #[test_case("2001:db8:1::/48", Some("2001:db8:1::/48") ; "ipv6_slash_48")]
    #[test_case("2001:db8:1:2::99", Some("2001:db8:1::/48") ; "ipv6_address")]
    #[test_case("2001:db8::/48", Some("2001:db8:0::/48") ; "ipv6_compressed")]
    #[test_case("203.0.113.0/24", None ; "ipv4_wider")]
    #[test_case("2001:db8:1:2::/64", None ; "ipv6_narrower")]
    #[test_case("2001:db8::/32", None ; "ipv6_wider")]
    #[test_case("example.com", None ; "name")]
    fn bans_name_the_networks_registrations_record(text: &str, network: Option<&str>) {
        assert_eq!(parse_network(text).ok().as_deref(), network);
    }
}
