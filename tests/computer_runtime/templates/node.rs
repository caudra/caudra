#[cfg(debug_assertions)]
use std::env;
use std::fs::File;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use caudra_computer::backend::{ComputerBackend, FreshSource, FreshSpec, Size, pinned_image};
use caudra_computer::firewall::Policy;
use caudra_computer::microsandbox::MicrosandboxBackend;
#[cfg(debug_assertions)]
use caudra_computer::microsandbox::node::NodeLaunch;
use caudra_computer::microsandbox::node::{
    BuildPin, GuestTarget, Installation, NODE_PORT, NodeDevices, NodeListener, NodeTransport,
    WIRE_VERSION, relay_pipe,
};
use caudra_storage::id::ComputerId;
use color_eyre::eyre::{OptionExt, Result, ensure};
use microsandbox::sandbox::{NetworkPolicy, PullPolicy};
use microsandbox::{Sandbox, Sandboxes};
use test_case::test_case;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex, split};
use tokio::time::timeout;

use super::{
    CPUS, DESKTOP_IMAGE_ENV, DESKTOP_MEMORY_MIB, DEV_IMAGE_ENV, DRAFT, FIRST, HOME_GIB, IMAGE_USER,
    LIFETIME, ROOT_MIB, SECOND, STOPPED_DISK_GIB, script, with_sandboxes,
};

const RESTRICT: &str = include_str!("../../../computer-images/restrict-admin.sh");
const PREPARE: &str = include_str!("../../../computer-images/prepare-node.sh");
const ROUND_TRIP: Duration = Duration::from_secs(10);
const PIPE_BYTES: usize = 2 << 20;
const PIPE_CHUNK: usize = 32 << 10;
const REVISION: &str = "0123456789abcdef0123456789abcdef01234567";
const CLEAN_SYSTEM: &str = "clean-system";
const UNSAFE_SYSTEM: &str = "unsafe-system";
const KEPT_SYSTEM: &str = "kept-system";
const NO_NODE: &str = "! mountpoint -q /opt/caudra-node && ! mountpoint -q /var/lib/caudra-node && test ! -e /home/ubuntu/.caudra-managed/marker";
const WRITE_NODE: &str = "set -e; mountpoint -q /opt/caudra-node; mountpoint -q /var/lib/caudra-node; touch /etc/transient /opt/caudra-node/installed /var/lib/caudra-node/persistent; sync";
const CHECK_NODE: &str = "test ! -e /etc/transient && test -f /opt/caudra-node/installed && test -f /var/lib/caudra-node/persistent";
const FIXTURE: &str = r#"
import hashlib, json, os, runpy, sys
from pathlib import Path
base, version, target, revision, wire, probe = sys.argv[1:]
fixture = runpy.run_path('computer-images/test_install_node.py')
licenses = fixture['compact_licenses'](target)
manifest = json.loads(licenses['manifest.json'])
manifest['graphs'] = [{'package':'caudra','version':version}]
manifest['caudra_build'] = {'revision':revision, 'link_wire':int(wire)}
licenses['manifest.json'] = json.dumps(manifest, indent=2, sort_keys=True).encode()
if probe:
    import subprocess
    output = Path(base) / 'node-probe'
    source = '''use std::{env, os::unix::process::CommandExt, process::Command};
fn main() {
    panic!("{}", Command::new("/usr/bin/python3").args(["-I", "-c", ''' + json.dumps(probe) + ''']).args(env::args().skip(1)).exec());
}'''
    subprocess.run(['rustc', '--target', target, '-C', 'strip=symbols', '-o', output, '-'], input=source.encode(), check=True)
    binary = output.read_bytes()
else:
    binary = fixture['elf'](target)
