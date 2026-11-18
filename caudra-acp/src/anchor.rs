//! The `at` a `_caudra/session/revert` or `_caudra/session/fork` names a point of the
//! conversation by, as a client shows it: a message's row by its `messageId` and role, one
//! run of its thinking, or a tool call.

use caudra_agent::session::anchor::HistoryAnchor;
use caudra_storage::id::{ItemId, MessageId};
use serde::Deserialize;

pub(crate) const MESSAGE_NEEDS_ROLE: &str = "`at` names a message with both `messageId` and `role`";
pub(crate) const PART_ONLY_FOR_THOUGHT: &str = "`part` goes only with role `thought`";
pub(crate) const THOUGHT_NEEDS_PART: &str = "role `thought` needs a `part`";
pub(crate) const ONE_TARGET: &str = "`at` names either a message or a `toolCallId`";
pub(crate) const ITEM_OR_AT: &str = "pass exactly one of `itemId` and `at`";
pub(crate) const MESSAGE_OR_AT: &str = "pass exactly one of `messageId` and `at`";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Role {
    User,
    Agent,
    Thought,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawAt {
    message_id: Option<MessageId>,
    role: Option<Role>,
    part: Option<usize>,
    tool_call_id: Option<String>,
}

/// A client's `at`, read as the anchor it names.
#[derive(Deserialize)]
#[serde(try_from = "RawAt")]
pub(crate) struct At(HistoryAnchor);

impl TryFrom<RawAt> for At {
    type Error = &'static str;

    fn try_from(raw: RawAt) -> Result<Self, Self::Error> {
        let anchor = match (raw.message_id, raw.role, raw.part, raw.tool_call_id) {
            (None, None, None, Some(call_id)) => HistoryAnchor::ToolCall { call_id },
            (Some(_), _, _, Some(_)) | (_, Some(_), _, Some(_)) => return Err(ONE_TARGET),
            (None, None, Some(_), Some(_)) => return Err(PART_ONLY_FOR_THOUGHT),
            (Some(message), Some(Role::Thought), Some(part), None) => {
                HistoryAnchor::Thought { message, part }
            }
            (Some(_), Some(Role::Thought), None, None) => return Err(THOUGHT_NEEDS_PART),
            (Some(_), Some(_), Some(_), None) => return Err(PART_ONLY_FOR_THOUGHT),
            (Some(message), Some(Role::User), None, None) => HistoryAnchor::Prompt { message },
            (Some(message), Some(Role::Agent), None, None) => HistoryAnchor::Reply { message },
            _ => return Err(MESSAGE_NEEDS_ROLE),
        };
        Ok(Self(anchor))
    }
}

/// The anchor a revert names by exactly one of an `itemId` or an `at`.
pub(crate) fn revert_anchor(
    item_id: Option<ItemId>,
    at: Option<At>,
) -> Result<HistoryAnchor, &'static str> {
    match (item_id, at) {
        (Some(item_id), None) => Ok(item_id.into()),
        (None, Some(At(anchor))) => Ok(anchor),
        _ => Err(ITEM_OR_AT),
    }
}

