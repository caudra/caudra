use microsandbox::sandbox::{NetworkAction, NetworkPolicy};
use serde_json::{from_value, json, to_value};
use std::net::IpAddr;
use test_case::test_case;

use super::{
    DNS, FirewallError, MAX_DENIED_HOSTS, MAX_RULES, PUBLIC_ADDRESSES, Policy, Protocol, Reason,
    Rule, Warning, WarningKind, presets, unknown_preset,
};

const NAME: &str = "packages.example.com";
const CHILD: &str = "cdn.packages.example.com";
const OTHER: &str = "notpackages.example.com";
const PUBLIC: &str = "1.1.1.1";
const PUBLIC_V6: &str = "2606:4700:4700::1111";
const HTTPS: u16 = 443;
const VNC: u16 = 5901;

fn https(destination: &str) -> Rule {
    Rule {
        destination: destination.to_owned(),
        protocol: Protocol::Tcp,
        port: HTTPS,
        end_port: None,
        subdomains: false,
    }
}

fn denying(hosts: &[&str], policy: Policy) -> Policy {
    Policy {
        denied_hosts: hosts.iter().map(|host| (*host).to_owned()).collect(),
        ..policy
    }
}

#[test_case(r#"{"mode":"internet"}"#; "missing version")]
#[test_case(r#"{"version":2,"mode":"internet"}"#; "unsupported version")]
#[test_case(r#"{"version":1,"mode":"internet","deny":[]}"#; "unknown field")]
#[test_case(r#"{"version":1,"mode":"offline","mode":"internet"}"#; "duplicate mode")]
#[test_case(r#"{"version":1,"mode":"offline","rules":[{"destination":"a.test","protocol":"tcp","port":80}]}"#; "disabled rows")]
#[test_case(r#"{"version":1,"mode":"restricted","rules":[{"destination":"a.test","protocol":"tcp","port":80,"action":"deny"}]}"#; "unknown action")]
#[test_case(r#"{"version":1,"mode":"restricted","rules":[{"destination":"a.test","protocol":"icmp","port":80}]}"#; "unsupported transport")]
fn rejects_unknown_or_ambiguous_policy(json: &str) {
    assert!(Policy::parse(json).is_err());
}

#[test_case("*.example.com"; "wildcard")]
#[test_case("host.microsandbox.internal")]
#[test_case("localhost")]
#[test_case("printer.local")]
#[test_case("example.com.."; "two root dots")]
#[test_case("https://example.com/")]
#[test_case("example.com:443")]
#[test_case("a..test")]
#[test_case("evil.\ncom")]
#[test_case("_srv.test")]
#[test_case("-test.example")]
#[test_case("x@y.test")]
#[test_case("0177.0.0.1")]
#[test_case("0x7f.0x1")]
#[test_case("1.1.1.1/33")]
#[test_case("::1%lo")]
#[test_case("0.0.0.0/0")]
#[test_case("8.0.0.0/6")]
#[test_case("2000::/3")]
fn rejects_invalid_destinations_and_mixed_networks(destination: &str) {
    let policy = Policy::restricted(vec![https(destination)]);
    assert!(policy.normalize().is_err());
    assert!(policy.compile(None).is_err());
}

#[test]
fn malformed_rules_and_checker_limits_fail_closed() {
    for rule in [
        Rule {
            port: 0,
            ..https(NAME)
        },
        Rule {
            end_port: Some(80),
            ..https(NAME)
        },
        Rule {
            port: 50,
            end_port: Some(60),
            ..https(NAME)
        },
        Rule {
            subdomains: true,
            ..https(PUBLIC)
        },
    ] {
        assert!(Policy::restricted(vec![rule]).normalize().is_err());
    }
    let large = Policy::restricted(vec![https(NAME); MAX_RULES + 1]);
    assert!(matches!(
        large.compile(None),
        Err(FirewallError::TooManyRules)
    ));
    let internet = Policy::internet();
    assert!(
        internet
            .check(&"a".repeat(500), Protocol::Tcp, HTTPS, &[])
            .is_err()
    );
    assert!(
        internet
            .check("1.1.1.1/32", Protocol::Tcp, HTTPS, &[])
            .is_err()
    );
    assert!(internet.check(PUBLIC, Protocol::Tcp, 0, &[]).is_err());
    assert!(internet.compile(Some(0)).is_err());
}