binary += os.urandom(600000)
release = fixture['Release'](Path(base), 'v' + version, target, binary, licenses)
release.archive.rename(Path(base) / 'fixture.tar.gz')
sys.stdout.buffer.write(hashlib.sha256((Path(base) / 'fixture.tar.gz').read_bytes()).digest())
"#;
#[cfg(debug_assertions)]
const PROBE: &str = r#"
import json, os, socket, sys
assert os.geteuid() == os.getegid() == 1000
assert os.getcwd() == os.environ['HOME'] == '/home/ubuntu'
assert os.path.samefile('.caudra-managed', '/var/lib/caudra-node/user')
assert os.environ['XDG_STATE_HOME'] == '/home/ubuntu/.caudra-managed/state'
assert not os.isatty(0) and not os.isatty(1)
assert len(sys.argv) == 4 and sys.argv[1:3] == ['node', '--managed-computer']
config = json.loads(sys.argv[3])
assert set(config) == {'binding', 'transport', 'pair'} and config['pair']
assert len(sys.stdin.buffer.read(81)) == 81
if config['transport'] == 'vsock':
    assert not sys.stdin.buffer.read(1)
    sock = socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM)
    sock.connect((socket.VMADDR_CID_HOST, 49001))
    reader, writer = sock.makefile('rb'), sock.makefile('wb')
else:
    assert config['transport'] == 'pipe'
    reader, writer = sys.stdin.buffer, sys.stdout.buffer
assert reader.read(4) == b'hub!'
writer.write(os.getpid().to_bytes(4, 'big'))
writer.flush()
reader.read(1)
"#;
#[cfg(debug_assertions)]
const PROBE_ENV: &str = "CAUDRA_COMPUTER_NODE_PROBE";
const CHECK_DISKS: &str = r#"
mountpoint -q /opt/caudra-node
mountpoint -q /var/lib/caudra-node
if test "$1" = first; then
    cp /bin/true /opt/caudra-node/test
    runuser -u ubuntu -- touch /home/ubuntu/.caudra-managed/marker
fi
runuser -u ubuntu -- /opt/caudra-node/test
runuser -u ubuntu -- test -f /home/ubuntu/.caudra-managed/marker
if runuser -u ubuntu -- test -w /opt/caudra-node; then exit 1; fi
"#;
const EXCHANGE: &str = r#"
import socket, sys
with socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM) as conn:
    conn.settimeout(5)
    conn.connect((socket.VMADDR_CID_HOST, int(sys.argv[1])))
    conn.sendall(b'guest')
    assert conn.makefile('rb').read(4) == b'hub!'
"#;

#[test_case(DEV_IMAGE_ENV, false; "without_a_network_device")]
#[test_case(DESKTOP_IMAGE_ENV, true; "offline_desktop")]
fn private_node_disks_and_link_survive_a_restricted_restart(image: &str, nic: bool) -> Result<()> {
    with_sandboxes(image, async |sandboxes, home, image| {
        probe(sandboxes, home, image, nic).await
    })
}

async fn probe(sandboxes: &Sandboxes, home: &Path, image: &str, nic: bool) -> Result<()> {
    let id = ComputerId::generate();
    let devices = NodeDevices::create(home, id).await?;
    let listener = devices.listen()?;
    ensure!(devices.listen().is_err());
    let builder = sandboxes
        .builder(FIRST)
        .image(image)
        .workdir("/")
        .root_disk(ROOT_MIB)
        .cpus(u8::try_from(CPUS)?)
        .memory(DESKTOP_MEMORY_MIB)
        .pull_policy(PullPolicy::Never)
        .max_duration(LIFETIME);
    let builder = if nic {
        builder.network(|net| {
            net.policy(NetworkPolicy::none())
                .strict(false)
                .tls(|tls| tls.enabled(false))
        })
    } else {
        builder.disable_network()
    };
    let vm = devices
        .attach(builder, NodeTransport::Vsock)
        .create_detached()
        .await?;
    verify(sandboxes, &devices, nic).await?;
    let pin = fixture(home)?;
    reconcile(sandboxes, &devices, home, &pin, Installation::Installed).await?;
    script(&vm, RESTRICT, IMAGE_USER).await?;
    script(&vm, CHECK_DISKS, FIRST).await?;
    exchange(&vm, &listener).await?;
    drop(listener);
    let reopened = NodeDevices::existing(home, id)?;
    let listener = reopened.listen()?;
    exchange(&vm, &listener).await?;
    vm.stop().await?;
    let restarted = sandboxes.start_detached(FIRST).await?;
    verify(sandboxes, &reopened, nic).await?;
    reconcile(sandboxes, &reopened, home, &pin, Installation::Current).await?;
    script(&restarted, "rm /opt/caudra-node/active", FIRST).await?;
    reconcile(sandboxes, &reopened, home, &pin, Installation::Reactivated).await?;
    script(&restarted, "printf damaged >\"$1\"", &pin.executable()).await?;
    reconcile(sandboxes, &reopened, home, &pin, Installation::Installed).await?;
    script(&restarted, RESTRICT, IMAGE_USER).await?;
    script(&restarted, CHECK_DISKS, "later").await?;
    exchange(&restarted, &listener).await?;
    restarted.stop().await?;
    sandboxes.remove(FIRST).await?;
    if !nic {
        restore(sandboxes, image, &reopened, &listener).await?;
    }
    drop(listener);
    NodeDevices::remove(home, id)?;
    Ok(())
}

