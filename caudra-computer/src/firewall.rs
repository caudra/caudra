mod address;
mod compile;
mod presets;
#[cfg(test)]
mod tests;

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::net::IpAddr;
use thiserror::Error;

use address::{Target, protected};
pub use presets::{Preset, presets, unknown_preset, update_access};

pub const VERSION: u8 = 1;
pub const MAX_RULES: usize = 128;
pub const MAX_DENIED_HOSTS: usize = 256;
const MAX_POLICY_BYTES: usize = 64 * 1024;
const DNS: u16 = 53;
const ENCRYPTED_DNS: u16 = 853;
const UDP_NAME_SERVICES: [u16; 3] = [137, 5353, 5355];
const PUBLIC_ADDRESSES: &str = "@public";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub version: u8,
    pub mode: Mode,
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// Hosts nothing reaches, each with everything below it, whatever the rules allow.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_hosts: Vec<String>,
}

/// Ordered by how much a computer reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Offline,
    Restricted,
    Internet,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub destination: String,
    pub protocol: Protocol,
    pub port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_port: Option<u16>,
    #[serde(default)]
    pub subdomains: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Tcp,
    Udp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub policy: Policy,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Warning {
    pub rule: usize,
    pub covered_by: usize,
    pub kind: WarningKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarningKind {
    Duplicate,
    Shadowed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub allowed: bool,
    pub reason: Reason,
    pub rule: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Offline,
    ProtectedAddress,
    ManagedDns,
    DeniedHost,
    Internet,
    Rule,
    NoMatchingRule,
}

#[derive(Debug, Error)]
pub enum FirewallError {
    #[error("Cannot read the firewall policy. Check the version, mode and rule fields.")]
    Format(#[from] serde_json::Error),
    #[error("This computer does not support firewall policy version {0}.")]
    Version(u8),
    #[error(
        "Unknown firewall preset or version. Check `computer firewall list` and review the current rules."
    )]
    Preset,
    #[error("Choose each preset once. Use Offline or Internet alone.")]
    Combination,
    #[error("Choose Restricted to add firewall rules.")]
    UnexpectedRules,
    #[error("Use at most {MAX_RULES} firewall rules.")]
    TooManyRules,
    #[error("Deny at most {MAX_DENIED_HOSTS} hosts.")]
    TooManyDeniedHosts,
    #[error("A firewall denies public hostnames such as example.com, not {0:?}.")]
    DeniedHost(String),
    #[error("The firewall policy exceeds {MAX_POLICY_BYTES} bytes.")]
    TooLarge,
    #[error("Enter a hostname or IP address without a URL, wildcard or port.")]
    Destination,
    #[error("Use a public IP address or a network that contains only public addresses.")]
    ProtectedNetwork,
    #[error("Only a hostname can include subdomains.")]
    Subdomains,
    #[error("Use ports 1 to 65535. The last port must not precede the first.")]
    Ports,
    #[error("The computer manages name resolution. Remove port {0} from the rule.")]
    ManagedDns(u16),
    #[error("The runtime rejected the firewall policy: {0}")]
    Runtime(String),
}

/// A policy's rules and denied hosts as they work, each once.
struct Effective<'a> {
    entries: Vec<Entry<'a>>,
    denied: Vec<Target>,
    warnings: Vec<Warning>,
}

struct Entry<'a> {
    index: usize,
    target: Target,
    rule: &'a Rule,
}

/// Whether `value` is a public host name a rule can allow, not an address or a network.
pub fn is_host_name(value: &str) -> bool {
    matches!(Target::parse(value), Ok(Target::Name(_)))
}

impl Policy {
    pub fn offline() -> Self {
        Self {
            version: VERSION,
            mode: Mode::Offline,
            rules: Vec::new(),
            denied_hosts: Vec::new(),
        }
    }

    pub fn internet() -> Self {
        Self {
            mode: Mode::Internet,
            ..Self::offline()
        }
    }

    pub fn restricted(rules: Vec<Rule>) -> Self {
        Self {
            mode: Mode::Restricted,
            rules,
            ..Self::offline()
        }
    }

