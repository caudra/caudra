use std::future::pending;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use caudra_config::ComputersConfig;
use caudra_config::computers::ComputerNetwork;
use caudra_storage::auth::now_millis;
use caudra_storage::computers::{
    BootPurpose, ComputerKind, ComputerNode, ComputerStore, FirewallSource, ReviewedFollower,
};
use caudra_storage::id::NodeId;
use test_case::test_case;
use tokio::time::{pause, timeout};

use super::{
    CAPACITY_LOCK, FIRST, Fixture, IMAGE, IMAGE_USER, NAME, OTHER, block_on, draft, linked,
    preview, publish, request, restricted_request, user_image,
};
use crate::backend::{Cancel, ComputerBackend, ImageInfo};
use crate::catalog::UPDATE_HOSTS_LABEL;
use crate::fake::{CannedExec, FakeBackend};
use crate::firewall::{MAX_RULES, Policy, Rule, update_access};
use crate::microsandbox::node::NodeTransport;
use crate::registry::update::{
    CHANGE_LIMIT, CHECK, DIRECT, FOLLOWER_CHANGED, MAX_WARNINGS, MIRRORS, MIRRORS_BLOCKED,
    NEVER_ENDED, NO_NETWORK, STOP, TEMPORARY, UNCHANGED_EXIT, UNSUPPORTED, UNSUPPORTED_EXIT,
    WARNING_PREFIX, update_command,
};
use crate::registry::{
    Computer, Computers, CreateRequest, FirewallAction, FirewallTarget, LinkedRequest, NodeBuild,
    NodeUpdateResult, RegistryError, RestartOutcome, UpdatePhase, UpdatePlan, UpdateProgress,
    UpdateReport, UpdateResult, UpdateSkip,
};

const UBUNTU: &[u8] = b"ubuntu\n";
const FEDORA: &[u8] = b"fedora\n";
const FAILED_EXIT: i32 = 100;
const APT_ERROR: &str = "E: Unable to fetch some archives";
const PROGRESS_LINE: &str = "Unpacking libc6";
const KALI: &[u8] = b"kali\n";
const UPDATE_HOST: &str = "registry.npmjs.org";
const PACKAGE_HOST: &str = "kali.download";
const SCRIPT_FAILED: &str = "The upgrade script 50-rea failed (exit code 1).";
const THIRD: &str = "third";
const FOURTH: &str = "fourth";
const ARCHIVE: [u8; 32] = [7; 32];
const WORK_LIMIT: Duration = Duration::from_secs(10);
const STILL_CHANGING: Duration = Duration::from_millis(300);

fn enroll(fixture: &Fixture, computer: &Computer) -> ComputerNode {
    let hub = NodeId::generate();
    ComputerStore::open(&fixture.state)
        .unwrap()
        .enroll_node(&computer.lifecycle, hub, hub, ARCHIVE, now_millis())
        .unwrap()
}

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
        let id = plan.targets[0].id;
        let after = computers.lifecycle(id).await.unwrap();
        if keep_running {
            assert_eq!(after.boot_purpose, BootPurpose::Normal);
        } else {
            assert_eq!(after.boot_purpose, BootPurpose::Maintenance);
            computers.start(NAME, Some(&id)).await.unwrap();
            let started = computers.lifecycle(id).await.unwrap();
            assert_eq!(started.boot, after.boot + 1);
            assert_eq!(started.boot_purpose, BootPurpose::Normal);
        }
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

#[test_case("github@1", UpdateResult::Skipped { reason: MIRRORS_BLOCKED.to_owned() }; "mirrors_blocked")]
#[test_case("github@1+ubuntu@1", UpdateResult::Updated; "mirrors_open")]
fn an_update_that_keeps_the_firewall_opens_no_mirrors(presets: &str, expected: UpdateResult) {
    let fixture = Fixture::new();
    ubuntu(&fixture, MIRRORS, 0);
    block_on(async {
        let computers = fixture.open().await;
        let policy = Policy::from_presets(presets)
            .unwrap()
            .denying([UPDATE_HOST]);
        computers.create(online(NAME, Some(policy))).await.unwrap();
        let mut plan = computers
            .plan_update(Some(&[NAME.to_owned()]))
            .await
            .unwrap();
        plan.targets[0].keeps_firewall = true;
        let results = computers
            .update_all(&plan.targets, &|_, _| {}, &Cancel::never())
            .await;
        assert_eq!(results, [expected]);
    });
}

