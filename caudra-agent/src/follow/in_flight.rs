//! What a held session's running turn showed so far that storage does not
//! hold yet, in the order it showed it: its prompts, the message streaming
//! now and the calls still running. The terminal keeps it to tell a server
//! that starts following mid-turn, and the server to tell a browser that
//! opens the session mid-turn.

use caudra_storage::id::CaudraId;

use super::{
    MAX_PROMPT_BYTES, MAX_PROMPTS, MAX_TOOL_OUTPUT_BYTES, Prompt, StreamEvent, head, tail,
};

/// The most of one message's text and thinking kept to replay.
const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
/// The most stretches of text and thinking one message keeps, each begun
/// where the kind changed or a call came between.
const MAX_BLOCKS: usize = 256;
/// The most calls kept; a batch past it replays its newest.
const MAX_CALLS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Block {
    Text,
    Thinking,
}

#[derive(Debug)]
enum Shown {
    Prompt(Prompt),
    Message(CaudraId),
    /// Text or thinking of the message streaming now.
    Block(Block, String),
    Call(Call),
}

#[derive(Debug, Default)]
pub struct InFlight {
    /// What the turn showed that storage does not hold, as it came: at most
    /// [`MAX_PROMPTS`] prompts, one message with at most [`MAX_BLOCKS`]
    /// blocks, and [`MAX_CALLS`] calls.
    shown: Vec<Shown>,
    message: Option<CaudraId>,
    bytes: usize,
}

#[derive(Debug)]
struct Call {
    id: String,
    name: String,
    output: String,
    failed: Option<bool>,
}

impl InFlight {
    /// The message streaming now, which the deltas without one belong to.
    pub fn message(&self) -> Option<CaudraId> {
        self.message
    }

    pub fn apply(&mut self, event: &StreamEvent) {
        match event {
            StreamEvent::Prompt { message, text } => {
                let text = head(text, MAX_PROMPT_BYTES);
                match self.shown.iter_mut().find_map(|shown| match shown {
                    Shown::Prompt(prompt) if prompt.message == *message => Some(prompt),
                    _ => None,
                }) {
                    Some(prompt) => text.clone_into(&mut prompt.text),
                    None => {
                        self.bound(|shown| matches!(shown, Shown::Prompt(_)), MAX_PROMPTS);
                        self.shown.push(Shown::Prompt(Prompt {
                            message: *message,
                            text: text.to_owned(),
                        }));
                    }
                }
            }
            StreamEvent::MessageStarted { message } if self.message != Some(*message) => {
                self.shown
                    .retain(|shown| !matches!(shown, Shown::Message(_) | Shown::Block(..)));
                self.shown.push(Shown::Message(*message));
                self.message = Some(*message);
                self.bytes = 0;
            }
            StreamEvent::MessageStarted { .. } => {}
            StreamEvent::Text { message, text } => self.append(*message, Block::Text, text),
            StreamEvent::Thinking { message, text } => self.append(*message, Block::Thinking, text),
            StreamEvent::ToolStarted { id, name } if self.call(id).is_none() => {
                self.bound(|shown| matches!(shown, Shown::Call(_)), MAX_CALLS);
                self.shown.push(Shown::Call(Call {
                    id: id.clone(),
                    name: name.clone(),
                    output: String::new(),
                    failed: None,
                }));
            }
            StreamEvent::ToolStarted { .. } => {}
            StreamEvent::ToolOutput { id, output } => {
                if let Some(call) = self.call(id) {
                    tail(output, MAX_TOOL_OUTPUT_BYTES).clone_into(&mut call.output);
                }
            }
            StreamEvent::ToolEnded { id, failed } => {
                if let Some(call) = self.call(id) {
                    call.failed = Some(*failed);
                }
            }
            StreamEvent::TurnEnded { .. } => *self = Self::default(),
            StreamEvent::Saved { .. } | StreamEvent::Gap => {}
        }
    }