#[test]
fn normalized_policy_keeps_distinct_services_and_reports_original_rows() {
    let policy = Policy::restricted(vec![
        Rule {
            end_port: Some(HTTPS),
            ..https(" Packages.Example.COM. ")
        },
        https(NAME),
        https("1.1.1.9/24"),
        https(PUBLIC),
        Rule {
            protocol: Protocol::Udp,
            ..https(PUBLIC)
        },
        Rule {
            subdomains: true,
            ..https(NAME)
        },
        https(CHILD),
    ]);
    let review = policy.normalize().unwrap();
    assert_eq!(
        review.warnings,
        [
            Warning {
                rule: 1,
                covered_by: 0,
                kind: WarningKind::Duplicate
            },
            Warning {
                rule: 3,
                covered_by: 2,
                kind: WarningKind::Shadowed
            },
            Warning {
                rule: 6,
                covered_by: 5,
                kind: WarningKind::Shadowed
            },
        ]
    );
    assert_eq!(review.policy.rules.len(), 4);
    assert_eq!(review.policy.rules[0], https(NAME));
    assert_eq!(review.policy.rules[1], https("1.1.1.0/24"));
    assert_eq!(
        to_value(policy.compile(None).unwrap()).unwrap(),
        to_value(review.policy.compile(None).unwrap()).unwrap()
    );
    assert_eq!(
        Policy::parse(&policy.to_json().unwrap()).unwrap(),
        review.policy
    );
}

#[test]
fn checks_explicit_subdomains_and_inclusive_service_ranges_without_dns() {
    let policy = Policy::restricted(vec![
        Rule {
            subdomains: true,
            port: 440,
            end_port: Some(HTTPS),
            ..https(NAME)
        },
        Rule {
            protocol: Protocol::Udp,
            ..https("2606:4700:4700::/48")
        },
    ]);
    for (destination, protocol, port, allowed) in [
        (NAME, Protocol::Tcp, 440, true),
        (CHILD, Protocol::Tcp, HTTPS, true),
        (CHILD, Protocol::Tcp, 444, false),
        (CHILD, Protocol::Udp, HTTPS, false),
        (OTHER, Protocol::Tcp, HTTPS, false),
        (PUBLIC_V6, Protocol::Udp, HTTPS, true),
        (PUBLIC_V6, Protocol::Tcp, HTTPS, false),
        (PUBLIC, Protocol::Tcp, HTTPS, false),
    ] {
        assert_eq!(
            policy
                .check(destination, protocol, port, &[])
                .unwrap()
                .allowed,
            allowed
        );
    }
    let grants = policy
        .compile(None)
        .unwrap()
        .rules
        .into_iter()
        .filter(|rule| rule.action == NetworkAction::Allow)
        .collect::<Vec<_>>();
    assert_eq!(
        to_value(grants).unwrap(),
        json!([
            { "direction":"egress", "destination":{"domain_suffix":NAME}, "action":"allow",
              "protocols":["tcp"], "ports":[{"start":440,"end":HTTPS}] },
            { "direction":"egress", "destination":{"cidr":"2606:4700:4700::/48"}, "action":"allow",
              "protocols":["udp"], "ports":[{"start":HTTPS,"end":HTTPS}] }
        ])
    );
}