fn fixture(home: &Path) -> Result<BuildPin> {
    #[cfg(debug_assertions)]
    let probe = if env::var(PROBE_ENV).as_deref() == Ok("1") {
        PROBE
    } else {
        ""
    };
    #[cfg(not(debug_assertions))]
    let probe = "";
    let target = GuestTarget::native()?;
    let built = Command::new("python3")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["-I", "-B", "-c", FIXTURE])
        .arg(home)
        .args([env!("CARGO_PKG_VERSION"), target.triple(), REVISION])
        .arg(WIRE_VERSION.to_string())
        .arg(probe)
        .output()?;
    ensure!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let pin = BuildPin::for_hub(
        target,
        built.stdout.as_slice().try_into()?,
        REVISION,
        WIRE_VERSION,
    )?;
    pin.stage(home, File::open(home.join("fixture.tar.gz"))?)?;
    Ok(pin)
}

#[cfg(debug_assertions)]
async fn supervised(
    backend: &MicrosandboxBackend,
    vm: &Sandbox,
    id: ComputerId,
    pin: &BuildPin,
    private_home: bool,
) -> Result<()> {
    if env::var(PROBE_ENV).as_deref() != Ok("1") {
        return Ok(());
    }
    let launch = || NodeLaunch::probe(id, pin.clone(), IMAGE_USER, private_home);
    let mut process = backend.start_node(FIRST, launch()?).await?;
    process.write_all(b"hub!").await?;
    let pid = timeout(ROUND_TRIP, process.read_u32()).await??;
    ensure!(pid > 1);
    ensure!(backend.start_node(FIRST, launch()?).await.is_err());
    drop(process);
    script(
        vm,
        "timeout 10 tail --pid=\"$1\" -s 0.1 -f /dev/null",
        &pid.to_string(),
    )
    .await?;
    Ok(())
}

async fn reconcile(
    sandboxes: &Sandboxes,
    devices: &NodeDevices,
    home: &Path,
    pin: &BuildPin,
    expected: Installation,
) -> Result<()> {
    let outcome = devices
        .reconcile(
            sandboxes,
            FIRST,
            None,
            NodeTransport::Vsock,
            IMAGE_USER,
            pin.cached(home)?,
        )
        .await?;
    ensure!(outcome == expected, "{outcome:?}");
    Ok(())
}

