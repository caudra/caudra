use caudra_computer::registry::{
    AdminAccess, Computers, CreateRequest, LinkedRequest, USER_CREATOR,
};
use caudra_storage::StateDir;
use color_eyre::eyre::{Result, ensure};
use test_case::test_case;

use super::{
    DESKTOP_IMAGE_ENV, DEV_IMAGE_ENV, DRAFT, FIRST, HOME_GIB, ROOT, SECOND, make_draft, publish,
    ready_desktop, registry_test, run_as, run_script,
};

const WRITTEN: &str = "/home/ubuntu/written";
const ALLOWED: &str = r#"
set -eu
test "$(id -un)" = ubuntu
sudo -n true
sudo -n passwd -S root | grep -q '^root L '
sudo -n passwd -S ubuntu | grep -q '^ubuntu L '
test "$(stat -c %U /home/ubuntu/written)" = ubuntu
"#;
const RESTRICTED: &str = r#"
set -eu
test "$(id -un)" = ubuntu
if sudo -n true 2>/dev/null; then echo "sudo works"; exit 1; fi
if su -c true root </dev/null 2>/dev/null; then echo "su works"; exit 1; fi
test -z "$(findmnt -rno TARGET,OPTIONS | grep -v nosuid)"
"#;
const SANDBOXED_CHROME: &str = r#"
set -eu
dir=$(mktemp -d)
chromium --headless=new --user-data-dir="$dir/profile" about:blank >"$dir/log" 2>&1 &
browser=$!
renderer=
for _ in $(seq 60); do
  for pid in $(pgrep -u ubuntu -x 'chrome|chromium'); do
    if tr '\0' ' ' </proc/$pid/cmdline | grep -q -- '--type=renderer'; then renderer=$pid; break; fi
  done
  if [ -n "$renderer" ]; then break; fi
  sleep 1
done
if [ -z "$renderer" ]; then cat "$dir/log"; exit 1; fi
for ns in user pid; do
  theirs=$(readlink /proc/$renderer/ns/$ns)
  ours=$(readlink /proc/self/ns/$ns)
  test -n "$theirs" && test "$theirs" != "$ours"
done
grep -q '^Seccomp:[[:space:]]*2$' /proc/$renderer/status
kill $browser
"#;
const IMAGE_UID: &str = "1000\n";
const SUDO: &str = "sudo -n true";
const PRINT_UID: &str = "id -u";

#[test_case(DESKTOP_IMAGE_ENV, "desktop-ubuntu"; "desktop_ubuntu")]
#[test_case(DEV_IMAGE_ENV, "dev-ubuntu"; "dev_ubuntu")]
fn administrator_access_is_restricted_from_a_version_and_while_stopped(
    image_env: &str,
    image: &str,
) -> Result<()> {
    registry_test(image_env, image, exercise)
}

async fn exercise(computers: &Computers, image: &str, tag: &str, _: &StateDir) -> Result<()> {
    let (template, size) = make_draft(computers, image, tag).await?;
    computers
        .set_admin(DRAFT, &template, AdminAccess::Restricted)
        .await?;
    ensure!(run_script(computers, DRAFT, SUDO).await?.code == 0);
    publish(computers, template, 1).await?;

    let linked = computers
        .new_linked(LinkedRequest {
            name: FIRST.to_owned(),
            template,
            version: 1,
            follow: true,
            firewall: None,
            size: size.clone(),
            home_gib: HOME_GIB,
            space: None,
        })
        .await?;
    ensure!(linked.settings.admin == AdminAccess::Restricted);
    restricted(computers, FIRST).await?;
    computers.stop(FIRST, Some(&linked.record.id)).await?;

    let independent = computers
        .create(CreateRequest {
            name: SECOND.to_owned(),
            image: image.to_owned(),
            cpus: Some(size.cpus),
            memory_mib: Some(size.memory_mib),
            disk_gib: Some(size.disk_gib),
            created_by: USER_CREATOR.to_owned(),
            ..CreateRequest::default()
        })
        .await?;
    let id = Some(&independent.record.id);
    computers.write_file(SECOND, WRITTEN, b"", id).await?;
    let allowed = run_script(computers, SECOND, ALLOWED).await?;
    ensure!(allowed.code == 0, "{allowed:?}");
    computers.stop(SECOND, id).await?;
    computers
        .set_admin(SECOND, &independent.record.id, AdminAccess::Restricted)
        .await?;
    computers.start(SECOND, id).await?;
    restricted(computers, SECOND).await
}

/// Checks that nothing in computer `name` becomes root, and that its desktop and Chrome's own
/// sandbox still work.
async fn restricted(computers: &Computers, name: &str) -> Result<()> {
    let checked = run_script(computers, name, RESTRICTED).await?;
    ensure!(checked.code == 0, "{checked:?}");
    let as_root = run_as(computers, name, PRINT_UID, ROOT).await?;
    ensure!(as_root.stdout == IMAGE_UID.as_bytes(), "{as_root:?}");
    if computers.get(name).await?.record.desktop_port.is_some() {
        ready_desktop(computers, name).await?;
        let chrome = run_script(computers, name, SANDBOXED_CHROME).await?;
        ensure!(chrome.code == 0, "{chrome:?}");
    }
    Ok(())
}