#[test]
fn rebinding_and_host_exclusions_take_precedence_over_matching_rules() {
    let restricted = Policy::restricted(vec![https(NAME), https(PUBLIC), https(PUBLIC_V6)]);
    let hosts: [IpAddr; 2] = [PUBLIC.parse().unwrap(), PUBLIC_V6.parse().unwrap()];
    for policy in [
        restricted,
        Policy::internet(),
        Policy::from_presets("web@1").unwrap(),
    ] {
        assert!(
            policy
                .check_resolved(NAME, hosts[0], Protocol::Tcp, HTTPS, &[])
                .unwrap()
                .allowed
        );
        for address in [
            PUBLIC,
            PUBLIC_V6,
            "::ffff:1.1.1.1",
            "127.0.0.1",
            "::ffff:127.0.0.1",
            "::1",
            "0.0.0.0",
            "169.254.169.254",
            "168.63.129.16",
            "100.96.0.1",
            "198.18.0.2",
            "10.0.0.1",
            "192.168.3.4",
            "172.19.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "2001:db8::1",
            "fd42:6d73:62::1",
            "fe80::1",
            "64:ff9b::a00:1",
            "2002:7f00:1::1",
            "ff02::1",
        ] {
            let ip = address.parse().unwrap();
            let direct = policy.check(address, Protocol::Tcp, HTTPS, &hosts).unwrap();
            let rebound = policy
                .check_resolved(NAME, ip, Protocol::Tcp, HTTPS, &hosts)
                .unwrap();
            assert_eq!(direct.reason, Reason::ProtectedAddress, "{address}");
            assert!(!direct.allowed);
            assert_eq!(direct, rebound);
        }
    }
}

fn assert_dns(policy: &NetworkPolicy, name: &str, action: NetworkAction) {
    for protocol in [Protocol::Tcp, Protocol::Udp] {
        let transport = from_value(to_value(protocol).unwrap()).unwrap();
        assert_eq!(
            policy.evaluate_dns_query(&name.parse().unwrap(), transport, DNS),
            action
        );
    }
}

#[test]
fn offline_keeps_only_the_local_desktop() {
    let policy = Policy::offline().compile(Some(VNC)).unwrap();
    assert_eq!(policy.default_ingress, NetworkAction::Deny);
    assert_eq!(policy.default_egress, NetworkAction::Deny);
    assert_dns(&policy, NAME, NetworkAction::Deny);
    assert_eq!(
        to_value(policy.rules).unwrap(),
        json!([{
            "direction":"ingress", "destination":{"cidr":"127.0.0.1/32"}, "action":"allow",
            "protocols":["tcp"], "ports":[{"start": VNC,"end": VNC}]
        }])
    );
    assert!(Policy::offline().compile(None).unwrap().rules.is_empty());
}

#[test]
fn gateway_dns_uses_names_not_connection_protocols_or_host_denials() {
    let exact = Policy::restricted(vec![https(NAME)]).compile(None).unwrap();
    assert_dns(&exact, NAME, NetworkAction::Allow);
    assert_dns(&exact, CHILD, NetworkAction::Deny);
    let suffix = Policy::restricted(vec![Rule {
        subdomains: true,
        ..https(NAME)
    }])
    .compile(None)
    .unwrap();
    assert_dns(&suffix, CHILD, NetworkAction::Allow);
    assert_dns(&suffix, OTHER, NetworkAction::Deny);
    for rules in [vec![], vec![https(PUBLIC)]] {
        assert_dns(
            &Policy::restricted(rules).compile(None).unwrap(),
            NAME,
            NetworkAction::Deny,
        );
    }
    assert_dns(
        &Policy::internet().compile(None).unwrap(),
        OTHER,
        NetworkAction::Allow,
    );
}

#[test]
fn both_families_block_direct_dns_and_the_host_before_any_grant() {
    let restricted = Policy::restricted(vec![https(NAME), https(PUBLIC), https(PUBLIC_V6)]);
    for policy in [
        restricted,
        Policy::internet(),
        Policy::from_presets("web@1").unwrap(),
    ] {
        let engine = policy.compile(None).unwrap();
        assert_eq!(engine.default_egress, NetworkAction::Deny);
        let first = engine
            .rules
            .iter()
            .position(|r| r.action == NetworkAction::Allow)
            .unwrap();
        let denies = to_value(&engine.rules[..first]).unwrap();
        let denies = denies.as_array().unwrap();
        for cidr in ["0.0.0.0/0", "::/0"] {
            assert!(denies.iter().any(|r| r["destination"]["cidr"] == cidr
                && r["ports"] == json!([{"start": DNS, "end": DNS}])
                && r["protocols"] == json!([])));
        }
        for cidr in ["169.254.0.0/16", "8000::/1"] {
            assert!(
                denies
                    .iter()
                    .any(|r| r["destination"]["cidr"] == cidr && r["ports"] == json!([]))
            );
        }
        assert!(denies.iter().any(|r| r["destination"]["group"] == "host"));
        assert!(
            denies
                .iter()
                .any(|r| r["destination"]["group"] == "private")
        );
        for port in [DNS, 853, 137, 5353, 5355] {
            assert_eq!(
                policy
                    .check(PUBLIC, Protocol::Udp, port, &[])
                    .unwrap()
                    .reason,
                Reason::ManagedDns
            );
        }
    }
}

