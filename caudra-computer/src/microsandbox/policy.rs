use if_addrs::get_if_addrs;
use microsandbox::sandbox::{
    ModificationDisposition, NetworkPolicy, NetworkSpec, PlannedChange, PortProtocol,
    SandboxBuilder, SandboxModificationBuilder, SandboxModificationPlan, SandboxRecord,
    SandboxStatus,
};
use serde_json::to_value;
use std::net::IpAddr;

use super::{MicrosandboxBackend, PUBLISHED_HOST, TRANSITIONING, backend_error};
use crate::{
    backend::{BackendError, PublishedPort},
    firewall::Policy,
};

const POLICY_FIELD: &str = "network.policy";
const NO_DEVICE: &str =
    "This computer has no network device. Changing the firewall cannot add one.";
const NO_LIVE_POLICY: &str = "This runtime cannot update the firewall while the computer runs. Stop the computer and start it with an updated runtime.";
const UNKNOWN: &str =
    "Caudra could not confirm the firewall settings. Stop the computer before trying again.";
const UNSAFE_NETWORK: &str =
    "The computer's network or desktop settings do not match the settings Caudra manages.";
const NO_ADDRESSES: &str = "Caudra could not identify this machine's network addresses.";

pub(crate) fn host_addresses() -> Result<Vec<IpAddr>, BackendError> {
    let interfaces = get_if_addrs().map_err(|_| BackendError::Runtime(NO_ADDRESSES.into()))?;
    let mut addresses: Vec<_> = interfaces
        .iter()
        .map(|interface| interface.ip().to_canonical())
        .collect();
    if addresses.is_empty() {
        return Err(BackendError::Runtime(NO_ADDRESSES.into()));
    }
    addresses.sort_unstable();
    addresses.dedup();
    Ok(addresses)
}

pub(super) fn compile_policy(
    policy: &Policy,
    desktop: Option<&PublishedPort>,
) -> Result<NetworkPolicy, BackendError> {
    if !cfg!(feature = "net") {
        return Err(BackendError::Invalid(NO_LIVE_POLICY.into()));
    }
    if desktop.is_some_and(|port| port.host == 0 || port.guest == 0) {
        return Err(BackendError::Invalid(UNSAFE_NETWORK.into()));
    }
    policy
        .compile(desktop.map(|port| port.guest))
        .map_err(|error| BackendError::Invalid(error.to_string()))
}

pub(super) fn with_policy(builder: SandboxBuilder, policy: NetworkPolicy) -> SandboxBuilder {
    builder.network(|net| {
        net.policy(policy)
            .strict(false)
            .dns(|dns| dns.rebind_protection(true))
            .tls(|tls| tls.enabled(false))
    })
}

impl MicrosandboxBackend {
    pub(super) async fn apply_policy(
        &self,
        name: &str,
        policy: &Policy,
        desktop: Option<&PublishedPort>,
    ) -> Result<(), BackendError> {
        let compiled = compile_policy(policy, desktop)?;
        let record = self.policy_record(name, desktop, None).await?;
        let live = record.status_snapshot() == SandboxStatus::Running;
        let change = record.modify().network(|net| {
            let net = if compiled.has_domain_rules() {
                net.strict(false)
            } else {
                net
            };
            net.replace_policy(compiled)
        });
        let change = if live {
            require_live(change.clone()).await?;
            change
        } else {
            change.next_start()
        };
        let plan = change.apply().await.map_err(|_| unknown())?;
        if !plan.applied || !plan.conflicts.is_empty() || (live && !live_policy(&plan)) {
            return Err(unknown());
        }
        self.confirm_policy(&record, policy, desktop)
            .await
            .map_err(|_| unknown())
    }

    pub(super) async fn check_policy(
        &self,
        name: &str,
        policy: &Policy,
        desktop: Option<&PublishedPort>,
    ) -> Result<(), BackendError> {
        let compiled = compile_policy(policy, desktop)?;
        let record = self.policy_record(name, desktop, Some(&compiled)).await?;
        if record.status_snapshot() != SandboxStatus::Running {
            return Ok(());
        }
        require_live(record.modify().network(|net| net.replace_policy(compiled))).await?;
        self.confirm_policy(&record, policy, desktop).await
    }

    async fn confirm_policy(
        &self,
        before: &SandboxRecord,
        policy: &Policy,
        desktop: Option<&PublishedPort>,
    ) -> Result<(), BackendError> {
        let compiled = compile_policy(policy, desktop)?;
        let after = self
            .policy_record(before.name(), desktop, Some(&compiled))
            .await?;
        if after.id() != before.id()
            || after.status_snapshot() != before.status_snapshot()
            || after.local_state().and_then(|state| state.pid)
                != before.local_state().and_then(|state| state.pid)
        {
            return Err(unknown());
        }
        Ok(())
    }

