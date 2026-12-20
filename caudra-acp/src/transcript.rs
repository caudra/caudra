//! A session's transcript in pages: the units a reader pages through across
//! compaction seams, the tail a load replays to a client that pages, and
//! `_caudra/session/transcript`, which reads the page before what it holds.

use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use agent_client_protocol_schema::v1::{
    AgentResponse, CompactionId, CompactionStatus, CompactionUpdate, Error as AcpError, Meta,
    SessionId, SessionUpdate,
};
use caudra_agent::headless::HistoryWalk;
use caudra_agent::tools::ToolRegistry;
use caudra_agent::{History, StoredSession};
use caudra_providers::transcript_pages::{Stretch, TranscriptUnits, page_start};
use caudra_providers::{HistoryItem, HistoryItemKind};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId as CaudraSessionId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::warn;

use crate::dispatch::ext_response;
use crate::errors::{invalid_params, invalid_request, parse_params};
use crate::outbound::Caller;
use crate::restore::{self, Kept, Walk};
use crate::server::Server;
use crate::structured;
use crate::translate::{META_NAMESPACE, Media};

/// Reads the page of a session's transcript that ends where what the client
/// holds starts.
pub(crate) const SESSION_TRANSCRIPT: &str = "_caudra/session/transcript";
/// A structured client may ask a load for the tail with
/// `_meta.caudra.transcript.tail` and read the pages before it with
/// [`SESSION_TRANSCRIPT`].
pub(crate) const SESSION_TRANSCRIPT_FEATURE: &str = "session/transcript";
/// Where a load asks for the tail, and where its answer says which units the
/// tail holds.
pub(crate) const META_TRANSCRIPT: &str = "transcript";
const TAIL_FIELD: &str = "tail";
/// About how many bytes of updates a tail holds before it starts later.
pub(crate) const TAIL_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Marks, in `_meta.caudra`, the update a replay shows where a compaction
/// started the stretch after it.
pub(crate) const META_SEAM: &str = "transcriptSeam";
const SEAM_ID_PREFIX: &str = "seam:";
const SNAPSHOT_SEPARATOR: char = ':';
pub(crate) const CURSOR_OUTSIDE: &str =
    "cursor must be past the start of the session's transcript and not past its end";

/// How much of a session's transcript a load replays.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ReplayExtent {
    /// The whole active history, as every load replayed before transcripts paged.
    Active,
    /// The newest units of the transcript, which the client pages back from.
    Tail,
}

impl ReplayExtent {
    /// What a load whose `_meta` is `meta` asks for. Only a structured client
    /// pages, so only one is replayed the tail.
    pub(crate) fn asked(meta: Option<&Meta>, structured: bool) -> Self {
        let tail = meta
            .and_then(|meta| meta.get(META_NAMESPACE))
            .and_then(|caudra| caudra.get(META_TRANSCRIPT))
            .and_then(|transcript| transcript.get(TAIL_FIELD))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if structured && tail {
            Self::Tail
        } else {
            Self::Active
        }
    }
}

/// Which units of a transcript of `total` a replay shows, and how the client
/// reads the page before them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TranscriptSpan {
    pub(crate) total: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// The cursor of the page before, none once the span starts the transcript.
    pub(crate) prev_cursor: Option<usize>,
    /// What the client names the units before the tail by when it reads them.
    pub(crate) snapshot_id: String,
}

impl TranscriptSpan {
    /// Puts the span on a load's answer, as `_meta.caudra.transcript`.
    pub(crate) fn tell(&self, response: &mut AgentResponse) {
        if let AgentResponse::LoadSessionResponse(loaded) = response {
            loaded
                .meta
                .get_or_insert_with(Default::default)
                .entry(META_NAMESPACE.to_owned())
                .or_insert_with(|| json!({}))[META_TRANSCRIPT] = json!(self);
        }
    }
}

/// What a replay of a transcript shows its messages with. `kept` places what
/// it holds by the stretch shown, whatever its `archived` says.
pub(crate) struct Showing<'a> {
    pub(crate) registry: &'a ToolRegistry,
    pub(crate) cwd: &'a Path,
    pub(crate) storage: &'a StateDir,
    pub(crate) kept: Kept<'a>,
    pub(crate) media: Media,
}

/// The newest units of a transcript as a load replays them.
pub(crate) struct Tail {
    pub(crate) updates: Vec<SessionUpdate>,
    pub(crate) span: TranscriptSpan,
}

/// A session's transcript as a reader scrolls it, in the units
/// [`TranscriptUnits`] counts.
#[derive(Default)]
pub(crate) struct Transcript<'a> {
    items: Vec<&'a HistoryItem>,
    units: TranscriptUnits,
}

