//! The firewall that keeps a computer to the websites its agents may open.

use caudra_computer::firewall::{FirewallError, Policy, Protocol, Rule, is_host_name};
use caudra_config::limits::{EffectiveLimits, LimitPart};
use http::StatusCode;

use super::ComputerRefusal;
use crate::auth::LOCALHOST;

const HTTPS: u16 = 443;
const WEB_PORTS: [u16; 2] = [80, HTTPS];

/// The firewall that lets a computer reach no website `limits` block, `None` when they name no
/// website. Refused when no firewall can.
pub(super) fn firewall(limits: &EffectiveLimits) -> Result<Option<Policy>, ComputerRefusal> {
    if !limits.limits_part(LimitPart::Website) {
        return Ok(None);
    }
    policy(limits)
        .map(Some)
        .map_err(|error| ComputerRefusal::Request {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: format!(
                "A computer's firewall cannot follow the website limits of this space: {error} Create the computer without a network (`network: \"none\"`)."
            ),
        })
}

fn policy(limits: &EffectiveLimits) -> Result<Policy, FirewallError> {
    let (allowed, blocked) = limits.websites();
    let allowing = match allowed {
        None => Policy::internet(),
        Some(hosts) => {
            let rules: Vec<_> = hosts.into_iter().map(rules).collect::<Result<_, _>>()?;
            match rules.concat() {
                rules if rules.is_empty() => Policy::offline(),
                rules => Policy::restricted(rules),
            }
        }
    };
    let blocked = blocked.into_iter().filter(|host| reachable(host));
    Ok(allowing.denying(blocked).normalize()?.policy)
}

/// What lets a computer load `host` and every host below it, nothing for a host no computer
/// reaches. No firewall takes a top-level domain, so one is refused instead of left out, or a
/// computer would start without the websites below it.
fn rules(host: &str) -> Result<Vec<Rule>, FirewallError> {
    let destination = destination(host);
    let rules = WEB_PORTS.map(|port| Rule {
        destination: destination.to_owned(),
        protocol: Protocol::Tcp,
        port,
        end_port: None,
        subdomains: is_host_name(destination),
    });
    match Policy::restricted(rules.into()).normalize() {
        Ok(review) => Ok(review.policy.rules),
        Err(_) if is_host_name(&format!("www.{destination}")) => {
            Err(FirewallError::Hostname(host.to_owned()))
        }
        Err(_) => Ok(Vec::new()),
    }
}

/// Whether a computer with internet access reaches `host`.
fn reachable(host: &str) -> bool {
    let refused = Policy::internet()
        .check(destination(host), Protocol::Tcp, HTTPS, &[])
        .is_ok_and(|decision| !decision.allowed);
    host != LOCALHOST && !refused
}

/// `host` as a firewall spells it, an IPv6 address without its brackets.
fn destination(host: &str) -> &str {
    host.trim_matches(['[', ']'])
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;

    use caudra_computer::firewall::{MAX_DENIED_HOSTS, MAX_RULES, Policy, Protocol, Rule};
    use caudra_config::spaces::SpaceContext;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{WEB_PORTS, firewall};
    use crate::computers::ComputerRefusal;

    const LEVEL: &str = "scout";

    /// The firewall for `lists` of websites that hold together, each at a level of its own.
    fn held_to(lists: &[Value]) -> Result<Option<Policy>, ComputerRefusal> {
        let agent = lists
            .iter()
            .fold(SpaceContext::detached(), |agent, websites| {
                let limits = serde_json::from_value(json!({ "websites": websites })).unwrap();
                agent.with_limits(LEVEL, limits).unwrap()
            });
        firewall(agent.held().limits())
    }

    fn hosts(count: usize) -> Vec<String> {
        (0..count).map(|index| format!("{index}.test")).collect()
    }

    #[test]
    fn website_policy_nested() {
        let policy = held_to(&[
            json!({"only": ["example.com", "rust-lang.org"]}),
            json!({"only": ["docs.example.com", "example.org"]}),
            json!({"except": ["private.docs.example.com"]}),
        ]);

        let rules = WEB_PORTS.map(|port| Rule {
            destination: "docs.example.com".to_owned(),
            protocol: Protocol::Tcp,
            port,
            end_port: None,
            subdomains: true,
        });
        let expected = Policy::restricted(rules.to_vec()).denying(["private.docs.example.com"]);
        assert_eq!(policy.unwrap(), Some(expected));
    }

    #[test_case(&[], None ; "no_list")]
    #[test_case(&[json!({"except": ["example.com", "localhost", "10.0.0.1", "[::1]"]})],
        Some(Policy::internet().denying(["example.com"])) ; "hosts_no_computer_reaches")]
    fn a_list_of_blocked_websites_leaves_the_rest(lists: &[Value], expected: Option<Policy>) {
        assert_eq!(held_to(lists).unwrap(), expected);
    }

    #[test_case(&[json!({"only": []})] ; "no_website")]
    #[test_case(&[json!({"only": ["example.com"]}), json!({"only": ["example.org"]})] ; "none_in_both")]
    #[test_case(&[json!({"only": ["localhost"]})] ; "none_a_computer_reaches")]
    #[test_case(&[json!({"only": ["internal", "jira.corp.internal", "10.0.0.1"]})] ; "private_network")]
    fn empty_only_is_offline(lists: &[Value]) {
        assert_eq!(held_to(lists).unwrap(), Some(Policy::offline()));
    }

    #[test_case(json!({"only": ["org"]}), "org" ; "allowed_top_level_domain")]
    #[test_case(json!({"only": ["example.com", "org"]}), "org" ; "allowed_top_level_domain_beside_a_host")]
    #[test_case(json!({"except": ["com"]}), "com" ; "top_level_domain")]
    #[test_case(json!({"except": ["1.1.1.1"]}), "1.1.1.1" ; "public_address")]
    #[test_case(json!({"only": hosts(MAX_RULES / WEB_PORTS.len() + 1)}), MAX_RULES ; "too_many_allowed")]
    #[test_case(json!({"except": hosts(MAX_DENIED_HOSTS + 1)}), MAX_DENIED_HOSTS ; "too_many_blocked")]
    fn invalid_or_oversize_fails_closed(websites: Value, named: impl Debug) {
        let Err(ComputerRefusal::Request { message, .. }) = held_to(&[websites]) else {
            panic!("a firewall takes the websites");
        };
        assert!(message.contains(&format!("{named:?}")), "{message}");
    }
}
