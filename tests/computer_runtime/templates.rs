#[path = "templates/admin.rs"]
mod admin;
#[path = "templates/firewall.rs"]
mod firewall;
#[path = "templates/initial_home.rs"]
mod initial_home;

use std::env;
use std::fs::File;
use std::future::pending;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use caudra_computer::backend::{Command as GuestCommand, Size};
use caudra_computer::firewall::Policy;
use caudra_computer::registry::{
    AdminAccess, CloneRequest, Computer, Computers, CreateRequest, DisposableRequest,
    DisposableSource, DraftRequest, LinkedRequest, RegistryError, TemplateAction, USER_CREATOR,
};
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::computers::{Claim, ComputerKind, ComputerStore, Intent, SystemState};
use caudra_storage::id::ComputerId;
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
    KVM_DEVICE, ROOT, SHORT_TEMP_ROOT, STOPPED_DISK_GIB, loaded_image, open, ready_desktop, run_as,
    run_script, timed,
};

const DEV_IMAGE_ENV: &str = "CAUDRA_COMPUTER_DEV_IMAGE";
const KALI_DESKTOP_IMAGE_ENV: &str = "CAUDRA_COMPUTER_KALI_DESKTOP_IMAGE";
const KALI_DEV_IMAGE_ENV: &str = "CAUDRA_COMPUTER_KALI_DEV_IMAGE";
const DRAFT: &str = "draft";
const IMAGE_USER: &str = "ubuntu";
const RECOVERED: &str = "system-recovered";
const FIRST: &str = "first";
const SECOND: &str = "second";
const COPY: &str = "copy";
const COPY_FILES: &str = "echo system >/etc/source; echo home >/home/ubuntu/source; sync";
const CHECK_COPY: &str = "test $(cat /etc/source) = system && test $(cat /home/ubuntu/source) = home && test ! -e /etc/caudra-vnc-password && cat /etc/machine-id";
const JOB_EXIT: i32 = 17;
const UNTIL_CANCELLED: &str = "exec tail -f /dev/null";
const HOME: &str = "/home";
const EXT4: &str = "ext4";
const DISK_BYTES: u64 = 256 << 20;
const ROOT_MIB: u32 = 6144;
const LIFETIME: Duration = Duration::from_secs(180);
const HOME_GIB: u32 = 1;
const PREPARE: &str = include_str!("../../computer-images/prepare-home.sh");
const SETUP: &str = r#"
test -s /etc/machine-id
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
test -s /etc/machine-id
test "$(cat /etc/machine-id)" != draft-id
test "$(cat /etc/template-version)" = one
runuser -u ubuntu -- sh -ec 'test -r ~/.profile; echo "$1" > ~/owner' sh "$2"
echo dirty >/etc/template-version
sync
"#;
const REBOOT: &str = r#"
test "$(cat /home/ubuntu/owner)" = "$2"
test "$(cat /etc/template-version)" = "$1"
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

#[test_case(DESKTOP_IMAGE_ENV, "desktop-ubuntu"; "desktop_ubuntu")]
#[test_case(DEV_IMAGE_ENV, "dev-ubuntu"; "dev_ubuntu")]
fn registry_publishes_the_preview_and_keeps_each_home(image_env: &str, image: &str) -> Result<()> {
    registry_test(image_env, image, registry_flow)
}

#[test_case(DESKTOP_IMAGE_ENV, "desktop-ubuntu"; "desktop_ubuntu")]
#[test_case(DEV_IMAGE_ENV, "dev-ubuntu"; "dev_ubuntu")]
fn registry_keeps_a_disposable_and_clones_an_independent_disk(
    image_env: &str,
    image: &str,
) -> Result<()> {
    registry_test(image_env, image, copy_flow)
}

fn registry_test(
    image_env: &str,
    image: &str,
    run: impl AsyncFnOnce(&Computers, &str, &str, &StateDir) -> Result<()>,
) -> Result<()> {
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
    let home = root.path();
    set_sdk_msb_path(BINARY);
    Runtime::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let tag = format!("ghcr.io/caudra/computer-{image}:latest");
            loaded_image(home, Path::new(&archive), Some(&tag)).await?;
            let state = StateDir::from_path(home.join("state"));
            let computers = open(home, &state).await?.computers;
            let result = run(&computers, image, &tag, &state).await;
            for vm in computers.backend().list().await? {
                if vm.state.is_up() {
                    computers.backend().stop(&vm.name).await?;
                }
                computers.backend().remove(&vm.name).await?;
            }
            result
        })
}

