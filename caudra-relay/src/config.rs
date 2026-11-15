use std::time::Duration;

use caudra_connect::relay_side::MAX_RELAY_STREAMS;

pub const DEFAULT_DRAIN: Duration = Duration::from_secs(80);
pub const MAX_DRAIN: Duration = Duration::from_secs(90);
pub const DEFAULT_INACTIVE_AFTER: Duration = Duration::from_secs(90 * 24 * 60 * 60);
const DEFAULT_REGISTRATIONS_PER_IP_PER_DAY: u32 = 10;
const DEFAULT_REGISTRATIONS_PER_DAY: u32 = 1000;
const DEFAULT_ORDERS_PER_WEEK: u32 = 3;
/// Let's Encrypt allows 50 new certificates per registered domain per week; this leaves room
/// for the relay's own certificate and orders that fail late.
const DEFAULT_NEW_CERTIFICATES_PER_WEEK: u32 = 40;
const DEFAULT_API_REQUESTS_PER_IP_PER_MINUTE: u32 = 120;
const DEFAULT_REGISTRATION_ATTEMPTS_PER_IP_PER_HOUR: u32 = 30;
const DEFAULT_MAX_CONNECTIONS: usize = 16 * 1024;
const DEFAULT_CONNECTIONS_PER_IP: usize = 256;
const DEFAULT_STREAMS_PER_CLIENT: usize = MAX_RELAY_STREAMS / 2;
const DEFAULT_BANDWIDTH_PER_DEVICE: u64 = 2 * 1024 * 1024;
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Quotas the relay enforces per client address and per device. Whatever one IPv4 address or
/// IPv6 /64 may use, its IPv6 /48 may use four times over.
#[derive(Debug, Clone)]
pub struct Limits {
    /// New devices one IPv4 address or IPv6 /64 may register in any 24 hours.
    pub registrations_per_ip_per_day: u32,
    /// New devices from every address together in any 24 hours, by the addresses the relay
    /// reports, so a relay that invents addresses still registers no more.
    pub registrations_per_day: u32,
    /// Certificate orders that do not renew the current certificate, per device in any 7 days.
    /// Renewals are exempt, as Let's Encrypt exempts ARI renewals.
    pub orders_per_week: u32,
    /// Certificate orders that do not renew, across all devices in any 7 days, so the relay
    /// stays inside its CA's limit for the device zone.
    pub new_certificates_per_week: u32,
    /// API requests one IPv4 address or IPv6 /64 may send per minute, checked before the
    /// relay verifies a signature.
    pub api_requests_per_ip_per_minute: u32,
    /// Registration attempts one IPv4 address or IPv6 /64 may send per hour, successful or not.
    pub registration_attempts_per_ip_per_hour: u32,
    /// Connections open at once on the TLS listener, device tunnels included.
    pub max_connections: usize,
    /// Connections one IPv4 address or IPv6 /64 may hold open at once, device tunnels included.
    pub connections_per_ip: usize,
    /// Concurrent client streams per device, at most [`MAX_RELAY_STREAMS`].
    pub streams_per_device: usize,
    /// Concurrent streams one client address may hold to one device.
    pub streams_per_client: usize,
    /// Bytes per second a device's streams may carry, both directions together.
    pub bandwidth_per_device: u64,
    /// A spliced stream that carries nothing in either direction for this long is closed.
    pub idle_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            registrations_per_ip_per_day: DEFAULT_REGISTRATIONS_PER_IP_PER_DAY,
            registrations_per_day: DEFAULT_REGISTRATIONS_PER_DAY,
            orders_per_week: DEFAULT_ORDERS_PER_WEEK,
            new_certificates_per_week: DEFAULT_NEW_CERTIFICATES_PER_WEEK,
            api_requests_per_ip_per_minute: DEFAULT_API_REQUESTS_PER_IP_PER_MINUTE,
            registration_attempts_per_ip_per_hour: DEFAULT_REGISTRATION_ATTEMPTS_PER_IP_PER_HOUR,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            connections_per_ip: DEFAULT_CONNECTIONS_PER_IP,
            streams_per_device: MAX_RELAY_STREAMS,
            streams_per_client: DEFAULT_STREAMS_PER_CLIENT,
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

    use super::RelayConfig;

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
