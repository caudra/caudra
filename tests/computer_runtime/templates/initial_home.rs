use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_computer::registry::{Computers, LinkedRequest, RegistryError};
use caudra_storage::StateDir;
use caudra_storage::computers::{SystemId, SystemState};
use caudra_storage::id::ComputerId;
use color_eyre::eyre::{OptionExt, Result, WrapErr, ensure};
use serde_json::{Value, json};
use test_case::test_case;

use super::{
    DESKTOP_IMAGE_ENV, DEV_IMAGE_ENV, DRAFT, FIRST, HOME_GIB, KALI_DESKTOP_IMAGE_ENV,
    KALI_DEV_IMAGE_ENV, ROOT, make_draft, publish, registry_test, run_as, run_script,
};

const FILE: &str = "starter";
const FILE_BYTES: usize = 64 * 1024;
const MARKER: &str = "initial-home-round-trip";
const IMPORT: &str = "kit/hello";
const SETUP: &str = "mkdir ~/kit && echo first >~/kit/hello && echo private >~/kit/.env && echo omitted >~/kit/other";
const CHANGED: &str = "echo second >~/kit/hello";
const CHECK: &str = "test -O ~/starter && test -x ~/starter && test $(stat -c %s ~/starter) = 65536 && test $(cat ~/kit/hello) = second && test ! -e ~/kit/other && test ! -e ~/kit/.env";
const UPDATE: &str = "echo newer >/etc/skel/kit/hello; sync";
const OWN: &str = "echo mine >~/kit/hello; sync";
const RETAINED: &str = "test $(cat ~/kit/hello) = mine && test $(cat /etc/skel/kit/hello) = newer";
const CLEAN: &str = "test -z \"$(find /dev/shm -name 'caudra-home-*' -print -quit)\"";

#[test_case(DESKTOP_IMAGE_ENV, "desktop-ubuntu"; "desktop_ubuntu")]
#[test_case(DEV_IMAGE_ENV, "dev-ubuntu"; "dev_ubuntu")]
#[test_case(KALI_DESKTOP_IMAGE_ENV, "desktop-kali"; "desktop_kali")]
#[test_case(KALI_DEV_IMAGE_ENV, "dev-kali"; "dev_kali")]
fn initial_home_only_seeds_a_new_private_disk(image_env: &str, image: &str) -> Result<()> {
    registry_test(image_env, image, exercise)
}

async fn request(
    computers: &Computers,
    id: ComputerId,
    system: Option<SystemId>,
    mut action: Value,
) -> Result<Value> {
    action["template"] = json!(id);
    action["revision"] = json!(computers.template(id).await?.revision);
    if let Some(system) = system {
        action["system"] = json!(system);
    } else {
        action["boot"] = json!(computers.lifecycle(id).await?.boot);
    }
    let stage = format!(
        "initial home {:?}: {} {}",
        system, action["action"], action["area"]
    );
    computers
        .initial_home(serde_json::from_value(action)?)
        .await
        .wrap_err(stage)
}

fn find<'a>(rows: &'a Value, path: &str) -> Result<&'a Value> {
    rows.as_array()
        .and_then(|entries| entries.iter().find(|row| row["path"] == path))
        .ok_or_eyre("missing initial home entry")
}

async fn edit(computers: &Computers, id: ComputerId) -> Result<()> {
    let mut bytes = MARKER.as_bytes().to_vec();
    bytes.resize(FILE_BYTES, 0);
    let content = STANDARD.encode(bytes);
    let write =
        json!({"action":"write","path":FILE,"content":content,"expected":null,"executable":true});
    let saved = request(computers, id, None, write).await?;
    ensure!(find(&saved["entries"], ".bashrc")?["kind"] == "file");
    let entry = find(&saved["entries"], FILE)?;
    let read = json!({"action":"read","area":"initial","path":FILE,"token":entry["token"]});
    ensure!(request(computers, id, None, read).await?["content"] == content);
    let logs = computers
        .backend()
        .logs(&id.to_string(), 1024 * 1024)
        .await?;
    let text = String::from_utf8_lossy(&logs.bytes);
    ensure!(!text.contains(MARKER) && !text.contains(&content[..24]));
    ensure!(run_script(computers, DRAFT, SETUP).await?.code == 0);
    let draft = request(computers, id, None, json!({"action":"list","area":"draft"})).await?;
    ensure!(find(&draft["entries"], IMPORT)?["kind"] == "file");
    let review = json!({"action":"review","paths":["kit"]});
    let plan = request(computers, id, None, review.clone()).await?;
    ensure!(find(&plan["exclusions"], "kit/.env")?["kind"] == "excluded");
    let selected = |plan: &Value| -> Result<Value> {
        let file = find(&plan["changes"], IMPORT)?;
        Ok(json!({"action":"import","changes":[file]}))
    };
    ensure!(run_script(computers, DRAFT, CHANGED).await?.code == 0);
    let stale = request(computers, id, None, selected(&plan)?)
        .await
        .unwrap_err();
    ensure!(matches!(
        stale.downcast_ref::<RegistryError>(),
        Some(RegistryError::Invalid(_))
    ));
    let plan = request(computers, id, None, review).await?;
    request(computers, id, None, selected(&plan)?).await?;
    ensure!(run_as(computers, DRAFT, CLEAN, ROOT).await?.code == 0);
    Ok(())
}

async fn exercise(computers: &Computers, image: &str, tag: &str, _: &StateDir) -> Result<()> {
    let (id, size) = make_draft(computers, image, tag).await?;
    edit(computers, id).await?;
    computers.stop(DRAFT, Some(&id)).await?;
    let revision = computers.template(id).await?.revision;
    let system = computers.seal_template(id, revision).await?;
    let inventory = request(
        computers,
        id,
        Some(system),
        json!({"action":"list","area":"initial"}),
    )
    .await?;
    let hello = find(&inventory["entries"], IMPORT)?;
    ensure!(computers.system(system).await?.state == SystemState::Candidate);
    ensure!(computers.backend().list().await?.len() == 1);
    let sealed = computers.template(id).await?;
    let preview = computers
        .preview_template(id, sealed.revision, system)
        .await?;
    ensure!(
        run_script(computers, &preview.record.name, CHECK)
            .await?
            .code
            == 0
    );
    computers
        .remove(&preview.record.name, true, Some(&preview.record.id))
        .await?;
    let tested = computers.template(id).await?;
    let version = computers
        .publish_template(id, tested.revision, system, String::new())
        .await?;
    let linked = computers
        .new_linked(LinkedRequest {
            name: FIRST.to_owned(),
            template: id,
            version,
            follow: true,
            firewall: None,
            size,
            home_gib: HOME_GIB,
            space: None,
        })
        .await?;
    ensure!(run_script(computers, FIRST, CHECK).await?.code == 0);
    ensure!(run_script(computers, FIRST, OWN).await?.code == 0);
    computers.stop(FIRST, Some(&linked.record.id)).await?;
    computers.start(DRAFT, Some(&id)).await?;
    ensure!(run_as(computers, DRAFT, UPDATE, ROOT).await?.code == 0);
    let read = json!({"action":"read","area":"initial","path":IMPORT,"token":hello["token"]});
    ensure!(
        request(computers, id, Some(system), read).await?["content"] == STANDARD.encode("second\n")
    );
    publish(computers, id, 2).await?;
    computers.start(FIRST, Some(&linked.record.id)).await?;
    ensure!(run_script(computers, FIRST, RETAINED).await?.code == 0);
    Ok(())
}