impl<'a> Transcript<'a> {
    /// The transcript `walked` found over the history of `session`, empty where its history
    /// could not be walked, as then neither could its active history.
    pub(crate) fn of(session: &'a StoredSession, walked: &HistoryWalk) -> Self {
        walked.as_ref().map_or_else(
            |_| Self::default(),
            |path| Self::new(path.items(session.messages())),
        )
    }

    pub(crate) fn new(items: Vec<&'a HistoryItem>) -> Self {
        Self {
            units: TranscriptUnits::new(&items),
            items,
        }
    }

    pub(crate) fn total(&self) -> usize {
        self.units.total()
    }

    /// Where a tail starts before its bytes are counted.
    pub(crate) fn tail_candidate(&self) -> usize {
        self.units.tail_start()
    }

    /// The calls units `units` make, whose outputs their replay shows.
    pub(crate) fn calls(&self, units: Range<usize>) -> Vec<String> {
        self.items[self.units.unit_item(units.start)..self.units.unit_item(units.end)]
            .iter()
            .filter_map(|item| match &item.kind {
                HistoryItemKind::ToolCall { call_id, .. } => Some(call_id.clone()),
                _ => None,
            })
            .collect()
    }

    /// The span holding every unit.
    pub(crate) fn whole(&self) -> TranscriptSpan {
        self.span(0..self.total(), self.snapshot_id(0))
    }

    /// The units a load replays to a client that pages: from
    /// [`Self::tail_candidate`], or later, at the first unit from which the
    /// updates fit [`TAIL_MAX_BYTES`].
    pub(crate) fn tail(&self, showing: &Showing<'_>) -> Result<Tail, AcpError> {
        let candidate = self.tail_candidate();
        let total = self.total();
        let (mut updates, ends) = self.replay(candidate..total, showing);
        let mut bytes = Vec::with_capacity(ends.len());
        let mut shown = 0;
        for end in &ends {
            let mut unit = 0;
            for update in &updates[shown..*end] {
                unit += restore::json_bytes(update)?;
            }
            bytes.push(unit);
            shown = *end;
        }
        let start = total - fitting(&bytes);
        let cut = (start - candidate)
            .checked_sub(1)
            .map_or(0, |last| ends[last]);
        updates.drain(..cut);
        Ok(Tail {
            updates,
            span: self.span(start..total, self.snapshot_id(start)),
        })
    }

    /// The units of the page `request` asks for, or none where the units before
    /// the start its snapshot names changed since.
    fn asked(&self, request: &PageRequest) -> Result<Option<Range<usize>>, AcpError> {
        if !self.holds(&request.snapshot_id) {
            return Ok(None);
        }
        if request.cursor == 0 || request.cursor > self.total() {
            return Err(invalid_params(CURSOR_OUTSIDE));
        }
        Ok(Some(page_start(request.cursor - 1)..request.cursor))
    }

    fn span(&self, units: Range<usize>, snapshot_id: String) -> TranscriptSpan {
        TranscriptSpan {
            total: self.total(),
            start: units.start,
            end: units.end,
            prev_cursor: (units.start > 0).then_some(units.start),
            snapshot_id,
        }
    }

    /// What a client holding the units from `start` on is told the units
    /// before them are: `start`, and the first item of the unit before it. The
    /// transcript up to an item follows from the item, so the same item there
    /// means the same units before `start`, whatever was appended or compacted
    /// after them. A revert, rewind or fork that rewrote them leaves another.
    fn snapshot_id(&self, start: usize) -> String {
        match start.checked_sub(1) {
            Some(last) if start <= self.total() => {
                let item = self.items[self.units.unit_item(last)];
                format!("{start}{SNAPSHOT_SEPARATOR}{}", item.id)
            }
            _ => start.to_string(),
        }
    }

    /// Whether the units before the start `snapshot` names are still the ones
    /// it was taken of.
    fn holds(&self, snapshot: &str) -> bool {
        snapshot
            .split_once(SNAPSHOT_SEPARATOR)
            .map_or(snapshot, |(start, _)| start)
            .parse()
            .is_ok_and(|start| self.snapshot_id(start) == snapshot)
    }

    /// What shows units `units`, with a divider where they cross into a
    /// stretch a compaction started, and how many of its updates are shown
    /// once each unit is.
    fn replay(
        &self,
        units: Range<usize>,
        showing: &Showing<'_>,
    ) -> (Vec<SessionUpdate>, Vec<usize>) {
        let mut updates = Vec::new();
        let mut ends = Vec::with_capacity(units.len());
        for (at, stretch) in self.units.stretches().iter().enumerate() {
            let last = stretch.first_unit + stretch.units.len();
            let shown = units.start.max(stretch.first_unit)..units.end.min(last);
            if shown.is_empty() {
                continue;
            }
            if at > 0 && shown.start == stretch.first_unit {
                updates.push(seam(self.items[stretch.items.start]));
            }
            let before = updates.len();
            let local = shown.start - stretch.first_unit..shown.end - stretch.first_unit;
            let (shown_updates, unit_ends) = self.replay_stretch(stretch, local, showing);
            updates.extend(shown_updates);
            ends.extend(unit_ends.into_iter().map(|end| before + end));
        }
        (updates, ends)
    }