#[test]
fn preset_snapshots_are_independent_and_combine_in_catalog_order() {
    for preset in presets() {
        let selection = format!("{}@{}", preset.id, preset.version);
        let mut copy = Policy::from_presets(&selection).unwrap();
        assert_eq!(copy, preset.policy);
        copy.rules.clear();
        assert_eq!(Policy::from_presets(&selection).unwrap(), preset.policy);
    }
    let combined = Policy::from_presets("ubuntu@1+development@1+github@1").unwrap();
    assert_eq!(
        combined,
        Policy::from_presets("github@1+development@1+ubuntu@1").unwrap()
    );
    for (name, port, allowed) in [
        ("archive.ubuntu.com", 80, true),
        ("pypi.org", HTTPS, true),
        ("api.github.com", HTTPS, true),
        ("github.com", 80, false),
        ("unknown.github.com", HTTPS, false),
        (OTHER, HTTPS, false),
    ] {
        assert_eq!(
            combined
                .check(name, Protocol::Tcp, port, &[])
                .unwrap()
                .allowed,
            allowed
        );
    }
    assert_dns(&combined.compile(None).unwrap(), OTHER, NetworkAction::Deny);
}

#[test_case("github")]
#[test_case("github@2")]
#[test_case("missing@1")]
#[test_case("web@1+web@1")]
#[test_case("offline@1+github@1")]
#[test_case("web@1+internet@1")]
fn rejects_stale_or_ambiguous_presets(selection: &str) {
    assert!(Policy::from_presets(selection).is_err());
}

#[test_case("github@1+development@1" => None ; "known")]
#[test_case("github@1+github@2" => Some("github@2") ; "newer_version")]
#[test_case("github" => Some("github") ; "no_version")]
fn names_the_first_preset_this_build_does_not_know(selection: &str) -> Option<&str> {
    unknown_preset(selection)
}

#[test]
fn equal_policies_share_a_digest_whatever_their_spelling() {
    let spelled = Policy::restricted(vec![https("Packages.Example.com"), https(NAME)]);
    let normalized = Policy::restricted(vec![https(NAME)]);

    assert_eq!(spelled.digest().unwrap(), normalized.digest().unwrap());
    assert_ne!(
        normalized.digest().unwrap(),
        Policy::offline().digest().unwrap()
    );
}

#[test_case(Policy::offline(), Policy::internet(), true ; "offline_to_internet")]
#[test_case(Policy::internet(), Policy::restricted(vec![https(NAME)]), false ; "internet_to_restricted")]
#[test_case(Policy::restricted(Vec::new()), Policy::offline(), false ; "empty_restricted_to_offline")]
#[test_case(Policy::offline(), Policy::restricted(vec![https(NAME)]), true ; "offline_to_a_rule")]
#[test_case(Policy::restricted(vec![https(NAME)]), Policy::restricted(vec![https(OTHER)]), true ; "another_destination")]
#[test_case(Policy::restricted(vec![https(NAME), https(OTHER)]), Policy::restricted(vec![https(OTHER)]), false ; "fewer_destinations")]
#[test_case(Policy::restricted(vec![https(PUBLIC_ADDRESSES)]), Policy::restricted(vec![https(NAME)]), false ; "covered_by_public")]
#[test_case(denying(&[NAME], Policy::internet()), denying(&[CHILD], Policy::internet()), true ; "a_host_no_longer_denied")]
#[test_case(denying(&[CHILD], Policy::internet()), denying(&[NAME], Policy::internet()), false ; "a_wider_denial")]
#[test_case(denying(&[NAME], Policy::internet()), Policy::offline(), false ; "a_denial_taken_offline")]
fn a_policy_widens_when_it_reaches_more(before: Policy, next: Policy, widens: bool) {
    assert_eq!(before.widens(&next).unwrap(), widens);
}

