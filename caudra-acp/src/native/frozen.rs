//! The native channel's frames and control RPC as native v1 records them: `wire-v1.json` holds
//! one sample of every variant of every type the channel carries beside the session's frames,
//! the workflow and automation contracts it carries unchanged among them, and each must read
//! back as it is written. Until a release ships the native channel, a change updates them in
//! place. From then on it moves `NATIVE_PROTOCOL_VERSION`.

use caudra_agent::native::frozen::{assert_every_variant, assert_frozen_version, read_back};
use caudra_automation::request::{AutomationError, AutomationRequest, AutomationResponse};
use caudra_workflow::{WorkflowError, WorkflowRequest, WorkflowResponse};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use strum::VariantNames;
use test_case::test_case;

use super::channel::WireChannelFrame;
use super::rpc::{
    WireAgentCommand, WireAsideAdmission, WireAsideKind, WireAsideRefusal, WireAutomationSignal,
    WireAutopilotRequest, WireCancelOutcome, WireChunk, WireControlError, WireDocument,
    WireGoalAdmission, WireHold, WireInvalid, WireMcpCommand, WireOperation, WireOperationStatus,
    WireOutcome, WirePermissionAnswer, WireQuery, WireQueryAnswer, WireQueueOutcome,
    WireQueueRefusal, WireRead, WireReply, WireRequest, WireRestoreMode, WireRestoreOutcome,
    WireRestoreRefusal, WireRowGrant, WireTaskGuideState, WireTaskOperation, WireTaskSwitched,
    WireTaskTarget, WireTransition,
};

const FROZEN: &str = include_str!("wire-v1.json");
const TAG_FIELDS: [&str; 2] = ["type", "kind"];
const CONTRACT_TAG: &str = "kind";
/// A variant no contract names, whose refusal lists the ones it does.
const UNNAMED: &str = "\u{0}";
const NAMES_ITS_VARIANTS: &str = "a contract refuses a variant it does not name";

/// The variant `sample` names: its tag field, the key it is the value of, or itself.
fn variant(sample: &Value) -> Option<&str> {
    match sample {
        Value::String(name) => Some(name),
        Value::Object(fields) => TAG_FIELDS
            .iter()
            .find_map(|tag| fields.get(*tag)?.as_str())
            .or_else(|| fields.keys().next().map(String::as_str)),
        _ => None,
    }
}

fn every_variant<T: Serialize + DeserializeOwned + VariantNames>(name: &str) {
    assert_every_variant(name, read_back::<T>(FROZEN, name, variant), T::VARIANTS);
}