    /// Forgets the prompts, after a rewrite of the history gave them new
    /// ids, which storage shows them under; the message streaming now, not
    /// in the history yet, and the calls, whose ids a rewrite keeps, stay.
    pub fn rewritten(&mut self) {
        self.shown
            .retain(|shown| !matches!(shown, Shown::Prompt(_)));
    }

    /// Forgets what storage now holds: the prompts and the message `stored`
    /// names, and each call `finished` names.
    pub fn stored(&mut self, stored: impl Fn(CaudraId) -> bool, finished: impl Fn(&str) -> bool) {
        let message_stored = self.message.is_some_and(&stored);
        if message_stored {
            self.bytes = 0;
        }
        self.shown.retain(|shown| match shown {
            Shown::Prompt(prompt) => !stored(prompt.message),
            Shown::Message(_) => true,
            Shown::Block(..) => !message_stored,
            Shown::Call(call) => !finished(&call.id),
        });
    }

    /// Where the turn stands, without the text it streamed: its prompts, the
    /// message streaming now, and the calls still running with the last of
    /// their output seen.
    pub fn running(mut self) -> Self {
        self.shown.retain(|shown| match shown {
            Shown::Block(..) => false,
            Shown::Call(call) => call.failed.is_none(),
            Shown::Prompt(_) | Shown::Message(_) => true,
        });
        Self {
            shown: self.shown,
            message: self.message,
            bytes: 0,
        }
    }

    /// What tells someone who saw none of it all this shows, in the order
    /// it showed it.
    pub fn replay(&self) -> Vec<StreamEvent> {
        let mut events = Vec::new();
        for shown in &self.shown {
            match shown {
                Shown::Prompt(Prompt { message, text }) => events.push(StreamEvent::Prompt {
                    message: *message,
                    text: text.clone(),
                }),
                Shown::Message(message) => {
                    events.push(StreamEvent::MessageStarted { message: *message })
                }
                Shown::Block(block, text) => {
                    let Some(message) = self.message else {
                        continue;
                    };
                    let text = text.clone();
                    events.push(match block {
                        Block::Text => StreamEvent::Text { message, text },
                        Block::Thinking => StreamEvent::Thinking { message, text },
                    });
                }
                Shown::Call(call) => {
                    events.push(StreamEvent::ToolStarted {
                        id: call.id.clone(),
                        name: call.name.clone(),
                    });
                    if !call.output.is_empty() {
                        events.push(StreamEvent::ToolOutput {
                            id: call.id.clone(),
                            output: call.output.clone(),
                        });
                    }
                    if let Some(failed) = call.failed {
                        events.push(StreamEvent::ToolEnded {
                            id: call.id.clone(),
                            failed,
                        });
                    }
                }
            }
        }
        events
    }

    /// Adds `text` to the message streaming now: to the stretch of its kind
    /// it continues, as a browser shows it, else as a stretch of its own,
    /// after all shown so far, as a call or another kind came between.
    fn append(&mut self, message: CaudraId, block: Block, text: &str) {
        if self.message != Some(message) || self.bytes + text.len() > MAX_MESSAGE_BYTES {
            return;
        }
        let continued = self
            .shown
            .iter_mut()
            .rev()
            .find(|shown| !matches!(shown, Shown::Prompt(_)))
            .and_then(|shown| match shown {
                Shown::Block(last, kept) if *last == block => Some(kept),
                _ => None,
            });
        if let Some(kept) = continued {
            kept.push_str(text);
        } else if self
            .shown
            .iter()
            .filter(|shown| matches!(shown, Shown::Block(..)))
            .count()
            < MAX_BLOCKS
        {
            self.shown.push(Shown::Block(block, text.to_owned()));
        } else {
            return;
        }
        self.bytes += text.len();
    }

    /// Drops the oldest of what `kind` matches while `max` of them are kept,
    /// silently: storage shows it once it holds it.
    fn bound(&mut self, kind: impl Fn(&Shown) -> bool, max: usize) {
        if self.shown.iter().filter(|shown| kind(shown)).count() >= max
            && let Some(oldest) = self.shown.iter().position(kind)
        {
            self.shown.remove(oldest);
        }
    }

