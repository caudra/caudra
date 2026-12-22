use std::sync::Mutex;

use caudra_config::ComputersConfig;
use caudra_config::computers::ComputerNetwork;
use caudra_storage::computers::{ComputerKind, ReviewedFollower};
use test_case::test_case;

use super::{
    FIRST, Fixture, IMAGE, IMAGE_USER, NAME, OTHER, block_on, draft, linked, preview, publish,
    request, restricted_request, user_image,
};
use crate::backend::Cancel;
use crate::fake::CannedExec;
use crate::firewall::{Policy, package_mirrors};
use crate::registry::update::{
    CHECK, DIRECT, FOLLOWER_CHANGED, MIRRORS, MIRRORS_BLOCKED, NO_NETWORK, TEMPORARY,
    UNCHANGED_EXIT, UNSUPPORTED, UNSUPPORTED_EXIT, update_command,
};
use crate::registry::{
    Computer, Computers, CreateRequest, LinkedRequest, RestartOutcome, UpdatePhase, UpdatePlan,
    UpdateProgress, UpdateReport, UpdateResult, UpdateSkip,
};

const UBUNTU: &[u8] = b"ubuntu\n";
const FEDORA: &[u8] = b"fedora\n";
const FAILED_EXIT: i32 = 100;
const APT_ERROR: &str = "E: Unable to fetch some archives";
const PROGRESS_LINE: &str = "Unpacking libc6";
const THIRD: &str = "third";
const FOURTH: &str = "fourth";

fn answer(fixture: &Fixture, mode: &str, stdout: &[u8], code: i32) {
    fixture.backend.on_exec(
        update_command(mode),
        CannedExec {
            stdout: stdout.to_vec(),
            code,
            ..CannedExec::default()
        },
    );
}

fn ubuntu(fixture: &Fixture, access: &str, code: i32) {
    answer(fixture, CHECK, UBUNTU, 0);
    answer(fixture, access, PROGRESS_LINE.as_bytes(), code);
}

async fn update(computers: &Computers, names: &[&str]) -> (UpdatePlan, Vec<UpdateResult>) {
    let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    let plan = computers.plan_update(Some(&names)).await.unwrap();
    let results = computers
        .update_all(&plan.targets, &|_, _| {}, &Cancel::never())
        .await;
    (plan, results)
}

async fn running(computers: &Computers, name: &str) -> bool {
    let computer = computers.get(name).await.unwrap();
    computer.state.is_some_and(|state| state.is_up())
}

fn online(name: &str, firewall: Option<Policy>) -> CreateRequest {
    CreateRequest {
        network: Some(ComputerNetwork::Public),
        firewall,
        ..request(name, IMAGE)
    }
}

async fn saved_policy(computers: &Computers, name: &str) -> Policy {
    let id = computers.get(name).await.unwrap().record.id;
    let saved = computers.stored_firewall(id).await.unwrap().unwrap();
    Policy::parse(&saved.policy).unwrap()
}

#[test_case(false, false; "stopped")]
#[test_case(true, false; "running")]
#[test_case(false, true; "restricted_admin")]
fn an_independent_computer_is_upgraded_and_left_as_it_was(keep_running: bool, restricted: bool) {
    let fixture = Fixture::new();
    user_image(&fixture, Some(IMAGE_USER));
    ubuntu(&fixture, DIRECT, 0);
    block_on(async {
        let computers = fixture.open().await;
        let create = if restricted {
            CreateRequest {
                network: Some(ComputerNetwork::Public),
                ..restricted_request()
            }
        } else {
            online(NAME, Some(Policy::internet()))
        };
        computers.create(create).await.unwrap();
        if !keep_running {
            computers.stop(NAME, None).await.unwrap();
        }
        let phases = Mutex::new(Vec::new());
        let plan = computers
            .plan_update(Some(&[NAME.to_owned()]))
            .await
            .unwrap();
        assert_eq!(plan.targets[0].running, keep_running);
        let results = computers
            .update_all(
                &plan.targets,
                &|_, report| {
                    if let UpdateReport::Progress(progress) = report {
                        phases.lock().unwrap().push(progress);
                    }
                },
                &Cancel::never(),
            )
            .await;
        assert_eq!(results, [UpdateResult::Updated]);
        assert_eq!(running(&computers, NAME).await, keep_running);
        let phases = phases.into_inner().unwrap();
        assert!(phases.contains(&UpdateProgress {
            phase: UpdatePhase::Upgrading,
            line: Some(PROGRESS_LINE.to_owned()),
        }));
        assert_eq!(
            phases
                .iter()
                .any(|progress| progress.phase == UpdatePhase::Stopping),
            !keep_running
        );
    });
}

