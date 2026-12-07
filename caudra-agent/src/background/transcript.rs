use std::collections::BTreeMap;
use std::sync::Arc;

use caudra_providers::{
    ContentBlock, DocumentSource, HistoryItem, Message, ReasoningSource, ResponsesReasoning,
    project_messages,
};
use caudra_storage::background::TranscriptWrite;
use caudra_storage::id::{GenerationId, MessageId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::History;

const IDENTITY_MISMATCH: &str = "task transcript message identities do not match its history";

#[derive(Clone)]
pub(crate) enum Pending {
    Stored(TranscriptWrite),
    Prepared(Arc<Prepared>),
    Messages {
        messages: Arc<[TranscriptMessage]>,
        checkpoint: bool,
    },
}

pub(crate) struct Prepared {
    pub write: TranscriptWrite,
    pub snapshot: Option<Snapshot>,
    pub messages: Option<usize>,
}

impl From<TranscriptWrite> for Pending {
    fn from(write: TranscriptWrite) -> Self {
        Self::Stored(write)
    }
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub generation: GenerationId,
    hashes: Arc<[[u8; 32]]>,
}

impl Snapshot {
    pub fn of(messages: &[TranscriptMessage]) -> Result<Option<Self>, serde_json::Error> {
        let Some(generation) = snapshot(messages) else {
            return Ok(None);
        };
        let hashes = messages
            .iter()
            .map(|message| {
                let bytes = serde_json::to_vec(&(
                    message.caudra_identity.as_ref().map(|identity| identity.id),
                    &message.message,
                    &message.caudra_reasoning_source,
                    &message.caudra_documents,
                    &message.caudra_tool_documents,
                    &message.caudra_reasoning,
                ))?;
                Ok(Sha256::digest(bytes).into())
            })
            .collect::<Result<Vec<_>, serde_json::Error>>()?;
        Ok(Some(Self {
            generation,
            hashes: hashes.into(),
        }))
    }

    pub fn retain(&mut self, messages: &mut [TranscriptMessage], previous: &Self) {
        if self.hashes.starts_with(&previous.hashes) {
            self.generation = previous.generation;
            for message in messages {
                if let Some(identity) = &mut message.caudra_identity {
                    identity.generation = self.generation;
                }
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MessageIdentity {
    pub id: MessageId,
    pub generation: GenerationId,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TranscriptMessage {
    #[serde(flatten)]
    pub message: Message,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caudra_identity: Option<MessageIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caudra_reasoning_source: Option<ReasoningSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caudra_documents: Vec<DocumentSource>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub caudra_tool_documents: BTreeMap<String, Vec<DocumentSource>>,
    /// The summary a compaction left, ahead of which the history archived
    /// items this transcript no longer holds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub caudra_compaction_summary: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caudra_reasoning: Vec<HostReasoning>,
}

/// What a thinking block holds for the host alone, which the provider message
/// does not serialize. Without `interrupted`, a resumed task would replay a
/// partial, unsigned block as if it were complete.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HostReasoning {
    index: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    interrupted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    responses: Option<ResponsesReasoning>,
}

impl HostReasoning {
    fn of(message: &Message) -> Vec<Self> {
        message
            .content
            .iter()
            .enumerate()
            .filter_map(|(index, block)| match block {
                ContentBlock::Thinking {
                    interrupted,
                    duration_ms,
                    responses,
                    ..
                } if *interrupted || duration_ms.is_some() || responses.is_some() => Some(Self {
                    index,
                    interrupted: *interrupted,
                    duration_ms: *duration_ms,
                    responses: responses.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    fn restore(self, message: &mut Message) {
        if let Some(ContentBlock::Thinking {
            interrupted,
            duration_ms,
            responses,
            ..
        }) = message.content.get_mut(self.index)
        {
            *interrupted = self.interrupted;
            *duration_ms = self.duration_ms;
            *responses = self.responses;
        }
    }
}

pub fn encode(items: &[HistoryItem]) -> Result<Vec<TranscriptMessage>, String> {
    let generation = GenerationId::generate();
    let messages = project_messages(items).map_err(|error| error.to_string())?;
    let ids: Vec<_> = items
        .chunk_by(|left, right| left.group_id == right.group_id)
        .map(|group| group[0].group_id)
        .collect();
    if messages.len() != ids.len() {
        return Err(IDENTITY_MISMATCH.into());
    }
    Ok(messages
        .into_iter()
        .zip(ids)
        .map(|(message, id)| TranscriptMessage {
            caudra_reasoning_source: message.reasoning_source.clone(),
            caudra_documents: message.documents.clone(),
            caudra_tool_documents: message.tool_result_documents.clone(),
            caudra_compaction_summary: message.is_compaction_summary,
            caudra_reasoning: HostReasoning::of(&message),
            message,
            caudra_identity: Some(MessageIdentity { id, generation }),
        })
        .collect())
}

pub fn history(messages: Vec<TranscriptMessage>) -> History {
    let mut history = History::default();
    for mut message in messages {
        message.message.reasoning_source = message.caudra_reasoning_source;
        message.message.documents = message.caudra_documents;
        message.message.tool_result_documents = message.caudra_tool_documents;
        message.message.is_compaction_summary = message.caudra_compaction_summary;
        for reasoning in message.caudra_reasoning {
            reasoning.restore(&mut message.message);
        }
        match message.caudra_identity {
            Some(identity) => history.push_in(message.message, identity.id),
            None => history.push(message.message),
        }
    }
    history
}

pub fn snapshot(messages: &[TranscriptMessage]) -> Option<GenerationId> {
    let generation = messages.first()?.caudra_identity.as_ref()?.generation;
    messages
        .iter()
        .all(|message| {
            message
                .caudra_identity
                .as_ref()
                .is_some_and(|identity| identity.generation == generation)
        })
        .then_some(generation)
}

#[cfg(test)]
mod tests {
    use caudra_providers::{ContentBlock, Message, ResponsesReasoning, Role};
    use caudra_storage::id::MessageId;
    use serde_json::json;
    use test_case::test_case;

    use super::{Snapshot, TranscriptMessage, encode, history, snapshot};
    use crate::History;

    const THOUGHT: &str = "half a thought";
    const DURATION_MS: u64 = 1_250;
    const ITEM_ID: &str = "rs_child";
    const CIPHERTEXT: &str = "sealed";
    const PROMPT: &str = "inspect the child";
    const ANSWER: &str = "checked";
    const CALL: &str = "child-call";
    const TOOL: &str = "file_read";

    fn retain_snapshot(
        messages: &mut [TranscriptMessage],
        previous: &[TranscriptMessage],
    ) -> Result<(), serde_json::Error> {
        if let (Some(mut next), Some(previous)) = (Snapshot::of(messages)?, Snapshot::of(previous)?)
        {
            next.retain(messages, &previous);
        }
        Ok(())
    }

    #[test_case(false, false; "append_preserves_snapshot")]
    #[test_case(true, false; "rewrite_changes_snapshot")]
    #[test_case(true, true; "changed_content_under_same_id_changes_snapshot")]
    fn snapshots_distinguish_appends_from_rewrites(rewrite: bool, same_id: bool) {
        let mut source = History::default();
        source.push(Message::user(PROMPT.into()));
        let id = source.active_items()[0].group_id;
        let previous = encode(source.active_items()).unwrap();
        if rewrite {
            source.truncate(0);
        }
        if same_id {
            source.push_in(Message::user(ANSWER.into()), id);
        } else {
            source.push(Message::user(ANSWER.into()));
        }
        let mut current = encode(source.active_items()).unwrap();
        retain_snapshot(&mut current, &previous).unwrap();
        assert_eq!(snapshot(&current) == snapshot(&previous), !rewrite);
    }

    #[test_case(false; "current_transcript")]
    #[test_case(true; "legacy_reader")]
    fn task_transcript_keeps_announced_message_and_call_ids(legacy: bool) {
        let prompt = MessageId::generate();
        let assistant = MessageId::generate();
        let mut original = History::default();
        original.push_in(Message::user(PROMPT.into()), prompt);
        let mut answer = Message::user(ANSWER.into());
        answer.role = Role::Assistant;
        answer.content.push(ContentBlock::ToolUse {
            id: CALL.into(),
            name: TOOL.into(),
            input: json!({}),
            thought_signature: None,
        });
        original.push_in(answer, assistant);
        let encoded = encode(original.active_items()).unwrap();
        let generation = encoded[0].caudra_identity.as_ref().unwrap().generation;
        let saved = serde_json::to_string(&encoded).unwrap();
        if legacy {
            let messages: Vec<Message> = serde_json::from_str(&saved).unwrap();
            assert_eq!(
                serde_json::to_value(messages).unwrap(),
                serde_json::to_value(original.as_slice()).unwrap()
            );
        } else {
            let messages: Vec<TranscriptMessage> = serde_json::from_str(&saved).unwrap();
            assert!(
                messages.iter().all(
                    |message| message.caudra_identity.as_ref().unwrap().generation == generation
                )
            );
            let restored = history(messages);
            assert_eq!(restored.active_items()[0].group_id, prompt);
            assert_eq!(restored.active_items()[1].group_id, assistant);
            assert_eq!(
                serde_json::to_value(restored.as_slice()).unwrap(),
                serde_json::to_value(original.as_slice()).unwrap()
            );
        }
    }

    #[test_case(PROMPT; "prompt")]
    #[test_case(ANSWER; "answer")]
    fn old_task_transcripts_have_no_stable_identity(text: &str) {
        let saved = serde_json::to_string(&vec![Message::user(text.into())]).unwrap();
        let messages: Vec<TranscriptMessage> = serde_json::from_str(&saved).unwrap();
        assert!(messages[0].caudra_identity.is_none());
        assert_eq!(history(messages).as_slice()[0].user_text(), Some(text));
    }

    /// A saved transcript still tells which message a compaction left, which
    /// the provider message alone does not serialize.
    #[test_case(true ; "compaction_summary")]
    #[test_case(false ; "plain_reply")]
    fn task_transcripts_keep_the_compaction_summary(summary: bool) {
        let mut source = History::default();
        source.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: ANSWER.into(),
            }],
            is_compaction_summary: summary,
            ..Message::default()
        });
        let saved = serde_json::to_string(&encode(source.active_items()).unwrap()).unwrap();

        let messages: Vec<TranscriptMessage> = serde_json::from_str(&saved).unwrap();

        assert_eq!(messages[0].caudra_compaction_summary, summary);
        assert_eq!(
            history(messages).as_slice()[0].is_compaction_summary,
            summary
        );
    }

    #[test_case(true ; "interrupted")]
    #[test_case(false ; "complete")]
    fn task_transcripts_keep_host_reasoning_fields(interrupted: bool) {
        let mut source = History::default();
        source.push(Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Text {
                    text: ANSWER.into(),
                },
                ContentBlock::Thinking {
                    thinking: THOUGHT.into(),
                    signature: None,
                    duration_ms: Some(DURATION_MS),
                    interrupted,
                    responses: Some(ResponsesReasoning {
                        item_id: ITEM_ID.into(),
                        encrypted_content: Some(CIPHERTEXT.into()),
                    }),
                },
            ],
            ..Message::default()
        });
        let saved = serde_json::to_string(&encode(source.active_items()).unwrap()).unwrap();

        let messages: Vec<TranscriptMessage> = serde_json::from_str(&saved).unwrap();
        let restored = history(messages);

        assert!(matches!(
            &restored.as_slice()[0].content[1],
            ContentBlock::Thinking {
                interrupted: restored_interrupted,
                duration_ms: Some(DURATION_MS),
                responses: Some(ResponsesReasoning { item_id, encrypted_content: Some(ciphertext) }),
                ..
            } if *restored_interrupted == interrupted && item_id == ITEM_ID && ciphertext == CIPHERTEXT
        ));
    }
}