#[test]
fn a_full_firewall_that_allows_the_mirrors_lets_an_update_run() {
    let fixture = Fixture::new();
    ubuntu(&fixture, MIRRORS, 0);
    let mirrors = Policy::from_presets("ubuntu@1").unwrap().rules;
    let others = (mirrors.len()..MAX_RULES).map(|index| Rule {
        destination: format!("{index}.test"),
        ..mirrors[0].clone()
    });
    let full = Policy::restricted(mirrors.iter().cloned().chain(others).collect());
    block_on(async {
        let computers = fixture.open().await;
        computers
            .create(online(NAME, Some(full.clone())))
            .await
            .unwrap();
        let (_, results) = update(&computers, &[NAME]).await;
        assert_eq!(results, [UpdateResult::Updated]);
        assert_eq!(saved_policy(&computers, NAME).await, full);
    });
}

#[test]
fn opened_mirrors_leave_denied_hosts_denied() {
    let fixture = Fixture::new();
    block_on(async {
        let computers = fixture.open().await;
        let policy = Policy::offline().denying([UPDATE_HOST]);
        let vm = computers.create(online(NAME, Some(policy))).await.unwrap();
        let saved = computers.stored_firewall(vm.record.id).await.unwrap();
        let mirrors = update_access(Some("ubuntu"), &[UPDATE_HOST.to_owned()]).unwrap();
        computers
            .open_mirrors(vm.record.id, vm.lifecycle.boot, &saved.unwrap(), &mirrors)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            fixture.backend.enforced_policy(NAME).unwrap().denied_hosts,
            [UPDATE_HOST]
        );
    });
}

#[test]
fn revocation_in_another_process_ends_work_and_releases_the_update_lock() {
    let fixture = Fixture::new();
    user_image(&fixture, Some(IMAGE_USER));
    block_on(async {
        let owner = fixture.open().await;
        let vm = owner
            .create(online(NAME, Some(Policy::offline())))
            .await
            .unwrap();
        let binding = enroll(&fixture, &vm);
        let boot = vm.lifecycle.boot;
        let mut other = ComputerStore::open(&fixture.state).unwrap();
        let run = owner.run_node_work(&binding, boot, async {
            other.revoke_node(&binding).unwrap();
            pending::<()>().await
        });
        assert!(timeout(WORK_LIMIT, run).await.unwrap().is_err());
        assert!(owner.work_lock(binding.computer, NAME, true).await.is_ok());
        assert!(other.node_enrollment(binding.computer).unwrap().is_none());
    });
}

#[test]
fn starting_an_outdated_node_leaves_the_computers_locks_to_its_update() {
    let fixture = Fixture::new();
    user_image(&fixture, Some(IMAGE_USER));
    block_on(async {
        let owner = fixture.open().await;
        let vm = owner
            .create(online(NAME, Some(Policy::offline())))
            .await
            .unwrap();
        let binding = enroll(&fixture, &vm);
        let _update = owner.work_lock(binding.computer, NAME, true).await.unwrap();
        let start =
            || owner.start_managed_node(NAME, &binding, binding.host, vm.lifecycle.boot, None);
        fixture.backend.set_node_builds(vec![ARCHIVE]);
        assert!(matches!(start().await, Err(RegistryError::Busy(_))));
        fixture.backend.set_node_builds(vec![[9; 32]]);
        assert!(matches!(start().await, Err(RegistryError::Backend(_))));
    });
}