async fn restore(
    sandboxes: &Sandboxes,
    image: &str,
    devices: &NodeDevices,
    listener: &NodeListener,
) -> Result<()> {
    let draft = sandboxes
        .builder(DRAFT)
        .image(image)
        .workdir("/")
        .root_disk(ROOT_MIB)
        .memory(DESKTOP_MEMORY_MIB)
        .pull_policy(PullPolicy::Never)
        .disable_network()
        .max_duration(LIFETIME)
        .create_detached()
        .await?;
    draft.stop().await?;
    let saved = draft
        .snapshot_with("clean", |options| options.record_integrity())
        .await?;
    sandboxes.remove(DRAFT).await?;
    let fresh = |name: &str| {
        sandboxes
            .builder(name)
            .override_snapshot_member(&saved.checkpoint)
            .snapshot_launch_options(false, false)
            .snapshot_resource_options(false, false, None)
            .workdir("/")
            .root_disk(ROOT_MIB)
            .memory(DESKTOP_MEMORY_MIB)
            .pull_policy(PullPolicy::Never)
            .disable_network()
            .max_duration(LIFETIME)
    };
    let restored = devices
        .attach(fresh(FIRST), NodeTransport::Vsock)
        .create_detached()
        .await?;
    verify(sandboxes, devices, false).await?;
    script(&restored, PREPARE, IMAGE_USER).await?;
    script(&restored, RESTRICT, IMAGE_USER).await?;
    script(&restored, CHECK_DISKS, "later").await?;
    exchange(&restored, listener).await?;
    restored.stop().await?;
    sandboxes.remove(FIRST).await?;
    let other = fresh(SECOND).create_detached().await?;
    let record = sandboxes.get_for_control(SECOND).await?;
    for config in [
        record.config()?,
        record
            .active_config()?
            .ok_or_eyre("missing active configuration")?,
    ] {
        ensure!(config.spec.vsock.routes.is_empty() && config.spec.mounts.is_empty());
    }
    script(
        &other,
        "test ! -e /opt/caudra-node/test && test ! -e /home/ubuntu/.caudra-managed/marker",
        "",
    )
    .await?;
    other.stop().await?;
    sandboxes.remove(SECOND).await?;
    saved.snapshot.remove().await?;
    Ok(())
}

async fn verify(sandboxes: &Sandboxes, devices: &NodeDevices, nic: bool) -> Result<()> {
    let record = sandboxes.get_for_control(FIRST).await?;
    let active = record
        .active_config()?
        .ok_or_eyre("missing active configuration")?;
    for config in [record.config()?, active] {
        devices.verify(&config, None)?;
        let network = config.spec.network;
        ensure!(network.enabled == nic && network.ports.is_empty());
        if nic {
            ensure!(
                serde_json::to_value(network.policy)?
                    == serde_json::to_value(NetworkPolicy::none())?
            );
        }
    }
    Ok(())
}

async fn exchange(vm: &Sandbox, listener: &NodeListener) -> Result<()> {
    let host = async {
        let mut stream = listener.accept().await?;
        let mut message = [0; 5];
        stream.read_exact(&mut message).await?;
        ensure!(&message == b"guest");
        stream.write_all(b"hub!").await?;
        Ok(())
    };
    let guest = async {
        let port = NODE_PORT.to_string();
        let output = vm
            .exec_with("/usr/bin/python3", |options| {
                options.user(IMAGE_USER).args(["-I", "-c", EXCHANGE, &port])
            })
            .await?;
        ensure!(output.status().success, "{}", output.stderr()?);
        Ok(())
    };
    timeout(ROUND_TRIP, async { tokio::try_join!(guest, host) }).await??;
    Ok(())
}

#[test]
fn private_node_disks_follow_only_the_selected_restore() -> Result<()> {
    with_sandboxes(DEV_IMAGE_ENV, linked_disks)
}

