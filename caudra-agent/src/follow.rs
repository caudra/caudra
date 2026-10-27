//! Following a session a terminal holds: the terminal opens a connection to
//! the running `caudra serve` of its state directory and streams its turns
//! there, so a browser shows them live, read-only. The server only answers
//! on that connection; it never connects to a terminal or asks it anything.
//!
//! Frames are JSON, each after its length as four big-endian bytes.

mod client;
mod connect;
mod hub;
mod in_flight;
#[cfg(windows)]
pub mod pipe;

use std::io::{self, Read, Write};
use std::iter;
use std::time::Duration;

use caudra_providers::{HistoryItem, HistoryItemKind, UserOrigin};
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::TitleSource;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use client::{
    FollowClient, FollowTiming, Holdings, SERVE_DISCOVERY_INTERVAL, following, start_following,
};
pub use hub::{
    FollowEvent, FollowHub, HubRefusal, MAX_FOLLOWED_SESSIONS, MAX_TERMINALS, Subscription,
    TerminalLink, Told,
};
pub use in_flight::InFlight;

pub const FOLLOW_PROTOCOL_VERSION: u32 = 2;
pub const LEASE_RECHECK: Duration = Duration::from_secs(1);
/// Where a terminal opens its follow connection: on the server's control
/// channel, off the browser's `/api`.
pub const FOLLOW_PATH: &str = "/control/follow";
/// What the HTTP/1 upgrade to a follow connection names.
pub const FOLLOW_UPGRADE: &str = "caudra-follow";
/// The longest frame either side sends or takes.
pub const MAX_FRAME_BYTES: usize = 256 * 1024;
/// The most of one text or thinking delta a frame carries.
pub const MAX_DELTA_BYTES: usize = 64 * 1024;
/// The most of a tool call's live output a frame carries: its tail.
pub const MAX_TOOL_OUTPUT_BYTES: usize = 16 * 1024;
/// The most sessions one terminal names as held.
pub const MAX_HELD_SESSIONS: usize = 64;
/// The most of what one prompt shows that its event carries.
pub const MAX_PROMPT_BYTES: usize = 32 * 1024;
/// What a prompt shows for each image it holds, as a browser shows a
/// stored one.
pub const IMAGE_PLACEHOLDER: &str = "[image]";
/// The most prompts of one turn told; a turn given more tells its newest.
pub(crate) const MAX_PROMPTS: usize = 16;
const LENGTH_BYTES: usize = 4;
/// What an event frame takes besides its text, with room to spare: its
/// field names, its session and message ids, and its quotes.
const EVENT_ENVELOPE_BYTES: usize = 1024;
/// The most a piece of text may take once escaped, so its frame fits.
const MAX_PIECE_BYTES: usize = MAX_FRAME_BYTES - EVENT_ENVELOPE_BYTES;
/// What JSON writes for a control character other than the short escapes.
const UNICODE_ESCAPE_BYTES: usize = 6;
const SHORT_ESCAPE_BYTES: usize = 2;
const _: () = assert!(MAX_PROMPT_BYTES * UNICODE_ESCAPE_BYTES <= MAX_PIECE_BYTES);
/// Where a Windows server's follow pipes are named, each after a random id.
#[cfg(any(windows, test))]
pub const PIPE_PREFIX: &str = r"\\.\pipe\caudra-follow-";

pub const UNSUPPORTED_VERSION: &str = "this server speaks another follow protocol version";
pub const NOT_THE_PEER: &str = "the hello names a process other than the one connected";
pub const NOT_THIS_USER: &str = "the process connected runs as another user";
pub const LEASE_NOT_HELD: &str = "the process the hello names does not hold this session's lease";
pub const TOO_MANY_SESSIONS: &str = "a terminal may name at most 64 held sessions";
pub const TOO_MANY_TERMINALS: &str = "too many terminals follow this server";
pub const HELLO_FIRST: &str = "a follow connection starts with a hello";

