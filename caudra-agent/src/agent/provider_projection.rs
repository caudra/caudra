use std::borrow::Cow;
use std::collections::HashMap;
use std::slice;

use caudra_providers::estimate_tokens_cached;
use caudra_providers::{
    ContentBlock, EMPTY_RESPONSE_MARKER, Message, Model, ReasoningTransport, ResponsesReasoning,
    Role, SteeringKind, adapt_attachments_for_model,
};
use serde_json::Value;

use super::history::{is_refusal_marker, is_user_turn, repair_tool_pairs};
use super::steering::EMPTY_RULE;
use crate::tools::{SKILL_TOOL_NAME, TOOL_OUTPUT_TOOL_NAME};

const PROTECTED_USER_TURNS: usize = 2;
const PROTECTED_OLD_RESULT_TOKENS: usize = 40_000;
const PRUNE_TRIGGER_TOKENS: usize = 20_000;
const READ_LIMIT: usize = 200;
const PRUNED_MARKER: &str = "[Old tool result pruned.";
/// Results that must survive pruning: the retrieval tool's own output would
/// send the model back to a notice it already read, and a skill's payload is
/// the instructions the agent is still following.
const PRUNE_PROTECTED_TOOLS: &[&str] = &[TOOL_OUTPUT_TOOL_NAME, SKILL_TOOL_NAME];

struct Candidate {
    message_index: usize,
    block_index: usize,
    estimated_tokens: usize,
}

pub struct ProjectedHistory {
    pub messages: Vec<Message>,
    /// Calls the trailing assistant turn made that have no result yet.
    pub running_calls: usize,
}

/// The history exactly as the next request sends it: old results pruned,
/// reasoning lowered for the target, empty turns filled, tool pairs repaired,
/// images described for a model without vision, and every PDF the request
/// cannot carry noted instead. Borrows when no step changes anything.
pub fn project_request<'a>(
    messages: &'a [Message],
    tools: &Value,
    model: &Model,
    transport: ReasoningTransport,
) -> Cow<'a, [Message]> {
    adapt_attachments(
        model,
        repair_tool_pairs(project_for_target(messages, tools, model, transport)),
    )
}

/// The next request for a reader rather than a provider. Calls the trailing
/// turn is still running stay open instead of being answered with
/// placeholders, because their real results join the request after them.
pub fn project_for_inspection(
    messages: &[Message],
    tools: &Value,
    model: &Model,
    transport: ReasoningTransport,
) -> ProjectedHistory {
    let Some((running, settled)) = messages
        .split_last()
        .filter(|(last, _)| matches!(last.role, Role::Assistant) && last.has_tool_calls())
    else {
        return ProjectedHistory {
            messages: project_request(messages, tools, model, transport).into_owned(),
            running_calls: 0,
        };
    };
    let mut projected = project_request(settled, tools, model, transport).into_owned();
    projected.extend(
        adapt_attachments(
            model,
            project_for_target(slice::from_ref(running), tools, model, transport),
        )
        .into_owned(),
    );
    ProjectedHistory {
        messages: projected,
        running_calls: running.tool_uses().count(),
    }
}

fn adapt_attachments<'a>(model: &Model, messages: Cow<'a, [Message]>) -> Cow<'a, [Message]> {
    match messages {
        Cow::Borrowed(messages) => adapt_attachments_for_model(model, messages),
        Cow::Owned(messages) => match adapt_attachments_for_model(model, &messages) {
            Cow::Borrowed(_) => Cow::Owned(messages),
            Cow::Owned(adapted) => Cow::Owned(adapted),
        },
    }
}

