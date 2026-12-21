use ipnet::IpNet;
use std::{
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};

use super::FirewallError;

const MAX_NAME: usize = 253;
const MAX_LABEL: usize = 63;
const MAX_INPUT: usize = 256;

pub(super) const EXCLUSIONS: &[IpNet] = &[
    v4([0, 0, 0, 0], 8),
    v4([10, 0, 0, 0], 8),
    v4([100, 64, 0, 0], 10),
    v4([127, 0, 0, 0], 8),
    v4([168, 63, 129, 16], 32),
    v4([169, 254, 0, 0], 16),
    v4([172, 16, 0, 0], 12),
    v4([192, 0, 0, 0], 24),
    v4([192, 0, 2, 0], 24),
    v4([192, 31, 196, 0], 24),
    v4([192, 52, 193, 0], 24),
    v4([192, 88, 99, 0], 24),
    v4([192, 168, 0, 0], 16),
    v4([192, 175, 48, 0], 24),
    v4([198, 18, 0, 0], 15),
    v4([198, 51, 100, 0], 24),
    v4([203, 0, 113, 0], 24),
    v4([224, 0, 0, 0], 3),
    v6(0, 0, 0, 3),
    v6(0x2001, 0, 0, 23),
    v6(0x2001, 0xdb8, 0, 32),
    v6(0x2002, 0, 0, 16),
    v6(0x2620, 0x4f, 0x8000, 48),
    v6(0x3fff, 0, 0, 20),
    v6(0x4000, 0, 0, 2),
    v6(0x8000, 0, 0, 1),
];

const fn v4(octets: [u8; 4], prefix: u8) -> IpNet {
    IpNet::new_assert(
        IpAddr::V4(Ipv4Addr::from_bits(u32::from_be_bytes(octets))),
        prefix,
    )
}

const fn v6(a: u16, b: u16, c: u16, prefix: u8) -> IpNet {
    IpNet::new_assert(IpAddr::V6(Ipv6Addr::new(a, b, c, 0, 0, 0, 0, 0)), prefix)
}

pub(super) fn protected(net: IpNet) -> bool {
    EXCLUSIONS
        .iter()
        .any(|blocked| blocked.contains(&net) || net.contains(blocked))
}

pub(super) enum Target {
    Public,
    Network(IpNet),
    Name(String),
}

impl Target {
    pub(super) fn parse(input: &str) -> Result<Self, FirewallError> {
        if input.len() > MAX_INPUT || input.chars().any(char::is_control) {
            return Err(FirewallError::Destination);
        }
        let value = input.trim();
        if let Ok(ip) = value.parse::<IpAddr>() {
            return Ok(Self::Network(ip.to_canonical().into()));
        }
        if value.contains('/') {
            let net = value
                .parse::<IpNet>()
                .map_err(|_| FirewallError::Destination)?;
            return Ok(Self::Network(net.trunc()));
        }
        let name = value
            .strip_suffix('.')
            .unwrap_or(value)
            .to_ascii_lowercase();
        let (_, tld) = name.rsplit_once('.').ok_or(FirewallError::Destination)?;
        if name.len() > MAX_NAME
            || !name.split('.').all(valid_label)
            || !(tld.bytes().all(|c| c.is_ascii_alphabetic()) || tld.starts_with("xn--"))
            || matches!(tld, "localhost" | "local" | "internal" | "arpa" | "onion")
        {
            return Err(FirewallError::Destination);
        }
        Ok(Self::Name(name))
    }

    pub(super) fn covers(&self, other: &Self, subdomains: bool) -> bool {
        match (self, other) {
            (Self::Public, _) => true,
            (Self::Network(net), Self::Network(candidate)) => net.contains(candidate),
            (Self::Name(name), Self::Name(candidate)) => {
                name == candidate
                    || (subdomains
                        && candidate
                            .strip_suffix(name)
                            .is_some_and(|prefix| prefix.ends_with('.')))
            }
            _ => false,
        }
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Public => f.write_str(super::PUBLIC_ADDRESSES),
            Self::Name(name) => f.write_str(name),
            Self::Network(net) if net.prefix_len() == net.max_prefix_len() => net.addr().fmt(f),
            Self::Network(net) => net.fmt(f),
        }
    }
}

fn valid_label(label: &str) -> bool {
    (1..=MAX_LABEL).contains(&label.len())
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
}