    /// What shows units `local` of `stretch`, and how many of its updates are
    /// shown once each is. The stretch is read into messages up to the end of
    /// `local` alone.
    fn replay_stretch(
        &self,
        stretch: &Stretch,
        local: Range<usize>,
        showing: &Showing<'_>,
    ) -> (Vec<SessionUpdate>, Vec<usize>) {
        let items = &self.items[stretch.items.clone()];
        let read = stretch.units.get(local.end).copied().unwrap_or(items.len());
        let history = match History::restored(items[..read].iter().copied().cloned().collect()) {
            Ok(history) => history,
            Err(error) => {
                warn!(%error, first_unit = stretch.first_unit, "transcript stretch unreadable; paging past it");
                return (Vec::new(), vec![0; local.len()]);
            }
        };
        let message_units = message_units(&history, items, &stretch.units);
        let from = message_units.partition_point(|unit| *unit < local.start);
        let kept = Kept {
            archived: stretch.items.start,
            ..showing.kept
        };
        let (updates, ends) = restore::replay_span(
            showing.registry,
            &history,
            showing.cwd,
            showing.storage,
            &kept,
            showing.media,
            from..history.len(),
        );
        let unit_ends = local
            .map(|unit| {
                message_units
                    .partition_point(|of| *of <= unit)
                    .checked_sub(1)
                    .map_or(0, |last| ends[last])
            })
            .collect();
        (updates, unit_ends)
    }
}

/// How many of the units at the end, whose updates take `bytes` each, fit
/// [`TAIL_MAX_BYTES`]. The last one always does.
fn fitting(bytes: &[usize]) -> usize {
    let fit = bytes
        .iter()
        .rev()
        .scan(0, |sum, unit| {
            *sum += unit;
            Some(*sum)
        })
        .take_while(|sum| *sum <= TAIL_MAX_BYTES)
        .count();
    fit.max(bytes.len().min(1))
}

/// The unit, of `units` over `items`, each message of `history` starts in. A
/// message the read made up, as for a call stored without its result, is in
/// the unit of the message before it.
fn message_units(history: &History, items: &[&HistoryItem], units: &[usize]) -> Vec<usize> {
    let mut firsts = HashMap::new();
    for (at, item) in items.iter().enumerate() {
        firsts.entry(item.group_id).or_insert(at);
    }
    let mut unit = 0;
    history
        .message_ids()
        .map(|group| {
            if let Some(at) = firsts.get(&group) {
                unit = units.partition_point(|start| start <= at).saturating_sub(1);
            }
            unit
        })
        .collect()
}

/// The divider a replay shows before the first unit of a stretch a compaction
/// started, named for that unit's first item.
fn seam(first: &HistoryItem) -> SessionUpdate {
    let meta = Meta::from_iter([(META_NAMESPACE.to_owned(), json!({ META_SEAM: true }))]);
    let id = CompactionId::new(format!("{SEAM_ID_PREFIX}{}", first.id));
    SessionUpdate::CompactionUpdate(
        CompactionUpdate::new(id, CompactionStatus::Completed).meta(meta),
    )
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PageRequest {
    session_id: SessionId,
    /// Where the page ends: the start of what the client holds.
    cursor: usize,
    snapshot_id: String,
}

/// A page of a session's transcript, none where the units before the tail the
/// client holds changed, which it then loads again.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    updates: Vec<SessionUpdate>,
    #[serde(flatten)]
    span: TranscriptSpan,
    snapshot_changed: bool,
}