#[test]
fn staging_a_node_archive_preserves_the_pairing_and_waits_for_a_normal_boot() {
    const NEW: [u8; 32] = [9; 32];
    let fixture = Fixture::new();
    user_image(&fixture, Some(IMAGE_USER));
    block_on(async {
        let owner = fixture.open().await;
        let other = fixture.open().await;
        let vm = owner
            .create(online(NAME, Some(Policy::offline())))
            .await
            .unwrap();
        let id = vm.record.id;
        let binding = enroll(&fixture, &vm);
        let stage = || other.set_local_node_archive(id, Some(binding.revision), NEW);
        assert!(stage().await.is_err());
        owner.stop(NAME, None).await.unwrap();
        let exclusive = owner.work_lock(id, NAME, true).await.unwrap();
        assert!(matches!(stage().await, Err(RegistryError::Busy(_))));
        drop(exclusive);
        assert!(
            owner
                .set_local_node_archive(id, Some(binding.revision + 1), NEW)
                .await
                .is_err()
        );
        let mut store = ComputerStore::open(&fixture.state).unwrap();
        let old = owner.lifecycle(id).await.unwrap();
        stage().await.unwrap();
        let updated = owner.lifecycle(id).await.unwrap();
        stage().await.unwrap();
        assert_eq!(owner.lifecycle(id).await.unwrap(), updated);
        assert_eq!(updated.boot, old.boot);
        assert!(
            store
                .stage_node_archive(&old, &binding, ARCHIVE, now_millis())
                .is_err()
        );
        assert_eq!(
            store.node_enrollment(id).unwrap(),
            Some(ComputerNode {
                archive_sha256: NEW,
                ..binding.clone()
            })
        );
        assert!(!running(&owner, NAME).await);
        assert!(fixture.backend.node_installs().is_empty());
        owner
            .start_checked(
                NAME,
                Some(&id),
                Some(old.boot),
                None,
                None,
                BootPurpose::Maintenance,
            )
            .await
            .unwrap();
        assert!(fixture.backend.node_installs().is_empty());
        owner.stop(NAME, None).await.unwrap();
        owner.start(NAME, None).await.unwrap();
        assert_eq!(
            fixture.backend.node_installs(),
            [(id, IMAGE_USER.to_owned(), NEW)]
        );
        assert_eq!(saved_policy(&owner, NAME).await, Policy::offline());
        owner.stop(NAME, None).await.unwrap();
        store.revoke_node(&binding).unwrap();
        assert!(stage().await.is_err());
    });
}

#[test_case(ARCHIVE; "repair_the_same_build")]
#[test_case([9; 32]; "select_another_archive")]
fn restarting_a_node_fences_the_old_process_but_keeps_the_boot(digest: [u8; 32]) {
    let fixture = Fixture::new();
    user_image(&fixture, Some(IMAGE_USER));
    block_on(async {
        let owner = fixture.open().await;
        let other = fixture.open().await;
        let vm = owner
            .create(online(NAME, Some(Policy::offline())))
            .await
            .unwrap();
        let id = vm.record.id;
        let binding = enroll(&fixture, &vm);
        let restart = |revision, digest| {
            other.restart_node(id, revision, digest, |node, _| node.host == node.hub)
        };
        assert!(restart(binding.revision, digest).await.is_err());
        assert_eq!(
            owner.lifecycle(id).await.unwrap().revision,
            binding.revision
        );
        owner.stop(NAME, None).await.unwrap();
        owner.start(NAME, None).await.unwrap();
        let before = owner.lifecycle(id).await.unwrap();
        let revision = before.revision;
        let active = owner.begin_node_work(&binding, before.boot).await.unwrap();
        assert!(matches!(
            restart(revision, digest).await,
            Err(RegistryError::Busy(_))
        ));
        drop(active);
        assert!(restart(revision + 1, digest).await.is_err());
        assert!(
            other
                .restart_node(id, revision, digest, |_, _| false)
                .await
                .is_err()
        );
        assert_eq!(owner.lifecycle(id).await.unwrap(), before);
        let terminal = owner.access(NAME, Some(&id)).await.unwrap();
        restart(revision, digest).await.unwrap();
        restart(revision, digest).await.unwrap();
        assert!(restart(revision, [0; 32]).await.is_err());
        assert_eq!(
            fixture.backend.node_installs(),
            [
                (id, IMAGE_USER.to_owned(), ARCHIVE),
                (id, IMAGE_USER.to_owned(), digest)
            ]
        );
        assert!(
            owner
                .check_node_boot(NAME, &binding, before.boot)
                .await
                .is_err()
        );
        let store = ComputerStore::open(&fixture.state).unwrap();
        let updated = store
            .node_for_boot(id, before.boot, now_millis())
            .unwrap()
            .unwrap();
        assert_eq!(updated.revision, binding.revision);
        assert_eq!(updated.restart_revision, Some(revision + 1));
        assert!(updated.restart_verified);
        assert_eq!(updated.archive_sha256, digest);
        owner
            .check_node_boot(NAME, &updated, before.boot)
            .await
            .unwrap();
        assert_eq!(owner.lifecycle(id).await.unwrap().boot, before.boot);
        assert_eq!(saved_policy(&owner, NAME).await, Policy::offline());
        drop(terminal);
        owner.stop(NAME, None).await.unwrap();
        assert!(restart(revision + 1, digest).await.is_err());
    });
}

