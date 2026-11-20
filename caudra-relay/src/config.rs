use std::{net::IpAddr, time::Duration};

use caudra_connect::relay_side::MAX_RELAY_STREAMS;
use color_eyre::eyre::{Result, bail};
use http::HeaderValue;
use thiserror::Error;
use url::Url;

use crate::{
    dns::{at_or_below, is_dns_label, overlap},
    secret::Secret,
};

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
const DEFAULT_CLIENT_NETWORKS_REVIEW_AT: u32 = 32;
const DEFAULT_CLIENT_NETWORKS_PER_DEVICE_PER_DAY: u32 = 32;
const DEFAULT_MAX_FLOWS: usize = 16 * 1024;
const DEFAULT_FLOWS_PER_DEVICE: usize = 256;
const DEFAULT_FLOWS_PER_CLIENT: usize = 16;
const DEFAULT_INITIALS_PER_IP_PER_MINUTE: u32 = 120;
const MAX_DNS_NAME: usize = 253;
const APEX_PAIR_REQUIRED: &str = "--apex-host and --apex-redirect must be set together";
const APEX_HOST_INVALID: &str = "--apex-host must be a DNS name that is neither the relay host nor the device zone, nor below either";
const HOSTS_OVERLAP: &str = "the relay host and the device zone must not be equal or lie one below the other, or device names would collide with the relay's own";
const APEX_REDIRECT_INVALID: &str = "--apex-redirect must be an absolute https URL";
const HTTPS_PREFIX: &str = "https://";
const SECURITY_CONTACT_INVALID: &str = "--apex-security-contact must be an email address";
const SECURITY_CONTACT_WITHOUT_APEX: &str = "--apex-security-contact needs --apex-host";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum LimitsError {
    #[error("--client-networks-review-at and --client-networks-per-device must be at least 1")]
    ClientNetworksZero,
    #[error("--client-networks-review-at must not be greater than --client-networks-per-device")]
    ReviewAboveCap,
}

/// Quotas the relay enforces per client address and per device. Whatever one IPv4 address or
/// IPv6 /64 may use, its IPv6 /48 may use four times over, except where a limit names the /48.
#[derive(Debug, Clone)]
pub struct Limits {
    /// New devices one IPv4 address or IPv6 /64 may register in any 24 hours, and four times
    /// as many from one IPv6 /48.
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
    /// Client networks, each an IPv4 address or IPv6 /48, active for one device within the last
    /// 24 hours at which the relay asks its authority to review the device. Clients are still
    /// admitted.
    pub client_networks_review_at: u32,
    /// Client networks, each an IPv4 address or IPv6 /48, active for one device within the last
    /// 24 hours. Clients from networks beyond it are refused.
    pub client_networks_per_device_per_day: u32,
    /// Client QUIC flows open at once, each a device and a client address.
    pub max_flows: usize,
    /// Client QUIC flows one device may hold open at once.
    pub flows_per_device: usize,
    /// Client QUIC flows one IPv4 address or IPv6 /64 may hold open at once, to any device.
    pub flows_per_client: usize,
    /// QUIC handshakes and migrations one IPv4 address or IPv6 /64 may start per minute,
    /// counted before the relay reads their server name.
    pub initials_per_ip_per_minute: u32,
}