    /// This policy with `hosts` as the ones nothing reaches.
    pub fn denying(self, hosts: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            denied_hosts: hosts.into_iter().map(Into::into).collect(),
            ..self
        }
    }

    pub fn parse(json: &str) -> Result<Self, FirewallError> {
        if json.len() > MAX_POLICY_BYTES {
            return Err(FirewallError::TooLarge);
        }
        Ok(serde_json::from_str::<Self>(json)?.normalize()?.policy)
    }

    pub fn to_json(&self) -> Result<String, FirewallError> {
        let json = serde_json::to_string(&self.normalize()?.policy)?;
        if json.len() > MAX_POLICY_BYTES {
            return Err(FirewallError::TooLarge);
        }
        Ok(json)
    }

    /// The SHA-256 of the normalized policy's JSON, in lowercase hex, which names its rules on
    /// every machine.
    pub fn digest(&self) -> Result<String, FirewallError> {
        Ok(Sha256::digest(self.to_json()?)
            .iter()
            .fold(String::new(), |mut hex, byte| {
                let _ = write!(hex, "{byte:02x}");
                hex
            }))
    }

    fn effective(&self) -> Result<Effective<'_>, FirewallError> {
        if self.version != VERSION {
            return Err(FirewallError::Version(self.version));
        }
        if self.mode != Mode::Restricted && !self.rules.is_empty() {
            return Err(FirewallError::UnexpectedRules);
        }
        if self.rules.len() > MAX_RULES {
            return Err(FirewallError::TooManyRules);
        }
        let mut entries: Vec<Entry<'_>> = Vec::new();
        let mut warnings = Vec::new();
        for (index, rule) in self.rules.iter().enumerate() {
            let entry = Entry::new(index, rule)?;
            if let Some(earlier) = entries.iter().find(|other| other.covers(&entry)) {
                let kind = if entry.covers(earlier) {
                    WarningKind::Duplicate
                } else {
                    WarningKind::Shadowed
                };
                warnings.push(Warning {
                    rule: index,
                    covered_by: earlier.index,
                    kind,
                });
            } else {
                entries.push(entry);
            }
        }
        Ok(Effective {
            entries,
            denied: self.denied()?,
            warnings,
        })
    }

    /// The denied hosts in order, without those another one covers.
    fn denied(&self) -> Result<Vec<Target>, FirewallError> {
        if self.denied_hosts.len() > MAX_DENIED_HOSTS {
            return Err(FirewallError::TooManyDeniedHosts);
        }
        let mut denied: Vec<Target> = Vec::new();
        for host in &self.denied_hosts {
            let Ok(target @ Target::Name(_)) = Target::parse(host) else {
                return Err(FirewallError::DeniedHost(host.clone()));
            };
            if !denied.iter().any(|held| held.covers(&target, true)) {
                denied.retain(|held| !target.covers(held, true));
                denied.push(target);
            }
        }
        denied.sort_by_cached_key(Target::to_string);
        Ok(denied)
    }

    pub fn normalize(&self) -> Result<Review, FirewallError> {
        let effective = self.effective()?;
        Ok(Review {
            policy: Self {
                version: VERSION,
                mode: self.mode,
                rules: effective.entries.iter().map(Entry::normalized).collect(),
                denied_hosts: effective.denied.iter().map(Target::to_string).collect(),
            },
            warnings: effective.warnings,
        })
    }

    /// Whether `next` lets a computer reach anything this policy does not: a wider mode, a rule
    /// none of this policy's rules covers, or a host it no longer denies.
    pub fn widens(&self, next: &Self) -> Result<bool, FirewallError> {
        let before = self.effective()?;
        let after = next.effective()?;
        let reach = |policy: &Self, entries: &[Entry<'_>]| match policy.mode {
            Mode::Restricted if entries.is_empty() => Mode::Offline,
            mode => mode,
        };
        let (from, to) = (reach(self, &before.entries), reach(next, &after.entries));
        if to == Mode::Offline {
            return Ok(false);
        }
        let still_denied = |host| after.denied.iter().any(|held| held.covers(host, true));
        if !before.denied.iter().all(still_denied) {
            return Ok(true);
        }
        if from != to {
            return Ok(to > from);
        }
        Ok(to == Mode::Restricted
            && after
                .entries
                .iter()
                .any(|entry| !before.entries.iter().any(|held| held.covers(entry))))
    }

    pub fn check(
        &self,
        destination: &str,
        protocol: Protocol,
        port: u16,
        host_addresses: &[IpAddr],
    ) -> Result<Decision, FirewallError> {
        let target = Target::parse(destination)?;
        let address = match target {
            Target::Network(_) if destination.contains('/') => {
                return Err(FirewallError::Destination);
            }
            Target::Network(net) => Some(net.addr()),
            Target::Name(_) => None,
            Target::Public => return Err(FirewallError::Destination),
        };
        self.decide(target, address, protocol, port, host_addresses)
    }

    pub fn check_resolved(
        &self,
        name: &str,
        address: IpAddr,
        protocol: Protocol,
        port: u16,
        host_addresses: &[IpAddr],
    ) -> Result<Decision, FirewallError> {
        let target = Target::parse(name)?;
        if !matches!(target, Target::Name(_)) {
            return Err(FirewallError::Destination);
        }
        self.decide(target, Some(address), protocol, port, host_addresses)
    }

    fn decide(
        &self,
        target: Target,
        address: Option<IpAddr>,
        protocol: Protocol,
        port: u16,
        host_addresses: &[IpAddr],
    ) -> Result<Decision, FirewallError> {
        let Effective {
            entries, denied, ..
        } = self.effective()?;
        if port == 0 {
            return Err(FirewallError::Ports);
        }
        let mut rule = None;
        let reason = if self.mode == Mode::Offline {
            Reason::Offline
        } else if address.is_some_and(|ip| {
            protected(IpNet::from(ip.to_canonical()))
                || host_addresses
                    .iter()
                    .any(|host| host.to_canonical() == ip.to_canonical())
        }) {
            Reason::ProtectedAddress
        } else if protocol.managed_port(port, port).is_some() {
            Reason::ManagedDns
        } else if denied.iter().any(|host| host.covers(&target, true)) {
            Reason::DeniedHost
        } else if self.mode == Mode::Internet {
            Reason::Internet
        } else if let Some(entry) = entries.iter().find(|entry| {
            entry.rule.protocol == protocol
                && (entry.rule.port..=entry.rule.end()).contains(&port)
                && entry.target.covers(&target, entry.rule.subdomains)
        }) {
            rule = Some(entry.index);
            Reason::Rule
        } else {
            Reason::NoMatchingRule
        };
        Ok(Decision {
            allowed: matches!(reason, Reason::Internet | Reason::Rule),
            reason,
            rule,
        })
    }
}