async fn copy_disk(computers: &Computers, source: &Computer) -> Result<Computer> {
    let name = &source.record.name;
    if source.record.desktop_port.is_some() {
        ready_desktop(computers, name).await?;
    }
    let written = run_as(computers, name, COPY_FILES, ROOT).await?;
    ensure!(written.code == 0, "{written:?}");
    let identity = run_script(computers, name, "cat /etc/machine-id")
        .await?
        .stdout;
    let copy = computers
        .clone_computer(CloneRequest {
            source: source.record.id,
            boot: source.lifecycle.boot,
            revision: source.lifecycle.revision,
            name: COPY.to_owned(),
            stop: true,
        })
        .await?;
    ensure!(copy.record.id != source.record.id);
    ensure!(copy.lifecycle.kind == ComputerKind::Independent);
    ensure!(copy.lifecycle.launch.deadline_ms.is_none());
    if source.record.desktop_port.is_some() {
        ensure!(copy.record.desktop_port != source.record.desktop_port);
        ready_desktop(computers, COPY).await?;
    }
    let check = run_as(computers, COPY, CHECK_COPY, ROOT).await?;
    ensure!(
        check.code == 0 && !check.stdout.is_empty() && check.stdout != identity,
        "{check:?}"
    );
    Ok(copy)
}

async fn restart_copy(computers: &Computers, copy: Computer) -> Result<()> {
    let id = Some(&copy.record.id);
    computers.stop(COPY, id).await?;
    computers.start(COPY, id).await?;
    if copy.record.desktop_port.is_some() {
        ready_desktop(computers, COPY).await?;
    }
    let check = run_as(computers, COPY, CHECK_COPY, ROOT).await?;
    ensure!(check.code == 0, "{check:?}");
    computers.remove(COPY, true, id).await?;
    Ok(())
}

async fn copy_flow(computers: &Computers, image: &str, tag: &str, state: &StateDir) -> Result<()> {
    let source = computers
        .create(CreateRequest {
            name: FIRST.to_owned(),
            image: image.to_owned(),
            cpus: Some(CPUS),
            disk_gib: Some(STOPPED_DISK_GIB),
            memory_mib: Some(DESKTOP_MEMORY_MIB),
            created_by: USER_CREATOR.to_owned(),
            ..CreateRequest::default()
        })
        .await?;
    let internet = firewall::listed(computers, FIRST).await?;
    ensure!(
        internet["status"] == "live"
            && internet["policy"] == serde_json::to_value(Policy::internet())?
    );
    firewall::change(computers, FIRST, Policy::offline()).await?;
    let copy = copy_disk(computers, &source).await?;
    computers.start(FIRST, Some(&source.record.id)).await?;
    if source.record.desktop_port.is_some() {
        ready_desktop(computers, FIRST).await?;
        ensure!(
            run_as(computers, FIRST, "test ! -e /etc/caudra-vnc-password", ROOT)
                .await?
                .code
                == 0
        );
    }
    computers
        .remove(FIRST, true, Some(&source.record.id))
        .await?;
    restart_copy(computers, copy).await?;
    let digest = computers
        .backend()
        .inspect_image(tag)
        .await?
        .digest
        .ok_or_eyre("missing base digest")?;
    let request = DisposableRequest {
        source: DisposableSource::Image {
            image: image.to_owned(),
            digest,
            admin: AdminAccess::Allowed,
        },
        size: source.settings.size(),
        home_gib: HOME_GIB,
        minutes: 5,
        firewall: Policy::restricted(Vec::new()),
    };
    let manual = computers
        .new_disposable(request.clone(), USER_CREATOR)
        .await?;
    let active = firewall::listed(computers, &manual.record.name).await?;
    ensure!(
        active["status"] == "live" && active["policy"] == serde_json::to_value(&request.firewall)?
    );
    let copy = copy_disk(computers, &manual).await?;
    ensure!(
        ComputerStore::open(state)?
            .get(&manual.record.name)?
            .is_none()
    );
    restart_copy(computers, copy).await?;
    let command = GuestCommand::Shell(format!("test ! -e /home/ubuntu/source && exit {JOB_EXIT}"));
    let task = computers
        .run_once(request.clone(), USER_CREATOR, command)
        .await?;
    ensure!(task.wait(computers, |_| Ok(()), pending()).await? == JOB_EXIT);
    let command = GuestCommand::Shell(UNTIL_CANCELLED.to_owned());
    let task = computers
        .run_once(request.clone(), USER_CREATOR, command.clone())
        .await?;
    ensure!(matches!(
        task.wait(computers, |_| Ok(()), async {}).await,
        Err(RegistryError::Cancelled(_))
    ));
    let task = computers.run_once(request, USER_CREATOR, command).await?;
    let lost = task.computer().clone();
    ensure!(!computers.reconcile_private(&lost, now_millis()).await?);
    drop(task);
    ensure!(computers.reconcile_private(&lost, now_millis()).await?);
    ensure!(computers.list().await?.is_empty());
    ensure!(computers.backend().list().await?.is_empty());
    Ok(())
}