/// What a terminal sends on its follow connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalFrame {
    Hello {
        version: u32,
        pid: u32,
        sessions: Vec<CaudraId>,
    },
    /// Every session the terminal holds now, in place of what it said before.
    Hold { sessions: Vec<CaudraId> },
    /// Establishes a load on this link, after validating its session's lease.
    Begin { session: CaudraId, incarnation: u64 },
    Event {
        session: CaudraId,
        incarnation: u64,
        epoch: Epoch,
        event: StreamEvent,
    },
}

/// Which rewrite of a session's history an event was observed in: the
/// session's rewrite generation, which each compaction, revert and unrevert
/// carries one on and storage keeps with the history it left. A terminal
/// stamps each event with the generation its agent was in when it produced
/// it, a server reads it from storage, and they agree once storage holds what
/// the terminal saved; until then the terminal's is the newer. A count, so
/// no two processes' clocks decide which came first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Epoch(pub u64);

/// What a held session does, as it happens. Each names the id its stored
/// item will carry, so the server shows the stored one in its place.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StreamEvent {
    /// A prompt the turn answers, ahead of everything the turn shows: all
    /// it shows, in one frame, in place of any copy of it told before.
    Prompt {
        message: CaudraId,
        text: String,
    },
    MessageStarted {
        message: CaudraId,
    },
    Text {
        message: CaudraId,
        text: String,
    },
    Thinking {
        message: CaudraId,
        text: String,
    },
    ToolStarted {
        id: String,
        name: String,
    },
    /// The tail of everything the call printed so far.
    ToolOutput {
        id: String,
        output: String,
    },
    ToolEnded {
        id: String,
        failed: bool,
    },
    TurnEnded {
        cancelled: bool,
        error: Option<String>,
    },
    /// The terminal handed its first `items` history items to storage.
    Saved {
        items: u64,
    },
    /// The terminal dropped events of this session, which storage fills in.
    Gap,
}

/// What the server answers on a terminal's follow connection, and all it
/// ever sends there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerFrame {
    /// The hello was taken: which sessions a browser follows now, and those
    /// the terminal named but may not stream.
    Welcome {
        followed: Vec<CaudraId>,
        refused: Vec<RefusedSession>,
    },
    /// The sessions a browser follows now, after a change.
    Followed {
        sessions: Vec<CaudraId>,
        refused: Vec<RefusedSession>,
    },
    /// The connection is refused, and closes.
    Refused { reason: String },
}

impl StreamEvent {
    /// Whether it shows something of the turn, which an epoch newer than the
    /// one it was observed in leaves stale. An end, a save and a gap show
    /// nothing, and hold whenever they were said.
    pub fn shows(&self) -> bool {
        !matches!(
            self,
            Self::TurnEnded { .. } | Self::Saved { .. } | Self::Gap
        )
    }

    /// This event as events whose text, once escaped, fits a frame: text
    /// and thinking split where they grow too long, which their readers
    /// join again, and every other event as it is.
    pub fn pieces(self) -> Vec<Self> {
        match self {
            Self::Text { message, text } => split_escaped(&text)
                .map(|text| Self::Text {
                    message,
                    text: text.to_owned(),
                })
                .collect(),
            Self::Thinking { message, text } => split_escaped(&text)
                .map(|text| Self::Thinking {
                    message,
                    text: text.to_owned(),
                })
                .collect(),
            event => vec![event],
        }
    }
}

/// A prompt a turn answers: the id storage keeps it under, and what it
/// shows as, at most [`MAX_PROMPT_BYTES`] of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    pub message: CaudraId,
    pub text: String,
}

/// A prompt found in history, before any of its text is copied.
struct Given<'a> {
    message: CaudraId,
    text: Option<&'a str>,
    images: usize,
}

impl Given<'_> {
    fn shown(self) -> Option<Prompt> {
        let mut text = head(self.text.unwrap_or_default(), MAX_PROMPT_BYTES).to_owned();
        for _ in 0..self.images {
            if text.len() + IMAGE_PLACEHOLDER.len() > MAX_PROMPT_BYTES {
                break;
            }
            text.push_str(IMAGE_PLACEHOLDER);
        }
        (!text.is_empty()).then_some(Prompt {
            message: self.message,
            text,
        })
    }
}