impl Limits {
    /// Refuses client network thresholds of zero, and a review threshold above the cap.
    pub fn check(&self) -> Result<(), LimitsError> {
        if self.client_networks_review_at == 0 || self.client_networks_per_device_per_day == 0 {
            return Err(LimitsError::ClientNetworksZero);
        }
        if self.client_networks_review_at > self.client_networks_per_device_per_day {
            return Err(LimitsError::ReviewAboveCap);
        }
        Ok(())
    }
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
            client_networks_review_at: DEFAULT_CLIENT_NETWORKS_REVIEW_AT,
            client_networks_per_device_per_day: DEFAULT_CLIENT_NETWORKS_PER_DEVICE_PER_DAY,
            max_flows: DEFAULT_MAX_FLOWS,
            flows_per_device: DEFAULT_FLOWS_PER_DEVICE,
            flows_per_client: DEFAULT_FLOWS_PER_CLIENT,
            initials_per_ip_per_minute: DEFAULT_INITIALS_PER_IP_PER_MINUTE,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RelayConfig {
    /// The relay's own host, which it terminates TLS for.
    pub relay_host: String,
    /// Devices answer at `<label>.<name>.<device_zone>`.
    pub device_zone: String,
    apex: Option<(String, HeaderValue)>,
    /// The address the apex host's `/.well-known/security.txt` names.
    security_contact: Option<String>,
    /// Keys the hashes of the client networks the relay records, and through a key derived from
    /// it the devices' QUIC routes. Without one, each start makes a key of its own, so routes
    /// change across restarts.
    pub client_network_key: Option<Secret>,
    /// Whether the relay takes client QUIC on its UDP port and names each device's route in
    /// its tunnel's `Ready`.
    pub udp: bool,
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
            apex: None,
            security_contact: None,
            client_network_key: None,
            udp: true,
            limits: Limits::default(),
            drain: DEFAULT_DRAIN,
            inactive_after: DEFAULT_INACTIVE_AFTER,
        }
    }

    pub fn device_host(&self, name: &str) -> String {
        format!("{name}.{}", self.device_zone)
    }

    pub fn set_apex(&mut self, host: Option<&str>, redirect: Option<&str>) -> Result<()> {
        let (host, redirect) = match (host, redirect) {
            (Some(host), Some(redirect)) => (host.to_ascii_lowercase(), redirect),
            (None, None) => {
                self.apex = None;
                return Ok(());
            }
            _ => bail!(APEX_PAIR_REQUIRED),
        };
        if host.len() > MAX_DNS_NAME
            || !host.contains('.')
            || host.parse::<IpAddr>().is_ok()
            || !host.split('.').all(is_dns_label)
            || at_or_below(&host, &self.relay_host)
            || at_or_below(&host, &self.device_zone)
        {
            bail!(APEX_HOST_INVALID);
        }
        let valid_url = Url::parse(redirect).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host_str().is_some()
                && redirect
                    .get(..HTTPS_PREFIX.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(HTTPS_PREFIX))
        });
        let header = HeaderValue::from_str(redirect).ok();
        let Some(header) = header.filter(|_| valid_url) else {
            bail!(APEX_REDIRECT_INVALID);
        };
        self.apex = Some((host, header));
        Ok(())
    }

    /// Sets the address the apex host's `security.txt` names, which needs an apex host.
    pub fn set_security_contact(&mut self, contact: Option<&str>) -> Result<()> {
        let Some(contact) = contact else {
            self.security_contact = None;
            return Ok(());
        };
        if self.apex.is_none() {
            bail!(SECURITY_CONTACT_WITHOUT_APEX);
        }
        let valid = contact
            .chars()
            .all(|character| character.is_ascii_graphic())
            && contact.split_once('@').is_some_and(|(local, domain)| {
                !local.is_empty()
                    && !domain.contains('@')
                    && domain.contains('.')
                    && !domain.starts_with('.')
                    && !domain.ends_with('.')
            });
        if !valid {
            bail!(SECURITY_CONTACT_INVALID);
        }
        self.security_contact = Some(contact.to_owned());
        Ok(())
    }

    pub(crate) fn security_contact(&self) -> Option<&str> {
        self.security_contact.as_deref()
    }

    /// Refuses a relay host and a device zone whose names overlap.
    pub fn check_hosts(&self) -> Result<()> {
        if overlap(&self.relay_host, &self.device_zone) {
            bail!(HOSTS_OVERLAP);
        }
        Ok(())
    }

    pub(crate) fn apex(&self) -> Option<(&str, &HeaderValue)> {
        self.apex
            .as_ref()
            .map(|(host, redirect)| (host.as_str(), redirect))
    }

    /// Whether the relay may mirror the devices an authority answers for, which live under
    /// `device_zone`: only those of its own device zone. An authority that names no zone
    /// predates locations and may answer only for no location.
    pub fn serves(&self, device_zone: &str, location: &str) -> bool {
        match device_zone {
            "" => location.is_empty(),
            zone => zone.eq_ignore_ascii_case(&self.device_zone),
        }
    }

    /// The label and the device name an SNI addresses as `<label>.<name>.<device zone>`, or
    /// `<name>.<device zone>` with no label. `None` for any other host.
    pub fn device_address<'a>(&self, sni: &'a str) -> Option<(Option<&'a str>, &'a str)> {
        let relative = sni
            .strip_suffix(self.device_zone.as_str())?
            .strip_suffix('.')?;
        let (label, name) = match relative.split_once('.') {
            Some((label, name)) => (Some(label), name),
            None => (None, relative),
        };
        let nonempty = |part: &str| !part.is_empty() && !part.contains('.');
        (nonempty(name) && label.is_none_or(nonempty)).then_some((label, name))
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        APEX_HOST_INVALID, APEX_PAIR_REQUIRED, APEX_REDIRECT_INVALID,
        DEFAULT_CLIENT_NETWORKS_PER_DEVICE_PER_DAY, DEFAULT_CLIENT_NETWORKS_REVIEW_AT,
        HOSTS_OVERLAP, Limits, LimitsError, RelayConfig,
    };

    const RELAY_HOST: &str = "relay.caudra.net";
    const DEVICE_ZONE: &str = "d.caudra.net";
    const EU_ZONE: &str = "eu.d.caudra.net";
    const APEX_HOST: &str = "caudra.net";
    const REDIRECT: &str = "https://caudra.ai/path?query=value#fragment";

    #[test_case(None, None, None ; "disabled")]
    #[test_case(Some(APEX_HOST), Some(REDIRECT), None ; "configured")]
    #[test_case(Some(APEX_HOST), Some("HTTPS://caudra.ai/"), None ; "scheme_case")]
    #[test_case(Some(APEX_HOST), None, Some(APEX_PAIR_REQUIRED) ; "missing_redirect")]
    #[test_case(None, Some(REDIRECT), Some(APEX_PAIR_REQUIRED) ; "missing_host")]
    #[test_case(Some(RELAY_HOST), Some(REDIRECT), Some(APEX_HOST_INVALID) ; "relay_host")]
    #[test_case(Some("RELAY.CAUDRA.NET"), Some(REDIRECT), Some(APEX_HOST_INVALID) ; "relay_host_case")]
    #[test_case(Some(DEVICE_ZONE), Some(REDIRECT), Some(APEX_HOST_INVALID) ; "device_zone")]
    #[test_case(Some("a.b.d.caudra.net"), Some(REDIRECT), Some(APEX_HOST_INVALID) ; "under_device_zone")]
    #[test_case(Some("a.D.CAUDRA.NET"), Some(REDIRECT), Some(APEX_HOST_INVALID) ; "device_zone_case")]
    #[test_case(Some("other-d.caudra.net"), Some(REDIRECT), None ; "not_under_device_zone")]
    #[test_case(Some("www.relay.caudra.net"), Some(REDIRECT), Some(APEX_HOST_INVALID) ; "under_relay_host")]
    #[test_case(Some("127.0.0.1"), Some(REDIRECT), Some(APEX_HOST_INVALID) ; "ip_address")]
    #[test_case(Some("bad_name.net"), Some(REDIRECT), Some(APEX_HOST_INVALID) ; "underscore")]
    #[test_case(Some("-bad.net"), Some(REDIRECT), Some(APEX_HOST_INVALID) ; "leading_hyphen")]
    #[test_case(Some("bad-.net"), Some(REDIRECT), Some(APEX_HOST_INVALID) ; "trailing_hyphen")]
    #[test_case(Some("bad..net"), Some(REDIRECT), Some(APEX_HOST_INVALID) ; "empty_label")]
    #[test_case(Some("*.caudra.net"), Some(REDIRECT), Some(APEX_HOST_INVALID) ; "wildcard")]
    #[test_case(Some("caudra.net:443"), Some(REDIRECT), Some(APEX_HOST_INVALID) ; "port")]
    #[test_case(Some("https://caudra.net"), Some(REDIRECT), Some(APEX_HOST_INVALID) ; "host_is_url")]
    #[test_case(Some(APEX_HOST), Some("http://caudra.ai/"), Some(APEX_REDIRECT_INVALID) ; "insecure_redirect")]
    #[test_case(Some(APEX_HOST), Some("/relative"), Some(APEX_REDIRECT_INVALID) ; "relative_redirect")]
    #[test_case(Some(APEX_HOST), Some("https:"), Some(APEX_REDIRECT_INVALID) ; "missing_authority")]
    #[test_case(Some(APEX_HOST), Some("https://caudra.ai/\r\nInjected: yes"), Some(APEX_REDIRECT_INVALID) ; "header_injection")]
    fn apex_configuration_validates_hosts_and_redirects(
        host: Option<&str>,
        redirect: Option<&str>,
        error: Option<&str>,
    ) {
        let mut config = RelayConfig::new(RELAY_HOST, DEVICE_ZONE);
        assert_eq!(
            config
                .set_apex(host, redirect)
                .err()
                .map(|error| error.to_string())
                .as_deref(),
            error
        );
        if error.is_none() {
            assert_eq!(
                config
                    .apex()
                    .map(|(_, redirect)| redirect.to_str().unwrap()),
                redirect
            );
        }
    }

    #[test_case(RELAY_HOST, DEVICE_ZONE, None ; "siblings")]
    #[test_case(DEVICE_ZONE, DEVICE_ZONE, Some(HOSTS_OVERLAP) ; "equal")]
    #[test_case("relay.d.caudra.net", DEVICE_ZONE, Some(HOSTS_OVERLAP) ; "relay_host_in_device_zone")]
    #[test_case(RELAY_HOST, "d.relay.caudra.net", Some(HOSTS_OVERLAP) ; "device_zone_below_relay_host")]
    #[test_case("D.Caudra.Net.", DEVICE_ZONE, Some(HOSTS_OVERLAP) ; "equal_but_for_case")]
    fn the_relay_host_and_device_zone_never_overlap(
        relay_host: &str,
        device_zone: &str,
        error: Option<&str>,
    ) {
        let checked = RelayConfig::new(relay_host, device_zone).check_hosts();
        assert_eq!(
            checked.err().map(|error| error.to_string()).as_deref(),
            error
        );
    }

    #[test_case(DEFAULT_CLIENT_NETWORKS_REVIEW_AT, DEFAULT_CLIENT_NETWORKS_PER_DEVICE_PER_DAY, None ; "defaults")]
    #[test_case(16, 32, None ; "review_below_the_cap")]
    #[test_case(33, 32, Some(LimitsError::ReviewAboveCap) ; "review_above_the_cap")]
    #[test_case(0, 32, Some(LimitsError::ClientNetworksZero) ; "review_at_zero")]
    #[test_case(0, 0, Some(LimitsError::ClientNetworksZero) ; "both_zero")]
    #[test_case(1, 0, Some(LimitsError::ClientNetworksZero) ; "cap_at_zero")]
    fn client_network_thresholds_are_positive_and_review_comes_first(
        review_at: u32,
        cap: u32,
        error: Option<LimitsError>,
    ) {
        let limits = Limits {
            client_networks_review_at: review_at,
            client_networks_per_device_per_day: cap,
            ..Limits::default()
        };
        assert_eq!(limits.check().err(), error);
    }

    #[test_case(DEVICE_ZONE, DEVICE_ZONE, "", true ; "no_location")]
    #[test_case(EU_ZONE, EU_ZONE, "eu", true ; "own_location")]
    #[test_case(EU_ZONE, "EU.D.Caudra.Net", "eu", true ; "own_location_but_for_case")]
    #[test_case(EU_ZONE, "us.d.caudra.net", "us", false ; "another_location")]
    #[test_case(DEVICE_ZONE, EU_ZONE, "eu", false ; "zone_without_a_location")]
    #[test_case(EU_ZONE, DEVICE_ZONE, "", false ; "no_location_for_a_zone_with_one")]
    #[test_case(DEVICE_ZONE, "", "", true ; "authority_before_locations")]
    #[test_case(EU_ZONE, "", "eu", false ; "location_without_a_zone")]
    fn a_relay_serves_only_its_device_zone(
        device_zone: &str,
        answered_zone: &str,
        location: &str,
        served: bool,
    ) {
        let config = RelayConfig::new(RELAY_HOST, device_zone);
        assert_eq!(config.serves(answered_zone, location), served);
    }

    #[test_case("label.quiet-otter-7f3k.d.caudra.net", Some((Some("label"), "quiet-otter-7f3k")) ; "labelled_device")]
    #[test_case("quiet-otter-7f3k.d.caudra.net", Some((None, "quiet-otter-7f3k")) ; "bare_device")]
    #[test_case("a.b.c.d.caudra.net", None ; "nested_label")]
    #[test_case(".quiet-otter-7f3k.d.caudra.net", None ; "empty_label")]
    #[test_case("label..d.caudra.net", None ; "empty_name")]
    #[test_case(".d.caudra.net", None ; "empty_bare_name")]
    #[test_case("d.caudra.net", None ; "zone_apex")]
    #[test_case("quiet-otter-7f3kd.caudra.net", None ; "no_separator")]
    #[test_case("relay.caudra.net", None ; "relay_host")]
    fn device_address_takes_a_label_and_a_name_under_the_zone(
        sni: &str,
        address: Option<(Option<&str>, &str)>,
    ) {
        let config = RelayConfig::new("relay.caudra.net", "d.caudra.net");
        assert_eq!(config.device_address(sni), address);
    }
}