impl Server {
    /// Reads the page a structured client attached to the session asks for, off
    /// the dispatcher, on a read-only connection outside the save fence.
    pub(crate) fn session_transcript(&self, caller: Caller, raw: &Value) {
        let request = match parse_params::<PageRequest>(raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let state = match self.attached(&request.session_id, caller.connection) {
            Ok(state) => state,
            Err(error) => return self.respond(caller, Err(error)),
        };
        if !self
            .client(caller.connection)
            .is_some_and(|client| client.structured)
        {
            return self.respond(caller, Err(invalid_request(structured::REQUIRED)));
        }
        let registry = Arc::clone(&state.runtime.registry);
        let cwd = state.cwd.clone();
        let storage = state.owner.storage().clone();
        let session = state.owner.session().id();
        let outbound = state.outbound.clone();
        smol::spawn(async move {
            let result = smol::unblock(move || {
                read_page(&storage, &registry, &cwd, session, &request)
                    .and_then(|page| ext_response(&page))
            })
            .await;
            outbound.reply(caller, result);
        })
        .detach();
    }
}

/// Reads the page `request` asks for of `session`, with the outputs of its
/// calls alone. Relative paths resolve against `cwd` where the session
/// recorded none.
fn read_page(
    storage: &StateDir,
    registry: &ToolRegistry,
    cwd: &Path,
    session: CaudraSessionId,
    request: &PageRequest,
) -> Result<Page, AcpError> {
    let walk = Walk::default();
    let shown = walk.shown_by(|stored, walked| {
        let transcript = Transcript::of(stored, walked);
        match transcript.asked(request) {
            Ok(Some(units)) => transcript.calls(units),
            _ => Vec::new(),
        }
    });
    let read = restore::read_stored(storage, session, shown)
        .map_err(|error| restore::unread(session, &error))?;
    let walked = walk.of(&read.session);
    let transcript = Transcript::of(&read.session, &walked);
    let Some(units) = transcript.asked(request)? else {
        return Ok(Page {
            updates: Vec::new(),
            span: TranscriptSpan {
                total: transcript.total(),
                start: request.cursor,
                end: request.cursor,
                prev_cursor: None,
                snapshot_id: request.snapshot_id.clone(),
            },
            snapshot_changed: true,
        });
    };
    let decisions = restore::agent_decisions(read.decisions, session, None);
    let spans = restore::readable_spans(read.spans, session);
    let recorded = Path::new(&read.session.cwd);
    let showing = Showing {
        registry,
        cwd: if recorded.is_absolute() {
            recorded
        } else {
            cwd
        },
        storage,
        kept: Kept {
            outputs: read.session.tool_outputs(),
            records: read.session.tool_records(),
            turn_totals: read.session.turn_totals(),
            decisions: &decisions,
            notices: &read.notices,
            spans: &spans,
            archived: 0,
        },
        media: Media::Referenced,
    };
    let (mut updates, _) = transcript.replay(units.clone(), &showing);
    structured::structured_replay(&mut updates);
    Ok(Page {
        updates,
        span: transcript.span(units, request.snapshot_id.clone()),
        snapshot_changed: false,
    })
}

#[cfg(test)]
mod tests {
    use agent_client_protocol_schema::v1::{ErrorCode, LoadSessionResponse};
    use caudra_agent::notice::NoticeLogs;
    use caudra_agent::{AgentEvent, Envelope};
    use caudra_providers::transcript_pages::TRANSCRIPT_PAGE_MESSAGES;
    use caudra_providers::{
        ContentBlock, Message, Role, active_history_items, resolve_history_head,
        transcript_history_items,
    };
    use caudra_storage::sessions::PendingConversationRevert;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::dispatch::{INITIALIZE, SESSION_LOAD};
    use crate::outbound::ConnectionId;
    use crate::test_support::{
        FIXTURE_MESSAGE_ID, FIXTURE_SESSION_ID, PROMPT_ID, SECOND_PROMPT_ID, SELECTED_SPEC,
        TestServer, history_items, project_dir, state_dir, web_fixture,
    };

    const PAGE: usize = TRANSCRIPT_PAGE_MESSAGES;
    const PROJECT: &str = "/project";
    const ARCHIVED: &str = "a";
    const ACTIVE: &str = "b";
    const SEAM: &str = "seam";
    const CALL: &str = "call";
    const TOOL: &str = "shell";
    const LIVE_TEXT: &str = "live after the tail";
    const LIVE_RUN: u64 = 1;
    const FIXTURE_SNAPSHOT: &str = "50:itm_01k8zpx2scfn79y451pb1x9sfp";
    const FIXTURE_SEAM: &str = "seam:itm_01k8zpx2scfn79y451pb1x9sfp";
    const BRANCH: &str = "c";
    const WALKED_APART: &str =
        "a read that walks its history once must show what walking it apart showed";