    pub(super) async fn policy_record(
        &self,
        name: &str,
        desktop: Option<&PublishedPort>,
        expected: Option<&NetworkPolicy>,
    ) -> Result<SandboxRecord, BackendError> {
        let record = self
            .sandboxes
            .get_for_control(name)
            .await
            .map_err(backend_error)?;
        let saved = record.config().map_err(|_| unknown())?;
        let active = record.active_config().map_err(|_| unknown())?;
        check_snapshot(
            record.status_snapshot(),
            record.local_state().ok_or_else(unknown)?.pid,
            &saved.spec.network,
            active.as_ref().map(|config| &config.spec.network),
            desktop,
            expected,
        )?;
        Ok(record)
    }
}

async fn require_live(change: SandboxModificationBuilder) -> Result<(), BackendError> {
    let plan = change.dry_run().await.map_err(|_| unknown())?;
    if !live_policy(&plan) {
        return Err(BackendError::Invalid(NO_LIVE_POLICY.into()));
    }
    Ok(())
}

fn live_policy(plan: &SandboxModificationPlan) -> bool {
    let mut replacement = false;
    for change in &plan.changes {
        let PlannedChange::Config(change) = change else {
            return false;
        };
        if change.disposition != ModificationDisposition::Live {
            return false;
        }
        replacement |= change.field == POLICY_FIELD;
    }
    replacement && plan.conflicts.is_empty()
}

fn check_snapshot(
    status: SandboxStatus,
    pid: Option<i32>,
    saved: &NetworkSpec,
    active: Option<&NetworkSpec>,
    desktop: Option<&PublishedPort>,
    expected: Option<&NetworkPolicy>,
) -> Result<(), BackendError> {
    check_network(saved, desktop, expected)?;
    match (status, pid, active) {
        (SandboxStatus::Running, Some(pid), Some(active)) if pid > 0 => {
            check_network(active, desktop, expected)
        }
        (SandboxStatus::Running, _, _) => Err(BackendError::Invalid(NO_LIVE_POLICY.into())),
        (SandboxStatus::Created | SandboxStatus::Stopped | SandboxStatus::Crashed, None, None) => {
            Ok(())
        }
        (SandboxStatus::Starting | SandboxStatus::Draining | SandboxStatus::Paused, _, _) => {
            Err(BackendError::Invalid(TRANSITIONING.into()))
        }
        _ => Err(unknown()),
    }
}

fn check_network(
    network: &NetworkSpec,
    desktop: Option<&PublishedPort>,
    expected: Option<&NetworkPolicy>,
) -> Result<(), BackendError> {
    if !network.enabled {
        return Err(BackendError::Invalid(NO_DEVICE.into()));
    }
    let ports_match = match (network.ports.as_slice(), desktop) {
        ([], None) => true,
        ([actual], Some(port)) => {
            actual.host_bind == PUBLISHED_HOST
                && actual.protocol == PortProtocol::Tcp
                && actual.host_port == port.host
                && actual.guest_port == port.guest
        }
        _ => false,
    };
    if !ports_match
        || network.outbound_proxy.is_some()
        || network.trust_host_cas
        || network.tls.as_ref().is_some_and(|tls| tls.enabled)
        || network
            .dns
            .as_ref()
            .is_some_and(|dns| !dns.rebind_protection || !dns.nameservers.is_empty())
        || network
            .secrets
            .as_ref()
            .is_some_and(|secrets| !secrets.secrets.is_empty())
        || network
            .interface
            .as_ref()
            .is_some_and(|interface| interface != &Default::default())
        || network.nat64_prefixes != NetworkSpec::default().nat64_prefixes
    {
        return Err(BackendError::Invalid(UNSAFE_NETWORK.into()));
    }
    if let Some(policy) = expected
        && ((network.strict && policy.has_domain_rules())
            || to_value(&network.policy).map_err(|_| unknown())?
                != to_value(policy).map_err(|_| unknown())?)
    {
        return Err(unknown());
    }
    Ok(())
}

fn unknown() -> BackendError {
    BackendError::Runtime(UNKNOWN.into())
}

#[cfg(test)]
mod tests {
    use microsandbox::sandbox::{
        NetworkPolicy, NetworkSpec, PortProtocol, PublishedPortSpec, SandboxStatus,
    };
    use serde_json::{Value, from_value, json};
    use test_case::test_case;

    use super::{PUBLISHED_HOST, check_network, check_snapshot};
    use crate::backend::PublishedPort;
    use crate::firewall::{Policy, Protocol, Rule};

    const DESKTOP: PublishedPort = PublishedPort {
        host: 49152,
        guest: 5901,
    };
    const PID: i32 = 234;