#[test_case(0, UpdateResult::Updated; "changed")]
#[test_case(UNCHANGED_EXIT, UpdateResult::UpToDate; "unchanged")]
#[test_case(FAILED_EXIT, UpdateResult::Failed { error: String::new() }; "failed")]
fn a_restricted_firewall_reaches_only_the_mirrors_while_upgrading(
    code: i32,
    expected: UpdateResult,
) {
    let fixture = Fixture::new();
    answer(&fixture, CHECK, UBUNTU, 0);
    fixture.backend.on_exec(
        update_command(MIRRORS),
        CannedExec {
            stderr: format!("{PROGRESS_LINE}\n{APT_ERROR}\n").into_bytes(),
            code,
            ..CannedExec::default()
        },
    );
    block_on(async {
        let computers = fixture.open().await;
        let github = Policy::from_presets("github@1").unwrap();
        computers
            .create(online(NAME, Some(github.clone())))
            .await
            .unwrap();
        let (_, results) = update(&computers, &[NAME]).await;
        match (&results[0], expected) {
            (UpdateResult::Failed { error }, UpdateResult::Failed { .. }) => {
                assert!(error.contains(APT_ERROR), "{error}");
                assert!(error.contains(&FAILED_EXIT.to_string()), "{error}");
            }
            (result, expected) => assert_eq!(result, &expected),
        }
        assert_eq!(saved_policy(&computers, NAME).await, github);
        assert_eq!(fixture.backend.enforced_policy(NAME), Some(github));
    });
}

#[test]
fn an_offline_computer_gets_the_mirrors_of_its_system_only() {
    let fixture = Fixture::new();
    ubuntu(&fixture, MIRRORS, 0);
    block_on(async {
        let computers = fixture.open().await;
        computers
            .create(online(NAME, Some(Policy::offline())))
            .await
            .unwrap();
        computers
            .create(online(OTHER, Some(Policy::offline())))
            .await
            .unwrap();
        let (_, results) = update(&computers, &[NAME]).await;
        assert_eq!(results, [UpdateResult::Updated]);
        assert_eq!(saved_policy(&computers, NAME).await, Policy::offline());
        assert!(package_mirrors("ubuntu").is_some());
        assert!(package_mirrors("kali").is_some());
        answer(&fixture, CHECK, FEDORA, 0);
        let (_, results) = update(&computers, &[OTHER]).await;
        assert_eq!(
            results,
            [UpdateResult::Skipped {
                reason: MIRRORS_BLOCKED.to_owned()
            }]
        );
        assert_eq!(saved_policy(&computers, OTHER).await, Policy::offline());
    });
}

#[test]
fn an_unsupported_system_is_skipped_and_stopped_again() {
    let fixture = Fixture::new();
    answer(&fixture, CHECK, b"", UNSUPPORTED_EXIT);
    block_on(async {
        let computers = fixture.open().await;
        computers
            .create(online(NAME, Some(Policy::internet())))
            .await
            .unwrap();
        computers.stop(NAME, None).await.unwrap();
        let (_, results) = update(&computers, &[NAME]).await;
        assert_eq!(
            results,
            [UpdateResult::Skipped {
                reason: UNSUPPORTED.to_owned()
            }]
        );
        assert!(!running(&computers, NAME).await);
    });
}