async fn publish(computers: &Computers, id: ComputerId, version: u32) -> Result<()> {
    let change = format!("echo {version} >/etc/template-version; echo private >/home/draft; sync");
    ensure!(run_as(computers, DRAFT, &change, ROOT).await?.code == 0);
    computers.stop(DRAFT, Some(&id)).await?;
    let draft = computers.template(id).await?;
    let candidate = computers.seal_template(id, draft.revision).await?;
    let sealed = computers.template(id).await?;
    let preview = computers
        .preview_template(id, sealed.revision, candidate)
        .await?;
    let name = &preview.record.name;
    ensure!(preview.lifecycle.system == Some(candidate));
    ensure!(preview.lifecycle.launch.deadline_ms.is_some());
    let check = format!("test ! -e /home/draft && test $(cat /etc/template-version) = {version}");
    ensure!(run_script(computers, name, &check).await?.code == 0);
    computers
        .remove(name, true, Some(&preview.record.id))
        .await?;
    let tested = computers.template(id).await?;
    let published = computers
        .publish_template(id, tested.revision, candidate, change)
        .await?;
    ensure!(published == version);
    Ok(())
}

async fn make_draft(computers: &Computers, image: &str, tag: &str) -> Result<(ComputerId, Size)> {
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
    if draft.record.desktop_port.is_some() {
        ready_desktop(computers, DRAFT).await?;
    }
    Ok((template, size))
}

async fn registry_flow(
    computers: &Computers,
    image: &str,
    tag: &str,
    state: &StateDir,
) -> Result<()> {
    let (template, size) = make_draft(computers, image, tag).await?;
    publish(computers, template, 1).await?;
    for (name, follow) in [(FIRST, true), (SECOND, false)] {
        let linked = computers
            .new_linked(LinkedRequest {
                name: name.to_owned(),
                template,
                version: 1,
                follow,
                firewall: None,
                size: size.clone(),
                home_gib: HOME_GIB,
            })
            .await?;
        let write = format!("test ! -f ~/owner && echo {name} > ~/owner && sync");
        ensure!(run_script(computers, name, &write).await?.code == 0);
        if follow {
            let copy = copy_disk(computers, &linked).await?;
            restart_copy(computers, copy).await?;
        } else {
            computers.stop(name, Some(&linked.record.id)).await?;
        }
    }
    computers.start(DRAFT, Some(&template)).await?;
    publish(computers, template, 2).await?;
    let latest = computers.template(template).await?;
    for (name, version) in [(SECOND, 1), (FIRST, 2), (FIRST, 1)] {
        computers.start(name, None).await?;
        let check = format!(
            "test $(cat ~/owner) = {name} && test $(cat /etc/template-version) = {version}"
        );
        ensure!(run_script(computers, name, &check).await?.code == 0);
        computers.stop(name, None).await?;
        if version == 2 {
            computers
                .revert_template(template, latest.revision, 1)
                .await?;
        }
    }
    let target = template.to_string();
    let backend = computers.backend();
    ensure!(backend.recover_capture(&target, RECOVERED).await?.is_none());
    let claim = Claim {
        owner: USER_CREATOR.to_owned(),
        plan: Some(RECOVERED.to_owned()),
        now_ms: now_millis(),
    };
    let revision = computers.lifecycle(template).await?.revision;
    ComputerStore::open(state)?.begin(template, revision, Intent::Capture, &claim)?;
    let saved = backend.capture(&target, RECOVERED).await?;
    let pending = computers.get(DRAFT).await?;
    ensure!(computers.reconcile_private(&pending, now_millis()).await?);
    let systems = computers.systems(template).await?;
    let candidate = systems.last().ok_or_eyre("missing recovered candidate")?;
    ensure!(candidate.state == SystemState::Candidate);
    ensure!(computers.template(template).await?.current == Some(1));
    computers
        .template_action(TemplateAction::Retire {
            template,
            revision: computers.template(template).await?.revision,
            system: candidate.id,
        })
        .await?;
    backend.remove_capture(&saved).await?;
    Ok(())
}

async fn script(vm: &Sandbox, script: &str, argument: &str) -> Result<()> {
    let output = vm
        .exec_with("/bin/sh", |options| {
            options
                .user(ROOT)
                .cwd("/")
                .args(["-ec", script, "sh", argument, vm.name(), IMAGE_USER])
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
    script(&draft, PREPARE, "new").await?;
    script(&draft, SETUP, "").await?;
    draft.stop().await?;
    let v1 = draft
        .snapshot_with("v1", |options| options.record_integrity())
        .await?;
    let draft = sandboxes.start_detached(DRAFT).await?;
    script(&draft, PREPARE, "existing").await?;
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
        script(&vm, "test ! -s /etc/machine-id", "").await?;
        script(&vm, PREPARE, "new").await?;
        script(&vm, FIRST_BOOT, "").await?;
        vm.stop().await?;
        sandboxes.remove(vm.name()).await?;
    }
    let updated = restore(sandboxes, home, FIRST, &v2.checkpoint).await?;
    let pinned = restore(sandboxes, home, SECOND, &v1.checkpoint).await?;
    script(&updated, PREPARE, "existing").await?;
    script(&pinned, PREPARE, "existing").await?;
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