#[test_case(Policy::internet() ; "internet")]
#[test_case(Policy::restricted(vec![Rule { subdomains: true, ..https("example.com") }]) ; "a_rule_for_a_parent")]
fn except_denies_apex_and_children(allowing: Policy) {
    let policy = denying(&[NAME], allowing);
    let engine = policy.compile(None).unwrap();
    for host in [NAME, CHILD] {
        let decision = policy.check(host, Protocol::Tcp, HTTPS, &[]).unwrap();
        assert_eq!(decision.reason, Reason::DeniedHost);
        assert!(!decision.allowed);
        assert_dns(&engine, host, NetworkAction::Deny);
    }
    assert!(
        policy
            .check(OTHER, Protocol::Tcp, HTTPS, &[])
            .unwrap()
            .allowed
    );
    assert_dns(&engine, OTHER, NetworkAction::Allow);
}

#[test]
fn denied_hosts_are_kept_once_in_order() {
    let spelled = denying(
        &["z.test.", CHILD, " Packages.Example.COM ", "z.test"],
        Policy::internet(),
    );
    let policy = Policy::parse(&spelled.to_json().unwrap()).unwrap();
    assert_eq!(policy, denying(&[NAME, "z.test"], Policy::internet()));
    assert_eq!(policy.digest().unwrap(), spelled.digest().unwrap());
}

#[test_case(PUBLIC ; "address")]
#[test_case("com" ; "top_level_domain")]
#[test_case("*.example.com" ; "wildcard")]
fn a_denied_host_that_would_not_hold_is_refused(host: &str) {
    assert!(matches!(
        denying(&[host], Policy::internet()).compile(None),
        Err(FirewallError::DeniedHost(refused)) if refused == host
    ));
}

#[test]
fn oversized_denials_are_refused_before_they_are_saved() {
    let label = "a".repeat(60);
    let long = format!("{label}.{label}.{label}.{label}.test");
    let hosts = |count: usize| (0..count).map(|index| format!("{index}.{long}"));
    let policy = Policy {
        denied_hosts: hosts(MAX_DENIED_HOSTS + 1).collect(),
        ..Policy::internet()
    };
    assert!(matches!(
        policy.to_json(),
        Err(FirewallError::TooManyDeniedHosts)
    ));
    let policy = Policy {
        denied_hosts: hosts(MAX_DENIED_HOSTS).collect(),
        ..Policy::restricted(hosts(MAX_RULES).map(|host| https(&host)).collect())
    };
    assert!(matches!(policy.to_json(), Err(FirewallError::TooLarge)));
}

#[test]
fn browsing_is_public_tcp_on_two_ports_with_managed_dns() {
    let web = Policy::from_presets("web@1").unwrap();
    assert_eq!(web, Policy::from_presets("github@1+web@1").unwrap());
    for destination in [NAME, PUBLIC, PUBLIC_V6] {
        for (protocol, port, allowed) in [
            (Protocol::Tcp, 80, true),
            (Protocol::Tcp, HTTPS, true),
            (Protocol::Udp, HTTPS, false),
            (Protocol::Tcp, 22, false),
        ] {
            assert_eq!(
                web.check(destination, protocol, port, &[]).unwrap().allowed,
                allowed
            );
        }
    }
    let engine = web.compile(None).unwrap();
    assert_dns(&engine, OTHER, NetworkAction::Allow);
    let grants = engine
        .rules
        .into_iter()
        .filter(|r| r.action == NetworkAction::Allow)
        .collect::<Vec<_>>();
    assert_eq!(grants.len(), 3);
    for (rule, port) in grants[1..].iter().zip([80, HTTPS]) {
        let rule = to_value(rule).unwrap();
        assert_eq!(rule["destination"]["group"], "public");
        assert_eq!(rule["protocols"], json!(["tcp"]));
        assert_eq!(rule["ports"], json!([{"start":port,"end":port}]));
    }
}