#[test_case(true, NodeUpdateResult::Restarted; "running")]
#[test_case(false, NodeUpdateResult::Staged; "stopped")]
fn an_update_moves_an_enrolled_node_to_the_build_its_hub_needs(
    keep_running: bool,
    expected: NodeUpdateResult,
) {
    const NEW: [u8; 32] = [9; 32];
    let fixture = Fixture::new();
    user_image(&fixture, Some(IMAGE_USER));
    block_on(async {
        let computers = fixture.open().await;
        let vm = computers
            .create(online(NAME, Some(Policy::offline())))
            .await
            .unwrap();
        computers.create(request(OTHER, IMAGE)).await.unwrap();
        enroll(&fixture, &vm);
        computers.stop(NAME, None).await.unwrap();
        if keep_running {
            computers.start(NAME, None).await.unwrap();
        }
        let boot = computers.lifecycle(vm.record.id).await.unwrap().boot;
        let update = async || {
            let plan = computers.plan_update(None).await.unwrap();
            let [node] = plan.nodes.as_slice() else {
                panic!("{:?}", plan.nodes);
            };
            assert_eq!((node.id, node.running), (vm.record.id, keep_running));
            let results = computers
                .update_nodes(&plan.nodes, &|_, _| {}, &Cancel::never())
                .await;
            (node.build, results)
        };
        let (build, results) = update().await;
        assert_eq!(build, NodeBuild::Missing);
        assert!(matches!(
            results.as_slice(),
            [NodeUpdateResult::Skipped { .. }]
        ));
        fixture.backend.set_node_builds(vec![NEW]);
        assert_eq!(update().await, (NodeBuild::Ready, vec![expected]));
        fixture.backend.set_node_builds(vec![NEW, [8; 32]]);
        assert_eq!(
            update().await,
            (NodeBuild::Current, vec![NodeUpdateResult::UpToDate])
        );
        assert_eq!(running(&computers, NAME).await, keep_running);
        assert_eq!(computers.lifecycle(vm.record.id).await.unwrap().boot, boot);
    });
}

#[test]
fn a_node_that_is_answering_is_left_alone() {
    let fixture = Fixture::new();
    user_image(&fixture, Some(IMAGE_USER));
    fixture.backend.set_node_builds(vec![[9; 32]]);
    block_on(async {
        let computers = fixture.open().await;
        let vm = computers
            .create(online(NAME, Some(Policy::offline())))
            .await
            .unwrap();
        let binding = enroll(&fixture, &vm);
        let plan = computers.plan_update(None).await.unwrap();
        let update = async || {
            computers
                .update_nodes(&plan.nodes, &|_, _| {}, &Cancel::never())
                .await
                .remove(0)
        };
        let work = computers
            .begin_node_work(&binding, vm.lifecycle.boot)
            .await
            .unwrap();
        assert!(matches!(update().await, NodeUpdateResult::Skipped { .. }));
        drop(work);
        ComputerStore::open(&fixture.state)
            .unwrap()
            .revoke_node(&binding)
            .unwrap();
        assert!(matches!(update().await, NodeUpdateResult::Skipped { .. }));
        assert!(fixture.backend.node_installs().is_empty());
        let plan = computers.plan_update(None).await.unwrap();
        assert!(plan.nodes.is_empty());
    });
}