/// The prompts the turn under way in `items` answers that came after the
/// one `sent` names, oldest first and at most [`MAX_PROMPTS`]: the last the
/// user gave in a row since a run last ended, whatever the model did since,
/// as a turn that calls a tool first holds its call before anyone hears of
/// it. Only these are copied. With them comes what names the newest, for
/// the next call's `sent`: when it happened, which a compaction's copy of it
/// keeps under its new id, so a prompt sent before a compaction never goes
/// again as its copy.
pub(crate) fn opening_prompts(
    items: &[HistoryItem],
    sent: Option<CaudraId>,
) -> (Vec<Prompt>, Option<CaudraId>) {
    let mut given: Vec<Given> = Vec::new();
    let mut newest = None;
    let latest = items
        .iter()
        .rev()
        .skip_while(|item| !is_prompt(item))
        .take_while(|item| in_a_row(item) && (sent.is_none() || Some(sent_as(item)) != sent))
        .filter(|item| is_prompt(item));
    for item in latest {
        newest = newest.or(Some(sent_as(item)));
        let images = match &item.kind {
            HistoryItemKind::User { images, .. } => images.len(),
            _ => 0,
        };
        if let Some(prompt) = given.last_mut()
            && prompt.message == item.group_id
        {
            prompt.text = item.first_user_text().or(prompt.text);
            prompt.images += images;
            continue;
        }
        if given.len() == MAX_PROMPTS {
            break;
        }
        given.push(Given {
            message: item.group_id,
            text: item.first_user_text(),
            images,
        });
    }
    let prompts = given.into_iter().rev().filter_map(Given::shown).collect();
    (prompts, newest)
}

/// What names `item` as sent: when it happened, or for a copy whose
/// original is unknown, the copy itself, so it goes once.
fn sent_as(item: &HistoryItem) -> CaudraId {
    item.happened_at().unwrap_or(item.id)
}

fn is_prompt(item: &HistoryItem) -> bool {
    matches!(
        item.kind,
        HistoryItemKind::User {
            origin: UserOrigin::Turn,
            ..
        }
    )
}

/// Whether `item` may sit among the prompts a turn opens with: what the
/// user gave, and never a marker that ended a run.
fn in_a_row(item: &HistoryItem) -> bool {
    matches!(
        &item.kind,
        HistoryItemKind::User { origin, .. } if *origin != UserOrigin::Synthetic
    )
}

/// `text` in pieces that each take at most [`MAX_PIECE_BYTES`] once
/// escaped as a JSON string, cut between characters.
fn split_escaped(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut escaped = 0;
        let end = rest
            .char_indices()
            .find(|&(_, character)| {
                escaped += escaped_len(character);
                escaped > MAX_PIECE_BYTES
            })
            .map_or(rest.len(), |(end, _)| end);
        let (piece, after) = rest.split_at(end);
        rest = after;
        Some(piece)
    })
}

/// What `character` takes in a JSON string as `serde_json` writes it.
fn escaped_len(character: char) -> usize {
    match character {
        '"' | '\\' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t' => SHORT_ESCAPE_BYTES,
        '\0'..='\u{1f}' => UNICODE_ESCAPE_BYTES,
        _ => character.len_utf8(),
    }
}

/// How the process at the other end of a follow connection differs from
/// the one it should be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerMismatch {
    /// It is not the process named: in the hello, or in the serve record.
    OtherProcess,
    OtherUser,
}

/// Whether `peer`, the process the operating system says is at the other
/// end, if it says, is `named`, and runs as this user.
pub fn peer_mismatch(peer: Option<u32>, named: u32, same_user: bool) -> Option<PeerMismatch> {
    if peer != Some(named) {
        return Some(PeerMismatch::OtherProcess);
    }
    (!same_user).then_some(PeerMismatch::OtherUser)
}