    #[test]
    fn a_saved_policy_does_not_confirm_a_running_firewall() {
        let expected = Policy::offline().compile(None).unwrap();
        let saved: NetworkSpec = from_value(json!({"policy": expected})).unwrap();
        let drift: NetworkSpec = from_value(json!({"policy": NetworkPolicy::allow_all()})).unwrap();
        let verify = |status, pid, next, active| {
            check_snapshot(status, pid, next, active, None, Some(&expected))
        };
        verify(SandboxStatus::Running, Some(PID), &saved, Some(&saved)).unwrap();
        verify(SandboxStatus::Stopped, None, &saved, None).unwrap();
        assert!(verify(SandboxStatus::Running, Some(PID), &saved, Some(&drift)).is_err());
        assert!(verify(SandboxStatus::Running, Some(PID), &drift, Some(&saved)).is_err());
        assert!(verify(SandboxStatus::Running, Some(PID), &saved, None).is_err());
        assert!(verify(SandboxStatus::Running, None, &saved, Some(&saved)).is_err());
        assert!(verify(SandboxStatus::Stopped, Some(PID), &saved, None).is_err());
        assert!(verify(SandboxStatus::Starting, None, &saved, None).is_err());
    }

    #[test_case(json!({"enabled": false}); "legacy device disabled")]
    #[test_case(json!({"tls": {"enabled": true}}); "interception")]
    #[test_case(json!({"outbound_proxy": {"protocol":"socks5", "address":"127.0.0.1:1080"}}); "proxy")]
    #[test_case(json!({"dns": {"rebind_protection":false}}); "rebinding")]
    #[test_case(json!({"dns": {"nameservers":["1.1.1.1"]}}); "resolver override")]
    #[test_case(json!({"interface": {"ipv4_address":"1.1.1.1"}}); "interface override")]
    fn refuses_unsafe_settings_before_any_replacement(settings: Value) {
        let network = from_value(settings).unwrap();
        assert!(check_network(&network, None, None).is_err());
    }

    #[test]
    fn only_the_expected_desktop_attachment_is_accepted() {
        let expected = Policy::offline().compile(Some(DESKTOP.guest)).unwrap();
        let mut network: NetworkSpec = from_value(json!({"policy": expected})).unwrap();
        let verify =
            |network: &NetworkSpec| check_network(network, Some(&DESKTOP), Some(&expected));
        assert!(verify(&network).is_err());
        let port = PublishedPortSpec {
            host_bind: PUBLISHED_HOST.into(),
            host_port: DESKTOP.host,
            guest_port: DESKTOP.guest,
            protocol: PortProtocol::Tcp,
        };
        network.ports.push(port.clone());
        verify(&network).unwrap();
        assert!(check_network(&network, None, None).is_err());
        for mismatch in [
            PublishedPortSpec {
                host_bind: "0.0.0.0".into(),
                ..port.clone()
            },
            PublishedPortSpec {
                protocol: PortProtocol::Udp,
                ..port.clone()
            },
            PublishedPortSpec {
                host_port: DESKTOP.host + 1,
                ..port.clone()
            },
            PublishedPortSpec {
                guest_port: DESKTOP.guest + 1,
                ..port.clone()
            },
        ] {
            network.ports[0] = mismatch;
            assert!(verify(&network).is_err());
        }
        network.ports = vec![port.clone(), port];
        assert!(verify(&network).is_err());
    }

    #[test_case(Policy::offline(); "offline")]
    #[test_case(Policy::internet(); "internet")]
    #[test_case(Policy::restricted(vec![Rule {
        destination: "packages.example.com".into(),
        protocol: Protocol::Tcp,
        port: 443,
        end_port: None,
        subdomains: true,
    }]); "restricted hostname")]
    fn the_launch_settings_pass_the_running_check(policy: Policy) {
        let expected = policy.compile(Some(DESKTOP.guest)).unwrap();
        let launched = launched_network(&expected);
        let verify = |active: &NetworkSpec| {
            check_snapshot(
                SandboxStatus::Running,
                Some(PID),
                &launched,
                Some(active),
                Some(&DESKTOP),
                Some(&expected),
            )
        };
        verify(&launched).unwrap();
        assert!(verify(&launched_network(&NetworkPolicy::allow_all())).is_err());
    }

    fn launched_network(policy: &NetworkPolicy) -> NetworkSpec {
        let mut network: NetworkSpec = from_value(json!({
            "policy": policy,
            "strict": false,
            "dns": {"rebind_protection": true},
            "tls": {"enabled": false},
        }))
        .unwrap();
        network.ports.push(PublishedPortSpec {
            host_bind: PUBLISHED_HOST.into(),
            host_port: DESKTOP.host,
            guest_port: DESKTOP.guest,
            protocol: PortProtocol::Tcp,
        });
        network
    }

    #[test]
    fn a_hostname_grant_requires_the_runtime_to_accept_opaque_tls() {
        let policy = NetworkPolicy::builder()
            .default_deny()
            .egress(|rule| rule.tcp().port(443).allow().domain("packages.example.com"))
            .build()
            .unwrap();
        let mut network: NetworkSpec =
            from_value(json!({"policy": policy, "strict": true})).unwrap();
        assert!(check_network(&network, None, Some(&policy)).is_err());
        network.strict = false;
        check_network(&network, None, Some(&policy)).unwrap();
    }
}
