use std::io::ErrorKind;
use std::net::TcpListener;

use caudra_computer::backend::Size;
use caudra_computer::desktop::Desktops;
use caudra_computer::firewall::{Policy, Protocol, Rule};
use caudra_computer::registry::{
    Computers, DraftRequest, FirewallAction, FirewallTarget, LinkedRequest,
};
use caudra_storage::StateDir;
use color_eyre::eyre::{OptionExt, Result, ensure};
use serde_json::{Value, json};
use test_case::test_case;

use super::super::{SESSION, is_png};
use super::{
    CPUS, DESKTOP_IMAGE_ENV, DESKTOP_MEMORY_MIB, DEV_IMAGE_ENV, DRAFT, FIRST, HOME_GIB,
    STOPPED_DISK_GIB, publish, ready_desktop, registry_test, run_script,
};

const HTTPS: u16 = 443;
const TEST_DOMAIN: &str = "packages.test";
const LIVE: &str = "live";
const PROBE: &str = r#"python3 - "$1" <<'PY'
import ipaddress, socket, sys
gateway = next(line.split()[1] for line in open('/etc/resolv.conf') if line.startswith('nameserver'))
assert ipaddress.ip_address(gateway).is_private
try:
    with socket.create_connection((gateway, int(sys.argv[1])), timeout=2) as connection:
        connection.sendall(b'test')
        connection.recv(1)
except OSError:
    pass
PY"#;

#[test_case(DESKTOP_IMAGE_ENV, "desktop-ubuntu"; "desktop_ubuntu")]
#[test_case(DEV_IMAGE_ENV, "dev-ubuntu"; "dev_ubuntu")]
fn a_linked_boot_replaces_the_draft_firewall_and_retains_its_own(
    image_env: &str,
    image: &str,
) -> Result<()> {
    registry_test(image_env, image, policies)
}

pub(super) async fn listed(computers: &Computers, name: &str) -> Result<Value> {
    let rows = computers.firewall_action(FirewallAction::List).await?;
    rows["computers"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["name"] == name))
        .cloned()
        .ok_or_eyre("missing firewall")
}

pub(super) async fn change(computers: &Computers, name: &str, policy: Policy) -> Result<()> {
    let current = computers.get(name).await?;
    let row = listed(computers, name).await?;
    ensure!(row["status"] == LIVE, "{row}");
    let target = FirewallTarget {
        id: current.record.id,
        boot: current.lifecycle.boot,
        revision: row["revision"].as_u64().ok_or_eyre("missing revision")?,
    };
    let action = if policy == Policy::offline() {
        FirewallAction::Block { target }
    } else {
        FirewallAction::Apply {
            target,
            policy: policy.clone(),
        }
    };
    let result = computers.firewall_action(action).await?;
    let after = &result["computers"][0];
    ensure!(
        after["status"] == LIVE && after["error"].is_null() && after["policy"] == json!(policy),
        "{after}"
    );
    ensure!(after["boot"] == current.lifecycle.boot);
    ensure!(
        run_script(computers, name, "test -d /home/ubuntu")
            .await?
            .code
            == 0
    );
    if current.record.desktop_port.is_some() {
        let desktop = ready_desktop(computers, name).await?;
        let frame = Desktops::rfb()
            .screenshot(&desktop, SESSION, None, false)
            .await?;
        ensure!(is_png(&frame));
    }
    Ok(())
}

async fn policies(computers: &Computers, image: &str, tag: &str, _: &StateDir) -> Result<()> {
    let digest = computers
        .backend()
        .inspect_image(tag)
        .await?
        .digest
        .ok_or_eyre("missing base digest")?;
    let size = Size {
        cpus: CPUS,
        memory_mib: DESKTOP_MEMORY_MIB,
        disk_gib: STOPPED_DISK_GIB,
    };
    let draft = computers
        .new_template(DraftRequest {
            name: DRAFT.to_owned(),
            image: image.to_owned(),
            digest,
            size: size.clone(),
            home_gib: HOME_GIB,
        })
        .await?;
    let template = draft.record.id;
    let restricted = Policy::restricted(vec![Rule {
        destination: TEST_DOMAIN.to_owned(),
        protocol: Protocol::Tcp,
        port: HTTPS,
        end_port: None,
        subdomains: false,
    }]);
    change(computers, DRAFT, restricted.clone()).await?;
    publish(computers, template, 1).await?;
    let linked = computers
        .new_linked(LinkedRequest {
            name: FIRST.to_owned(),
            template,
            version: 1,
            follow: true,
            firewall: None,
            size,
            home_gib: HOME_GIB,
            space: None,
        })
        .await?;
    let row = listed(computers, FIRST).await?;
    ensure!(row["policy"] == json!(Policy::offline()), "{row}");
    change(computers, FIRST, Policy::from_presets("web@1")?).await?;
    change(computers, FIRST, Policy::internet()).await?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let attempt = format!("set -- {port}\n{PROBE}");
    let refused = run_script(computers, FIRST, &attempt).await?;
    ensure!(refused.code == 0, "{refused:?}");
    ensure!(matches!(listener.accept(), Err(error) if error.kind() == ErrorKind::WouldBlock));
    change(computers, FIRST, restricted.clone()).await?;
    computers.stop(FIRST, Some(&linked.record.id)).await?;
    computers.start(FIRST, Some(&linked.record.id)).await?;
    let row = listed(computers, FIRST).await?;
    ensure!(
        row["status"] == LIVE && row["policy"] == json!(restricted),
        "{row}"
    );
    change(
        computers,
        FIRST,
        Policy::from_presets("github@1+development@1")?,
    )
    .await?;
    change(computers, FIRST, Policy::offline()).await
}