#[test]
fn another_machines_node_is_updated_from_that_machine() {
    let fixture = Fixture::new();
    user_image(&fixture, Some(IMAGE_USER));
    fixture.backend.set_node_builds(vec![[9; 32]]);
    block_on(async {
        let computers = fixture.open().await;
        let vm = computers
            .create(online(NAME, Some(Policy::offline())))
            .await
            .unwrap();
        ComputerStore::open(&fixture.state)
            .unwrap()
            .enroll_node(
                &vm.lifecycle,
                NodeId::generate(),
                NodeId::generate(),
                ARCHIVE,
                now_millis(),
            )
            .unwrap();
        let plan = computers.plan_update(None).await.unwrap();
        assert_eq!(plan.nodes[0].build, NodeBuild::OtherHub);
        let results = computers
            .update_nodes(&plan.nodes, &|_, _| {}, &Cancel::never())
            .await;
        assert!(matches!(
            results.as_slice(),
            [NodeUpdateResult::Skipped { .. }]
        ));
    });
}

#[test]
fn a_restart_without_confirmation_cannot_replay_or_report_success() {
    let fixture = Fixture::new();
    user_image(&fixture, Some(IMAGE_USER));
    block_on(async {
        let owner = fixture.open().await;
        let vm = owner
            .create(online(NAME, Some(Policy::offline())))
            .await
            .unwrap();
        let id = vm.record.id;
        let binding = enroll(&fixture, &vm);
        owner.stop(NAME, None).await.unwrap();
        owner.start(NAME, None).await.unwrap();
        let reviewed = owner.lifecycle(id).await.unwrap();
        let mut store = ComputerStore::open(&fixture.state).unwrap();
        let pending = store
            .claim_node_restart(
                &reviewed,
                &binding,
                reviewed.revision,
                ARCHIVE,
                now_millis(),
            )
            .unwrap()
            .unwrap();
        assert!(
            owner
                .restart_node(id, reviewed.revision, ARCHIVE, |_, _| true)
                .await
                .is_err()
        );
        assert_eq!(fixture.backend.node_installs().len(), 1);
        store.revoke_node(&pending).unwrap();
        assert!(
            store
                .verify_node_restart(&pending, reviewed.boot, now_millis())
                .is_err()
        );
    });
}

/// A firewall change saves its policy, then installs and confirms it, all under the computer's
/// lock.
#[test]
fn a_node_check_waits_for_a_firewall_change_to_end() {
    let mut fixture = Fixture::new();
    fixture.backend = Arc::new(FakeBackend::with_capacity_lock(
        fixture.state.path().join(CAPACITY_LOCK),
    ));
    user_image(&fixture, Some(IMAGE_USER));
    block_on(async {
        let owner = fixture.open().await;
        let other = fixture.open().await;
        let vm = owner
            .create(online(NAME, Some(Policy::offline())))
            .await
            .unwrap();
        let (id, boot) = (vm.record.id, vm.lifecycle.boot);
        let binding = enroll(&fixture, &vm);
        let mut store = ComputerStore::open(&fixture.state).unwrap();
        let mut unconfirmed = |policy: &Policy| {
            let revision = store.firewall(id).unwrap().unwrap().revision;
            let source = FirewallSource::Own(policy.to_json().unwrap());
            store.set_firewall(id, revision, &source).unwrap()
        };

        let changing = other.operation_lock(id, NAME).await.unwrap();
        let policy = Policy::internet();
        let revision = unconfirmed(&policy);
        let mut check = Box::pin(owner.check_node_boot(NAME, &binding, boot));
        assert!(timeout(STILL_CHANGING, &mut check).await.is_err());
        fixture
            .backend
            .replace_policy(NAME, &policy, None)
            .await
            .unwrap();
        other.confirm_policy(id, boot, revision).await.unwrap();
        drop(changing);
        check.await.unwrap();

        unconfirmed(&Policy::offline());
        let unlocked = owner.check_node_boot(NAME, &binding, boot);
        assert!(timeout(CHANGE_LIMIT, unlocked).await.unwrap().is_err());
        let _stuck = other.operation_lock(id, NAME).await.unwrap();
        pause();
        assert!(owner.check_node_boot(NAME, &binding, boot).await.is_err());
    });
}

