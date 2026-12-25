//! The firewall that keeps a computer to the websites its agents may open.

use caudra_computer::firewall::{Policy, Protocol, Rule, is_host_name};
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
    let (allowed, blocked) = limits.websites();
    let allowed: Option<Vec<Rule>> =
        allowed.map(|hosts| hosts.into_iter().flat_map(rules).collect());
    let allowing = match allowed {
        None => Policy::internet(),
        Some(rules) if rules.is_empty() => Policy::offline(),
        Some(rules) => Policy::restricted(rules),
    };
    let blocked = blocked.into_iter().filter(|host| reachable(host));
    let policy = Policy {
        denied_hosts: blocked.map(str::to_owned).collect(),
        ..allowing
    };
    let review = policy
        .normalize()
        .map_err(|error| ComputerRefusal::Request {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            message: format!(
                "A computer's firewall cannot hold the websites this space allows: {error} Create the computer without a network (`network: \"none\"`)."
            ),
        })?;
    Ok(Some(review.policy))
}

/// What lets a computer load `host` and every host below it, nothing for a host no computer
/// reaches.
fn rules(host: &str) -> Vec<Rule> {
    let destination = destination(host);
    let rules = WEB_PORTS.map(|port| Rule {
        destination: destination.to_owned(),
        protocol: Protocol::Tcp,
        port,
        end_port: None,
        subdomains: is_host_name(destination),
    });
    Policy::restricted(rules.to_vec())
        .normalize()
        .map(|review| review.policy.rules)
        .unwrap_or_default()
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

    fn denying(hosts: &[&str], policy: Policy) -> Policy {
        Policy {
            denied_hosts: hosts.iter().map(|host| (*host).to_owned()).collect(),
            ..policy
        }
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
        let expected = denying(
            &["private.docs.example.com"],
            Policy::restricted(rules.to_vec()),
        );
        assert_eq!(policy.unwrap(), Some(expected));
    }

    #[test_case(&[], None ; "no_list")]
    #[test_case(&[json!({"except": ["example.com", "localhost", "10.0.0.1", "[::1]"]})],
        Some(denying(&["example.com"], Policy::internet())) ; "hosts_no_computer_reaches")]
    fn a_list_of_blocked_websites_leaves_the_rest(lists: &[Value], expected: Option<Policy>) {
        assert_eq!(held_to(lists).unwrap(), expected);
    }

    #[test_case(&[json!({"only": []})] ; "no_website")]
    #[test_case(&[json!({"only": ["example.com"]}), json!({"only": ["example.org"]})] ; "none_in_both")]
    #[test_case(&[json!({"only": ["localhost"]})] ; "none_a_computer_reaches")]
    fn empty_only_is_offline(lists: &[Value]) {
        assert_eq!(held_to(lists).unwrap(), Some(Policy::offline()));
    }

    #[test_case(json!({"except": ["com"]}) ; "top_level_domain")]
    #[test_case(json!({"except": ["1.1.1.1"]}) ; "public_address")]
    #[test_case(json!({"only": hosts(MAX_RULES / WEB_PORTS.len() + 1)}) ; "too_many_allowed")]
    #[test_case(json!({"except": hosts(MAX_DENIED_HOSTS + 1)}) ; "too_many_blocked")]
    fn invalid_or_oversize_fails_closed(websites: Value) {
        assert!(matches!(
            held_to(&[websites]),
            Err(ComputerRefusal::Request { .. })
        ));
    }
}
