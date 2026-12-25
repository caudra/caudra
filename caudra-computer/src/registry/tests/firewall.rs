use std::io::{self, Read};
use std::sync::Arc;

use bytes::Bytes;
use caudra_config::computers::ComputerNetwork;
use caudra_storage::computers::{ComputerStore, FirewallSource, Intent, LifecycleError};
use caudra_storage::id::HubFirewallProfileId;
use futures_util::stream;
use serde_json::{Value, from_value};
use test_case::test_case;

use super::{CAPACITY_LOCK, Fixture, IMAGE, NAME, OTHER, block_on, claimed, request};
use crate::fake::{FakeBackend, PolicyFailure};
use crate::firewall::Policy;
use crate::registry::network::{UNKNOWN_PRESET, WRONG_DIGEST};
use crate::registry::transfer::{ExportSource, FirewallBinding};
use crate::registry::{
    Computer, Computers, CreateRequest, FirewallAction, FirewallTarget, HubProfile, MirrorOutcome,
    MirrorReport, RegistryError, UnreadHubProfile,
};

const PROFILE: &str = "packages";
const LIVE: &str = "live";
const UNKNOWN: &str = "unknown";
const BUSY: &str = "busy";
const INITIAL: u64 = 1;
const HUB: &str = "node_hub";
const TENURE: &str = "tenure";
const HUB_SOURCE: &str = "hub";
const DETACHED_SOURCE: &str = "detached";
const UNREAD_REASON: &str = "unknown field `quota`";
const SESSION: &str = "session";
const DENIED: &str = "example.com";

fn target(computer: &Computer, revision: u64) -> FirewallTarget {
    FirewallTarget {
        id: computer.record.id,
        boot: computer.lifecycle.boot,
        revision,
    }
}

async fn online(computers: &Computers, name: &str) -> Computer {
    let mut request = request(name, IMAGE);
    request.network = Some(ComputerNetwork::Public);
    let computer = computers.create(request).await.unwrap();
    let view = computers.network_view(&computer).await.unwrap();
    assert_eq!(view["status"], LIVE);
    assert_eq!(view["revision"], INITIAL);
    computer
}

#[test]
fn image_create_installs_a_snapshot_before_boot_and_never_enables_a_disabled_device() {
    let fixture = Fixture::new();
    block_on(async {
        let computers = fixture.open().await;
        let mut create = request(NAME, IMAGE);
        let policy = Policy::from_presets("github@1+development@1").unwrap();
        create.firewall = Some(policy.clone());
        create.network = Some(ComputerNetwork::None);
        assert!(computers.create(create.clone()).await.is_err());
        assert_eq!(fixture.backend.enforced_policy(NAME), None);
        create.network = Some(ComputerNetwork::Public);
        let computer = computers.create(create).await.unwrap();
        assert_eq!(fixture.backend.enforced_policy(NAME), Some(policy.clone()));
        let view = computers.network_view(&computer).await.unwrap();
        assert_eq!(view["status"], LIVE);
        assert_eq!(
            from_value::<Policy>(view["policy"].clone()).unwrap(),
            policy
        );
        let catalog = computers
            .firewall_action(FirewallAction::List)
            .await
            .unwrap();
        assert_eq!(catalog["profiles"].as_array().unwrap().len(), 0);
        assert_eq!(catalog["presets"].as_array().unwrap().len(), 7);
    });
}

fn denying(policy: Policy) -> Policy {
    Policy {
        denied_hosts: vec![DENIED.to_owned()],
        ..policy
    }
}

/// Creates running computer [`NAME`], which reaches the internet but [`DENIED`].
async fn denied(computers: &Computers) -> Computer {
    let create = CreateRequest {
        network: Some(ComputerNetwork::Public),
        firewall: Some(denying(Policy::internet())),
        created_by: SESSION.to_owned(),
        ..request(NAME, IMAGE)
    };
    computers.create(create).await.unwrap()
}