#[test]
fn node_work_and_package_upgrades_exclude_each_other_across_processes() {
    let mut fixture = Fixture::new();
    fixture.backend = Arc::new(FakeBackend::with_capacity_lock(
        fixture.state.path().join(CAPACITY_LOCK),
    ));
    user_image(&fixture, Some(IMAGE_USER));
    ubuntu(&fixture, MIRRORS, 0);
    block_on(async {
        let owner = fixture.open().await;
        let other = fixture.open().await;
        let vm = owner
            .create(online(NAME, Some(Policy::offline())))
            .await
            .unwrap();
        let id = vm.record.id;
        let boot = vm.lifecycle.boot;
        let binding = enroll(&fixture, &vm);
        let changing = other.operation_lock(id, NAME).await.unwrap();
        assert!(matches!(
            owner.access(NAME, Some(&id)).await,
            Err(RegistryError::Busy(_))
        ));
        owner.check_node_boot(NAME, &binding, boot).await.unwrap();
        drop(changing);
        let turn = owner.begin_node_work(&binding, boot).await.unwrap();
        let job = other.begin_node_work(&binding, boot).await.unwrap();
        drop(turn);
        assert!(
            !owner
                .stop_if_idle(NAME, id, u64::MAX, || false)
                .await
                .unwrap()
        );
        assert!(matches!(
            update(&owner, &[NAME]).await.1.as_slice(),
            [UpdateResult::Failed { .. }]
        ));
        drop(job);
        let maintenance = owner.work_lock(id, NAME, true).await.unwrap();
        assert!(matches!(
            other.begin_node_work(&binding, boot).await,
            Err(RegistryError::Busy(_))
        ));
        drop(maintenance);
        assert_eq!(update(&other, &[NAME]).await.1, [UpdateResult::Updated]);
        owner.stop(NAME, None).await.unwrap();
        owner
            .start_checked(
                NAME,
                Some(&id),
                Some(boot),
                None,
                None,
                BootPurpose::Maintenance,
            )
            .await
            .unwrap();
        assert!(other.begin_node_work(&binding, boot + 1).await.is_err());
        assert_eq!(fixture.backend.node_disks(NAME), None);
        assert!(fixture.backend.node_installs().is_empty());
        owner.stop(NAME, None).await.unwrap();
        owner.start(NAME, None).await.unwrap();
        assert_eq!(fixture.backend.node_disks(NAME), Some(id));
        assert!(other.begin_node_work(&binding, boot).await.is_err());
        assert!(other.begin_node_work(&binding, boot + 2).await.is_ok());
        ComputerStore::open(&fixture.state)
            .unwrap()
            .revoke_node(&binding)
            .unwrap();
        assert!(other.begin_node_work(&binding, boot + 2).await.is_err());
        owner.stop(NAME, None).await.unwrap();
        owner.start(NAME, None).await.unwrap();
        assert_eq!(fixture.backend.node_disks(NAME), None);
        assert_eq!(
            fixture.backend.node_installs(),
            [(id, IMAGE_USER.to_owned(), ARCHIVE)]
        );
    });
}

#[test_case(None; "no_account")]
#[test_case(Some("root"); "root")]
#[test_case(Some("guest"); "unsupported_account")]
fn a_stale_enrollment_cannot_attach_disks_to_an_unsupported_image(user: Option<&str>) {
    let fixture = Fixture::new();
    user_image(&fixture, user);
    block_on(async {
        let computers = fixture.open().await;
        let vm = computers
            .create(online(NAME, Some(Policy::offline())))
            .await
            .unwrap();
        let binding = enroll(&fixture, &vm);
        computers.stop(NAME, None).await.unwrap();
        computers.start(NAME, None).await.unwrap();
        assert!(running(&computers, NAME).await);
        assert!(
            computers
                .begin_node_work(&binding, vm.lifecycle.boot + 1)
                .await
                .is_err()
        );
        assert!(fixture.backend.node_disks(NAME).is_none());
        assert!(fixture.backend.node_installs().is_empty());
    });
}

