use std::env;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use color_eyre::eyre::{OptionExt, Result, ensure};
use futures_util::future::try_join;
use microsandbox::config::set_sdk_msb_path;
use microsandbox::sandbox::{NetworkPolicy, PullPolicy};
use microsandbox::{Checkpoint, Context, LocalContext, Sandbox, Sandboxes, SnapshotStateKind};
use tempfile::Builder;
use test_case::test_case;
use tokio::runtime::Builder as Runtime;

use super::{
    BINARY, CPUS, DESKTOP_IMAGE_ENV, DESKTOP_MEMORY_MIB, GATE_ENV, GATE_ON, HOME_PREFIX,
    KVM_DEVICE, ROOT, SHORT_TEMP_ROOT, loaded_image, timed,
};

const DEV_IMAGE_ENV: &str = "CAUDRA_COMPUTER_DEV_IMAGE";
const DRAFT: &str = "draft";
const FIRST: &str = "first";
const SECOND: &str = "second";
const HOME: &str = "/home";
const EXT4: &str = "ext4";
const DISK_BYTES: u64 = 256 << 20;
const ROOT_MIB: u32 = 6144;
const LIFETIME: Duration = Duration::from_secs(180);
const SETUP: &str = r#"
test "$(id -u ubuntu)" = 1000
mountpoint -q /home
for dir in /run /tmp /var/log /root; do
    mount -t tmpfs -o size=64m,mode=755,nodev,nosuid tmpfs "$dir"
done
chmod 1777 /tmp
chmod 700 /root
ln -sf /run/machine-id /etc/machine-id
echo draft-id >/etc/machine-id
echo control >/run/desktop-secret
echo draft >/home/private
echo one >/etc/template-version
sync
"#;
const FIRST_BOOT: &str = r#"
mountpoint -q /home
test ! -e /home/private
test ! -e /home/ubuntu/owner
test ! -e /run/desktop-secret
test ! -s /etc/machine-id
test "$(cat /etc/template-version)" = one
install -d -m700 -o ubuntu -g ubuntu /home/ubuntu
cp -a /etc/skel/. /home/ubuntu/
chown -R ubuntu:ubuntu /home/ubuntu
runuser -u ubuntu -- sh -ec 'test -r ~/.profile; echo "$1" > ~/owner' sh "$1"
echo dirty >/etc/template-version
sync
"#;
const REBOOT: &str = r#"
test "$(cat /home/ubuntu/owner)" = "$1"
test "$(cat /etc/template-version)" = "$2"
test ! -e /home/private
"#;

#[test_case(DESKTOP_IMAGE_ENV; "desktop_ubuntu")]
#[test_case(DEV_IMAGE_ENV; "dev_ubuntu")]
fn stopped_templates_keep_private_homes_separate(image_env: &str) -> Result<()> {
    let (Ok(GATE_ON), true, Some(archive)) = (
        env::var(GATE_ENV).as_deref(),
        Path::new(KVM_DEVICE).exists(),
        env::var_os(image_env),
    ) else {
        eprintln!("skipped: needs {KVM_DEVICE}, {GATE_ENV}={GATE_ON} and {image_env}");
        return Ok(());
    };
    let root = Builder::new()
        .prefix(HOME_PREFIX)
        .tempdir_in(SHORT_TEMP_ROOT)?;
    set_sdk_msb_path(BINARY);
    Runtime::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let home = root.path();
            let image = loaded_image(home, Path::new(&archive), None).await?;
            let context = LocalContext::builder()
                .home(home)
                .config_path(home.join("config.json"))
                .build()?;
            let sandboxes = context.sandboxes();
            let result = exercise(&sandboxes, home, &image).await;
            for name in [FIRST, SECOND, DRAFT] {
                if let Ok(vm) = sandboxes.get(name).await {
                    let _ = vm.stop().await;
                    sandboxes.remove(name).await?;
                }
            }
            result
        })
}

fn disk(home: &Path, name: &str) -> PathBuf {
    home.join(format!("{name}.raw"))
}

async fn script(vm: &Sandbox, script: &str, version: &str) -> Result<()> {
    let output = vm
        .exec_with("/bin/sh", |options| {
            options
                .user(ROOT)
                .cwd("/")
                .args(["-ec", script, "sh", vm.name(), version])
        })
        .await?;
    ensure!(
        output.status().success,
        "{}: {script}: {}",
        vm.name(),
        output.stderr()?
    );
    Ok(())
}