/// The anchor a fork names by exactly one of a prompt's `messageId`, which it stops short of,
/// or an `at`.
pub(crate) fn fork_anchor(
    message_id: Option<MessageId>,
    at: Option<At>,
) -> Result<HistoryAnchor, &'static str> {
    match (message_id, at) {
        (Some(message), None) => Ok(HistoryAnchor::Prompt { message }),
        (None, Some(At(anchor))) => Ok(anchor),
        _ => Err(MESSAGE_OR_AT),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;

    const MESSAGE: &str = "msg_01k8zpx2scfn79y451pb1x9sfp";
    const ITEM: &str = "itm_01k8zpx2scfn79y451pb1x9sfp";
    const CALL: &str = "toolu_01";

    fn message() -> MessageId {
        MESSAGE.parse().unwrap()
    }

    #[test_case(json!({"messageId": MESSAGE, "role": "user"}), HistoryAnchor::Prompt { message: message() } ; "prompt")]
    #[test_case(json!({"messageId": MESSAGE, "role": "agent"}), HistoryAnchor::Reply { message: message() } ; "agent")]
    #[test_case(json!({"messageId": MESSAGE, "role": "thought", "part": 2}), HistoryAnchor::Thought { message: message(), part: 2 } ; "thought")]
    #[test_case(json!({"toolCallId": CALL}), HistoryAnchor::ToolCall { call_id: CALL.into() } ; "tool_call")]
    fn an_at_reads_as_the_anchor_it_names(at: Value, expected: HistoryAnchor) {
        let At(anchor) = serde_json::from_value(at).unwrap();
        assert_eq!(anchor, expected);
    }

    #[test_case(json!({"messageId": MESSAGE}), MESSAGE_NEEDS_ROLE ; "message_without_role")]
    #[test_case(json!({"role": "agent"}), MESSAGE_NEEDS_ROLE ; "role_without_message")]
    #[test_case(json!({}), MESSAGE_NEEDS_ROLE ; "nothing")]
    #[test_case(json!({"messageId": MESSAGE, "role": "thought"}), THOUGHT_NEEDS_PART ; "thought_without_part")]
    #[test_case(json!({"messageId": MESSAGE, "role": "agent", "part": 0}), PART_ONLY_FOR_THOUGHT ; "part_on_a_reply")]
    #[test_case(json!({"messageId": MESSAGE, "role": "user", "toolCallId": CALL}), ONE_TARGET ; "message_and_call")]
    #[test_case(json!({"toolCallId": CALL, "part": 0}), PART_ONLY_FOR_THOUGHT ; "part_on_a_call")]
    fn an_at_naming_no_one_point_is_refused(at: Value, refusal: &str) {
        let error = serde_json::from_value::<At>(at).err().unwrap();
        assert_eq!(error.to_string(), refusal);
    }

    #[test]
    fn an_at_with_an_unknown_field_is_refused() {
        let at = json!({"toolCallId": CALL, "itemId": ITEM});
        assert!(serde_json::from_value::<At>(at).is_err());
    }

    fn at(value: Value) -> Option<At> {
        Some(serde_json::from_value(value).unwrap())
    }

    #[test_case(Some(ITEM), None => Ok(HistoryAnchor::from(ITEM.parse::<ItemId>().unwrap())) ; "an_item")]
    #[test_case(None, at(json!({"toolCallId": CALL})) => Ok(HistoryAnchor::ToolCall { call_id: CALL.into() }) ; "an_at")]
    #[test_case(Some(ITEM), at(json!({"toolCallId": CALL})) => Err(ITEM_OR_AT) ; "both")]
    #[test_case(None, None => Err(ITEM_OR_AT) ; "neither")]
    fn a_revert_names_one_anchor(
        item_id: Option<&str>,
        at: Option<At>,
    ) -> Result<HistoryAnchor, &'static str> {
        revert_anchor(item_id.map(|id| id.parse().unwrap()), at)
    }

    #[test_case(Some(MESSAGE), None => Ok(HistoryAnchor::Prompt { message: message() }) ; "a_prompt")]
    #[test_case(None, at(json!({"messageId": MESSAGE, "role": "agent"})) => Ok(HistoryAnchor::Reply { message: message() }) ; "an_at")]
    #[test_case(Some(MESSAGE), at(json!({"toolCallId": CALL})) => Err(MESSAGE_OR_AT) ; "both")]
    #[test_case(None, None => Err(MESSAGE_OR_AT) ; "neither")]
    fn a_fork_names_one_anchor(
        message_id: Option<&str>,
        at: Option<At>,
    ) -> Result<HistoryAnchor, &'static str> {
        fork_anchor(message_id.map(|id| id.parse().unwrap()), at)
    }
}