/// An editor opened meanwhile starts from the rules of the computer, not from a guess.
#[test]
fn a_busy_computer_still_tells_its_rules() {
    let fixture = Fixture::new();
    block_on(async {
        let computers = fixture.open().await;
        let computer = denied(&computers).await;
        computers
            .begin_operation(&computer.lifecycle, Intent::Stop, None)
            .await
            .unwrap();

        let stopping = computers.get(NAME).await.unwrap();
        let view = computers.network_view(&stopping).await.unwrap();

        assert_eq!(view["status"], BUSY);
        assert_eq!(
            from_value::<Policy>(view["policy"].clone()).unwrap(),
            denying(Policy::internet())
        );
    });
}

#[test]
fn restart_preserves_denies() {
    let fixture = Fixture::new();
    block_on(async {
        let computers = fixture.open().await;
        denied(&computers).await;
        computers.stop(NAME, None).await.unwrap();

        let reopened = fixture.open().await;
        reopened.start(NAME, None).await.unwrap();
        assert_eq!(
            fixture.backend.enforced_policy(NAME),
            Some(denying(Policy::internet()))
        );

        let computer = reopened.get(NAME).await.unwrap();
        let target = target(&computer, computer.lifecycle.firewall_revision);
        reopened
            .firewall_action(FirewallAction::Block { target })
            .await
            .unwrap();
        assert_eq!(
            fixture.backend.saved_policy(NAME),
            Some(denying(Policy::offline()))
        );
    });
}

#[test]
fn a_firewall_change_cannot_cross_reviewed_dispatch() {
    let mut fixture = Fixture::new();
    fixture.backend = Arc::new(FakeBackend::with_capacity_lock(
        fixture.state.path().join(CAPACITY_LOCK),
    ));
    block_on(async {
        let computers = fixture.open().await;
        let editor = fixture.open().await;
        let computer = online(&computers, NAME).await;
        let block = || FirewallAction::Block {
            target: target(&computer, INITIAL),
        };
        let dispatch = computers.reviewed_access(&computer, INITIAL).await.unwrap();
        assert!(matches!(
            editor.firewall_action(block()).await,
            Err(RegistryError::Busy(_))
        ));
        drop(dispatch);
        editor.firewall_action(block()).await.unwrap();
        assert!(computers.reviewed_access(&computer, INITIAL).await.is_err());
        computers
            .reviewed_access(&computer, INITIAL + 1)
            .await
            .unwrap();
    });
}

#[test_case(PolicyFailure::Unconfirmed; "lost_acknowledgement")]
#[test_case(PolicyFailure::SavedOnly; "only_the_saved_policy_changed")]
#[test_case(PolicyFailure::Refused; "runtime_refused")]
fn unconfirmed_updates_fall_back_to_a_verified_block(failure: PolicyFailure) {
    let fixture = Fixture::new();
    block_on(async {
        let computers = fixture.open().await;
        let computer = online(&computers, NAME).await;
        fixture.backend.fail_next_policy(failure);
        let answer = computers
            .firewall_action(FirewallAction::Apply {
                target: target(&computer, INITIAL),
                policy: Policy::internet(),
            })
            .await
            .unwrap();
        let result = &answer["computers"][0];
        assert!(result["error"].is_string());
        assert_eq!(result["status"], LIVE);
        assert_eq!(
            result["policy"],
            serde_json::to_value(Policy::offline()).unwrap()
        );
        assert_eq!(
            fixture.backend.enforced_policy(NAME),
            Some(Policy::offline())
        );
        assert_eq!(fixture.backend.saved_policy(NAME), Some(Policy::offline()));
    });
}

#[test]
fn interrupted_grant_never_widens_access_after_a_restart() {
    let fixture = Fixture::new();
    block_on(async {
        let computers = fixture.open().await;
        let computer = online(&computers, NAME).await;
        let id = computer.record.id;
        let offline = FirewallAction::Block {
            target: target(&computer, INITIAL),
        };
        computers.firewall_action(offline).await.unwrap();
        let source = FirewallSource::Own(Policy::internet().to_json().unwrap());
        let revision = ComputerStore::open(&fixture.state)
            .unwrap()
            .set_firewall(id, INITIAL + 1, &source)
            .unwrap();
        let reopened = fixture.open().await;
        let list = reopened
            .firewall_action(FirewallAction::List)
            .await
            .unwrap();
        assert_eq!(list["computers"][0]["status"], UNKNOWN);
        let expand = FirewallAction::Apply {
            target: target(&computer, revision),
            policy: Policy::internet(),
        };
        assert!(reopened.firewall_action(expand).await.is_err());
        assert!(reopened.reconcile_firewall(&computer).await.unwrap());
        reopened.stop(NAME, Some(&id)).await.unwrap();
        reopened.start(NAME, Some(&id)).await.unwrap();
        assert_eq!(
            fixture.backend.enforced_policy(NAME),
            Some(Policy::offline())
        );
        let stale = FirewallAction::Apply {
            target: target(&computer, revision + 1),
            policy: Policy::internet(),
        };
        assert!(reopened.firewall_action(stale).await.is_err());
    });
}

