//! Each crate's `wire-v1.json` holds one sample of every variant of every type it puts on the
//! native wire, and each must read back as it is written. Until a release ships the native
//! channel, a wire change updates these samples in place. From then on it moves
//! [`NATIVE_PROTOCOL_VERSION`] and records the new version's samples beside these.

use std::collections::BTreeSet;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::NATIVE_PROTOCOL_VERSION;

/// The version the recorded samples are of.
pub const FROZEN_VERSION: u32 = 2;
pub const MOVE_THE_VERSION: &str = "the native wire changed: update its samples, or move NATIVE_PROTOCOL_VERSION once a release shipped it";

/// Fails once [`NATIVE_PROTOCOL_VERSION`] moved past the recorded samples.
pub fn assert_frozen_version() {
    assert_eq!(
        NATIVE_PROTOCOL_VERSION, FROZEN_VERSION,
        "record the samples of native v{NATIVE_PROTOCOL_VERSION} and freeze them"
    );
}

/// Reads every sample of `name` in `frozen` as `T` and writes it back, answering the variant
/// `variant` finds each one names.
pub fn read_back<T: Serialize + DeserializeOwned>(
    frozen: &str,
    name: &str,
    variant: impl Fn(&Value) -> Option<&str>,
) -> BTreeSet<String> {
    let frozen: Value = serde_json::from_str(frozen).expect("the frozen samples are JSON");
    let samples = frozen[name]
        .as_array()
        .unwrap_or_else(|| panic!("no frozen samples of {name}"));
    samples
        .iter()
        .map(|sample| {
            let read: T = serde_json::from_str(&sample.to_string()).unwrap_or_else(|error| {
                panic!("{MOVE_THE_VERSION}: {name} reads {sample}: {error}")
            });
            let written = serde_json::to_value(&read).expect("a sample writes");
            assert_eq!(
                &written, sample,
                "{MOVE_THE_VERSION}: {name} writes it back"
            );
            variant(sample).unwrap_or_default().to_owned()
        })
        .collect()
}

/// Fails unless the samples of `name` name every one of `variants`.
pub fn assert_every_variant(name: &str, sampled: BTreeSet<String>, variants: &[&str]) {
    let known: BTreeSet<String> = variants.iter().map(|&variant| variant.to_owned()).collect();
    assert_eq!(sampled, known, "{MOVE_THE_VERSION}: {name}'s variants");
}

#[cfg(test)]
mod tests {
    use caudra_storage::usage_ledger::LedgerPurpose;
    use strum::VariantNames;
    use test_case::test_case;

    use super::super::buffer::{WireBufferChange, WireBufferUpdate};
    use super::super::directory::{WireBlockKind, WireDirectory, WirePaneState};
    use super::super::goal::WireGoalSections;
    use super::super::hooks::WireHooks;
    use super::super::mcp::{WireMcp, WireMcpStatus};
    use super::super::peer::{
        WireMessageChannel, WirePeerAnswer, WirePeerCommand, WirePeerDecision,
        WirePeerDecisionResult, WirePeerFrame, WirePeerRead, WirePolicyHold, WireWorkAction,
        WireWorkPause,
    };
    use super::super::report::{WireTabReport, WireTabReportFrame};
    use super::super::snapshot::{
        WireBoundaryFrame, WireQueueDelivery, WireQueueLane, WireQueueListing, WireQueuedMode,
    };
    use super::super::stream::WireFrameRef;
    use super::super::tasks::WireTaskSections;
    use super::super::{Project, WireEvent, WireFrame, WireLedgerPurpose};
    use super::*;