impl Protocol {
    fn managed_port(self, start: u16, end: u16) -> Option<u16> {
        [DNS, ENCRYPTED_DNS]
            .into_iter()
            .chain(UDP_NAME_SERVICES.into_iter().filter(|_| self == Self::Udp))
            .find(|port| (start..=end).contains(port))
    }
}

impl Rule {
    fn end(&self) -> u16 {
        self.end_port.unwrap_or(self.port)
    }
}

impl<'a> Entry<'a> {
    fn new(index: usize, rule: &'a Rule) -> Result<Self, FirewallError> {
        if rule.port == 0 || rule.end() < rule.port {
            return Err(FirewallError::Ports);
        }
        if let Some(port) = rule.protocol.managed_port(rule.port, rule.end()) {
            return Err(FirewallError::ManagedDns(port));
        }
        let target = if rule.destination == PUBLIC_ADDRESSES {
            Target::Public
        } else {
            Target::parse(&rule.destination)?
        };
        if rule.subdomains && !matches!(target, Target::Name(_)) {
            return Err(FirewallError::Subdomains);
        }
        if let Target::Network(net) = target
            && protected(net)
        {
            return Err(FirewallError::ProtectedNetwork);
        }
        Ok(Self {
            index,
            target,
            rule,
        })
    }

    fn normalized(&self) -> Rule {
        Rule {
            destination: self.target.to_string(),
            end_port: self.rule.end_port.filter(|end| *end != self.rule.port),
            ..*self.rule
        }
    }

    fn covers(&self, other: &Self) -> bool {
        self.rule.protocol == other.rule.protocol
            && self.rule.port <= other.rule.port
            && self.rule.end() >= other.rule.end()
            && (matches!(self.target, Target::Public)
                || self.rule.subdomains
                || !other.rule.subdomains)
            && self.target.covers(&other.target, self.rule.subdomains)
    }
}