async fn restore(
    sandboxes: &Sandboxes,
    home: &Path,
    name: &str,
    version: &Checkpoint,
) -> Result<Sandbox> {
    ensure!(matches!(version.state_kind(), SnapshotStateKind::File));
    let restore = sandboxes
        .builder(name)
        .override_snapshot_member(version)
        .snapshot_launch_options(false, false)
        .snapshot_resource_options(false, false, None)
        .root_disk(ROOT_MIB)
        .cpus(u8::try_from(CPUS)?)
        .memory(DESKTOP_MEMORY_MIB)
        .workdir("/")
        .snapshot_volume(HOME, |mount| mount.disk(disk(home, name)).fstype(EXT4))
        .pull_policy(PullPolicy::Never)
        .network(|net| {
            net.policy(NetworkPolicy::none())
                .tls(|tls| tls.enabled(false))
        })
        .max_duration(LIFETIME);
    let vm = timed(name, restore.create_detached()).await?;
    let record = sandboxes.get_for_control(name).await?;
    let active = record
        .active_config()?
        .ok_or_eyre("missing active configuration")?;
    for config in [record.config()?, active] {
        let network = config.spec.network;
        ensure!(network.enabled && network.ports.is_empty());
        ensure!(
            serde_json::to_value(network.policy)? == serde_json::to_value(NetworkPolicy::none())?
        );
        ensure!(network.tls.is_none_or(|tls| !tls.enabled));
    }
    Ok(vm)
}

async fn exercise(sandboxes: &Sandboxes, home: &Path, image: &str) -> Result<()> {
    for name in [DRAFT, FIRST, SECOND] {
        let path = disk(home, name);
        File::create_new(&path)?.set_len(DISK_BYTES)?;
        ensure!(
            Command::new("mkfs.ext4")
                .args(["-q", "-F"])
                .arg(path)
                .status()?
                .success()
        );
    }
    let draft = sandboxes
        .builder(DRAFT)
        .image(image)
        .workdir("/")
        .root_disk(ROOT_MIB)
        .cpus(u8::try_from(CPUS)?)
        .memory(DESKTOP_MEMORY_MIB)
        .volume(HOME, |mount| mount.disk(disk(home, DRAFT)).fstype(EXT4))
        .pull_policy(PullPolicy::Never)
        .disable_network()
        .max_duration(LIFETIME)
        .create_detached()
        .await?;
    script(&draft, SETUP, "").await?;
    draft.stop().await?;
    let v1 = draft
        .snapshot_with("v1", |options| options.record_integrity())
        .await?;
    let draft = sandboxes.start_detached(DRAFT).await?;
    script(
        &draft,
        "test -f /home/private; echo two >/etc/template-version; sync",
        "",
    )
    .await?;
    draft.stop().await?;
    let v2 = draft
        .snapshot_with("v2", |options| options.record_integrity())
        .await?;
    sandboxes.remove(DRAFT).await?;
    let (first, second) = try_join(
        restore(sandboxes, home, FIRST, &v1.checkpoint),
        restore(sandboxes, home, SECOND, &v1.checkpoint),
    )
    .await?;
    for vm in [first, second] {
        script(&vm, FIRST_BOOT, "").await?;
        vm.stop().await?;
        sandboxes.remove(vm.name()).await?;
    }
    let updated = restore(sandboxes, home, FIRST, &v2.checkpoint).await?;
    let pinned = restore(sandboxes, home, SECOND, &v1.checkpoint).await?;
    script(&updated, REBOOT, "two").await?;
    script(&pinned, REBOOT, "one").await?;
    pinned.stop().await?;
    let shrink = pinned
        .modify()
        .root_disk_size(ROOT_MIB - 1)
        .next_start()
        .dry_run()
        .await?;
    ensure!(
        shrink
            .conflicts
            .iter()
            .any(|conflict| conflict.field == "root_disk_size")
    );
    ensure!(v1.snapshot.remove().await.is_err());
    updated.stop().await?;
    v2.snapshot.remove().await?;
    v1.snapshot.remove().await?;
    let independent = sandboxes.start_detached(SECOND).await?;
    script(&independent, REBOOT, "one").await
}