    const FROZEN: &str = include_str!("wire-v1.json");
    const V2: &str = include_str!("wire-v2.json");
    const RETIRED_HOST_SECTIONS: &str =
        r#"{"queue_generation": 7, "task_epoch": 3, "btw_ready": true}"#;
    const RETIRED_PEER_SECTION: &str = r#"{"peer": {"registration": {"session_id": "CgvcNK4trPyzzTFvaHx9k",
        "name": "Fix the parser", "cwd": "/work/project", "mode": "Build", "permission_mode": "ask",
        "inbound": "accept", "blocked": false, "busy": false}, "controls": null}}"#;
    const RETIRED_RESTORED_SECTIONS: &str = r#"{
        "work": {"jobs": [], "shells": [], "transcript_lengths": {"task-1": 1},
            "dangling": {"task-1": [{"call_id": "call-2", "tool": "bash", "input": {}}]},
            "recovered": ["task-1"], "code_runs": [], "code_reports": []},
        "dangling": [{"call_id": "call-1", "tool": "bash", "input": {}}],
        "resumes": true
    }"#;
    const STALE_HOST_REFUSED: &str =
        "a snapshot from a v1 host that still sends the retired sections must read";
    const RETIRED_KEPT: &str = "a reader must drop the retired sections a stale host sends";

    #[test]
    fn the_frozen_samples_are_this_versions() {
        assert_frozen_version();
    }

    #[test]
    fn every_event_reads_back_as_frozen() {
        let sampled = [FROZEN, V2]
            .into_iter()
            .flat_map(|samples| {
                read_back::<WireFrame>(samples, "WireFrame", |frame| {
                    frame.pointer("/envelope/event/type")?.as_str()
                })
            })
            .collect();
        assert_every_variant("WireEvent", sampled, WireEvent::VARIANTS);
    }

    #[test]
    fn every_ledger_purpose_reads_back_as_frozen() {
        let sampled = read_back::<WireLedgerPurpose>(V2, "WireLedgerPurpose", Value::as_str);
        assert_every_variant("WireLedgerPurpose", sampled, WireLedgerPurpose::VARIANTS);
    }

    #[test_case(LedgerPurpose::Embedding, WireLedgerPurpose::Decision ; "embedding")]
    #[test_case(LedgerPurpose::Structured, WireLedgerPurpose::Extract ; "structured")]
    fn a_newer_ledger_purpose_crosses_v2_as_a_known_one(
        purpose: LedgerPurpose,
        wire: WireLedgerPurpose,
    ) {
        assert_eq!(purpose.project(), wire);
    }

    #[test]
    fn every_tab_report_reads_back_as_frozen() {
        let sampled = read_back::<WireTabReportFrame>(FROZEN, "WireTabReportFrame", |frame| {
            frame.pointer("/report/report")?.as_str()
        });
        assert_every_variant("WireTabReport", sampled, WireTabReport::VARIANTS);
    }

    #[test]
    fn a_boundary_frame_reads_back_as_frozen() {
        read_back::<WireBoundaryFrame>(FROZEN, "WireBoundaryFrame", |_| None);
    }

    #[test]
    fn a_boundary_frame_with_the_retired_host_sections_still_reads() {
        let frozen: Value = serde_json::from_str(FROZEN).unwrap();
        let sample = &frozen["WireBoundaryFrame"][0];
        let mut stale = sample.clone();
        for (pointer, retired) in [
            ("/snapshot/host", RETIRED_HOST_SECTIONS),
            ("/snapshot/host", RETIRED_PEER_SECTION),
            ("/snapshot/host/restored", RETIRED_RESTORED_SECTIONS),
        ] {
            let Value::Object(retired) = serde_json::from_str(retired).unwrap() else {
                panic!("the retired sections are an object");
            };
            stale
                .pointer_mut(pointer)
                .and_then(Value::as_object_mut)
                .expect("the sample carries the section")
                .extend(retired);
        }

        let read: WireBoundaryFrame = serde_json::from_value(stale).expect(STALE_HOST_REFUSED);

        assert_eq!(
            &serde_json::to_value(read).unwrap(),
            sample,
            "{RETIRED_KEPT}"
        );
    }

    #[test]
    fn the_goal_sections_read_back_as_frozen() {
        read_back::<WireGoalSections>(FROZEN, "WireGoalSections", |_| None);
    }

    #[test]
    fn the_task_sections_read_back_as_frozen() {
        read_back::<WireTaskSections>(FROZEN, "WireTaskSections", |_| None);
    }

    #[test]
    fn the_hooks_read_back_as_frozen() {
        read_back::<WireHooks>(FROZEN, "WireHooks", |_| None);
    }

    #[test]
    fn every_mcp_server_status_reads_back_as_frozen() {
        let frozen: Value = serde_json::from_str(FROZEN).unwrap();
        read_back::<WireMcp>(FROZEN, "WireMcp", |_| None);
        let sampled = frozen["WireMcp"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|sample| sample["servers"].as_array().into_iter().flatten())
            .filter_map(|server| match &server["status"] {
                Value::String(status) => Some(status.clone()),
                Value::Object(status) => status.keys().next().cloned(),
                _ => None,
            })
            .collect();
        assert_every_variant("WireMcpStatus", sampled, WireMcpStatus::VARIANTS);
    }

    #[test]
    fn every_buffer_change_reads_back_as_frozen() {
        let sampled = read_back::<WireBufferUpdate>(FROZEN, "WireBufferUpdate", |update| {
            update["change"]
                .as_object()?
                .keys()
                .next()
                .map(String::as_str)
        });
        assert_every_variant("WireBufferChange", sampled, WireBufferChange::VARIANTS);
    }

    /// Each value of `field` in the samples of `name` that `samples` reach.
    fn sampled_values<'a>(
        frozen: &'a Value,
        name: &str,
        samples: impl Fn(&'a Value) -> Vec<&'a Value>,
    ) -> BTreeSet<String> {
        frozen[name]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(samples)
            .filter_map(|value| value.as_str().map(str::to_owned))
            .collect()
    }

    #[test]
    fn every_peer_frame_reads_back_as_frozen() {
        let frozen: Value = serde_json::from_str(FROZEN).unwrap();
        read_back::<WirePeerFrame>(FROZEN, "WirePeerFrame", |_| None);
        let pauses = sampled_values(&frozen, "WirePeerFrame", |frame| {
            frame["reports"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|report| &report["pause"])
                .collect()
        });
        assert_every_variant("WireWorkPause", pauses, WireWorkPause::VARIANTS);
    }

    #[test]
    fn every_peer_read_reads_back_as_frozen() {
        let frozen: Value = serde_json::from_str(FROZEN).unwrap();
        let sampled =
            read_back::<WirePeerRead>(FROZEN, "WirePeerRead", |read| read["type"].as_str());
        assert_every_variant("WirePeerRead", sampled, WirePeerRead::VARIANTS);
        let channels = sampled_values(&frozen, "WirePeerRead", |read| {
            vec![&read["channel"]["type"]]
        });
        assert_every_variant("WireMessageChannel", channels, WireMessageChannel::VARIANTS);
    }

    #[test]
    fn every_peer_answer_reads_back_as_frozen() {
        let frozen: Value = serde_json::from_str(FROZEN).unwrap();
        let sampled =
            read_back::<WirePeerAnswer>(FROZEN, "WirePeerAnswer", |answer| answer["type"].as_str());
        assert_every_variant("WirePeerAnswer", sampled, WirePeerAnswer::VARIANTS);
        let holds = sampled_values(&frozen, "WirePeerAnswer", |answer| {
            answer["skipped"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|skipped| &skipped["hold"])
                .collect()
        });
        assert_every_variant("WirePolicyHold", holds, WirePolicyHold::VARIANTS);
        let results = sampled_values(&frozen, "WirePeerAnswer", |answer| vec![&answer["result"]]);
        assert_every_variant(
            "WirePeerDecisionResult",
            results,
            WirePeerDecisionResult::VARIANTS,
        );
    }

    #[test]
    fn every_peer_command_reads_back_as_frozen() {
        let frozen: Value = serde_json::from_str(FROZEN).unwrap();
        let sampled = read_back::<WirePeerCommand>(FROZEN, "WirePeerCommand", |command| {
            command["type"].as_str()
        });
        assert_every_variant("WirePeerCommand", sampled, WirePeerCommand::VARIANTS);
        let decisions = sampled_values(&frozen, "WirePeerCommand", |command| {
            vec![&command["decision"]]
        });
        assert_every_variant("WirePeerDecision", decisions, WirePeerDecision::VARIANTS);
        let actions = sampled_values(&frozen, "WirePeerCommand", |command| {
            vec![&command["action"]]
        });
        assert_every_variant("WireWorkAction", actions, WireWorkAction::VARIANTS);
    }

    #[test]
    fn every_directory_state_reads_back_as_frozen() {
        let frozen: Value = serde_json::from_str(FROZEN).unwrap();
        read_back::<WireDirectory>(FROZEN, "WireDirectory", |_| None);
        let states: Vec<&Value> = frozen["WireDirectory"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|directory| directory["nodes"].as_array().into_iter().flatten())
            .flat_map(|node| node["sessions"].as_array().into_iter().flatten())
            .map(|session| &session["state"])
            .collect();
        let sampled = states
            .iter()
            .filter_map(|state| match state {
                Value::String(state) => Some(state.clone()),
                Value::Object(state) => state.keys().next().cloned(),
                _ => None,
            })
            .collect();
        assert_every_variant("WirePaneState", sampled, WirePaneState::VARIANTS);
        let kinds = states
            .iter()
            .filter_map(|state| state["blocked"].as_str().map(str::to_owned))
            .collect();
        assert_every_variant("WireBlockKind", kinds, WireBlockKind::VARIANTS);
    }

    #[test]
    fn every_queue_entry_reads_back_as_frozen() {
        let frozen: Value = serde_json::from_str(FROZEN).unwrap();
        let deliveries = read_back::<WireQueueListing>(FROZEN, "WireQueueListing", |listing| {
            listing["delivery"].as_str()
        });
        assert_every_variant("WireQueueDelivery", deliveries, WireQueueDelivery::VARIANTS);
        fn entries<'a>(listing: &'a Value, field: &str) -> Vec<&'a Value> {
            listing["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|entry| &entry[field])
                .collect()
        }
        let lanes = sampled_values(&frozen, "WireQueueListing", |listing| {
            entries(listing, "lane")
        });
        assert_every_variant("WireQueueLane", lanes, WireQueueLane::VARIANTS);
        let modes = sampled_values(&frozen, "WireQueueListing", |listing| {
            entries(listing, "mode")
        });
        assert_every_variant("WireQueuedMode", modes, WireQueuedMode::VARIANTS);
    }

    #[test]
    fn a_frame_ref_reads_back_as_frozen() {
        read_back::<WireFrameRef>(FROZEN, "WireFrameRef", |_| None);
    }
}