async fn linked_disks(sandboxes: &Sandboxes, home: &Path, image: &str) -> Result<()> {
    let backend = MicrosandboxBackend::open_in(home.to_owned())?;
    let digest = backend
        .inspect_image(image)
        .await?
        .digest
        .ok_or_eyre("missing base digest")?;
    backend.create_home(DRAFT, HOME_GIB).await?;
    let mut spec = FreshSpec {
        name: DRAFT.into(),
        source: FreshSource::Draft {
            image: pinned_image(image, &digest)?,
        },
        size: Size {
            cpus: CPUS,
            memory_mib: DESKTOP_MEMORY_MIB,
            disk_gib: STOPPED_DISK_GIB,
        },
        home: Some(DRAFT.into()),
        node: None,
        policy: Policy::offline(),
        desktop: None,
        max_duration: Some(LIFETIME),
    };
    backend.launch(&spec).await?;
    backend.stop(DRAFT).await?;
    let capture = backend.capture(DRAFT, CLEAN_SYSTEM).await?;
    backend.remove(DRAFT).await?;
    let id = ComputerId::generate();
    backend.create_home(&id.to_string(), HOME_GIB).await?;
    spec.name = FIRST.into();
    spec.source = FreshSource::Capture(capture.clone());
    spec.home = Some(id.to_string());
    spec.node = Some((id, NodeTransport::Vsock));
    let pin = fixture(home)?;
    for (mode, action, expected) in [
        ("new", WRITE_NODE, Installation::Installed),
        ("existing", CHECK_NODE, Installation::Current),
    ] {
        backend.launch(&spec).await?;
        backend.verify_boot_home(FIRST, id).await?;
        let vm = sandboxes.get(FIRST).await?;
        script(&vm, super::PREPARE, mode).await?;
        script(&vm, RESTRICT, IMAGE_USER).await?;
        let installed = backend
            .install_cached_node(FIRST, id, true, IMAGE_USER, pin.clone())
            .await?;
        ensure!(installed == expected);
        #[cfg(debug_assertions)]
        supervised(&backend, &vm, id, &pin, true).await?;
        script(&vm, CHECK_DISKS, if mode == "new" { FIRST } else { SECOND }).await?;
        script(&vm, action, "").await?;
        backend.stop(FIRST).await?;
        ensure!(backend.capture(FIRST, UNSAFE_SYSTEM).await.is_err());
        backend.remove(FIRST).await?;
    }
    backend.copy_home(&id.to_string(), SECOND).await?;
    spec.node = None;
    for (name, disk) in [(SECOND, SECOND.to_owned()), (FIRST, id.to_string())] {
        spec.name = name.into();
        spec.home = Some(disk.clone());
        backend.launch(&spec).await?;
        backend.verify_home(name, &disk).await?;
        script(&sandboxes.get(name).await?, NO_NODE, "").await?;
        backend.stop(name).await?;
        backend.remove(name).await?;
    }
    spec.node = Some((id, NodeTransport::Pipe));
    backend.launch(&spec).await?;
    backend.stop(FIRST).await?;
    let own_home = id.to_string();
    ensure!(backend.verify_home(FIRST, &own_home).await.is_err());
    backend.prepare_node_disks(FIRST, id, true, false).await?;
    backend.verify_home(FIRST, &own_home).await?;
    copy_without_node(&backend, sandboxes, Some(SECOND)).await?;
    backend.remove(FIRST).await?;
    backend.remove_node_disks(id).await?;
    ensure!(NodeDevices::existing(home, id).is_err());
    backend.remove_capture(&capture).await?;
    Ok(())
}

async fn copy_without_node(
    backend: &MicrosandboxBackend,
    sandboxes: &Sandboxes,
    home: Option<&str>,
) -> Result<()> {
    let kept = backend.capture(FIRST, KEPT_SYSTEM).await?;
    backend
        .launch(&FreshSpec {
            name: SECOND.into(),
            source: FreshSource::Capture(kept.clone()),
            size: Size {
                cpus: CPUS,
                memory_mib: DESKTOP_MEMORY_MIB,
                disk_gib: STOPPED_DISK_GIB,
            },
            home: home.map(Into::into),
            node: None,
            policy: Policy::offline(),
            desktop: None,
            max_duration: Some(LIFETIME),
        })
        .await?;
    script(&sandboxes.get(SECOND).await?, NO_NODE, "").await?;
    backend.stop(SECOND).await?;
    backend.remove(SECOND).await?;
    backend.remove_capture(&kept).await?;
    Ok(())
}