#[test_case(false; "reconcile_running")]
#[test_case(true; "restart_stopped")]
fn interrupted_mirror_access_never_becomes_a_permanent_rule(restart: bool) {
    let fixture = Fixture::new();
    user_image(&fixture, Some(IMAGE_USER));
    block_on(async {
        let owner = fixture.open().await;
        let policy = Policy::from_presets("github@1").unwrap();
        let vm = owner
            .create(online(NAME, Some(policy.clone())))
            .await
            .unwrap();
        let id = vm.record.id;
        let boot = vm.lifecycle.boot;
        let binding = enroll(&fixture, &vm);
        let maintenance = owner.work_lock(id, NAME, true).await.unwrap();
        let mirrors = update_access(Some("ubuntu"), &[]).unwrap();
        let saved = owner.stored_firewall(id).await.unwrap().unwrap();
        owner
            .open_mirrors(id, boot, &saved, &mirrors)
            .await
            .unwrap()
            .unwrap();
        let other = fixture.open().await;
        assert!(!other.reconcile_firewall(&vm).await.unwrap());
        assert_ne!(fixture.backend.enforced_policy(NAME), Some(policy.clone()));
        assert_eq!(saved_policy(&other, NAME).await, policy);
        drop(maintenance);
        drop(owner);
        assert!(other.begin_node_work(&binding, boot).await.is_err());
        if restart {
            other.stop(NAME, None).await.unwrap();
            other.start(NAME, None).await.unwrap();
        } else {
            assert!(other.reconcile_firewall(&vm).await.unwrap());
        }
        assert_eq!(fixture.backend.enforced_policy(NAME), Some(policy));
        assert!(
            other
                .begin_node_work(&binding, boot + u64::from(restart))
                .await
                .is_ok()
        );
    });
}