/// Whether `name` is a follow pipe as a server names one: [`PIPE_PREFIX`],
/// then an id written as ids are written, and nothing else, so no record
/// points a terminal at another pipe or at a path past the prefix.
#[cfg(any(windows, test))]
fn is_follow_pipe(name: &str) -> bool {
    name.strip_prefix(PIPE_PREFIX).is_some_and(|written| {
        written
            .parse::<CaudraId>()
            .is_ok_and(|id| id.to_string() == written)
    })
}

/// The security descriptor, in SDDL, of an object the user `sid` owns and
/// alone may open: one entry for that user and nobody else, none inherited.
#[cfg(any(windows, test))]
fn user_only_descriptor(sid: &str) -> String {
    format!("O:{sid}D:P(A;;GA;;;{sid})")
}

/// How a follow pipe differs from the one its server record names.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PipeMismatch {
    /// Another user created it. A pipe's owner is fixed as it is created,
    /// which no later process reusing its server's pid changes.
    OtherOwner,
    Server(PeerMismatch),
}

/// Whether a follow pipe this user `owned` and `server` serves is the
/// server `named`, running as this user.
#[cfg(any(windows, test))]
fn pipe_mismatch(
    owned: bool,
    server: Option<u32>,
    named: u32,
    same_user: bool,
) -> Option<PipeMismatch> {
    if !owned {
        return Some(PipeMismatch::OtherOwner);
    }
    peer_mismatch(server, named, same_user).map(PipeMismatch::Server)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RefusedSession {
    pub session: CaudraId,
    pub reason: String,
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("a follow frame of {0} bytes is longer than {MAX_FRAME_BYTES}")]
    TooLong(usize),
    #[error("a follow frame is not valid: {0}")]
    Invalid(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// `frame` with its length ahead of it.
pub fn encode_frame(frame: &impl Serialize) -> Result<Vec<u8>, FrameError> {
    let mut bytes = vec![0; LENGTH_BYTES];
    serde_json::to_writer(&mut bytes, frame)?;
    let length = bytes.len() - LENGTH_BYTES;
    if length > MAX_FRAME_BYTES {
        return Err(FrameError::TooLong(length));
    }
    bytes[..LENGTH_BYTES].copy_from_slice(&(length as u32).to_be_bytes());
    Ok(bytes)
}

/// How long the frame after `header` is, if it is short enough to take.
pub fn frame_length(header: [u8; LENGTH_BYTES]) -> Result<usize, FrameError> {
    let length = u32::from_be_bytes(header) as usize;
    if length > MAX_FRAME_BYTES {
        return Err(FrameError::TooLong(length));
    }
    Ok(length)
}

pub fn decode_frame<T: DeserializeOwned>(body: &[u8]) -> Result<T, FrameError> {
    Ok(serde_json::from_slice(body)?)
}

pub(crate) fn write_frame(
    writer: &mut impl Write,
    frame: &impl Serialize,
) -> Result<(), FrameError> {
    writer.write_all(&encode_frame(frame)?)?;
    Ok(())
}

pub(crate) fn read_frame<T: DeserializeOwned>(reader: &mut impl Read) -> Result<T, FrameError> {
    let mut header = [0; LENGTH_BYTES];
    reader.read_exact(&mut header)?;
    let mut body = vec![0; frame_length(header)?];
    reader.read_exact(&mut body)?;
    decode_frame(&body)
}

/// At most the last `max` bytes of `text`, starting on a character boundary.
pub fn tail(text: &str, max: usize) -> &str {
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// At most the first `max` bytes of `text`, ending on a character boundary.
pub fn head(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_providers::{
        ContentBlock, ImageMediaType, ImageSource, Message, Role, expand_message_in,
    };
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::agent::History;

    const WIDE: &str = "aé€😀";
    const ANCHOR: &str = "[compacted]";
    /// The messages a compaction sums up: a turn before the one under way.
    const SUMMARIZED: usize = 2;
    const FIRST_PROMPT: &str = "first prompt";
    const QUEUED_PROMPT: &str = "queued behind it";
    const MODEL_TEXT: &str = "what the model reads";
    const SHOWN_TEXT: &str = "what the user typed";
    const CALL: &str = "call-1";
    const TOOL: &str = "shell";
    const RESULT: &str = "done";
    const REPLY: &str = "renamed";
    const OBSERVED: &str = "a file changed";
    const IMAGE_DATA: &str = "b64data";
    const CANCEL_MARKER: &str = "[Cancelled by user]";
    const LONG_TEXT_BYTES: usize = 300 * 1024;

    #[test_case(0, "" ; "nothing")]
    #[test_case(4, "😀" ; "whole_last_char")]
    #[test_case(5, "😀" ; "never_half_a_char")]
    #[test_case(100, WIDE ; "all")]
    fn tail_keeps_whole_characters(max: usize, kept: &str) {
        assert_eq!(tail(WIDE, max), kept);
    }

    #[test_case(0, "" ; "nothing")]
    #[test_case(2, "a" ; "never_half_a_char")]
    #[test_case(3, "aé" ; "whole_char")]
    #[test_case(100, WIDE ; "all")]
    fn head_keeps_whole_characters(max: usize, kept: &str) {
        assert_eq!(head(WIDE, max), kept);
    }

    #[test]
    fn a_frame_round_trips() {
        let frame = TerminalFrame::Event {
            session: CaudraId::generate(),
            incarnation: 0,
            epoch: Epoch(3),
            event: StreamEvent::Saved { items: 3 },
        };

        let bytes = encode_frame(&frame).unwrap();

        assert_eq!(
            read_frame::<TerminalFrame>(&mut bytes.as_slice()).unwrap(),
            frame
        );
    }

    /// R2-W3: text that escapes to far more than a frame takes, such as
    /// control characters, goes in pieces that each fit and join whole.
    #[test_case("\u{1}" ; "control_characters")]
    #[test_case("\"" ; "quotes")]
    #[test_case("x" ; "plain")]
    #[test_case("😀" ; "wide")]
    fn text_goes_in_pieces_that_each_fit_a_frame(unit: &str) {
        let session = CaudraId::generate();
        let message = CaudraId::generate();
        let text = unit.repeat(LONG_TEXT_BYTES / unit.len());

        let pieces = StreamEvent::Text {
            message,
            text: text.clone(),
        }
        .pieces();

        let mut joined = String::new();
        for piece in pieces {
            encode_frame(&TerminalFrame::Event {
                session,
                incarnation: 0,
                epoch: Epoch(3),
                event: piece.clone(),
            })
            .unwrap();
            let StreamEvent::Text { text, .. } = piece else {
                panic!("a text piece is text");
            };
            joined.push_str(&text);
        }
        assert_eq!(joined, text);
    }

    const PID: u32 = 4242;
    const SID: &str = "S-1-5-21-1004336348-1177238915-682003330-512";
    const OWNER_ENTRY: &str = "O:";
    /// A DACL that inherits no entry.
    const PROTECTED_DACL: &str = "D:P";
    const ALLOW_ENTRY: &str = "(A;";
    /// Everyone, anonymous callers, built-in users, authenticated users.
    const OTHERS: [&str; 4] = ["WD", "AN", "BU", "AU"];

    #[test_case(Some(PID), true, None ; "this_users_named_process")]
    #[test_case(Some(PID + 1), true, Some(PeerMismatch::OtherProcess) ; "another_process")]
    #[test_case(None, true, Some(PeerMismatch::OtherProcess) ; "an_unknown_process")]
    #[test_case(Some(PID), false, Some(PeerMismatch::OtherUser) ; "another_user")]
    fn only_this_users_named_process_is_trusted(
        peer: Option<u32>,
        same_user: bool,
        mismatch: Option<PeerMismatch>,
    ) {
        assert_eq!(peer_mismatch(peer, PID, same_user), mismatch);
    }

    /// R3-V5: a pipe another user created is refused whichever process
    /// serves it and whoever that runs as.
    #[test_case(true, Some(PID), true, None ; "this_users_pipe_and_server")]
    #[test_case(false, Some(PID), true, Some(PipeMismatch::OtherOwner) ; "another_users_pipe")]
    #[test_case(true, Some(PID + 1), true, Some(PipeMismatch::Server(PeerMismatch::OtherProcess)) ; "another_server")]
    #[test_case(true, Some(PID), false, Some(PipeMismatch::Server(PeerMismatch::OtherUser)) ; "a_server_of_another_user")]
    fn only_a_pipe_this_user_owns_is_trusted(
        owned: bool,
        server: Option<u32>,
        same_user: bool,
        mismatch: Option<PipeMismatch>,
    ) {
        assert_eq!(pipe_mismatch(owned, server, PID, same_user), mismatch);
    }

    /// R5-Y6: only the exact name a server gives its pipe is opened, never
    /// one that goes on past the id or names another pipe.
    #[test_case("{prefix}{id}", true ; "as_a_server_names_it")]
    #[test_case("{prefix}", false ; "the_prefix_alone")]
    #[test_case(r"{prefix}{id}\..\other", false ; "a_path_past_the_id")]
    #[test_case(r"{prefix}..\other", false ; "a_parent_past_the_prefix")]
    #[test_case("{prefix}{id}/other", false ; "a_slash_past_the_id")]
    #[test_case("{prefix}{id} ", false ; "a_space_past_the_id")]
    #[test_case("{prefix}0{id}", false ; "a_character_no_id_has")]
    #[test_case(r"\\.\pipe\other-{id}", false ; "another_pipe")]
    fn only_a_pipe_named_as_a_server_names_one_is_opened(name: &str, opened: bool) {
        let name = name
            .replace("{prefix}", PIPE_PREFIX)
            .replace("{id}", &CaudraId::generate().to_string());

        assert_eq!(is_follow_pipe(&name), opened, "{name}");
    }

    /// R2-W1, R3-V5: the follow pipe is owned by the user who serves it and
    /// grants that user alone, with no entry for everyone, other users, or
    /// anonymous callers, and inherits none.
    #[test]
    fn the_follow_pipe_grants_its_user_alone() {
        let descriptor = user_only_descriptor(SID);

        assert!(
            descriptor.starts_with(&format!("{OWNER_ENTRY}{SID}{PROTECTED_DACL}")),
            "{descriptor}"
        );
        assert_eq!(descriptor.matches(ALLOW_ENTRY).count(), 1, "{descriptor}");
        assert!(descriptor.ends_with(&format!(";{SID})")), "{descriptor}");
        for others in OTHERS {
            assert!(!descriptor.contains(&format!(";{others})")), "{descriptor}");
        }
    }

    fn items(messages: Vec<(Message, CaudraId)>) -> Vec<HistoryItem> {
        let mut items = Vec::new();
        for (message, group) in messages {
            let parent = items.last().map(|item: &HistoryItem| item.id);
            items.extend(expand_message_in(&message, parent, group));
        }
        items
    }

    fn reply() -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: REPLY.into() }],
            ..Message::default()
        }
    }

    fn prompt(message: CaudraId, text: &str) -> Prompt {
        Prompt {
            message,
            text: text.into(),
        }
    }

    /// R3-V1: what a turn answers is each prompt the user last gave in a
    /// row, as it shows, without the results and observations among them,
    /// however much the model did since.
    #[test]
    fn the_opening_prompts_are_the_last_the_user_gave_in_a_row() {
        let (first, queued, given) = (
            CaudraId::generate(),
            CaudraId::generate(),
            CaudraId::generate(),
        );
        let first_turn = items(vec![
            (Message::user(FIRST_PROMPT.into()), first),
            (Message::user(QUEUED_PROMPT.into()), queued),
        ]);
        let steered = items(vec![
            (Message::user(FIRST_PROMPT.into()), first),
            (
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::tool_use(CALL, TOOL, json!({}))],
                    ..Message::default()
                },
                CaudraId::generate(),
            ),
            (
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: CALL.into(),
                        content: RESULT.into(),
                        is_error: false,
                        output_ref: None,
                    }],
                    ..Message::default()
                },
                CaudraId::generate(),
            ),
            (
                Message::user_display(MODEL_TEXT.into(), SHOWN_TEXT.into()),
                given,
            ),
            (Message::observation(OBSERVED.into()), CaudraId::generate()),
        ]);
        let calling = items(vec![
            (Message::user(FIRST_PROMPT.into()), first),
            (
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::tool_use(CALL, TOOL, json!({}))],
                    ..Message::default()
                },
                CaudraId::generate(),
            ),
        ]);
        let answered = items(vec![
            (Message::user(FIRST_PROMPT.into()), first),
            (reply(), CaudraId::generate()),
        ]);

        assert_eq!(
            prompts(&first_turn, None),
            [prompt(first, FIRST_PROMPT), prompt(queued, QUEUED_PROMPT)]
        );
        assert_eq!(prompts(&steered, None), [prompt(given, SHOWN_TEXT)]);
        assert_eq!(prompts(&calling, None), [prompt(first, FIRST_PROMPT)]);
        assert_eq!(prompts(&answered, None), [prompt(first, FIRST_PROMPT)]);
        assert_eq!(prompts(&[], None), []);
    }

    /// R4-X1: only the prompts after the last one sent go, and a marker
    /// that ended a run ends the prompts a later turn opens with.
    #[test]
    fn only_the_prompts_after_the_last_sent_since_a_run_ended_go() {
        let (cancelled, first, queued) = (
            CaudraId::generate(),
            CaudraId::generate(),
            CaudraId::generate(),
        );
        let history = items(vec![
            (Message::user(FIRST_PROMPT.into()), cancelled),
            (
                Message::synthetic(CANCEL_MARKER.into()),
                CaudraId::generate(),
            ),
            (Message::user(QUEUED_PROMPT.into()), first),
            (Message::user(MODEL_TEXT.into()), queued),
        ]);

        assert_eq!(
            prompts(&history, None),
            [prompt(first, QUEUED_PROMPT), prompt(queued, MODEL_TEXT)]
        );
        assert_eq!(
            prompts(&history, origin(&history, cancelled)),
            [prompt(first, QUEUED_PROMPT), prompt(queued, MODEL_TEXT)]
        );
        assert_eq!(
            prompts(&history, origin(&history, first)),
            [prompt(queued, MODEL_TEXT)]
        );
        assert_eq!(prompts(&history, origin(&history, queued)), []);
        assert_eq!(opening_prompts(&history, None).1, origin(&history, queued));
    }

    fn prompts(items: &[HistoryItem], sent: Option<CaudraId>) -> Vec<Prompt> {
        opening_prompts(items, sent).0
    }

    /// When the message `group` in `items` happened.
    fn origin(items: &[HistoryItem], group: CaudraId) -> Option<CaudraId> {
        items
            .iter()
            .rfind(|item| item.group_id == group)
            .and_then(HistoryItem::happened_at)
    }

    /// R5-Y3: a prompt a compaction copied under a new id is the one it
    /// copied, so once sent it never goes again as its copy.
    #[test]
    fn a_prompt_sent_before_a_compaction_does_not_go_again_as_its_copy() {
        let mut history = History::new(vec![
            Message::user(FIRST_PROMPT.into()),
            reply(),
            Message::user(QUEUED_PROMPT.into()),
        ]);
        let (sent, newest) = opening_prompts(history.active_items(), None);
        let superseded = history.item_at_message_boundary(SUMMARIZED);
        let tail = history.as_slice()[SUMMARIZED..].to_vec();
        history.replace_superseding(
            [vec![Message::synthetic(ANCHOR.into()), reply()], tail].concat(),
            superseded,
        );
        let copied = history.active_items();

        assert_eq!(sent.len(), 1);
        assert_ne!(
            copied.last().map(|item| item.group_id),
            Some(sent[0].message)
        );
        assert_eq!(prompts(copied, newest), []);
    }

    /// R6-Z5: a copy whose original a compaction could not match names
    /// itself as sent, so it goes once, not on every turn's start.
    #[test]
    fn a_copy_of_an_unknown_original_goes_once() {
        let mut history = items(vec![
            (Message::user(FIRST_PROMPT.into()), CaudraId::generate()),
            (reply(), CaudraId::generate()),
            (Message::user(QUEUED_PROMPT.into()), CaudraId::generate()),
        ]);
        let copy = history.last_mut().unwrap();
        copy.stands_for = Some(copy.id);

        let (sent, newest) = opening_prompts(&history, None);

        assert_eq!(sent.len(), 1);
        assert_eq!(prompts(&history, newest), []);
    }

    /// R7-W3: a compaction carries the history a generation on from the one
    /// it was restored in, and an append leaves it there.
    #[test]
    fn a_compaction_carries_the_generation_on() {
        const RESTORED_IN: u64 = 4;
        let mut history = History::new(vec![
            Message::user(FIRST_PROMPT.into()),
            reply(),
            Message::user(QUEUED_PROMPT.into()),
        ])
        .with_rewrite_generation(RESTORED_IN);
        let superseded = history.item_at_message_boundary(SUMMARIZED);
        let tail = history.as_slice()[SUMMARIZED..].to_vec();
        history.replace_superseding(
            [vec![Message::synthetic(ANCHOR.into())], tail].concat(),
            superseded,
        );
        let compacted = history.rewrite_generation();
        history.push(reply());

        assert_eq!(
            [compacted, history.rewrite_generation()],
            [RESTORED_IN + 1; 2]
        );
    }

    fn image() -> ImageSource {
        ImageSource {
            media_type: ImageMediaType::Png,
            data: Arc::from(IMAGE_DATA),
        }
    }

    /// R4-X1: a prompt shows its images as a stored one does, so a prompt
    /// of images alone goes too.
    #[test]
    fn a_prompt_shows_its_images_as_placeholders() {
        let (alone, captioned) = (CaudraId::generate(), CaudraId::generate());
        let history = items(vec![
            (
                Message::user_with_images(String::new(), vec![image()]),
                alone,
            ),
            (
                Message::user_with_images(FIRST_PROMPT.into(), vec![image(), image()]),
                captioned,
            ),
        ]);

        assert_eq!(
            prompts(&history, None),
            [
                prompt(alone, IMAGE_PLACEHOLDER),
                prompt(
                    captioned,
                    &format!("{FIRST_PROMPT}{IMAGE_PLACEHOLDER}{IMAGE_PLACEHOLDER}")
                ),
            ]
        );
    }

    /// R4-X1: what goes is bounded, however many prompts the user queued
    /// and however long each.
    #[test]
    fn the_opening_prompts_are_bounded() {
        let long = "x".repeat(MAX_PROMPT_BYTES * 2);
        let ids: Vec<CaudraId> = (0..=MAX_PROMPTS).map(|_| CaudraId::generate()).collect();
        let history = items(
            ids.iter()
                .map(|&id| (Message::user(long.clone()), id))
                .collect(),
        );

        let prompts = prompts(&history, None);

        assert_eq!(
            prompts
                .iter()
                .map(|prompt| prompt.message)
                .collect::<Vec<_>>(),
            ids[1..]
        );
        assert!(
            prompts
                .iter()
                .all(|prompt| prompt.text.len() == MAX_PROMPT_BYTES)
        );
    }

    #[test]
    fn a_frame_longer_than_the_limit_is_refused_by_its_header() {
        let header = ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes();

        assert!(matches!(frame_length(header), Err(FrameError::TooLong(_))));
    }
}