fn project<'a>(messages: &'a [Message], tools: &Value) -> Cow<'a, [Message]> {
    if !has_tool(tools, TOOL_OUTPUT_TOOL_NAME) {
        return Cow::Borrowed(messages);
    }

    let protected_start = protected_turn_start(messages);
    if protected_start == 0 {
        return Cow::Borrowed(messages);
    }

    let tool_names: HashMap<&str, &str> = messages
        .iter()
        .flat_map(Message::tool_uses)
        .map(|(id, name, _)| (id, name))
        .collect();
    let eligible: Vec<Candidate> = messages[..protected_start]
        .iter()
        .enumerate()
        .flat_map(|(message_index, message)| {
            let tool_names = &tool_names;
            message
                .content
                .iter()
                .enumerate()
                .filter_map(move |(block_index, block)| {
                    let ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error: false,
                        output_ref: Some(_),
                    } = block
                    else {
                        return None;
                    };
                    // A result carrying a PDF is one line of text, so pruning
                    // it saves nothing: the page budget decides what stays.
                    if tool_names
                        .get(tool_use_id.as_str())
                        .is_some_and(|name| PRUNE_PROTECTED_TOOLS.contains(name))
                        || message.tool_result_documents.contains_key(tool_use_id)
                    {
                        return None;
                    }
                    Some(Candidate {
                        message_index,
                        block_index,
                        // Cached: this walks the whole pre-protected history on
                        // every request, and counting runs at 7-13 MB/s.
                        estimated_tokens: estimate_tokens_cached(content) as usize,
                    })
                })
        })
        .collect();

    let mut protected_tokens_remaining = PROTECTED_OLD_RESULT_TOKENS;
    let mut protecting = true;
    let mut candidates = Vec::new();
    for candidate in eligible.iter().rev() {
        if protecting && candidate.estimated_tokens <= protected_tokens_remaining {
            protected_tokens_remaining -= candidate.estimated_tokens;
        } else {
            protecting = false;
            candidates.push(candidate);
        }
    }
    let candidate_tokens = candidates
        .iter()
        .map(|candidate| candidate.estimated_tokens)
        .sum::<usize>();
    if candidate_tokens <= PRUNE_TRIGGER_TOKENS {
        return Cow::Borrowed(messages);
    }

    let mut projected = messages.to_vec();
    for candidate in candidates {
        let ContentBlock::ToolResult {
            content,
            output_ref: Some(output_ref),
            ..
        } = &mut projected[candidate.message_index].content[candidate.block_index]
        else {
            unreachable!("candidate shape changed while cloning history");
        };
        let id = &output_ref.id;
        *content = format!(
            "{PRUNED_MARKER} Full output ID: {id}. Use {TOOL_OUTPUT_TOOL_NAME}(output_id=\"{id}\", offset=1, limit={READ_LIMIT}), optionally with pattern=\"...\" to search it.]"
        );
    }
    Cow::Owned(projected)
}

fn project_for_target<'a>(
    messages: &'a [Message],
    tools: &Value,
    model: &Model,
    transport: ReasoningTransport,
) -> Cow<'a, [Message]> {
    let projected = collapse_stalls(project(messages, tools));
    if !projected.iter().any(|message| {
        reasoning_requires_lowering(message, model, transport) || needs_filler(message)
    }) {
        return projected;
    }

    let mut lowered = projected.into_owned();
    for message in &mut lowered {
        if reasoning_requires_lowering(message, model, transport) {
            lower_reasoning(message);
        }
        if needs_filler(message) {
            message.content.push(ContentBlock::Text {
                text: EMPTY_RESPONSE_MARKER.into(),
            });
        }
    }
    Cow::Owned(lowered)
}

fn reasoning_requires_lowering(
    message: &Message,
    model: &Model,
    transport: ReasoningTransport,
) -> bool {
    if !matches!(message.role, Role::Assistant)
        || !message.content.iter().any(|block| {
            matches!(
                block,
                ContentBlock::Thinking { .. } | ContentBlock::RedactedThinking { .. }
            ) || matches!(
                block,
                ContentBlock::ToolUse {
                    thought_signature: Some(_),
                    ..
                }
            )
        })
    {
        return false;
    }
    message.content.iter().any(|block| {
        matches!(
            block,
            ContentBlock::Thinking {
                interrupted: true,
                ..
            }
        ) || matches!(
            block,
            ContentBlock::Thinking {
                responses: Some(ResponsesReasoning {
                    encrypted_content,
                    ..
                }),
                ..
            } if encrypted_content.as_deref().is_none_or(str::is_empty)
        ) || (transport == ReasoningTransport::OpenAiResponses
            && matches!(
                block,
                ContentBlock::Thinking {
                    responses: None,
                    ..
                }
            ))
            || (transport == ReasoningTransport::AnthropicMessages
                && matches!(
                    block,
                    ContentBlock::Thinking { signature, .. }
                        if signature.as_deref().is_none_or(str::is_empty)
                ))
    }) || !message
        .reasoning_source
        .as_ref()
        .is_some_and(|source| source.matches(model, transport))
}

fn lower_reasoning(message: &mut Message) {
    let mut content = Vec::with_capacity(message.content.len());
    for block in message.content.drain(..) {
        match block {
            ContentBlock::Thinking { thinking, .. } if !thinking.is_empty() => {
                content.push(ContentBlock::Text { text: thinking });
            }
            ContentBlock::Thinking { .. } | ContentBlock::RedactedThinking { .. } => {}
            ContentBlock::ToolUse {
                id,
                name,
                input,
                thought_signature: _,
            } => content.push(ContentBlock::ToolUse {
                id,
                name,
                input,
                thought_signature: None,
            }),
            block => content.push(block),
        }
    }
    message.content = content;
    message.reasoning_source = None;
}

