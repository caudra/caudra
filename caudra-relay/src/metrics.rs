//! Hand-rolled Prometheus counters, served on the metrics listener only.

use std::{
    fmt::Write,
    sync::atomic::{AtomicU64, Ordering},
};

/// How a client connection on the TLS listener ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Api,
    Apex,
    Spliced,
    Offline,
    Overloaded,
    UnknownHost,
    NoServerName,
    Invalid,
    Timeout,
    Failed,
    /// A CA's TLS-ALPN-01 validation handshake, closed once it completed.
    Validation,
    /// A client from a network beyond the device's daily cap, refused with a TLS alert.
    Capped,
    /// A device name without the device's label, or with another, closed before the cap.
    WrongLabel,
}

impl Outcome {
    const ALL: [Self; 13] = [
        Self::Api,
        Self::Apex,
        Self::Spliced,
        Self::Offline,
        Self::Overloaded,
        Self::UnknownHost,
        Self::NoServerName,
        Self::Invalid,
        Self::Timeout,
        Self::Failed,
        Self::Validation,
        Self::Capped,
        Self::WrongLabel,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Api => "api",
            Self::Apex => "apex",
            Self::Spliced => "spliced",
            Self::Offline => "offline",
            Self::Overloaded => "overloaded",
            Self::UnknownHost => "unknown_host",
            Self::NoServerName => "no_server_name",
            Self::Invalid => "invalid",
            Self::Timeout => "timeout",
            Self::Failed => "failed",
            Self::Validation => "validation",
            Self::Capped => "capped",
            Self::WrongLabel => "wrong_label",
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
    tunnels_kicked: AtomicU64,
    mirror_zone_mismatches: AtomicU64,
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

    /// Counts a tunnel the relay closed because its device lost admission or reconnected.
    pub fn tunnel_kicked(&self) {
        self.tunnels_kicked.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts a sync the authority answered for a device zone other than the relay's.
    pub fn mirror_zone_mismatch(&self) {
        self.mirror_zone_mismatches.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn mirror_zone_mismatches(&self) -> u64 {
        self.mirror_zone_mismatches.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn connections(&self, outcome: Outcome) -> u64 {
        self.connections[outcome as usize].load(Ordering::Relaxed)
    }

    #[cfg(debug_assertions)]
    pub fn streams_open(&self) -> u64 {
        self.streams_open.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn tunnels_kicked(&self) -> u64 {
        self.tunnels_kicked.load(Ordering::Relaxed)
    }

    pub fn render(&self, tunnels_online: usize, draining: bool) -> String {
        let mut text = String::new();
        let mut metric =
            |name: &str, kind: &str, value: u64| write_metric(&mut text, name, kind, value);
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
            ("caudra_relay_tunnels_kicked_total", &self.tunnels_kicked),
            (
                "caudra_relay_mirror_zone_mismatches_total",
                &self.mirror_zone_mismatches,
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

pub(crate) fn write_metric(text: &mut String, name: &str, kind: &str, value: u64) {
    let _ = writeln!(text, "# TYPE {name} {kind}\n{name} {value}");
}

#[cfg(test)]
mod tests {
    use super::{Metrics, Outcome};

    #[test]
    fn render_counts_connections_by_outcome() {
        let metrics = Metrics::default();
        metrics.connection(Outcome::Spliced, 3, 5);
        let open = metrics.stream_opened();
        let text = metrics.render(1, false);
        assert!(text.contains("caudra_relay_connections_total{outcome=\"spliced\"} 1\n"));
        assert!(text.contains("caudra_relay_bytes_from_clients_total 3\n"));
        assert!(text.contains("caudra_relay_streams_open 1\n"));
        drop(open);
        assert!(
            metrics
                .render(1, false)
                .contains("caudra_relay_streams_open 0\n")
        );
    }
}
