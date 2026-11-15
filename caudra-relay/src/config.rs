use std::time::Duration;

use caudra_connect::wire::MAX_STREAMS;

pub const DEFAULT_DRAIN: Duration = Duration::from_secs(80);
pub const MAX_DRAIN: Duration = Duration::from_secs(90);
pub const DEFAULT_INACTIVE_AFTER: Duration = Duration::from_secs(90 * 24 * 60 * 60);
const DEFAULT_REGISTRATIONS_PER_IP_PER_DAY: u32 = 10;
const DEFAULT_ORDERS_PER_WEEK: u32 = 3;
const DEFAULT_BANDWIDTH_PER_DEVICE: u64 = 2 * 1024 * 1024;
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Quotas the relay enforces per client address and per device.
#[derive(Debug, Clone)]
pub struct Limits {
    /// New devices one IPv4 address or IPv6 /64 may register in any 24 hours.
    pub registrations_per_ip_per_day: u32,
    /// Certificate orders that do not renew the current certificate, per device in any 7 days.
    /// Renewals are exempt, as Let's Encrypt exempts ARI renewals.
    pub orders_per_week: u32,
    /// Concurrent client streams per device, at most [`MAX_STREAMS`].
    pub streams_per_device: usize,
    /// Bytes per second a device's streams may carry, both directions together.
    pub bandwidth_per_device: u64,
    /// A spliced stream that carries nothing in either direction for this long is closed.
    pub idle_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            registrations_per_ip_per_day: DEFAULT_REGISTRATIONS_PER_IP_PER_DAY,
            orders_per_week: DEFAULT_ORDERS_PER_WEEK,
            streams_per_device: MAX_STREAMS,
            bandwidth_per_device: DEFAULT_BANDWIDTH_PER_DEVICE,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RelayConfig {
    /// The relay's own host, which it terminates TLS for.
    pub relay_host: String,
    /// Devices live at `<name>.<device_zone>`.
    pub device_zone: String,
    pub limits: Limits,
    /// How long a shutdown waits for open streams, at most [`MAX_DRAIN`].
    pub drain: Duration,
    /// Devices unseen for this long are expired and their names retired.
    pub inactive_after: Duration,
}

impl RelayConfig {
    pub fn new(relay_host: impl Into<String>, device_zone: impl Into<String>) -> Self {
        Self {
            relay_host: relay_host.into(),
            device_zone: device_zone.into(),
            limits: Limits::default(),
            drain: DEFAULT_DRAIN,
            inactive_after: DEFAULT_INACTIVE_AFTER,
        }
    }

    pub fn device_host(&self, name: &str) -> String {
        format!("{name}.{}", self.device_zone)
    }

    /// The device name an SNI addresses, if it is a single label under the device zone.
    pub fn device_name<'a>(&self, sni: &'a str) -> Option<&'a str> {
        sni.strip_suffix(self.device_zone.as_str())?
            .strip_suffix('.')
            .filter(|name| !name.is_empty() && !name.contains('.'))
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case("quiet-otter-7f3k.d.caudra.net", Some("quiet-otter-7f3k") ; "device")]
    #[test_case("a.b.d.caudra.net", None ; "nested_label")]
    #[test_case(".d.caudra.net", None ; "empty_label")]
    #[test_case("d.caudra.net", None ; "zone_apex")]
    #[test_case("quiet-otter-7f3kd.caudra.net", None ; "no_separator")]
    #[test_case("relay.caudra.net", None ; "relay_host")]
    fn device_name_takes_one_label_under_the_zone(sni: &str, name: Option<&str>) {
        let config = RelayConfig::new("relay.caudra.net", "d.caudra.net");
        assert_eq!(config.device_name(sni), name);
    }
}