#[test]
fn the_plan_skips_temporary_and_offline_computers_and_merges_linked_ones() {
    let fixture = Fixture::new();
    block_on(async {
        let (computers, template) = draft(&fixture).await;
        let version = publish(&computers, template, FIRST).await;
        computers
            .new_linked(linked(template, version))
            .await
            .unwrap();
        let isolated = CreateRequest {
            network: Some(ComputerNetwork::None),
            ..request(THIRD, IMAGE)
        };
        computers.create(isolated).await.unwrap();
        computers.start(NAME, Some(&template)).await.unwrap();
        let (_, temporary) = preview(&computers, template, FIRST).await;
        let names = [
            OTHER.to_owned(),
            NAME.to_owned(),
            THIRD.to_owned(),
            temporary.record.name.clone(),
        ];
        let plan = computers.plan_update(Some(&names)).await.unwrap();
        assert_eq!(plan.targets.len(), 1);
        let target = &plan.targets[0];
        assert_eq!((target.id, target.template), (template, true));
        assert_eq!(target.linked, [OTHER]);
        assert_eq!(
            plan.skipped,
            [
                UpdateSkip {
                    name: THIRD.to_owned(),
                    reason: NO_NETWORK.to_owned()
                },
                UpdateSkip {
                    name: temporary.record.name.clone(),
                    reason: TEMPORARY.to_owned()
                },
            ]
        );
        let all = computers.plan_update(None).await.unwrap();
        assert_eq!(all.targets, plan.targets);
        assert_eq!(all.skipped.len(), 2);
    });
}

#[test]
fn a_template_update_publishes_a_version_its_followers_restart_into() {
    let fixture = Fixture::new();
    ubuntu(&fixture, MIRRORS, 0);
    block_on(async {
        let (computers, template) = draft(&fixture).await;
        let version = publish(&computers, template, FIRST).await;
        let follower = computers
            .new_linked(linked(template, version))
            .await
            .unwrap();
        let (plan, results) = update(&computers, &[OTHER]).await;
        assert_eq!(
            results,
            [UpdateResult::Published {
                version: version + 1
            }]
        );
        assert!(!running(&computers, NAME).await);
        assert_eq!(plan.targets[0].name, NAME);
        let draft = computers.get(NAME).await.unwrap();
        let saved = computers.stored_firewall(template).await.unwrap().unwrap();
        assert_eq!(Policy::parse(&saved.policy).unwrap(), Policy::offline());
        assert_eq!(
            computers.template(template).await.unwrap().current,
            Some(version + 1)
        );
        assert_eq!(draft.lifecycle.kind, ComputerKind::Draft);
        let followers = computers.followers(template).await.unwrap();
        assert_eq!(followers.len(), 1);
        let before = &followers[0];
        assert!(before.state.is_some_and(|state| state.is_up()));
        let restarted = computers.restart_followers(template).await.unwrap();
        assert_eq!(restarted.len(), 1);
        assert!(restarted[0].name == OTHER && restarted[0].outcome == RestartOutcome::Restarted);
        let after = computers.get(OTHER).await.unwrap();
        let systems = computers.systems(template).await.unwrap();
        let latest = systems
            .iter()
            .find(|system| system.version == Some(version + 1))
            .unwrap();
        assert_eq!(after.lifecycle.system, Some(latest.id));
        assert!(after.lifecycle.boot > before.lifecycle.boot);
        assert!(
            computers
                .restart(follower.record.id, before.lifecycle.boot)
                .await
                .is_err()
        );
    });
}