    fn assistant(text: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: text.into() }],
            ..Default::default()
        }
    }

    /// `units` messages said in turn by the user and the assistant, each
    /// saying `prefix` and its number.
    fn turns(prefix: &str, units: usize) -> Vec<Message> {
        (0..units)
            .map(|unit| {
                let text = format!("{prefix}{unit}");
                if unit % 2 == 0 {
                    Message::user(text)
                } else {
                    assistant(&text)
                }
            })
            .collect()
    }

    fn of(items: &[HistoryItem]) -> Transcript<'_> {
        Transcript::new(items.iter().collect())
    }

    fn numbered(prefix: &str, units: Range<usize>) -> Vec<String> {
        units.map(|unit| format!("{prefix}{unit}")).collect()
    }

    /// An archived stretch of `archived` units, then the active history of
    /// `active`, which the compaction that started it says it superseded.
    fn compacted(archived: usize, active: usize) -> Vec<HistoryItem> {
        let mut items = history_items(&turns(ARCHIVED, archived));
        let mut after = history_items(&turns(ACTIVE, active));
        after[0].supersedes = items.last().map(|item| item.id);
        items.append(&mut after);
        items
    }

    /// What `update` says, or that it is the divider of a seam.
    fn label(update: &Value) -> Option<String> {
        if update.pointer(&format!("/_meta/{META_NAMESPACE}/{META_SEAM}")) == Some(&json!(true)) {
            return Some(SEAM.to_owned());
        }
        update["content"]["text"].as_str().map(str::to_owned)
    }

    fn labels(updates: &[SessionUpdate]) -> Vec<String> {
        updates
            .iter()
            .filter_map(|update| label(&json!(update)))
            .collect()
    }

    fn showing<T>(read: impl FnOnce(&Showing<'_>) -> T) -> T {
        let registry = ToolRegistry::new();
        let dir = TempDir::new().unwrap();
        let storage = StateDir::from_path(dir.path().to_path_buf());
        let (outputs, records, turn_totals) = (HashMap::new(), HashMap::new(), HashMap::new());
        let notices = NoticeLogs::default();
        read(&Showing {
            registry: &registry,
            cwd: Path::new(PROJECT),
            storage: &storage,
            kept: Kept {
                outputs: &outputs,
                records: &records,
                turn_totals: &turn_totals,
                decisions: &[],
                notices: &notices,
                spans: &[],
                archived: 0,
            },
            media: Media::Inline,
        })
    }

    #[test_case(&[] => 0 ; "nothing")]
    #[test_case(&[1, 1, 1] => 3 ; "everything_fits")]
    #[test_case(&[TAIL_MAX_BYTES / 2, TAIL_MAX_BYTES / 2, 1] => 2 ; "the_newest_that_fit")]
    #[test_case(&[1, TAIL_MAX_BYTES + 1] => 1 ; "the_last_even_past_the_cap")]
    fn a_tail_keeps_the_newest_units_that_fit(bytes: &[usize]) -> usize {
        fitting(bytes)
    }

    /// A message of tool results is read with the calls it answers, so a page
    /// never parts a call from its result.
    #[test]
    fn units_are_messages_with_the_results_they_answer_joined() {
        let call = Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: CALL.into(),
                name: TOOL.into(),
                input: json!({}),
                thought_signature: None,
            }],
            ..Default::default()
        };
        let result = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: CALL.into(),
                content: CALL.into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        };
        let messages = [
            Message::user(ACTIVE.into()),
            call,
            result,
            assistant(ACTIVE),
        ];

        let items = history_items(&messages);
        let transcript = of(&items);

        assert_eq!(transcript.total(), 3);
        assert_eq!(transcript.calls(1..2), [CALL]);
        assert!(transcript.calls(2..3).is_empty());
    }

    #[test_case(0..2, &numbered(ARCHIVED, 0..2) ; "within_the_archived_stretch")]
    #[test_case(4..6, &[SEAM.to_owned(), format!("{ACTIVE}0"), format!("{ACTIVE}1")] ; "from_the_seam")]
    #[test_case(2..5, &[format!("{ARCHIVED}2"), format!("{ARCHIVED}3"), SEAM.to_owned(), format!("{ACTIVE}0")] ; "across_the_seam")]
    fn a_page_shows_a_divider_where_it_crosses_a_compaction(
        units: Range<usize>,
        expected: &[String],
    ) {
        let items = compacted(4, 2);
        let transcript = of(&items);

        let (updates, ends) = showing(|showing| transcript.replay(units.clone(), showing));

        assert_eq!(labels(&updates), expected);
        assert_eq!(ends.len(), units.len());
    }

    /// A tail shows what a full replay of its units shows, with the same ids,
    /// so a turn still running goes on in the updates the client holds.
    #[test]
    fn a_tail_reaches_back_to_the_prompt_of_its_turn_with_the_ids_of_a_full_replay() {
        let mut messages = turns(ARCHIVED, 2 * PAGE);
        messages.push(Message::user(ACTIVE.into()));
        messages.extend((0..2 * PAGE).map(|unit| assistant(&format!("{ACTIVE}{unit}"))));
        let items = history_items(&messages);
        let transcript = of(&items);

        let (tail, (whole, ends)) = showing(|showing| {
            (
                transcript.tail(showing).unwrap(),
                transcript.replay(0..transcript.total(), showing),
            )
        });

        assert_eq!(tail.span.start, 2 * PAGE);
        assert_eq!(tail.span.prev_cursor, Some(2 * PAGE));
        assert_eq!(json!(tail.updates), json!(whole[ends[2 * PAGE - 1]..]));
    }

    #[test]
    fn a_tail_too_large_starts_later_at_a_unit() {
        let large = "x".repeat(TAIL_MAX_BYTES / PAGE * 4);
        let mut messages = Vec::new();
        for unit in 0..PAGE + 4 {
            messages.push(Message::user(format!("{ACTIVE}{unit}")));
            messages.push(assistant(&large));
        }
        let items = history_items(&messages);
        let transcript = of(&items);

        let tail = showing(|showing| transcript.tail(showing).unwrap());

        let candidate = transcript.tail_candidate();
        assert!(
            tail.span.start > candidate,
            "{} after {candidate}",
            tail.span.start
        );
        assert_ne!(tail.span.start % PAGE, 0);
        assert!(restore::json_bytes(&tail.updates).unwrap() <= TAIL_MAX_BYTES);
    }

    /// Units appended or compacted after the client's tail leave the units
    /// before it as they were; a revert that rewrote them does not.
    #[test]
    fn a_snapshot_holds_until_the_units_before_it_are_rewritten() {
        let messages = turns(ACTIVE, 3 * PAGE);
        let items = history_items(&messages);
        let held = of(&items[..2 * PAGE]).snapshot_id(PAGE);
        let mut compacted = items.clone();
        compacted.extend(history_items(&turns(ARCHIVED, 2)));

        assert!(of(&items).holds(&held), "appended");
        assert!(of(&compacted).holds(&held), "compacted");
        assert!(!of(&history_items(&messages)).holds(&held), "rewritten");
        assert!(
            !of(&history_items(&turns(ACTIVE, PAGE - 1))).holds(&held),
            "reverted before it"
        );
    }

    enum Shape {
        Compacted,
        Rewound,
        RevertPending,
        RevertedToTheRoot,
        TailCapped,
    }

    fn shaped(shape: Shape) -> StoredSession {
        let mut items = compacted(2 * PAGE + 7, PAGE + 3);
        let (original, target) = (items.last().map(|item| item.id), items[items.len() - 4].id);
        let pending = match shape {
            Shape::RevertPending => Some(Some(target)),
            Shape::RevertedToTheRoot => Some(None),
            _ => None,
        };
        match shape {
            Shape::Compacted | Shape::RevertPending | Shape::RevertedToTheRoot => {}
            Shape::Rewound => {
                let mut branch = history_items(&turns(BRANCH, 3));
                branch[0].parent_id = Some(target);
                items.extend(branch);
            }
            Shape::TailCapped => {
                let large = "x".repeat(TAIL_MAX_BYTES / PAGE * 4);
                let messages: Vec<_> = (0..PAGE + 4)
                    .flat_map(|unit| [Message::user(format!("{ACTIVE}{unit}")), assistant(&large)])
                    .collect();
                let mut after = history_items(&messages);
                after[0].supersedes = items.last().map(|item| item.id);
                items.append(&mut after);
            }
        }
        let mut session = StoredSession::new(SELECTED_SPEC, PROJECT);
        session.replace_messages(items);
        if let Some(target_head) = pending {
            session.meta.history_head = target_head;
            session.meta.pending_revert = Some(PendingConversationRevert {
                original_head: original,
                target_head,
                file_status: None,
            });
        }
        session
    }

    /// A read walks a stored session's history once for its replay, its tail and its pages,
    /// and shows what walking its transcript and its active history apart shows.
    #[test_case(Shape::Compacted ; "a_compaction_seam")]
    #[test_case(Shape::Rewound ; "a_rewind_leaving_a_branch")]
    #[test_case(Shape::RevertPending ; "a_revert_pending")]
    #[test_case(Shape::RevertedToTheRoot ; "a_revert_to_the_empty_root")]
    #[test_case(Shape::TailCapped ; "a_tail_past_its_cap")]
    fn a_read_walked_once_shows_what_separate_walks_show(shape: Shape) {
        let dir = TempDir::new().unwrap();
        let storage = StateDir::from_path(dir.path().to_path_buf());
        let mut session = shaped(shape);
        session.save(&storage).unwrap();
        let head = resolve_history_head(
            session.messages(),
            session.meta.history_head,
            session.meta.pending_revert.is_some(),
        );
        let transcript_items = transcript_history_items(session.messages(), head).unwrap();
        let expected = of(&transcript_items);
        let active =
            History::restored(active_history_items(session.messages(), head).unwrap()).unwrap();
        let registry = ToolRegistry::new();
        let cwd = Path::new(PROJECT);
        let replayed = |extent| {
            restore::read_replay(&storage, session.id, false, extent)
                .unwrap()
                .replay(&registry, &storage, cwd, Media::Inline)
                .unwrap()
        };

        let (tail, whole) = (replayed(ReplayExtent::Tail), replayed(ReplayExtent::Active));

        let (expected_tail, expected_whole) = showing(|showing| {
            let kept = &showing.kept;
            let whole = restore::replay(
                &registry,
                &active,
                cwd,
                showing.storage,
                kept,
                Media::Inline,
            );
            (expected.tail(showing).unwrap(), whole)
        });
        assert_eq!(
            json!(tail.updates),
            json!(expected_tail.updates),
            "{WALKED_APART}"
        );
        assert_eq!(
            tail.transcript.as_ref(),
            Some(&expected_tail.span),
            "{WALKED_APART}"
        );
        assert_eq!(
            json!(whole.updates),
            json!(expected_whole),
            "{WALKED_APART}"
        );
        let snapshot_id = expected_tail.span.snapshot_id;
        let mut cursor = expected_tail.span.start;
        while cursor > 0 {
            let request = PageRequest {
                session_id: SessionId::new(session.id.to_string()),
                cursor,
                snapshot_id: snapshot_id.clone(),
            };
            let units = page_start(cursor - 1)..cursor;

            let page = read_page(&storage, &registry, cwd, session.id, &request).unwrap();

            let (mut updates, _) = showing(|showing| expected.replay(units.clone(), showing));
            structured::structured_replay(&mut updates);
            assert_eq!(json!(page.updates), json!(updates), "{WALKED_APART}");
            assert_eq!(page.span, expected.span(units.clone(), snapshot_id.clone()));
            cursor = units.start;
        }
    }

    fn structured_server() -> TestServer {
        let mut test = TestServer::with_session();
        test.server.handle_message(json!({"jsonrpc": "2.0", "id": PROMPT_ID, "method": INITIALIZE,
            "params": {"protocolVersion": 1, "clientCapabilities": {"_meta": {structured::CAPABILITY: 1}}}}));
        assert!(test.next_message()["error"].is_null());
        test
    }

    fn store(test: &TestServer, items: Vec<HistoryItem>) {
        let mut stored = StoredSession::new(SELECTED_SPEC, project_dir());
        stored.id = test.session().headless().session_id.id();
        stored.replace_messages(items);
        stored.save(&state_dir()).unwrap();
    }

    fn load(test: &TestServer, tail: bool) -> Value {
        let mut params = json!({"sessionId": test.sid, "cwd": project_dir(), "mcpServers": []});
        if tail {
            params["_meta"] = json!({META_NAMESPACE: {META_TRANSCRIPT: {TAIL_FIELD: true}}});
        }
        json!({"jsonrpc": "2.0", "id": SECOND_PROMPT_ID, "method": SESSION_LOAD, "params": params})
    }

    /// What a load replayed, and its answer.
    fn loaded(test: &mut TestServer, tail: bool) -> (Vec<String>, Value) {
        test.server.handle_message(load(test, tail));
        test.settle_next();
        let mut replayed = Vec::new();
        loop {
            let frame = test.next_message();
            if frame["id"] == SECOND_PROMPT_ID {
                return (replayed, frame);
            }
            replayed.extend(label(&frame["params"]["update"]));
        }
    }

    /// The answer to request `id`, past what the session tells meanwhile.
    fn reply_to(test: &TestServer, id: i64) -> Value {
        loop {
            let frame = test.awaited_message();
            if frame["id"] == id {
                return frame;
            }
        }
    }

    fn page_request(test: &TestServer, cursor: usize, snapshot: &Value) -> Value {
        json!({"jsonrpc": "2.0", "id": PROMPT_ID, "method": SESSION_TRANSCRIPT,
            "params": {"sessionId": test.sid, "cursor": cursor, "snapshotId": snapshot}})
    }

    /// A structured client asking for the tail is replayed the active history
    /// from the compaction on, pages back through what it archived, and goes
    /// on hearing the session live.
    #[test]
    fn a_tail_load_pages_back_across_the_compaction_and_hears_the_session_live() {
        let mut test = structured_server();
        store(&test, compacted(2 * PAGE, PAGE + 3));
        let events = test.pumped();

        let (replayed, answer) = loaded(&mut test, true);

        let mut expected = vec![SEAM.to_owned()];
        expected.extend(numbered(ACTIVE, 0..PAGE + 3));
        assert_eq!(replayed, expected);
        let span = &answer["result"]["_meta"][META_NAMESPACE][META_TRANSCRIPT];
        assert_eq!(span["total"], 3 * PAGE + 3);
        assert_eq!(span["start"], 2 * PAGE);
        assert_eq!(span["end"], 3 * PAGE + 3);
        assert_eq!(span["prevCursor"], 2 * PAGE);
        let snapshot = span["snapshotId"].clone();
        for (cursor, units) in [(2 * PAGE, PAGE..2 * PAGE), (PAGE, 0..PAGE)] {
            test.server
                .handle_message(page_request(&test, cursor, &snapshot));
            let reply = reply_to(&test, PROMPT_ID);
            let page = &reply["result"];
            assert_eq!(page["snapshotChanged"], false, "{reply}");
            assert_eq!(page["snapshotId"], snapshot);
            assert_eq!(page["start"], units.start);
            assert_eq!(page["end"], units.end);
            assert_eq!(
                page["prevCursor"],
                json!((units.start > 0).then_some(units.start))
            );
            let shown: Vec<_> = page["updates"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(label)
                .collect();
            assert_eq!(shown, numbered(ARCHIVED, units));
        }
        events
            .send(Envelope {
                event: AgentEvent::TextDelta {
                    text: LIVE_TEXT.into(),
                },
                run_id: LIVE_RUN,
                subagent: None,
                task: None,
            })
            .unwrap();
        while test.awaited_message()["params"]["update"]["content"]["text"] != LIVE_TEXT {}
    }

    #[test_case(true, false ; "a_structured_client_not_asking")]
    #[test_case(false, true ; "a_plain_client_asking")]
    fn a_load_not_paged_replays_the_whole_active_history_as_before(structured: bool, tail: bool) {
        let mut test = if structured {
            structured_server()
        } else {
            TestServer::with_session()
        };
        store(&test, history_items(&turns(ACTIVE, 3 * PAGE)));

        let (replayed, answer) = loaded(&mut test, tail);

        assert_eq!(replayed, numbered(ACTIVE, 0..3 * PAGE));
        assert!(
            answer["result"]["_meta"][META_NAMESPACE]
                .get(META_TRANSCRIPT)
                .is_none()
        );
    }

    #[test_case(0 ; "the_start")]
    #[test_case(PAGE + 1 ; "past_the_end")]
    fn a_page_outside_the_transcript_is_refused(cursor: usize) {
        let mut test = structured_server();
        store(&test, history_items(&turns(ACTIVE, PAGE)));

        test.server
            .handle_message(page_request(&test, cursor, &json!("0")));

        let refused = test.awaited_message();
        assert_eq!(
            refused["error"]["code"],
            i32::from(ErrorCode::InvalidParams)
        );
        assert_eq!(refused["error"]["data"], CURSOR_OUTSIDE);
    }

    #[test]
    fn a_page_of_a_rewritten_transcript_says_its_snapshot_changed() {
        let mut test = structured_server();
        store(&test, history_items(&turns(ACTIVE, PAGE + 1)));

        test.server
            .handle_message(page_request(&test, PAGE, &json!(FIXTURE_SNAPSHOT)));

        let page = test.awaited_message()["result"].clone();
        assert_eq!(page["snapshotChanged"], true);
        assert_eq!(page["updates"], json!([]));
    }

    #[test]
    fn a_page_is_read_only_by_a_structured_client_attached_to_the_session() {
        let mut test = TestServer::with_session();
        store(&test, history_items(&turns(ACTIVE, PAGE)));
        let (other, frames) = test.connect();

        test.server
            .server
            .handle_message(other, page_request(&test, PAGE, &json!("0")));
        test.server
            .handle_message(page_request(&test, PAGE, &json!("0")));

        let unattached = frames
            .recv_timeout(crate::test_support::FRAME_TIMEOUT)
            .unwrap();
        assert_eq!(
            unattached.message()["error"]["code"],
            i32::from(ErrorCode::ResourceNotFound)
        );
        assert_eq!(
            test.awaited_message()["error"]["message"],
            structured::REQUIRED
        );
        assert_ne!(other, ConnectionId::TEST);
    }

    /// What the web client parses: the page it asks for, the page it is
    /// answered, and the span a tail load answers with.
    #[test]
    fn session_transcript_speaks_what_the_web_client_reads() {
        web_fixture(
            "session-transcript",
            &json!(PageRequest {
                session_id: SessionId::from(FIXTURE_SESSION_ID),
                cursor: PAGE,
                snapshot_id: FIXTURE_SNAPSHOT.into(),
            }),
        );
        let items = compacted(1, 1);
        let transcript = of(&items);
        let (updates, _) = showing(|showing| transcript.replay(0..2, showing));
        let mut page = json!(Page {
            updates,
            span: transcript.span(0..2, FIXTURE_SNAPSHOT.into()),
            snapshot_changed: false,
        });
        for update in page["updates"].as_array_mut().unwrap() {
            if update.get("messageId").is_some() {
                update["messageId"] = json!(FIXTURE_MESSAGE_ID);
            } else {
                update["compactionId"] = json!(FIXTURE_SEAM);
            }
        }
        web_fixture("session-transcript-result", &page);
        let mut response = AgentResponse::LoadSessionResponse(LoadSessionResponse::new());
        TranscriptSpan {
            total: 2 * PAGE + 3,
            start: PAGE,
            end: 2 * PAGE + 3,
            prev_cursor: Some(PAGE),
            snapshot_id: FIXTURE_SNAPSHOT.into(),
        }
        .tell(&mut response);
        web_fixture("session-load-tail", &json!(response));
    }
}
