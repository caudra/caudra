use microsandbox::sandbox::NetworkPolicy;
use std::{collections::BTreeSet, net::IpAddr};

use super::{
    DNS, ENCRYPTED_DNS, FirewallError, Mode, Policy, Protocol, Target, UDP_NAME_SERVICES,
    address::{EXCLUSIONS, protected},
};

const DESKTOP_SOURCE: &str = "127.0.0.1/32";
const ALL_ADDRESSES: [&str; 2] = ["0.0.0.0/0", "::/0"];

impl Policy {
    pub fn compile(
        &self,
        host_addresses: &[IpAddr],
        desktop_port: Option<u16>,
    ) -> Result<NetworkPolicy, FirewallError> {
        let (entries, _) = self.effective()?;
        let mut policy = NetworkPolicy::builder().default_deny();
        if let Some(port) = desktop_port {
            if port == 0 {
                return Err(FirewallError::Ports);
            }
            policy = policy.ingress(|r| r.tcp().port(port).allow().cidr(DESKTOP_SOURCE));
        }
        if self.mode != Mode::Offline {
            for cidr in ALL_ADDRESSES {
                policy = policy.egress(|r| r.port(DNS).deny().cidr(cidr));
            }
            policy = policy
                .egress(|r| r.port(ENCRYPTED_DNS).deny().any())
                .egress(|r| r.udp().ports(UDP_NAME_SERVICES).deny().any())
                .egress(|r| {
                    r.port_range(1, DNS - 1)
                        .port_range(DNS + 1, u16::MAX)
                        .deny_host()
                })
                .egress(|r| r.deny_private());
            for net in EXCLUSIONS {
                policy = policy.egress(|r| r.deny().cidr(net.to_string()));
            }
            for host in host_addresses
                .iter()
                .map(IpAddr::to_canonical)
                .filter(|ip| !protected((*ip).into()))
                .collect::<BTreeSet<_>>()
            {
                policy = policy.egress(|r| r.deny().ip(host.to_string()));
            }
        }
        if self.mode == Mode::Internet {
            policy = policy
                .egress(|r| r.tcp().udp().port(DNS).allow_host())
                .egress(|r| r.tcp().udp().port_range(1, u16::MAX).allow_public());
        }
        for entry in entries {
            let rule = entry.rule;
            policy = policy.egress(|r| {
                let service = match rule.protocol {
                    Protocol::Tcp => r.tcp(),
                    Protocol::Udp => r.udp(),
                };
                let allow = service.port_range(rule.port, rule.end()).allow();
                match entry.target {
                    Target::Network(net) => allow.cidr(net.to_string()),
                    Target::Name(name) if rule.subdomains => allow.domain_suffix(name),
                    Target::Name(name) => allow.domain(name),
                }
            });
        }
        policy
            .build()
            .map_err(|error| FirewallError::Runtime(error.to_string()))
    }
}
