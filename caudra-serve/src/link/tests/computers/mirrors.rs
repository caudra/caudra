use caudra_agent::tools::native::computer::wire::{AgentRequest, TemplateMode, TransferMode};
use caudra_computer::fake::CannedExec;
use caudra_computer::registry::{TEMPLATE_PROTOCOL, UPDATE_CHECK, update_command};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;

use super::{
    COMPUTER_PATH, HOME_GIB, ID_FIELD, IMAGES_PATH, Linked, NAME, NAME_PLACEHOLDER, RUNNING,
    SELF_NODE, SESSION, STOP_PATH, TEMPLATE_BASE, TEMPLATE_CPUS, TEMPLATE_DISK_GIB,
    TEMPLATE_MEMORY_MIB, TEMPLATES_PATH, WAIT, computing, hub_call, json_of, listed, of, self_path,
    start_transfer, targets, transfer_result,
};
use crate::computers::NODE_MIRRORS;
use crate::computers::transfers::{MIRRORS, PLAN, UPDATES};

const FOLLOWER: &str = "work";
const PINNED: &str = "pinned";

fn post(l: &Linked, path: &str, body: Value) -> Value {
    let reply = l.rig.send(Method::POST, path, Some(body));
    assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.body);
    json_of(&reply)
}
fn catalog(l: &Linked, target: bool) -> Value {
    let path = if target {
        self_path(TEMPLATES_PATH)
    } else {
        l.path(TEMPLATES_PATH)
    };
    json_of(&l.rig.send(Method::GET, &path, None))["templates"][0].clone()
}
fn template(l: &Linked, mut body: Value) -> Value {
    body["protocol"] = json!(TEMPLATE_PROTOCOL);
    post(l, &l.path(TEMPLATES_PATH), body)
}
fn size() -> Value {
    json!({"cpus":TEMPLATE_CPUS,"memory_mib":TEMPLATE_MEMORY_MIB,"disk_gib":TEMPLATE_DISK_GIB})
}
fn draft(l: &Linked) -> Value {
    let images = json_of(&l.rig.send(Method::GET, &l.path(IMAGES_PATH), None));
    let image = images
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i[ID_FIELD] == TEMPLATE_BASE)
        .unwrap();
    let draft = template(
        l,
        json!({"action":"draft","name":NAME,"image":TEMPLATE_BASE,"digest":image["local_digest"],"home_gib":HOME_GIB,"size":size()}),
    );
    let reply = l.rig.send(Method::POST, &l.path(&of(STOP_PATH)), None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    draft["computer"][ID_FIELD].clone()
}
fn publish(l: &Linked, id: &Value) -> Value {
    let system = template(
        l,
        json!({"action":"seal","template":id,"revision":catalog(l,false)["revision"]}),
    )["system"]
        .clone();
    let preview = template(
        l,
        json!({"action":"preview","template":id,"revision":catalog(l,false)["revision"],"system":system}),
    );
    let path = COMPUTER_PATH.replace(
        NAME_PLACEHOLDER,
        preview["computer"]["name"].as_str().unwrap(),
    );
    let reply = l.rig.send(
        Method::DELETE,
        &format!("{}?stop=true", l.path(&path)),
        None,
    );
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    template(
        l,
        json!({"action":"publish","template":id,"revision":catalog(l,false)["revision"],"system":system,"notes":""}),
    );
    system
}
fn link(l: &Linked, id: &Value, follow: bool) -> Value {
    let name = if follow { FOLLOWER } else { PINNED };
    template(l,json!({"action":"link","name":name,"template":id,"version":1,"follow":follow,"home_gib":HOME_GIB,"size":size()}))["computer"].clone()
}
fn transfer(l: &Linked, id: &Value, kind: &str, mode: &str, template_mode: &str) -> Value {
    let mut body = json!({"items":[{"node":l.id,"id":id,"kind":kind}],"to":SELF_NODE,"mode":mode,"template_mode":template_mode});
    let plan = post(l, PLAN, body.clone());
    assert_eq!(plan["skipped"], json!([]), "{plan}");
    body["plan"] = plan.clone();
    let result = transfer_result(l, &start_transfer(l, body));
    let expected = if mode == "move" { "moved" } else { "copied" };
    assert_eq!(result["status"], expected, "{result}");
    plan
}
fn sync(l: &Linked) -> Value {
    let result = post(l, MIRRORS, json!({"action":"sync"}));
    assert!(result["mirrors"][0]["error"].is_null(), "{result}");
    result["mirrors"][0].clone()
}
#[test]
fn transfer_linked_move_syncs_deltas_and_keeps_a_retired_pin() {
    let (l, _) = computing();
    let id = draft(&l);
    publish(&l, &id);
    let pinned = link(&l, &id, false);
    let plan = transfer(&l, &pinned[ID_FIELD], "linked", "move", "mirror");
    assert_eq!(plan["mirrors"][0]["versions"], json!([1]));
    assert_eq!(targets(&l)[0]["lifecycle"]["pinned"], 1);
    assert_eq!(listed(&l).as_array().unwrap().len(), 1);
    let mirror = catalog(&l, true);
    assert_eq!(mirror["source"]["mirror"]["home_node"], l.id);
    assert_eq!(mirror["has_draft"], false);
    let refused=l.rig.send(Method::POST,&self_path(TEMPLATES_PATH),Some(json!({"protocol":TEMPLATE_PROTOCOL,"action":"seal","template":id,"revision":mirror["revision"]})));
    assert!(
        !refused.status.is_success() && refused.body.contains(&l.id),
        "{}",
        refused.body
    );
    let second = publish(&l, &id);
    let status = sync(&l);
    assert!(status["base"].is_string(), "{status}");
    assert_eq!(catalog(&l, true)["current"], 2);
    assert_eq!(catalog(&l, false)["mirrors"][0]["versions"], json!([1, 2]));
    post(
        &l,
        &self_path(TEMPLATES_PATH),
        json!({"protocol":TEMPLATE_PROTOCOL,"action":"link","name":FOLLOWER,"template":id,"version":2,"follow":false,"home_gib":HOME_GIB,"size":size()}),
    );
    template(
        &l,
        json!({"action":"retire","template":id,"revision":catalog(&l,false)["revision"],"system":second}),
    );
    sync(&l);
    let mirror = catalog(&l, true);
    assert!(
        mirror["systems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["version"] == 2 && s["kept_for_pinned"] == true),
        "{mirror}"
    );
    let path = self_path(&COMPUTER_PATH.replace(NAME_PLACEHOLDER, FOLLOWER));
    let reply = l
        .rig
        .send(Method::DELETE, &format!("{path}?stop=true"), None);
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    sync(&l);
    let mirror = catalog(&l, true);
    assert_eq!(mirror["systems"].as_array().unwrap().len(), 1, "{mirror}");
    assert_eq!(mirror["systems"][0]["version"], 1);
}

#[test_case(true;"unlink")]
#[test_case(false;"stop mirroring")]
fn transfer_detaches_a_mirror_without_losing_versions(unlink: bool) {
    let (l, _) = computing();
    let id = draft(&l);
    publish(&l, &id);
    transfer(&l, &id, "template", "copy", "mirror");
    if unlink {
        assert_eq!(l.rig.revoke(&l.id), StatusCode::NO_CONTENT);
    } else {
        post(
            &l,
            &l.path(NODE_MIRRORS),
            json!({"action":"stop","template":id,"node":SELF_NODE}),
        );
    }
    sync(&l);
    let mirror = catalog(&l, true);
    assert_eq!(mirror["source"], "detached", "{mirror}");
    assert_eq!(mirror["current"], 1);
    post(
        &l,
        &self_path(NODE_MIRRORS),
        json!({"action":"make_independent","template":id,"revision":mirror["revision"]}),
    );
    assert_eq!(catalog(&l, true)["source"], "local");
}

#[test]
fn transfer_agents_can_mirror_but_not_move_a_template_or_stop_sync() {
    let (l, _) = computing();
    let id = draft(&l);
    publish(&l, &id);
    let name = format!("{}:{NAME}", l.id);
    let plan = |mode| {
        hub_call(
            &l,
            Some(SESSION),
            AgentRequest::TransferPlan {
                names: vec![name.clone()],
                to: SELF_NODE.into(),
                mode,
                template_mode: Some(TemplateMode::Mirror),
            },
        )
    };
    assert!(plan(TransferMode::Move).is_err());
    let approved = plan(TransferMode::Copy).unwrap();
    assert_eq!(approved["mirrors"][0]["template"], id);
    let ended = hub_call(
        &l,
        Some(SESSION),
        AgentRequest::Transfer {
            names: vec![name.clone()],
            to: SELF_NODE.into(),
            mode: TransferMode::Copy,
            template_mode: Some(TemplateMode::Mirror),
            plan: approved,
            names_map: Default::default(),
            wait_sec: None,
        },
    )
    .unwrap();
    assert_eq!(ended["items"][0]["result"]["status"], "copied", "{ended}");
    let mirrors = |session, remove| {
        hub_call(
            &l,
            session,
            AgentRequest::TemplateMirrors {
                name: name.clone(),
                remove,
            },
        )
    };
    assert_eq!(mirrors(None, None).unwrap()["mirrors"][0]["synced"], 1);
    assert!(mirrors(Some(SESSION), Some(SELF_NODE.into())).is_err());
    assert_eq!(
        mirrors(None, Some(SELF_NODE.into())).unwrap()["stopping"],
        SELF_NODE
    );
    sync(&l);
    assert_eq!(catalog(&l, true)["source"], "detached");
}

#[test]
fn transfer_fork_has_a_private_draft_and_no_versions() {
    let (l, _) = computing();
    let id = draft(&l);
    publish(&l, &id);
    let plan = post(
        &l,
        PLAN,
        json!({"items":[{"node":l.id,"id":id}],"to":SELF_NODE,"mode":"copy"}),
    );
    assert!(
        plan["skipped"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("Copy as new template")
    );
    transfer(&l, &id, "template", "copy", "fork");
    let fork = catalog(&l, true);
    assert_eq!(fork["has_draft"], true, "{fork}");
    assert_ne!(fork[ID_FIELD], id);
    assert_eq!(fork["systems"], json!([]));
    assert_eq!(catalog(&l, false)["current"], 1);
}

#[test]
fn transfer_copy_then_update_via_mirror_restarts_both_followers() {
    let (l, service) = computing();
    let id = draft(&l);
    publish(&l, &id);
    let follower = link(&l, &id, true);
    transfer(&l, &follower[ID_FIELD], "linked", "copy", "mirror");
    let copy = &targets(&l)[0];
    assert_eq!(copy["state"], RUNNING);
    let home = || {
        listed(&l)
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == FOLLOWER)
            .unwrap()
            .clone()
    };
    let before = home();
    let items = json!([{"node":SELF_NODE,"id":copy[ID_FIELD]}]);
    let plan = post(&l, UPDATES, json!({"action":"plan","items":items}));
    assert_eq!(plan["machines"][0]["node"], l.id, "{plan}");
    assert_eq!(plan["machines"][0]["targets"][0][ID_FIELD], id, "{plan}");
    assert_eq!(plan["followers"].as_array().unwrap().len(), 2);
    let both =
        json!([{"node":SELF_NODE,"id":copy[ID_FIELD]},{"node":l.id,"id":follower[ID_FIELD]}]);
    let together = post(&l, UPDATES, json!({"action":"plan","items":both}));
    assert_eq!(together, plan);
    let fake = service.fake_backend().unwrap();
    for (mode, stdout) in [(UPDATE_CHECK, "ubuntu\n"), ("mirrors", "Unpacking libc6\n")] {
        fake.on_exec(
            update_command(mode),
            CannedExec {
                stdout: stdout.as_bytes().to_vec(),
                ..CannedExec::default()
            },
        );
    }
    let started = post(
        &l,
        UPDATES,
        json!({"action":"start","items":items,"restart_followers":true}),
    );
    let status = post(
        &l,
        UPDATES,
        json!({"action":"status","jobs":started["machines"],"wait":WAIT.as_secs()}),
    );
    assert_eq!(status["finished"], true, "{status}");
    assert_eq!(catalog(&l, true)["current"], 2, "{status}");
    assert_ne!(home()["lifecycle"]["boot"], before["lifecycle"]["boot"]);
    assert_ne!(
        targets(&l)[0]["lifecycle"]["boot"],
        copy["lifecycle"]["boot"]
    );
}