#[test_case(DEV_IMAGE_ENV; "existing_offline_computer")]
fn private_node_disks_retrofit_without_replacing_the_root(image: &str) -> Result<()> {
    with_sandboxes(image, async |sandboxes, home, image| {
        let vm = sandboxes
            .builder(FIRST)
            .image(image)
            .workdir("/")
            .root_disk(ROOT_MIB)
            .memory(DESKTOP_MEMORY_MIB)
            .pull_policy(PullPolicy::Never)
            .disable_network()
            .max_duration(LIFETIME)
            .create_detached()
            .await?;
        script(&vm, "echo retained >/etc/before-enrollment; sync", "").await?;
        vm.stop().await?;
        let id = ComputerId::generate();
        NodeDevices::configure_stopped(sandboxes, home, FIRST, id, false, true).await?;
        let devices = NodeDevices::existing(home, id)?;
        NodeDevices::configure_stopped(sandboxes, home, FIRST, id, false, true).await?;
        ensure!(
            NodeDevices::configure_stopped(
                sandboxes,
                home,
                FIRST,
                ComputerId::generate(),
                false,
                false
            )
            .await
            .is_err()
        );
        let vm = sandboxes.start_detached(FIRST).await?;
        let record = sandboxes.get_for_control(FIRST).await?;
        for config in [
            record.config()?,
            record
                .active_config()?
                .ok_or_eyre("missing active configuration")?,
        ] {
            devices.verify_disks_only(&config, None)?;
            ensure!(!config.spec.network.enabled);
        }
        script(&vm, "test $(cat /etc/before-enrollment) = retained", "").await?;
        script(&vm, RESTRICT, IMAGE_USER).await?;
        let backend = MicrosandboxBackend::open_in(home.to_owned())?;
        let pin = fixture(home)?;
        let installed = backend
            .install_cached_node(FIRST, id, false, IMAGE_USER, pin.clone())
            .await?;
        ensure!(installed == Installation::Installed);
        #[cfg(debug_assertions)]
        supervised(&backend, &vm, id, &pin, false).await?;
        script(&vm, CHECK_DISKS, FIRST).await?;
        timeout(ROUND_TRIP, pipe(&vm)).await??;
        ensure!(
            NodeDevices::configure_stopped(sandboxes, home, FIRST, id, false, false)
                .await
                .is_err()
        );
        vm.stop().await?;
        NodeDevices::configure_stopped(sandboxes, home, FIRST, id, false, false).await?;
        copy_without_node(&backend, sandboxes, None).await?;
        let vm = sandboxes.start_detached(FIRST).await?;
        let record = sandboxes.get_for_control(FIRST).await?;
        let active = record
            .active_config()?
            .ok_or_eyre("missing active configuration")?;
        ensure!(active.spec.mounts.is_empty() && active.spec.vsock.routes.is_empty());
        script(
            &vm,
            "test $(cat /etc/before-enrollment) = retained; ! mountpoint -q /var/lib/caudra-node",
            "",
        )
        .await?;
        vm.stop().await?;
        NodeDevices::configure_stopped(sandboxes, home, FIRST, id, false, true).await?;
        devices.verify_disks_only(&sandboxes.get_for_control(FIRST).await?.config()?, None)?;
        sandboxes.remove(FIRST).await?;
        NodeDevices::remove(home, id)?;
        Ok(())
    })
}

async fn pipe(vm: &Sandbox) -> Result<()> {
    let handle = vm
        .exec_stream_with("/bin/cat", |options| {
            options.user(IMAGE_USER).cwd("/").tty(false).stdin_pipe()
        })
        .await?;
    let (client, server) = duplex(PIPE_CHUNK);
    let (mut reader, mut writer) = split(client);
    let bytes = (0..=u8::MAX).cycle().take(PIPE_BYTES).collect::<Vec<_>>();
    let send = async {
        writer.write_all(&bytes).await?;
        writer.shutdown().await
    };
    let receive = async {
        let mut output = vec![0; PIPE_BYTES];
        reader.read_exact(&mut output).await?;
        Ok(output)
    };
    let (_, _, output) = tokio::try_join!(relay_pipe(handle, server), send, receive)?;
    ensure!(bytes == output);
    Ok(())
}