/// The filler a provider needs to accept an assistant turn that said nothing.
/// It is written here and nowhere else: persisted anywhere, it becomes an
/// in-context example of an empty turn that a later request learns from.
fn needs_filler(message: &Message) -> bool {
    matches!(message.role, Role::Assistant)
        && !message.content.iter().any(|block| {
            matches!(
                block,
                ContentBlock::Text { .. } | ContentBlock::ToolUse { .. }
            )
        })
}

/// A stall is a run of padding turns and the recovery prompts that answered
/// them. Only the most recent pair is sent: every earlier copy is one more
/// demonstration that assistant turns here are empty, which is what keeps a
/// stalled model stalled. A refusal is left out whole, because a model that
/// reads one refuses again.
pub(super) fn collapse_stalls(projected: Cow<'_, [Message]>) -> Cow<'_, [Message]> {
    let collapsed = {
        let messages = projected.as_ref();
        let mut dropped: Vec<_> = messages.iter().map(is_refusal_marker).collect();
        let mut index = 0;
        while index + 1 < messages.len() {
            if !starts_stall_pair(messages, index) {
                // An empty turn nothing asked to go on from: a refusal an older build kept.
                dropped[index] |=
                    messages[index].is_empty_padding() && recovery_after(messages, index).is_none();
                index += 1;
                continue;
            }
            let first = index;
            while starts_stall_pair(messages, index + 2) {
                index += 2;
            }
            dropped[first..index].fill(true);
            index += 2;
        }
        dropped.iter().any(|dropped| *dropped).then(|| {
            messages
                .iter()
                .zip(&dropped)
                .filter(|(_, dropped)| !**dropped)
                .map(|(message, _)| message.clone())
                .collect::<Vec<_>>()
        })
    };
    collapsed.map_or(projected, Cow::Owned)
}

fn starts_stall_pair(messages: &[Message], index: usize) -> bool {
    messages.get(index).is_some_and(Message::is_empty_padding)
        && recovery_after(messages, index) == Some(EMPTY_RULE)
}

/// The rule whose recovery prompt answers the turn at `index`.
fn recovery_after(messages: &[Message], index: usize) -> Option<&str> {
    let origin = messages.get(index + 1)?.steering.as_ref()?;
    (origin.kind == SteeringKind::Recovery).then_some(origin.rule.as_str())
}

fn has_tool(tools: &Value, name: &str) -> bool {
    tools.as_array().is_some_and(|definitions| {
        definitions
            .iter()
            .any(|definition| definition.get("name").and_then(Value::as_str) == Some(name))
    })
}

fn protected_turn_start(messages: &[Message]) -> usize {
    messages
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, message)| is_user_turn(message))
        .nth(PROTECTED_USER_TURNS - 1)
        .map_or(0, |(index, _)| index)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use caudra_providers::{IMAGE_OMITTED_NOTE, ImageMediaType, ImageSource, ReasoningSource};
    use caudra_storage::id::SessionId;
    use caudra_storage::tool_outputs::ToolOutputRef;
    use test_case::test_case;

    use super::*;
    use crate::UNAVAILABLE_RESULT;
    use crate::agent::history::refusal_marker;
    use crate::agent::steering::TRUNCATION_RULE;

    const FOREIGN_MODEL: &str = "openai/gpt-5.5";
    const FOREIGN_REASONING: &str = "reasoning another model produced";
    const UNSIGNED_REASONING: &str = "reasoning cut off before its signature";
    const SIGNATURE: &str = "signature";
    const IMAGE_DATA: &str = "aGVsbG8=";
    const PRUNED_CALL: &str = "pruned";
    const UNANSWERED_CALL: &str = "unanswered";
    const GAP_CALL: &str = "gap";

    fn anthropic_model() -> Model {
        Model::from_spec("anthropic/claude-sonnet-4-20250514").unwrap()
    }

    pub(crate) fn text_only_model() -> Model {
        let mut model = anthropic_model();
        model.supports_vision_override = Some(false);
        model
    }

    pub(crate) fn tools(include_read: bool) -> Value {
        if include_read {
            serde_json::json!([{"name": TOOL_OUTPUT_TOOL_NAME}, {"name": "bash"}])
        } else {
            serde_json::json!([{"name": "bash"}])
        }
    }

    fn output_ref(byte_count: usize) -> ToolOutputRef {
        ToolOutputRef {
            id: SessionId::generate().legacy_base58().parse().unwrap(),
            byte_count,
            line_count: 1,
        }
    }

    fn tool_use(id: &str, name: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(id, name, serde_json::json!({}))],
            ..Default::default()
        }
    }

    /// One o200k token per repeat, so a fixture's token count is its repeat
    /// count and the threshold cases stay exact rather than approximate.
    const ONE_TOKEN: &str = " a";
    const FILLER_MISSING: &str = "a projected assistant turn must carry a text block";

    fn stall_pairs(count: usize) -> Vec<Message> {
        (0..count)
            .flat_map(|_| {
                [
                    Message::empty_marker(),
                    Message::steering("stalled".into(), EMPTY_RULE, SteeringKind::Recovery),
                ]
            })
            .collect()
    }

    fn projected_stalls(messages: &[Message]) -> Vec<Message> {
        project_for_target(
            messages,
            &tools(false),
            &anthropic_model(),
            ReasoningTransport::Other,
        )
        .into_owned()
    }

    /// Every extra copy is one more demonstration that assistant turns here are
    /// empty, which is what keeps a stalled model stalled.
    #[test_case(1, 1; "single_pair_is_untouched")]
    #[test_case(2, 1; "two_collapse_to_the_last")]
    #[test_case(8, 1; "a_long_stall_collapses_to_the_last")]
    fn a_stall_reaches_the_provider_once(pairs: usize, expected: usize) {
        let mut messages = vec![Message::user("go".into())];
        messages.extend(stall_pairs(pairs));
        let projected = projected_stalls(&messages);

        assert_eq!(
            projected
                .iter()
                .filter(|message| message.is_empty_padding())
                .count(),
            expected
        );
        assert_eq!(
            projected
                .iter()
                .filter(|message| message.steering.is_some())
                .count(),
            expected
        );
        assert!(
            projected
                .iter()
                .all(|message| !matches!(message.role, Role::Assistant)
                    || message
                        .content
                        .iter()
                        .any(|block| matches!(block, ContentBlock::Text { .. }))),
            "{FILLER_MISSING}"
        );
    }

    #[test_case(refusal_marker(None); "a_refusal")]
    #[test_case(Message::empty_marker(); "an_empty_turn_an_older_build_kept_for_one")]
    fn a_refused_turn_never_reaches_the_provider(refused: Message) {
        let prompts = ["go", "go on"].map(|text| Message::user(text.into()));
        let [first, second] = prompts.clone();

        let projected = projected_stalls(&[first, refused, second]);

        let texts = |messages: &[Message]| -> Vec<_> {
            messages
                .iter()
                .map(|message| message.first_text_content().map(str::to_owned))
                .collect()
        };
        assert_eq!(texts(&projected), texts(&prompts));
    }

    /// Only the turn it answers makes sense of a prompt to go on.
    #[test]
    fn a_turn_cut_off_while_thinking_stays_before_its_recovery_prompt() {
        let messages = [
            Message::user("go".into()),
            Message::empty_marker(),
            Message::steering("go on".into(), TRUNCATION_RULE, SteeringKind::Recovery),
        ];

        let projected = projected_stalls(&messages);

        assert_eq!(projected.len(), messages.len());
        assert!(projected[1].is_empty_padding());
    }

    /// Padding holds no text of its own, so the filler a provider needs is
    /// written here and only here. A retained thinking block does not stand in
    /// for it: a provider that keeps reasoning still wants a text block.
    #[test_case(Vec::new(); "no_content")]
    #[test_case(vec![ContentBlock::thinking("stalled".into(), None)]; "reasoning_retained")]
    fn padding_is_given_provider_filler(content: Vec<ContentBlock>) {
        let model = anthropic_model();
        let padding = Message {
            content,
            reasoning_source: Some(ReasoningSource::new(&model, ReasoningTransport::Other)),
            ..Message::empty_marker()
        };
        let projected = projected_stalls(&[Message::user("go".into()), padding]);

        assert!(
            matches!(
                projected.last().and_then(|message| message.content.last()),
                Some(ContentBlock::Text { text }) if text == EMPTY_RESPONSE_MARKER
            ),
            "{FILLER_MISSING}"
        );
    }

    /// A turn that only called a tool is complete without text; adding filler
    /// would put words in a turn that never had any.
    #[test]
    fn a_tool_call_turn_is_left_alone() {
        let messages = vec![Message::user("go".into()), tool_use("t1", "bash")];
        assert!(matches!(
            project_for_target(
                &messages,
                &tools(false),
                &anthropic_model(),
                ReasoningTransport::Other,
            ),
            Cow::Borrowed(_)
        ));
    }

    fn content_of_tokens(tokens: usize) -> String {
        ONE_TOKEN.repeat(tokens)
    }

    fn result(id: &str, tokens: usize, is_error: bool, with_ref: bool) -> Message {
        let content = content_of_tokens(tokens);
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.into(),
                output_ref: with_ref.then(|| output_ref(content.len())),
                content,
                is_error,
            }],
            ..Default::default()
        }
    }

    fn qualifying_history(candidate_size: usize) -> Vec<Message> {
        vec![
            Message::user("old request".into()),
            tool_use("candidate", "bash"),
            result("candidate", candidate_size, false, true),
            tool_use("retained", "bash"),
            result("retained", PROTECTED_OLD_RESULT_TOKENS, false, true),
            Message::user("recent request one".into()),
            Message::user("recent request two".into()),
        ]
    }

    fn result_content<'a>(messages: &'a [Message], id: &str) -> &'a str {
        messages
            .iter()
            .flat_map(|message| &message.content)
            .find_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } if tool_use_id == id => Some(content.as_str()),
                _ => None,
            })
            .unwrap()
    }

    /// Pruning, reasoning lowering, tool-pair repair, and image fallback each
    /// have work here, the last for a model without vision: a result past the
    /// retention reserve, reasoning another model produced, a call whose
    /// result never arrived, and an image.
    pub(crate) fn rewritten_history() -> Vec<Message> {
        vec![
            Message::user("old request".into()),
            tool_use(PRUNED_CALL, "bash"),
            result(PRUNED_CALL, PROTECTED_OLD_RESULT_TOKENS + 1, false, true),
            foreign_reasoning([ContentBlock::tool_use(
                UNANSWERED_CALL,
                "bash",
                serde_json::json!({}),
            )]),
            Message::user_with_images(
                "recent request one".into(),
                vec![ImageSource::new(ImageMediaType::Png, Arc::from(IMAGE_DATA))],
            ),
            Message::user("recent request two".into()),
        ]
    }

    fn foreign_reasoning(calls: impl IntoIterator<Item = ContentBlock>) -> Message {
        Message {
            role: Role::Assistant,
            content: [ContentBlock::thinking(
                FOREIGN_REASONING.into(),
                Some("signature".into()),
            )]
            .into_iter()
            .chain(calls)
            .collect(),
            reasoning_source: Some(ReasoningSource::new(
                &Model::from_spec(FOREIGN_MODEL).unwrap(),
                ReasoningTransport::OpenAiResponses,
            )),
            ..Default::default()
        }
    }

    #[test]
    fn a_request_prunes_lowers_repairs_and_describes_images() {
        let history = rewritten_history();

        let request = project_request(
            &history,
            &tools(true),
            &text_only_model(),
            ReasoningTransport::AnthropicMessages,
        );

        assert!(result_content(&request, PRUNED_CALL).starts_with(PRUNED_MARKER));
        assert_eq!(
            result_content(&request, UNANSWERED_CALL),
            UNAVAILABLE_RESULT
        );
        let blocks: Vec<&ContentBlock> = request
            .iter()
            .flat_map(|message| &message.content)
            .collect();
        for expected in [FOREIGN_REASONING, IMAGE_OMITTED_NOTE] {
            assert!(
                blocks
                    .iter()
                    .any(|block| matches!(block, ContentBlock::Text { text } if text == expected)),
                "{expected}"
            );
        }
        assert!(
            !blocks
                .iter()
                .any(|block| block.is_thinking() || matches!(block, ContentBlock::Image { .. }))
        );
    }

    /// Every request runs this, so a history no step changes is never cloned.
    #[test]
    fn a_history_no_step_changes_is_borrowed() {
        let history = [
            Message::user("go".into()),
            tool_use("t1", "bash"),
            result("t1", 1, false, true),
        ];

        assert!(matches!(
            project_request(
                &history,
                &tools(true),
                &text_only_model(),
                ReasoningTransport::Other,
            ),
            Cow::Borrowed(_)
        ));
    }

    fn running_turn(calls: usize) -> Message {
        foreign_reasoning((0..calls).map(|index| {
            ContentBlock::tool_use(format!("running-{index}"), "bash", serde_json::json!({}))
        }))
    }

    /// A provider needs every call answered, so the request closes the calls
    /// still running with placeholders. A reader sees them open instead: their
    /// real results join the request after them. A trailing turn without calls
    /// is not running and gets its filler, and a gap right before the running
    /// turn is closed as the request closes it.
    #[test_case(vec![Message::empty_marker()], 0; "trailing_turn_needs_filler")]
    #[test_case(vec![running_turn(2)], 2; "running_calls")]
    #[test_case(vec![tool_use(GAP_CALL, "bash"), running_turn(2)], 2; "running_calls_after_a_gap")]
    fn inspection_is_the_request_with_running_calls_left_open(tail: Vec<Message>, running: usize) {
        let mut history = rewritten_history();
        history.extend(tail);
        let model = text_only_model();
        let transport = ReasoningTransport::AnthropicMessages;
        let request = project_request(&history, &tools(true), &model, transport);

        let inspected = project_for_inspection(&history, &tools(true), &model, transport);

        let placeholders = usize::from(running > 0);
        assert_eq!(
            serde_json::to_value(&inspected.messages).unwrap(),
            serde_json::to_value(&request[..request.len() - placeholders]).unwrap()
        );
        assert_eq!(inspected.running_calls, running);
    }

    #[test]
    fn exact_target_preserves_native_reasoning() {
        let model = anthropic_model();
        let mut message = Message {
            role: Role::Assistant,
            content: vec![ContentBlock::thinking(
                "private chain".into(),
                Some("signature".into()),
            )],
            ..Default::default()
        };
        message.reasoning_source = Some(caudra_providers::ReasoningSource::new(
            &model,
            ReasoningTransport::AnthropicMessages,
        ));

        let messages = [message];
        let projected = project_for_target(
            &messages,
            &tools(false),
            &model,
            ReasoningTransport::AnthropicMessages,
        );
        assert!(matches!(
            &projected[0].content[0],
            ContentBlock::Thinking {
                signature: Some(signature),
                ..
            } if signature == "signature"
        ));
    }

    #[test]
    fn different_target_lowers_visible_reasoning_and_drops_private_fields() {
        let source_model = anthropic_model();
        let target_model = Model::from_spec("openai/gpt-5.5").unwrap();
        let mut thinking = ContentBlock::thinking("visible summary".into(), Some("secret".into()));
        let ContentBlock::Thinking { responses, .. } = &mut thinking else {
            unreachable!();
        };
        *responses = Some(caudra_providers::ResponsesReasoning {
            item_id: "rs_1".into(),
            encrypted_content: Some("ciphertext".into()),
        });
        let mut message = Message {
            role: Role::Assistant,
            content: vec![
                thinking,
                ContentBlock::RedactedThinking {
                    data: "opaque".into(),
                },
                ContentBlock::ToolUse {
                    id: "call".into(),
                    name: "bash".into(),
                    input: serde_json::json!({}),
                    thought_signature: Some("tool-secret".into()),
                },
            ],
            ..Default::default()
        };
        message.reasoning_source = Some(caudra_providers::ReasoningSource::new(
            &source_model,
            ReasoningTransport::AnthropicMessages,
        ));

        let messages = [message];
        let projected = project_for_target(
            &messages,
            &tools(false),
            &target_model,
            ReasoningTransport::OpenAiResponses,
        );
        assert!(matches!(
            &projected[0].content[..],
            [
                ContentBlock::Text { text },
                ContentBlock::ToolUse {
                    thought_signature: None,
                    ..
                }
            ] if text == "visible summary"
        ));
        assert!(projected[0].reasoning_source.is_none());
    }

    #[test]
    fn interrupted_reasoning_is_lowered_even_for_the_same_target() {
        let model = anthropic_model();
        let mut thinking = ContentBlock::thinking("partial".into(), Some("signature".into()));
        let ContentBlock::Thinking { interrupted, .. } = &mut thinking else {
            unreachable!();
        };
        *interrupted = true;
        let mut message = Message {
            role: Role::Assistant,
            content: vec![thinking],
            ..Default::default()
        };
        message.reasoning_source = Some(caudra_providers::ReasoningSource::new(
            &model,
            ReasoningTransport::AnthropicMessages,
        ));

        let messages = [message];
        let projected = project_for_target(
            &messages,
            &tools(false),
            &model,
            ReasoningTransport::AnthropicMessages,
        );
        assert!(matches!(
            &projected[0].content[..],
            [ContentBlock::Text { text }] if text == "partial"
        ));
    }

    #[test_case(ReasoningTransport::AnthropicMessages, None, true ; "anthropic_unsigned")]
    #[test_case(ReasoningTransport::AnthropicMessages, Some(""), true ; "anthropic_empty_signature")]
    #[test_case(ReasoningTransport::AnthropicMessages, Some(SIGNATURE), false ; "anthropic_signed")]
    #[test_case(ReasoningTransport::OpenAiChatCompletions, None, false ; "chat_completions_unsigned")]
    fn unsigned_reasoning_is_lowered_for_anthropic_messages(
        transport: ReasoningTransport,
        signature: Option<&str>,
        lowered: bool,
    ) {
        let model = anthropic_model();
        let mut message = Message {
            role: Role::Assistant,
            content: vec![ContentBlock::thinking(
                UNSIGNED_REASONING.into(),
                signature.map(Into::into),
            )],
            ..Default::default()
        };
        message.reasoning_source = Some(caudra_providers::ReasoningSource::new(&model, transport));

        let messages = [message];
        let projected = project_for_target(&messages, &tools(false), &model, transport);

        assert_eq!(
            matches!(
                &projected[0].content[..],
                [ContentBlock::Text { text }] if text == UNSIGNED_REASONING
            ),
            lowered
        );
    }

    #[test]
    fn responses_reasoning_without_usable_ciphertext_is_lowered() {
        let model = Model::from_spec("openai/gpt-5.4").unwrap();
        for encrypted_content in [None, Some(String::new())] {
            let mut message = Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Thinking {
                    thinking: "visible summary".into(),
                    signature: None,
                    duration_ms: None,
                    interrupted: false,
                    responses: Some(ResponsesReasoning {
                        item_id: "rs_1".into(),
                        encrypted_content,
                    }),
                }],
                ..Default::default()
            };
            message.reasoning_source = Some(caudra_providers::ReasoningSource::new(
                &model,
                ReasoningTransport::OpenAiResponses,
            ));

            let messages = [message];
            let projected = project_for_target(
                &messages,
                &tools(false),
                &model,
                ReasoningTransport::OpenAiResponses,
            );

            assert!(matches!(
                &projected[0].content[..],
                [ContentBlock::Text { text }] if text == "visible summary"
            ));
        }
    }

    #[test]
    fn prunes_only_after_retention_and_trigger_thresholds() {
        let at_trigger = qualifying_history(PRUNE_TRIGGER_TOKENS);
        assert!(matches!(
            project(&at_trigger, &tools(true)),
            Cow::Borrowed(_)
        ));

        let over_trigger = qualifying_history(PRUNE_TRIGGER_TOKENS + 1);
        let projected = project(&over_trigger, &tools(true));
        assert!(matches!(&projected, Cow::Owned(_)));
        assert!(result_content(&projected, "candidate").starts_with(PRUNED_MARKER));
        assert_eq!(
            result_content(&projected, "retained"),
            content_of_tokens(PROTECTED_OLD_RESULT_TOKENS)
        );
    }

    #[test]
    fn replacement_keeps_ref_and_call_order_with_retrieval_instructions() {
        let history = qualifying_history(PRUNE_TRIGGER_TOKENS + 1);
        let original_ref = match &history[2].content[0] {
            ContentBlock::ToolResult { output_ref, .. } => output_ref.clone().unwrap(),
            _ => unreachable!(),
        };

        let projected = project(&history, &tools(true));
        let ContentBlock::ToolResult {
            tool_use_id,
            content,
            output_ref,
            ..
        } = &projected[2].content[0]
        else {
            unreachable!();
        };
        assert_eq!(tool_use_id, "candidate");
        assert_eq!(output_ref.as_ref(), Some(&original_ref));
        assert!(content.contains(&original_ref.id.to_string()));
        assert!(content.contains("offset=1, limit=200"));
        assert!(content.contains(TOOL_OUTPUT_TOOL_NAME));
        assert!(content.contains("pattern=\"...\""));
        assert_eq!(
            projected
                .iter()
                .flat_map(Message::tool_uses)
                .map(|(id, _, _)| id)
                .collect::<Vec<_>>(),
            ["candidate", "retained"]
        );
    }

    #[test]
    fn errors_missing_refs_and_protected_tools_are_never_candidates() {
        let large = PRUNE_TRIGGER_TOKENS + 1;
        let mut history = vec![Message::user("old request".into())];
        for (id, name, is_error, with_ref) in [
            ("error", "bash", true, true),
            ("missing-ref", "bash", false, false),
            ("read-result", TOOL_OUTPUT_TOOL_NAME, false, true),
            ("skill-result", SKILL_TOOL_NAME, false, true),
        ] {
            history.push(tool_use(id, name));
            history.push(result(id, large, is_error, with_ref));
        }
        history.extend(qualifying_history(large).into_iter().skip(1));

        let projected = project(&history, &tools(true));
        assert!(result_content(&projected, "candidate").starts_with(PRUNED_MARKER));
        for id in ["error", "missing-ref", "read-result", "skill-result"] {
            assert!(!result_content(&projected, id).starts_with(PRUNED_MARKER));
        }
    }

    #[test]
    fn latest_actual_user_loops_ignore_tool_results_observations_and_padding() {
        let large = PRUNE_TRIGGER_TOKENS + 1;
        let mut history = qualifying_history(large);
        history.truncate(5);
        history.push(Message::user("recent request one".into()));
        history.push(tool_use("recent", "bash"));
        history.push(result("recent", large, false, true));
        history.push(Message::observation("background update".into()));
        history.push(Message::synthetic("continue".into()));
        history.push(Message::user("recent request two".into()));

        let projected = project(&history, &tools(true));
        assert!(result_content(&projected, "candidate").starts_with(PRUNED_MARKER));
        assert!(!result_content(&projected, "recent").starts_with(PRUNED_MARKER));
    }

    #[test]
    fn retrieval_absent_leaves_qualifying_history_borrowed() {
        let history = qualifying_history(PRUNE_TRIGGER_TOKENS + 1);
        assert!(matches!(project(&history, &tools(false)), Cow::Borrowed(_)));
    }

    #[test]
    fn projection_does_not_mutate_canonical_serialization() {
        let history = qualifying_history(PRUNE_TRIGGER_TOKENS + 1);
        let before = serde_json::to_vec(&history).unwrap();

        let projected = project(&history, &tools(true));

        assert_ne!(serde_json::to_vec(projected.as_ref()).unwrap(), before);
        assert_eq!(serde_json::to_vec(&history).unwrap(), before);
    }

    #[test]
    fn a_single_result_larger_than_the_reserve_is_pruned() {
        let history = vec![
            Message::user("old request".into()),
            tool_use("huge", "bash"),
            result("huge", PROTECTED_OLD_RESULT_TOKENS + 1, false, true),
            Message::user("recent request one".into()),
            Message::user("recent request two".into()),
        ];

        let projected = project(&history, &tools(true));

        assert!(result_content(&projected, "huge").starts_with(PRUNED_MARKER));
    }

    #[test]
    fn an_oversized_result_ends_the_contiguous_protected_suffix() {
        let history = vec![
            Message::user("old request".into()),
            tool_use("older", "bash"),
            result("older", PRUNE_TRIGGER_TOKENS + 1, false, true),
            tool_use("oversized", "bash"),
            result("oversized", PROTECTED_OLD_RESULT_TOKENS + 1, false, true),
            tool_use("newer", "bash"),
            result("newer", 1, false, true),
            Message::user("recent request one".into()),
            Message::user("recent request two".into()),
        ];

        let projected = project(&history, &tools(true));

        assert!(result_content(&projected, "older").starts_with(PRUNED_MARKER));
        assert!(result_content(&projected, "oversized").starts_with(PRUNED_MARKER));
        assert!(!result_content(&projected, "newer").starts_with(PRUNED_MARKER));
    }

    /// CJK costs about one token per character while occupying three bytes, so
    /// the byte heuristic this replaced valued it at three quarters of a token
    /// per character. This fixture sits under the trigger by that measure and
    /// over it by a real count; pruning it is the regression.
    #[test]
    fn cjk_results_are_counted_by_tokens_not_by_bytes() {
        let cjk = "界".repeat(PRUNE_TRIGGER_TOKENS + 5_000);
        assert!(
            cjk.len() / 4 < PRUNE_TRIGGER_TOKENS,
            "fixture must look small to a bytes-per-token heuristic"
        );
        let history = vec![
            Message::user("old request".into()),
            tool_use("cjk", "bash"),
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "cjk".into(),
                    content: cjk,
                    is_error: false,
                    output_ref: Some(output_ref(100_000)),
                }],
                ..Default::default()
            },
            tool_use("retained", "bash"),
            result("retained", PROTECTED_OLD_RESULT_TOKENS, false, true),
            Message::user("recent request one".into()),
            Message::user("recent request two".into()),
        ];

        let projected = project(&history, &tools(true));

        assert!(result_content(&projected, "cjk").starts_with(PRUNED_MARKER));
    }
}