/// Every variant a contract serde reads by its `kind` names, as the refusal of an unnamed one
/// lists them: the contract derives no list of its own.
fn contract_variants<T: DeserializeOwned>() -> Vec<String> {
    let refusal = serde_json::from_value::<T>(json!({ CONTRACT_TAG: UNNAMED }))
        .err()
        .expect(NAMES_ITS_VARIANTS)
        .to_string();
    refusal
        .split('`')
        .skip(3)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

fn every_contract_variant<T: Serialize + DeserializeOwned>(name: &str) {
    let variants = contract_variants::<T>();
    let variants: Vec<&str> = variants.iter().map(String::as_str).collect();
    assert_every_variant(name, read_back::<T>(FROZEN, name, variant), &variants);
}

fn reads_back<T: Serialize + DeserializeOwned>(name: &str) {
    read_back::<T>(FROZEN, name, variant);
}

#[test]
fn the_frozen_samples_are_this_versions() {
    assert_frozen_version();
}

#[test_case(every_variant::<WireChannelFrame>, "WireChannelFrame" ; "wire_channel_frame")]
#[test_case(reads_back::<WireRequest>, "WireRequest" ; "wire_request")]
#[test_case(reads_back::<WireReply>, "WireReply" ; "wire_reply")]
#[test_case(every_variant::<WireOperation>, "WireOperation" ; "wire_operation")]
#[test_case(every_variant::<WireOutcome>, "WireOutcome" ; "wire_outcome")]
#[test_case(every_variant::<WireControlError>, "WireControlError" ; "wire_control_error")]
#[test_case(every_variant::<WireInvalid>, "WireInvalid" ; "wire_invalid")]
#[test_case(every_variant::<WireRead>, "WireRead" ; "wire_read")]
#[test_case(every_variant::<WireChunk>, "WireChunk" ; "wire_chunk")]
#[test_case(every_variant::<WireHold>, "WireHold" ; "wire_hold")]
#[test_case(every_variant::<WireRestoreMode>, "WireRestoreMode" ; "wire_restore_mode")]
#[test_case(every_variant::<WireTransition>, "WireTransition" ; "wire_transition")]
#[test_case(every_variant::<WireAsideKind>, "WireAsideKind" ; "wire_aside_kind")]
#[test_case(every_variant::<WireAutopilotRequest>, "WireAutopilotRequest" ; "wire_autopilot_request")]
#[test_case(every_variant::<WireAgentCommand>, "WireAgentCommand" ; "wire_agent_command")]
#[test_case(every_variant::<WireMcpCommand>, "WireMcpCommand" ; "wire_mcp_command")]
#[test_case(every_variant::<WireAutomationSignal>, "WireAutomationSignal" ; "wire_automation_signal")]
#[test_case(every_variant::<WireQuery>, "WireQuery" ; "wire_query")]
#[test_case(every_variant::<WireQueryAnswer>, "WireQueryAnswer" ; "wire_query_answer")]
#[test_case(every_variant::<WireOperationStatus>, "WireOperationStatus" ; "wire_operation_status")]
#[test_case(every_variant::<WireRestoreOutcome>, "WireRestoreOutcome" ; "wire_restore_outcome")]
#[test_case(every_variant::<WireRestoreRefusal>, "WireRestoreRefusal" ; "wire_restore_refusal")]
#[test_case(every_variant::<WireAsideAdmission>, "WireAsideAdmission" ; "wire_aside_admission")]
#[test_case(every_variant::<WireAsideRefusal>, "WireAsideRefusal" ; "wire_aside_refusal")]
#[test_case(every_variant::<WireGoalAdmission>, "WireGoalAdmission" ; "wire_goal_admission")]
#[test_case(every_variant::<WireQueueRefusal>, "WireQueueRefusal" ; "wire_queue_refusal")]
#[test_case(every_variant::<WireQueueOutcome>, "WireQueueOutcome" ; "wire_queue_outcome")]
#[test_case(every_variant::<WireTaskGuideState>, "WireTaskGuideState" ; "wire_task_guide_state")]
#[test_case(every_variant::<WireTaskSwitched>, "WireTaskSwitched" ; "wire_task_switched")]
#[test_case(every_variant::<WireCancelOutcome>, "WireCancelOutcome" ; "wire_cancel_outcome")]
#[test_case(reads_back::<WireDocument>, "WireDocument" ; "wire_document")]
#[test_case(reads_back::<WireTaskTarget>, "WireTaskTarget" ; "wire_task_target")]
#[test_case(every_variant::<WireTaskOperation>, "WireTaskOperation" ; "wire_task_operation")]
#[test_case(every_variant::<WirePermissionAnswer>, "WirePermissionAnswer" ; "wire_permission_answer")]
#[test_case(every_variant::<WireRowGrant>, "WireRowGrant" ; "wire_row_grant")]
#[test_case(every_contract_variant::<WorkflowRequest>, "WorkflowRequest" ; "workflow_request")]
#[test_case(every_contract_variant::<WorkflowResponse>, "WorkflowResponse" ; "workflow_response")]
#[test_case(every_contract_variant::<WorkflowError>, "WorkflowError" ; "workflow_error")]
#[test_case(every_contract_variant::<AutomationRequest>, "AutomationRequest" ; "automation_request")]
#[test_case(every_contract_variant::<AutomationResponse>, "AutomationResponse" ; "automation_response")]
#[test_case(every_contract_variant::<AutomationError>, "AutomationError" ; "automation_error")]
fn every_sample_reads_back_as_frozen(frozen: fn(&str), name: &str) {
    frozen(name);
}