#[test]
fn a_reviewed_restart_touches_only_reviewed_followers_on_their_reviewed_boot() {
    let fixture = Fixture::new();
    ubuntu(&fixture, MIRRORS, 0);
    block_on(async {
        let (computers, template) = draft(&fixture).await;
        let version = publish(&computers, template, FIRST).await;
        let mut followers = Vec::new();
        for name in [OTHER, THIRD, FOURTH] {
            let request = LinkedRequest {
                name: name.to_owned(),
                ..linked(template, version)
            };
            followers.push(computers.new_linked(request).await.unwrap());
        }
        let (_, results) = update(&computers, &[NAME]).await;
        let published = version + 1;
        assert_eq!(results, [UpdateResult::Published { version: published }]);
        let reviewed = |computer: &Computer, boot: u64| ReviewedFollower {
            id: computer.record.id,
            boot,
        };
        let boot = |computer: &Computer| computer.lifecycle.boot;
        let approved = [
            reviewed(&followers[0], boot(&followers[0])),
            reviewed(&followers[1], boot(&followers[1]) + 1),
        ];
        let stale = computers
            .restart_reviewed(template, version, &approved)
            .await
            .unwrap();
        assert!(
            stale.iter().all(|r| r.outcome != RestartOutcome::Restarted),
            "{stale:?}"
        );
        let restarted = computers
            .restart_reviewed(template, published, &approved)
            .await
            .unwrap();
        let outcome = |id| {
            restarted
                .iter()
                .find(|r| r.id == id)
                .map(|r| r.outcome.clone())
        };
        assert_eq!(
            outcome(followers[0].record.id),
            Some(RestartOutcome::Restarted)
        );
        assert_eq!(
            outcome(followers[1].record.id),
            Some(RestartOutcome::Skipped {
                reason: FOLLOWER_CHANGED.to_owned()
            })
        );
        assert_eq!(outcome(followers[2].record.id), None);
        for (follower, moved) in followers.iter().zip([true, false, false]) {
            let now = computers.get(&follower.record.name).await.unwrap();
            assert_eq!(
                now.lifecycle.boot > boot(follower),
                moved,
                "{}",
                now.record.name
            );
        }
    });
}

#[test]
fn a_running_draft_is_upgraded_but_not_published() {
    let fixture = Fixture::new();
    ubuntu(&fixture, MIRRORS, 0);
    block_on(async {
        let (computers, template) = draft(&fixture).await;
        let (_, results) = update(&computers, &[NAME]).await;
        assert_eq!(results, [UpdateResult::Unpublished]);
        assert!(running(&computers, NAME).await);
        assert!(computers.systems(template).await.unwrap().is_empty());
    });
}

#[test]
fn stopped_computers_wait_for_room_under_max_running() {
    let fixture = Fixture::new();
    ubuntu(&fixture, DIRECT, 0);
    block_on(async {
        let config = ComputersConfig {
            max_running: 1,
            ..ComputersConfig::default()
        };
        let computers = fixture.open_with(config).await.computers;
        for name in [NAME, OTHER] {
            computers
                .create(online(name, Some(Policy::internet())))
                .await
                .unwrap();
            computers.stop(name, None).await.unwrap();
        }
        let (_, results) = update(&computers, &[NAME, OTHER]).await;
        assert_eq!(results, [UpdateResult::Updated, UpdateResult::Updated]);
        assert!(!running(&computers, NAME).await && !running(&computers, OTHER).await);
    });
}

#[test]
fn a_cancelled_upgrade_is_killed_and_the_computer_restored() {
    let fixture = Fixture::new();
    answer(&fixture, CHECK, UBUNTU, 0);
    fixture.backend.on_exec(
        update_command(MIRRORS),
        CannedExec {
            stdout: format!("{PROGRESS_LINE}\n").into_bytes(),
            hangs: true,
            ..CannedExec::default()
        },
    );
    block_on(async {
        let computers = fixture.open().await;
        let github = Policy::from_presets("github@1").unwrap();
        computers
            .create(online(NAME, Some(github.clone())))
            .await
            .unwrap();
        computers.stop(NAME, None).await.unwrap();
        let plan = computers
            .plan_update(Some(&[NAME.to_owned()]))
            .await
            .unwrap();
        let (canceller, cancel) = Cancel::new();
        let report = |_, report| {
            if let UpdateReport::Progress(UpdateProgress { line: Some(_), .. }) = report {
                canceller.cancel();
            }
        };
        let results = computers.update_all(&plan.targets, &report, &cancel).await;
        assert_eq!(results, [UpdateResult::Cancelled]);
        assert_eq!(fixture.backend.kills(), 1);
        assert!(!running(&computers, NAME).await);
        assert_eq!(saved_policy(&computers, NAME).await, github);
        let item = computers
            .update_all(&plan.targets, &|_, _| {}, &cancel)
            .await;
        assert_eq!(item, [UpdateResult::Cancelled]);
    });
}