    fn call(&mut self, id: &str) -> Option<&mut Call> {
        self.shown.iter_mut().find_map(|shown| match shown {
            Shown::Call(call) if call.id == id => Some(call),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "Hel";
    const SECOND: &str = "lo";
    const THOUGHT: &str = "pondering";
    const CALL: &str = "call-1";
    const TOOL: &str = "shell";
    const OUTPUT: &str = "line\n";
    const PROMPT: &str = "rename foo to bar";
    const QUEUED: &str = "then run the tests";
    const STEERED: &str = "use the new name";

    fn streamed(message: CaudraId) -> InFlight {
        let mut in_flight = InFlight::default();
        for event in [
            StreamEvent::MessageStarted { message },
            StreamEvent::Thinking {
                message,
                text: THOUGHT.into(),
            },
            StreamEvent::Text {
                message,
                text: FIRST.into(),
            },
            StreamEvent::Text {
                message,
                text: SECOND.into(),
            },
            StreamEvent::ToolStarted {
                id: CALL.into(),
                name: TOOL.into(),
            },
            StreamEvent::ToolOutput {
                id: CALL.into(),
                output: OUTPUT.into(),
            },
        ] {
            in_flight.apply(&event);
        }
        in_flight
    }

    #[test]
    fn replay_tells_the_message_so_far_then_the_running_calls() {
        let message = CaudraId::generate();

        assert_eq!(
            streamed(message).replay(),
            [
                StreamEvent::MessageStarted { message },
                StreamEvent::Thinking {
                    message,
                    text: THOUGHT.into()
                },
                StreamEvent::Text {
                    message,
                    text: format!("{FIRST}{SECOND}")
                },
                StreamEvent::ToolStarted {
                    id: CALL.into(),
                    name: TOOL.into()
                },
                StreamEvent::ToolOutput {
                    id: CALL.into(),
                    output: OUTPUT.into()
                },
            ]
        );
    }

    #[test]
    fn what_storage_holds_is_not_replayed() {
        let message = CaudraId::generate();
        let mut in_flight = streamed(message);

        in_flight.stored(|stored| stored == message, |call| call == CALL);

        assert_eq!(
            in_flight.replay(),
            [StreamEvent::MessageStarted { message }]
        );
    }

    fn prompt(message: CaudraId, text: &str) -> StreamEvent {
        StreamEvent::Prompt {
            message,
            text: text.into(),
        }
    }

    fn call_started(id: &str) -> StreamEvent {
        StreamEvent::ToolStarted {
            id: id.into(),
            name: TOOL.into(),
        }
    }

    /// R3-V1, R4-X1, R5-Y2: every prompt of the turn, those it opened with
    /// and one steered in after a call, is told where it came among what the
    /// turn showed, each until storage holds it.
    #[test]
    fn what_the_turn_showed_is_told_in_the_order_it_came_until_storage_holds_each() {
        let (first, queued, steered) = (
            CaudraId::generate(),
            CaudraId::generate(),
            CaudraId::generate(),
        );
        let (message, after) = (CaudraId::generate(), CaudraId::generate());
        let mut in_flight = InFlight::default();
        for event in [
            prompt(first, PROMPT),
            prompt(queued, QUEUED),
            StreamEvent::MessageStarted { message },
            call_started(CALL),
            prompt(steered, STEERED),
            StreamEvent::MessageStarted { message: after },
        ] {
            in_flight.apply(&event);
        }

        let told = in_flight.replay();
        in_flight.stored(|stored| stored == first, |_| false);

        assert_eq!(
            told,
            [
                prompt(first, PROMPT),
                prompt(queued, QUEUED),
                call_started(CALL),
                prompt(steered, STEERED),
                StreamEvent::MessageStarted { message: after },
            ]
        );
        assert_eq!(
            in_flight.replay(),
            [
                prompt(queued, QUEUED),
                call_started(CALL),
                prompt(steered, STEERED),
                StreamEvent::MessageStarted { message: after },
            ]
        );
    }

    /// R5-Y2: text that goes on after a prompt steered in mid-message is
    /// told with the message's text before it, as a browser shows it, and
    /// text after a call is told after the call.
    #[test]
    fn text_goes_with_the_stretch_it_continues() {
        let (message, steered) = (CaudraId::generate(), CaudraId::generate());
        let mut in_flight = InFlight::default();
        for event in [
            StreamEvent::MessageStarted { message },
            StreamEvent::Text {
                message,
                text: FIRST.into(),
            },
            prompt(steered, STEERED),
            StreamEvent::Text {
                message,
                text: SECOND.into(),
            },
            call_started(CALL),
            StreamEvent::Text {
                message,
                text: SECOND.into(),
            },
        ] {
            in_flight.apply(&event);
        }

        assert_eq!(
            in_flight.replay(),
            [
                StreamEvent::MessageStarted { message },
                StreamEvent::Text {
                    message,
                    text: format!("{FIRST}{SECOND}")
                },
                prompt(steered, STEERED),
                call_started(CALL),
                StreamEvent::Text {
                    message,
                    text: SECOND.into()
                },
            ]
        );
    }

    /// R4-X1: a prompt told again, as after a reconnect, replaces its copy.
    #[test]
    fn a_prompt_told_again_replaces_its_copy() {
        let message = CaudraId::generate();
        let mut in_flight = InFlight::default();

        in_flight.apply(&prompt(message, PROMPT));
        in_flight.apply(&prompt(message, PROMPT));

        assert_eq!(in_flight.replay(), [prompt(message, PROMPT)]);
    }

    /// R4-X1: a turn given ever more prompts keeps its newest.
    #[test]
    fn the_prompts_kept_are_bounded() {
        let ids: Vec<CaudraId> = (0..=MAX_PROMPTS).map(|_| CaudraId::generate()).collect();
        let mut in_flight = InFlight::default();

        for &id in &ids {
            in_flight.apply(&prompt(id, PROMPT));
        }

        assert_eq!(
            in_flight.replay(),
            ids[1..]
                .iter()
                .map(|&id| prompt(id, PROMPT))
                .collect::<Vec<_>>()
        );
    }

    fn prompted(first: CaudraId, message: CaudraId) -> InFlight {
        let mut in_flight = InFlight::default();
        in_flight.apply(&prompt(first, PROMPT));
        for event in streamed(message).replay() {
            in_flight.apply(&event);
        }
        in_flight
    }

    /// R6-Z3: what a terminal tells again as it reconnects mid-turn, the
    /// message streaming and the calls still running, changes nothing:
    /// the order stays and no call shows twice.
    #[test]
    fn what_a_reconnect_tells_again_changes_nothing() {
        let (first, message) = (CaudraId::generate(), CaudraId::generate());
        let mut in_flight = prompted(first, message);
        let told = in_flight.replay();

        for event in prompted(first, message).running().replay() {
            in_flight.apply(&event);
        }

        assert_eq!(in_flight.replay(), told);
    }

    /// R6-Z1: a rewrite forgets the prompts, which it gave new ids, and
    /// keeps the message streaming with its text and the calls.
    #[test]
    fn a_rewrite_forgets_only_the_prompts() {
        let (first, message) = (CaudraId::generate(), CaudraId::generate());
        let mut in_flight = prompted(first, message);

        in_flight.rewritten();

        assert_eq!(in_flight.replay(), streamed(message).replay());
    }

    #[test]
    fn a_delta_of_another_message_is_not_kept() {
        let message = CaudraId::generate();
        let mut in_flight = InFlight::default();
        in_flight.apply(&StreamEvent::MessageStarted { message });

        in_flight.apply(&StreamEvent::Text {
            message: CaudraId::generate(),
            text: FIRST.into(),
        });

        assert_eq!(
            in_flight.replay(),
            [StreamEvent::MessageStarted { message }]
        );
    }

    #[test]
    fn a_turn_end_forgets_everything() {
        let mut in_flight = streamed(CaudraId::generate());

        in_flight.apply(&StreamEvent::TurnEnded {
            cancelled: false,
            error: None,
        });

        assert!(in_flight.replay().is_empty());
    }
}