#[test]
fn restoring_mirrors_does_not_undo_an_emergency_block() {
    let fixture = Fixture::new();
    block_on(async {
        let owner = fixture.open().await;
        let github = Policy::from_presets("github@1").unwrap();
        let vm = owner.create(online(NAME, Some(github))).await.unwrap();
        let id = vm.record.id;
        let boot = vm.lifecycle.boot;
        let mirrors = update_access(Some("ubuntu"), &[]).unwrap();
        let saved = owner.stored_firewall(id).await.unwrap().unwrap();
        let revision = owner
            .open_mirrors(id, boot, &saved, &mirrors)
            .await
            .unwrap()
            .unwrap();
        let target = FirewallTarget { id, boot, revision };
        owner
            .firewall_action(FirewallAction::Block { target })
            .await
            .unwrap();
        owner.restore_firewall(id, boot, revision).await.unwrap();
        assert!(
            owner
                .open_mirrors(id, boot, &saved, &mirrors)
                .await
                .is_err()
        );
        assert_eq!(saved_policy(&owner, NAME).await, Policy::offline());
        assert_eq!(
            fixture.backend.enforced_policy(NAME),
            Some(Policy::offline())
        );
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

#[test_case(KALI, None, Some(&[PACKAGE_HOST]); "packages_alone")]
#[test_case(KALI, Some(UPDATE_HOST), Some(&[PACKAGE_HOST, UPDATE_HOST]); "packages_and_scripts")]
#[test_case(b"\n", Some(UPDATE_HOST), Some(&[UPDATE_HOST]); "scripts_without_a_package_manager")]
#[test_case(FEDORA, Some(UPDATE_HOST), None; "packages_from_unknown_mirrors")]
fn an_update_reaches_the_hosts_its_image_names(
    system: &[u8],
    label: Option<&str>,
    reached: Option<&[&str]>,
) {
    let fixture = Fixture::new();
    fixture.backend.add_image(
        IMAGE,
        ImageInfo {
            labels: label
                .map(|hosts| (UPDATE_HOSTS_LABEL.to_owned(), hosts.to_owned()))
                .into_iter()
                .collect(),
            ..ImageInfo::default()
        },
    );
    answer(&fixture, CHECK, system, 0);
    answer(&fixture, MIRRORS, PROGRESS_LINE.as_bytes(), 0);
    block_on(async {
        let computers = fixture.open().await;
        computers
            .create(online(NAME, Some(Policy::offline())))
            .await
            .unwrap();
        let during = Mutex::new(None);
        let plan = computers
            .plan_update(Some(&[NAME.to_owned()]))
            .await
            .unwrap();
        let report = |_, report| {
            if let UpdateReport::Progress(UpdateProgress { line: Some(_), .. }) = report {
                *during.lock().unwrap() = fixture.backend.enforced_policy(NAME);
            }
        };
        let results = computers
            .update_all(&plan.targets, &report, &Cancel::never())
            .await;
        let expected = match reached {
            Some(_) => UpdateResult::Updated,
            None => UpdateResult::Skipped {
                reason: MIRRORS_BLOCKED.to_owned(),
            },
        };
        assert_eq!(results, [expected]);
        let during = during.into_inner().unwrap().map(|policy| {
            let mut hosts: Vec<String> = policy
                .rules
                .into_iter()
                .map(|rule| rule.destination)
                .collect();
            hosts.dedup();
            hosts
        });
        assert_eq!(
            during.as_deref(),
            reached
                .map(|hosts| hosts
                    .iter()
                    .map(|host| (*host).to_owned())
                    .collect::<Vec<_>>())
                .as_deref()
        );
        assert_eq!(
            fixture.backend.enforced_policy(NAME),
            Some(Policy::offline())
        );
    });
}

#[test_case(0, UpdateResult::Updated; "changed")]
#[test_case(UNCHANGED_EXIT, UpdateResult::UpToDate; "unchanged")]
fn warnings_are_kept_beside_the_result_up_to_a_limit(code: i32, expected: UpdateResult) {
    let fixture = Fixture::new();
    let warning = format!("{WARNING_PREFIX}{SCRIPT_FAILED}\n");
    let output = format!("{warning}{PROGRESS_LINE}\n{}", warning.repeat(MAX_WARNINGS));
    answer(&fixture, CHECK, UBUNTU, 0);
    answer(&fixture, DIRECT, output.as_bytes(), code);
    block_on(async {
        let computers = fixture.open().await;
        computers
            .create(online(NAME, Some(Policy::internet())))
            .await
            .unwrap();
        let warnings = Mutex::new(Vec::new());
        let plan = computers
            .plan_update(Some(&[NAME.to_owned()]))
            .await
            .unwrap();
        let report = |_, report| {
            if let UpdateReport::Warning(warning) = report {
                warnings.lock().unwrap().push(warning);
            }
        };
        let results = computers
            .update_all(&plan.targets, &report, &Cancel::never())
            .await;
        assert_eq!(results, [expected]);
        let warnings = warnings.into_inner().unwrap();
        assert_eq!(warnings.len(), MAX_WARNINGS);
        assert_eq!(warnings[1], [SCRIPT_FAILED; 2].join("\n"));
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
        let binding = enroll(&fixture, &follower);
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
        assert!(fixture.backend.node_installs().is_empty());
        assert!(
            fixture
                .backend
                .launches()
                .iter()
                .all(|launch| launch.node.is_none())
        );
        let restarted = computers.restart_followers(template).await.unwrap();
        assert_eq!(
            fixture.backend.node_installs(),
            [(binding.computer, IMAGE_USER.to_owned(), ARCHIVE)]
        );
        assert_eq!(
            fixture.backend.launches().last().unwrap().node,
            Some((binding.computer, NodeTransport::Vsock))
        );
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

#[test]
fn an_upgrade_whose_output_never_ends_loses_its_access() {
    let fixture = Fixture::new();
    answer(&fixture, CHECK, KALI, 0);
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
        computers
            .create(online(NAME, Some(Policy::offline())))
            .await
            .unwrap();
        let plan = computers
            .plan_update(Some(&[NAME.to_owned()]))
            .await
            .unwrap();
        let execs = fixture.backend.execs();
        let report = |_, report| {
            if let UpdateReport::Progress(UpdateProgress { line: Some(_), .. }) = report {
                assert_ne!(
                    fixture.backend.enforced_policy(NAME),
                    Some(Policy::offline())
                );
                pause();
            }
        };
        let results = computers
            .update_all(&plan.targets, &report, &Cancel::never())
            .await;
        let error = RegistryError::Invalid(NEVER_ENDED.to_owned()).to_string();
        assert_eq!(results, [UpdateResult::Failed { error }]);
        assert_eq!(fixture.backend.kills(), 1);
        assert_eq!(
            fixture.backend.execs() - execs,
            [CHECK, MIRRORS, STOP].len()
        );
        assert_eq!(
            fixture.backend.enforced_policy(NAME),
            Some(Policy::offline())
        );
        assert!(running(&computers, NAME).await);
    });
}
