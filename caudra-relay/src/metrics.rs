//! Hand-rolled Prometheus counters, served on the metrics listener only.

use std::{
    fmt::Write,
    sync::atomic::{AtomicU64, Ordering},
};

/// How a client connection on the TLS listener ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Api,
    Spliced,
    Offline,
    Overloaded,
    UnknownHost,
    NoServerName,
    Invalid,
    Timeout,
    Failed,
}

impl Outcome {
    const ALL: [Self; 9] = [
        Self::Api,
        Self::Spliced,
        Self::Offline,
        Self::Overloaded,
        Self::UnknownHost,
        Self::NoServerName,
        Self::Invalid,
        Self::Timeout,
        Self::Failed,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Api => "api",
            Self::Spliced => "spliced",
            Self::Offline => "offline",
            Self::Overloaded => "overloaded",
            Self::UnknownHost => "unknown_host",
            Self::NoServerName => "no_server_name",
            Self::Invalid => "invalid",
            Self::Timeout => "timeout",
            Self::Failed => "failed",
        }
    }
}

#[derive(Default)]
pub struct Metrics {
    connections: [AtomicU64; Outcome::ALL.len()],
    streams_open: AtomicU64,
    bytes_from_clients: AtomicU64,
    bytes_to_clients: AtomicU64,
    tunnels_admitted: AtomicU64,
    certificates_issued: AtomicU64,
    certificates_failed: AtomicU64,
}

/// Counts a stream as open until dropped.
pub struct OpenStream<'a>(&'a Metrics);

impl Drop for OpenStream<'_> {
    fn drop(&mut self) {
        self.0.streams_open.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Metrics {
    pub fn connection(&self, outcome: Outcome, from_client: u64, to_client: u64) {
        self.connections[outcome as usize].fetch_add(1, Ordering::Relaxed);
        self.bytes_from_clients
            .fetch_add(from_client, Ordering::Relaxed);
        self.bytes_to_clients
            .fetch_add(to_client, Ordering::Relaxed);
    }

    pub fn stream_opened(&self) -> OpenStream<'_> {
        self.streams_open.fetch_add(1, Ordering::Relaxed);
        OpenStream(self)
    }

    pub fn tunnel_admitted(&self) {
        self.tunnels_admitted.fetch_add(1, Ordering::Relaxed);
    }

    pub fn certificate(&self, issued: bool) {
        let counter = if issued {
            &self.certificates_issued
        } else {
            &self.certificates_failed
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub fn render(&self, tunnels_online: usize, tracked_nonces: usize, draining: bool) -> String {
        let mut text = String::new();
        let mut metric = |name: &str, kind: &str, value: u64| {
            let _ = writeln!(text, "# TYPE {name} {kind}\n{name} {value}");
        };
        metric(
            "caudra_relay_streams_open",
            "gauge",
            self.streams_open.load(Ordering::Relaxed),
        );
        metric(
            "caudra_relay_tunnels_online",
            "gauge",
            tunnels_online as u64,
        );
        metric(
            "caudra_relay_tracked_nonces",
            "gauge",
            tracked_nonces as u64,
        );
        metric("caudra_relay_draining", "gauge", u64::from(draining));
        for (name, counter) in [
            (
                "caudra_relay_bytes_from_clients_total",
                &self.bytes_from_clients,
            ),
            (
                "caudra_relay_bytes_to_clients_total",
                &self.bytes_to_clients,
            ),
            (
                "caudra_relay_tunnels_admitted_total",
                &self.tunnels_admitted,
            ),
            (
                "caudra_relay_certificates_issued_total",
                &self.certificates_issued,
            ),
            (
                "caudra_relay_certificates_failed_total",
                &self.certificates_failed,
            ),
        ] {
            metric(name, "counter", counter.load(Ordering::Relaxed));
        }
        let _ = writeln!(text, "# TYPE caudra_relay_connections_total counter");
        for outcome in Outcome::ALL {
            let count = self.connections[outcome as usize].load(Ordering::Relaxed);
            let _ = writeln!(
                text,
                "caudra_relay_connections_total{{outcome=\"{}\"}} {count}",
                outcome.label()
            );
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::{Metrics, Outcome};

    #[test]
    fn render_counts_connections_by_outcome() {
        let metrics = Metrics::default();
        metrics.connection(Outcome::Spliced, 3, 5);
        let open = metrics.stream_opened();
        let text = metrics.render(1, 0, false);
        assert!(text.contains("caudra_relay_connections_total{outcome=\"spliced\"} 1\n"));
        assert!(text.contains("caudra_relay_bytes_from_clients_total 3\n"));
        assert!(text.contains("caudra_relay_streams_open 1\n"));
        drop(open);
        assert!(
            metrics
                .render(1, 0, false)
                .contains("caudra_relay_streams_open 0\n")
        );
    }
}