#[test]
fn one_of_two_editors_wins_but_a_device_disabled_computer_stays_disabled() {
    let fixture = Fixture::new();
    block_on(async {
        let computers = fixture.open().await;
        let computer = online(&computers, NAME).await;
        let first = computers.firewall_action(FirewallAction::Block {
            target: target(&computer, INITIAL),
        });
        let second = computers.firewall_action(FirewallAction::Apply {
            target: target(&computer, INITIAL),
            policy: Policy::internet(),
        });
        let (first, second) = tokio::join!(first, second);
        assert_ne!(first.is_ok(), second.is_ok());
        let mut request = request(OTHER, IMAGE);
        request.network = Some(ComputerNetwork::None);
        let disabled = computers.create(request).await.unwrap();
        let enable = FirewallAction::Apply {
            target: target(&disabled, 0),
            policy: Policy::internet(),
        };
        assert!(computers.firewall_action(enable).await.is_err());
        assert_eq!(fixture.backend.enforced_policy(OTHER), None);
    });
}

#[test]
fn shared_edits_check_every_target_and_report_partial_failure() {
    let fixture = Fixture::new();
    block_on(async {
        let computers = fixture.open().await;
        let created = computers
            .firewall_action(FirewallAction::CreateProfile {
                name: PROFILE.to_owned(),
                policy: Policy::offline(),
            })
            .await
            .unwrap();
        let profile = from_value(created["id"].clone()).unwrap();
        let revision = created["revision"].as_u64().unwrap();
        let mut targets = Vec::new();
        for name in [NAME, OTHER] {
            let computer = online(&computers, name).await;
            computers
                .firewall_action(FirewallAction::Attach {
                    target: target(&computer, INITIAL),
                    profile,
                    revision,
                })
                .await
                .unwrap();
            targets.push(target(&computer, INITIAL + 1));
        }
        let shared = |targets| FirewallAction::UpdateProfile {
            profile,
            revision,
            targets,
            policy: Policy::internet(),
        };
        assert!(
            computers
                .firewall_action(shared(targets[..1].to_vec()))
                .await
                .is_err()
        );
        fixture.backend.fail_next_policy(PolicyFailure::Unconfirmed);
        let answer = computers.firewall_action(shared(targets)).await.unwrap();
        let results = answer["computers"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(
            results
                .iter()
                .filter(|row| row["error"].is_string())
                .count(),
            1
        );
        for row in results {
            let expected = if row["error"].is_string() {
                Policy::offline()
            } else {
                Policy::internet()
            };
            assert_eq!(
                fixture
                    .backend
                    .enforced_policy(row["name"].as_str().unwrap()),
                Some(expected)
            );
            assert_eq!(row["status"], LIVE);
        }
    });
}

fn hub_profile(id: HubFirewallProfileId, revision: u64, policy: Policy) -> HubProfile {
    HubProfile {
        id,
        name: PROFILE.to_owned(),
        revision,
        digest: policy.digest().unwrap(),
        policy,
        presets: None,
        adopt: None,
        reviewed: Vec::new(),
    }
}

fn applied(report: &MirrorReport) -> Vec<(String, String)> {
    match &report.outcome {
        MirrorOutcome::Applied { computers } => computers
            .iter()
            .map(|computer| (computer.name.clone(), computer.status.clone()))
            .collect(),
        outcome => panic!("{outcome:?}"),
    }
}

#[test]
fn a_hub_profile_edit_reaches_running_followers_live_and_a_withdrawal_keeps_the_rules() {
    let fixture = Fixture::new();
    block_on(async {
        let computers = fixture.open().await;
        let computer = online(&computers, NAME).await;
        let id = HubFirewallProfileId::generate();
        let first = computers
            .sync_hub_profiles(HUB, TENURE, &[hub_profile(id, 1, Policy::offline())], &[])
            .await
            .unwrap();
        assert_eq!(applied(&first[0]), []);
        let listed = computers
            .firewall_action(FirewallAction::List)
            .await
            .unwrap();
        let copy = &listed["profiles"][0];
        assert_eq!(copy["source"]["kind"], HUB_SOURCE);
        computers
            .firewall_action(FirewallAction::Attach {
                target: target(&computer, INITIAL),
                profile: from_value(copy["id"].clone()).unwrap(),
                revision: copy["revision"].as_u64().unwrap(),
            })
            .await
            .unwrap();
        let edit = FirewallAction::UpdateProfile {
            profile: from_value(copy["id"].clone()).unwrap(),
            revision: copy["revision"].as_u64().unwrap(),
            targets: vec![target(&computer, INITIAL + 1)],
            policy: Policy::internet(),
        };
        assert!(matches!(
            computers.firewall_action(edit).await,
            Err(RegistryError::Lifecycle(error)) if matches!(*error, LifecycleError::HubProfile(_))
        ));

        let unreviewed = computers
            .sync_hub_profiles(HUB, TENURE, &[hub_profile(id, 2, Policy::internet())], &[])
            .await
            .unwrap();
        assert!(
            matches!(&unreviewed[0].outcome, MirrorOutcome::Unreviewed { computers } if computers[0].id == computer.record.id)
        );
        assert_eq!(
            fixture.backend.enforced_policy(NAME),
            Some(Policy::offline())
        );
        let reviewed = HubProfile {
            reviewed: vec![computer.record.id],
            ..hub_profile(id, 2, Policy::internet())
        };

        let second = computers
            .sync_hub_profiles(HUB, TENURE, &[reviewed], &[])
            .await
            .unwrap();

        assert_eq!(applied(&second[0]), [(NAME.to_owned(), LIVE.to_owned())]);
        assert_eq!(
            fixture.backend.enforced_policy(NAME),
            Some(Policy::internet())
        );
        computers
            .sync_hub_profiles(HUB, TENURE, &[], &[])
            .await
            .unwrap();
        let listed = computers
            .firewall_action(FirewallAction::List)
            .await
            .unwrap();
        assert_eq!(listed["profiles"][0]["source"]["kind"], DETACHED_SOURCE);
        assert_eq!(
            fixture.backend.enforced_policy(NAME),
            Some(Policy::internet())
        );
    });
}

#[test_case(Some("github@9"), false, false => Some(format!("{UNKNOWN_PRESET} github@9")) ; "unknown_preset")]
#[test_case(None, true, false => Some(WRONG_DIGEST.to_owned()) ; "wrong_digest")]
#[test_case(None, false, true => Some(UNREAD_REASON.to_owned()) ; "unread")]
#[test_case(Some("github@1"), false, false => None ; "known_preset")]
fn a_hub_profile_this_machine_cannot_read_fails_and_keeps_the_copy(
    presets: Option<&str>,
    wrong_digest: bool,
    unread: bool,
) -> Option<String> {
    let fixture = Fixture::new();
    block_on(async {
        let computers = fixture.open().await;
        let id = HubFirewallProfileId::generate();
        computers
            .sync_hub_profiles(HUB, TENURE, &[hub_profile(id, 1, Policy::offline())], &[])
            .await
            .unwrap();
        let mut next = hub_profile(id, 2, Policy::internet());
        next.presets = presets.map(str::to_owned);
        if wrong_digest {
            next.digest = Policy::offline().digest().unwrap();
        }
        let (read, unread) = match unread {
            true => (
                Vec::new(),
                vec![UnreadHubProfile {
                    id,
                    revision: 2,
                    reason: UNREAD_REASON.to_owned(),
                }],
            ),
            false => (vec![next], Vec::new()),
        };

        let reports = computers
            .sync_hub_profiles(HUB, TENURE, &read, &unread)
            .await
            .unwrap();

        let listed = computers
            .firewall_action(FirewallAction::List)
            .await
            .unwrap();
        assert_eq!(listed["profiles"][0]["source"]["kind"], HUB_SOURCE);
        match &reports[0].outcome {
            MirrorOutcome::Failed { reason, retrying } => {
                assert!(!retrying, "{reason}");
                assert_eq!(
                    listed["profiles"][0]["policy"],
                    serde_json::to_value(Policy::offline()).unwrap()
                );
                Some(reason.clone())
            }
            MirrorOutcome::Applied { .. } | MirrorOutcome::Unreviewed { .. } => None,
        }
    })
}

/// Copies the only computer of `computers`, stopped, to `receiver` and answers the copy there.
async fn copied(computers: &Computers, receiver: &Computers) -> Computer {
    let claim = claimed(computers).await;
    let job = Some(claim.job);
    let computer = claim.source.id;
    let export = computers
        .export_for_job(
            ExportSource::Computer { computer },
            Default::default(),
            job,
            None,
        )
        .await
        .unwrap();
    let id = receiver
        .prepare_import(export.manifest.clone(), job, None)
        .await
        .unwrap()
        .import;
    for part in &export.manifest.parts {
        let (mut file, _) = computers.export_part(export.export, &part.name).unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        let body = stream::iter([Ok::<_, io::Error>(Bytes::from(bytes))]);
        receiver
            .receive_part(id, &part.name, 0..part.size, part.size, body)
            .await
            .unwrap();
    }
    receiver.finish_import(id).await.unwrap();
    receiver.adopt_import(id, NAME, job).await.unwrap();
    receiver.activate_import(id, false, job).await.unwrap();
    receiver.commit_import(id, false, job).await.unwrap();
    receiver.get(NAME).await.unwrap()
}

/// A computer that follows a hub profile's copy follows the target's copy only while it holds
/// the same rules, and otherwise takes the rules it had as its own, never wider ones.
#[test_case(Some(Policy::offline()), true ; "same_rules")]
#[test_case(Some(Policy::internet()), false ; "other_rules")]
#[test_case(None, false ; "no_copy")]
fn a_transferred_computer_follows_the_targets_copy_of_its_hub_profile(
    held: Option<Policy>,
    follows: bool,
) {
    let source = Fixture::new();
    let target_machine = Fixture::new();
    block_on(async {
        let computers = source.open().await;
        let receiver = target_machine.open().await;
        let computer = online(&computers, NAME).await;
        let id = HubFirewallProfileId::generate();
        computers
            .sync_hub_profiles(HUB, TENURE, &[hub_profile(id, 1, Policy::offline())], &[])
            .await
            .unwrap();
        let listed = computers
            .firewall_action(FirewallAction::List)
            .await
            .unwrap();
        let copy = &listed["profiles"][0];
        computers
            .firewall_action(FirewallAction::Attach {
                target: target(&computer, INITIAL),
                profile: from_value(copy["id"].clone()).unwrap(),
                revision: copy["revision"].as_u64().unwrap(),
            })
            .await
            .unwrap();
        let given: Vec<HubProfile> = held
            .map(|policy| hub_profile(id, 1, policy))
            .into_iter()
            .collect();
        receiver
            .sync_hub_profiles(HUB, TENURE, &given, &[])
            .await
            .unwrap();

        let copies = receiver.transfer_review().await.unwrap().hub_profiles;
        let mapping = computers.transfer_review().await.unwrap().computers[0]
            .firewall
            .onto(OTHER, &copies);
        let moved = copied(&computers, &receiver).await;

        assert_eq!(
            matches!(mapping.destination, FirewallBinding::HubProfile(_)),
            follows
        );
        assert_eq!(mapping.reason.is_none(), follows, "{:?}", mapping.reason);
        let view = receiver.network_view(&moved).await.unwrap();
        let held_copy = receiver
            .firewall_action(FirewallAction::List)
            .await
            .unwrap()["profiles"][0]["id"]
            .clone();
        let followed = if follows { held_copy } else { Value::Null };
        assert_eq!(view["profile"], followed, "{view}");
        assert_eq!(
            from_value::<Policy>(view["policy"].clone()).unwrap(),
            Policy::offline()
        );
    });
}
