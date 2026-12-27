use caudra_agent::tools::native::computer::wire::{AgentRequest, TemplateMode, TransferMode};
use caudra_computer::fake::CannedExec;
use caudra_computer::registry::{DETACHED_MIRROR, TEMPLATE_PROTOCOL, UPDATE_CHECK, update_command};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;

use super::{
    COMPUTER_PATH, HOME_GIB, ID_FIELD, IMAGES_PATH, Linked, NAME, NAME_PLACEHOLDER, RUNNING,
    SELF_NODE, SESSION, STOP_PATH, TEMPLATE_BASE, TEMPLATE_CPUS, TEMPLATE_DISK_GIB,
    TEMPLATE_MEMORY_MIB, TEMPLATES_PATH, Via, WAIT, agent, computing, hub_call, hub_space, json_of,
    listed, of, self_path, space, start_transfer, stored, targets, transfer_result,
};
use crate::computers::NODE_MIRRORS;
use crate::computers::transfers::{MIRRORS, PLAN, UPDATES, detached_there, independent_there};

const FOLLOWER: &str = "work";
const PINNED: &str = "pinned";
const UNKNOWN_NODE: &str = "nowhere";

fn post(l: &Linked, path: &str, body: Value) -> Value {
    let reply = l.rig.send(Method::POST, path, Some(body));
    assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.body);
    json_of(&reply)
}
/// `path` on the hub when `target`, else on the linked machine.
fn at(l: &Linked, target: bool, path: &str) -> String {
    if target {
        self_path(path)
    } else {
        l.path(path)
    }
}
fn catalog(l: &Linked, target: bool) -> Value {
    json_of(
        &l.rig
            .send(Method::GET, &at(l, target, TEMPLATES_PATH), None),
    )["templates"][0]
        .clone()
}
fn template(l: &Linked, body: Value) -> Value {
    template_at(l, false, body)
}
fn template_at(l: &Linked, target: bool, mut body: Value) -> Value {
    body["protocol"] = json!(TEMPLATE_PROTOCOL);
    post(l, &at(l, target, TEMPLATES_PATH), body)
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
    publish_at(l, false, id)
}
fn publish_at(l: &Linked, target: bool, id: &Value) -> Value {
    let revision = || catalog(l, target)["revision"].clone();
    let system = template_at(
        l,
        target,
        json!({"action":"seal","template":id,"revision":revision()}),
    )["system"]
        .clone();
    let preview = template_at(
        l,
        target,
        json!({"action":"preview","template":id,"revision":revision(),"system":system}),
    );
    let path = COMPUTER_PATH.replace(
        NAME_PLACEHOLDER,
        preview["computer"]["name"].as_str().unwrap(),
    );
    let reply = l.rig.send(
        Method::DELETE,
        &format!("{}?stop=true", at(l, target, &path)),
        None,
    );
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    template_at(
        l,
        target,
        json!({"action":"publish","template":id,"revision":revision(),"system":system,"notes":""}),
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

/// Every space shares a template, so an update of a computer that follows it reaches them all.
#[test_case(false ; "without_spaces")]
#[test_case(true ; "with_spaces")]
fn an_agent_updates_the_template_of_its_computer(divided: bool) {
    let (l, _) = computing();
    let id = draft(&l);
    publish(&l, &id);
    link(&l, &id, true);
    if divided {
        space(&l);
    }
    let request = AgentRequest::UpdatePlan {
        names: vec![FOLLOWER.to_owned()],
    };

    let plan = agent(&l, Via::Session, request).unwrap();

    let named = [
        &plan["targets"][0]["linked"][0],
        &plan["skipped"][0]["name"],
    ];
    let expected = match divided {
        false => [json!(FOLLOWER), Value::Null],
        true => [Value::Null, json!(FOLLOWER)],
    };
    assert_eq!(named, expected.each_ref(), "{plan}");
}

#[test]
fn transfer_linked_move_syncs_new_versions_and_keeps_a_retired_pin() {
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
    let label = l.rig.node(&l.id).unwrap()["label"].clone();
    assert_eq!(mirror["source"]["mirror"]["home_label"], label);
    assert_eq!(mirror["has_draft"], false);
    let sealed = json!({"action":"seal","template":id,"revision":mirror["revision"]});
    let mut preview = sealed.clone();
    preview["action"] = json!("preview");
    preview["system"] = mirror["systems"][0]["id"].clone();
    for mut body in [sealed, preview] {
        body["protocol"] = json!(TEMPLATE_PROTOCOL);
        let action = body["action"].clone();
        let refused = l
            .rig
            .send(Method::POST, &self_path(TEMPLATES_PATH), Some(body));
        assert!(
            !refused.status.is_success()
                && refused
                    .body
                    .contains(&format!("Edit it on {}.", label.as_str().unwrap())),
            "{action}: {}",
            refused.body
        );
    }
    let second = publish(&l, &id);
    sync(&l);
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

/// Why a plan to copy each of `items`, an id and its kind, from the linked machine to the hub
/// skips it, and what the plan calls the hub.
fn refusals(l: &Linked, items: &[(&Value, &str)]) -> (Vec<String>, String) {
    let items: Vec<Value> = items
        .iter()
        .map(|(id, kind)| json!({"node":l.id,"id":id,"kind":kind}))
        .collect();
    let plan = post(
        l,
        PLAN,
        json!({"items":items,"to":SELF_NODE,"mode":"copy","template_mode":"mirror"}),
    );
    let reasons = plan["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["reason"].as_str().unwrap().to_owned())
        .collect();
    (
        reasons,
        plan["labels"][SELF_NODE].as_str().unwrap().to_owned(),
    )
}

#[test_case(true;"unlink")]
#[test_case(false;"stop mirroring")]
fn transfer_detaches_a_mirror_without_losing_versions(unlink: bool) {
    let (l, _) = computing();
    let id = draft(&l);
    publish(&l, &id);
    let pinned = link(&l, &id, false);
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
    let refused = l.rig.send(
        Method::POST,
        &self_path(TEMPLATES_PATH),
        Some(
            json!({"protocol":TEMPLATE_PROTOCOL,"action":"seal","template":id,"revision":mirror["revision"]}),
        ),
    );
    assert!(refused.body.contains(DETACHED_MIRROR), "{}", refused.body);
    let name = mirror["name"].as_str().unwrap().to_owned();
    let ids = [(&id, "template"), (&pinned[ID_FIELD], "linked")];
    if !unlink {
        let (reasons, hub) = refusals(&l, &ids);
        assert_eq!(reasons, vec![detached_there(&name, &hub); ids.len()]);
    }
    let independent =
        json!({"action":"make_independent","template":id,"revision":mirror["revision"]});
    if unlink {
        post(&l, &self_path(NODE_MIRRORS), independent);
    } else {
        template_at(&l, true, independent);
    }
    let independent = catalog(&l, true);
    assert_eq!(independent["source"], "local");
    assert_eq!(independent["has_draft"], true, "{independent}");
    if !unlink {
        let (reasons, hub) = refusals(&l, &ids);
        assert_eq!(reasons, vec![independent_there(&name, &hub); ids.len()]);
    }
    let stopped = l.rig.send(Method::POST, &self_path(&of(STOP_PATH)), None);
    assert_eq!(stopped.status, StatusCode::OK, "{}", stopped.body);
    publish_at(&l, true, &id);
    assert_eq!(catalog(&l, true)["current"], 2);
}

#[test_case(false; "in_general")]
#[test_case(true; "in_a_space_of_their_own")]
fn transfer_agents_can_mirror_but_not_move_a_template_or_stop_sync(divided: bool) {
    let (l, _) = computing();
    let session = match divided {
        true => stored(&l, hub_space(&l)),
        false => SESSION.to_owned(),
    };
    let session = Some(session.as_str());
    let id = draft(&l);
    let name = format!("{}:{NAME}", l.id);
    let plan = |mode| {
        hub_call(
            &l,
            session,
            AgentRequest::TransferPlan {
                names: vec![name.clone()],
                to: SELF_NODE.into(),
                mode,
                template_mode: Some(TemplateMode::Mirror),
            },
        )
    };
    let ended = |approved| {
        let transfer = AgentRequest::Transfer {
            names: vec![name.clone()],
            to: SELF_NODE.into(),
            mode: TransferMode::Copy,
            template_mode: Some(TemplateMode::Mirror),
            plan: approved,
            names_map: Default::default(),
            wait_sec: None,
        };
        let ended = hub_call(&l, session, transfer).unwrap();
        ended["items"][0]["result"]["status"].clone()
    };
    assert_eq!(ended(plan(TransferMode::Copy).unwrap()), "skipped");
    publish(&l, &id);
    assert!(plan(TransferMode::Move).is_err());
    let approved = plan(TransferMode::Copy).unwrap();
    assert_eq!(approved["mirrors"][0]["template"], id);
    assert_eq!(ended(approved), "copied");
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
    let listed = mirrors(None, None).unwrap();
    assert_eq!(listed["mirrors"][0]["synced"], 1);
    assert!(mirrors(session, Some(SELF_NODE.into())).is_err());
    let stopping = mirrors(None, Some(SELF_NODE.into())).unwrap();
    assert_eq!(stopping["stopping"], SELF_NODE);
    let label = &stopping["labels"][SELF_NODE];
    assert!(label.is_string(), "{stopping}");
    assert_eq!(label, &listed["labels"][SELF_NODE]);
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
        json!({"action":"start","items":items,"restart_followers":true,"followers":plan["followers"]}),
    );
    let status = post(
        &l,
        UPDATES,
        json!({"action":"status","jobs":started["machines"],"wait":WAIT.as_secs()}),
    );
    assert_eq!(status["finished"], true, "{status}");
    let mut jobs = started["machines"].clone();
    jobs.as_array_mut()
        .unwrap()
        .push(json!({"node":UNKNOWN_NODE,"job":started["machines"][0]["job"]}));
    let partial = post(&l, UPDATES, json!({"action":"status","jobs":jobs}));
    assert_eq!(partial["finished"], false, "{partial}");
    assert_eq!(partial["machines"][0]["node"], l.id, "{partial}");
    assert_eq!(partial["machines"][0]["finished"], true, "{partial}");
    assert_eq!(partial["machines"][1]["node"], UNKNOWN_NODE, "{partial}");
    assert!(partial["machines"][1]["error"].is_string(), "{partial}");
    sync(&l);
    assert_eq!(catalog(&l, true)["current"], 2, "{status}");
    assert_ne!(home()["lifecycle"]["boot"], before["lifecycle"]["boot"]);
    assert_ne!(
        targets(&l)[0]["lifecycle"]["boot"],
        copy["lifecycle"]["boot"]
    );
}
