//! What a learner reads first: the moments of the project's conversations
//! since the last run, redacted, each under the reference `history.read`
//! takes, and fit to a byte budget by signal.
//!
//! Each session is followed on its own, since sessions interleave in the
//! project's timeline. Three kinds of item come out of it:
//!
//! - an exchange: a typed user message and the answer it replied to, with how
//!   that answer went. One the user cut off, or where a call was refused, is a
//!   correction.
//! - a discovery: a tool call that failed, then a call of the same tool that
//!   worked later in the same turn, with excerpts of the error and the fix.
//! - a compaction summary.
//!
//! The budget's first half takes items oldest first, so every run moves its
//! cursor. The rest goes to corrections, then discoveries, then summaries and
//! plain exchanges, or by salience once the pre-screen scored them. The cursor
//! stops at the oldest item left out, so nothing goes unread.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::mem;

use caudra_storage::history_search::{HistoryKind, HistoryRef, TimelineItem};
use caudra_storage::id::SessionId;

use crate::history::iso_time;
use crate::permissions::review::redact_text;

pub const DIGEST_BYTES: usize = 48 * 1024;
/// Filled oldest first before anything is picked by signal.
pub const HEAD_BYTES: usize = DIGEST_BYTES / 2;
pub const USER_BYTES: usize = 4 * 1024;
pub const ASSISTANT_BYTES: usize = 1024;
pub const SUMMARY_BYTES: usize = 2 * 1024;
pub const ERROR_BYTES: usize = 768;
pub const CALL_BYTES: usize = 384;
pub const MAX_DISCOVERIES_PER_TURN: usize = 3;
/// The kinds a digest is built from.
pub const KINDS: [HistoryKind; 5] = [
    HistoryKind::User,
    HistoryKind::Assistant,
    HistoryKind::Summary,
    HistoryKind::ToolCall,
    HistoryKind::ToolResult,
];
const CUT_MARK: &str = " […]";
const INTERRUPTED: &str = "(the user cut this answer off)";
const REFUSED: &str = "calls refused";
const FAILED: &str = "tool calls failed";
const HEADING_SEPARATOR: &str = " · ";

/// What makes an item worth reading, in the order the budget favours them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Signal {
    Correction,
    Discovery,
    Summary,
    Exchange,
}

impl Signal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Correction => "correction",
            Self::Discovery => "discovery",
            Self::Summary => "summary",
            Self::Exchange => "exchange",
        }
    }

    /// Where an item nobody scored stands on the salience scale.
    fn prior(self) -> f64 {
        match self {
            Self::Correction => 3.0,
            Self::Discovery => 2.0,
            Self::Summary | Self::Exchange => 1.0,
        }
    }
}

/// The pre-screen's judgement of an item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Salience {
    /// The expected level, from 0 (nothing to keep) to 3 (certain).
    pub level: f64,
    /// The probability the item holds nothing to keep.
    pub routine: f64,
}

/// One item of a digest.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub signal: Signal,
    /// What `history.read` takes to open the item.
    pub reference: HistoryRef,
    pub session_title: String,
    /// The oldest history the item covers: the cursor stops here when the
    /// item is left out.
    pub start_ms: u64,
    pub at_ms: u64,
    /// The redacted text under the item's heading.
    pub body: String,
    pub salience: Option<Salience>,
}

impl Entry {
    fn render(&self) -> String {
        format!(
            "### {}{HEADING_SEPARATOR}{}{HEADING_SEPARATOR}{}{HEADING_SEPARATOR}{}\n{}\n",
            self.reference,
            iso_time(self.at_ms),
            one_line(&self.session_title),
            self.signal.as_str(),
            self.body
        )
    }

    fn priority(&self) -> f64 {
        self.salience
            .map_or(self.signal.prior(), |salience| salience.level)
    }
}

/// The digest of a window of history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digest {
    pub text: String,
    /// Items in the text.
    pub items: usize,
    /// Sessions the items came from.
    pub sessions: usize,
    /// Where the next run starts: the end of the window, or the oldest
    /// history an item left out covers.
    pub through_ms: u64,
    /// More history was left for the next run.
    pub truncated: bool,
    /// Each item's reference, with when it ends.
    shown: HashMap<String, u64>,
}

impl Digest {
    /// The digest of `items`, which cover history up to `until_ms`.
    pub fn build(items: &[TimelineItem], until_ms: u64) -> Self {
        Self::pack(entries(items), until_ms)
    }

    /// Fits `entries`, oldest first, into [`DIGEST_BYTES`]: the oldest fill
    /// [`HEAD_BYTES`], the rest go by priority. The text keeps time order.
    pub fn pack(entries: Vec<Entry>, until_ms: u64) -> Self {
        let rendered: Vec<String> = entries.iter().map(Entry::render).collect();
        let mut chosen = vec![false; entries.len()];
        let mut used = 0;
        for (index, text) in rendered.iter().enumerate() {
            if used + text.len() > HEAD_BYTES {
                break;
            }
            chosen[index] = true;
            used += text.len();
        }
        let mut rest: Vec<usize> = (0..entries.len()).filter(|index| !chosen[*index]).collect();
        rest.sort_by(|left, right| by_priority(&entries[*left], &entries[*right]));
        for index in rest {
            if used + rendered[index].len() <= DIGEST_BYTES {
                chosen[index] = true;
                used += rendered[index].len();
            }
        }
        let left_out = entries
            .iter()
            .zip(&chosen)
            .filter(|(_, chosen)| !**chosen)
            .map(|(entry, _)| entry.start_ms)
            .min();
        let kept: Vec<(&Entry, String)> = entries
            .iter()
            .zip(rendered)
            .zip(&chosen)
            .filter(|(_, chosen)| **chosen)
            .map(|(pair, _)| pair)
            .collect();
        let sessions: HashSet<SessionId> = kept
            .iter()
            .map(|(entry, _)| entry.reference.session)
            .collect();
        Self {
            items: kept.len(),
            sessions: sessions.len(),
            through_ms: left_out.map_or(until_ms, |left_out| left_out.min(until_ms)),
            truncated: left_out.is_some(),
            shown: kept
                .iter()
                .map(|(entry, _)| (entry.reference.to_string(), entry.at_ms))
                .collect(),
            text: kept.into_iter().map(|(_, text)| text).collect(),
        }
    }

    /// Where the cursor goes when a run read only part of the digest: past
    /// the newest item `cited` names, but never past [`Self::through_ms`].
    /// `None` when it names none.
    pub fn read_through(&self, cited: &HashSet<String>) -> Option<u64> {
        cited
            .iter()
            .filter_map(|reference| self.shown.get(reference))
            .max()
            .map(|at_ms| (at_ms + 1).min(self.through_ms))
    }
}

/// Higher priority first, then the stronger signal, then the older item.
fn by_priority(left: &Entry, right: &Entry) -> Ordering {
    right
        .priority()
        .total_cmp(&left.priority())
        .then(left.signal.cmp(&right.signal))
        .then(left.at_ms.cmp(&right.at_ms))
}

/// The items of `items`, oldest first, each session followed on its own.
pub fn entries(items: &[TimelineItem]) -> Vec<Entry> {
    let mut turns: HashMap<SessionId, Turn<'_>> = HashMap::new();
    let mut entries = Vec::new();
    for item in items {
        let turn = turns.entry(item.reference.session).or_default();
        match item.kind {
            HistoryKind::User if item.authored => entries.push(mem::take(turn).exchange(item)),
            HistoryKind::User => *turn = Turn::default(),
            HistoryKind::Summary => entries.push(Entry {
                signal: Signal::Summary,
                reference: item.reference.clone(),
                session_title: item.session_title.clone(),
                start_ms: item.at_ms,
                at_ms: item.at_ms,
                body: excerpt(&item.text, SUMMARY_BYTES),
                salience: None,
            }),
            _ => entries.extend(turn.note(item)),
        }
    }
    entries
}

/// What one session did since its last user message.
#[derive(Default)]
struct Turn<'a> {
    answer: Option<&'a TimelineItem>,
    refused: usize,
    failed: usize,
    start_ms: Option<u64>,
    calls: HashMap<&'a str, &'a TimelineItem>,
    /// The first failure of each tool not yet followed by a call that worked.
    failures: HashMap<&'a str, Failure<'a>>,
    discoveries: usize,
}

struct Failure<'a> {
    call: Option<&'a TimelineItem>,
    result: &'a TimelineItem,
}

impl<'a> Turn<'a> {
    /// Takes in `item`, and returns the discovery it completes.
    fn note(&mut self, item: &'a TimelineItem) -> Option<Entry> {
        self.start_ms.get_or_insert(item.at_ms);
        match item.kind {
            HistoryKind::Assistant => self.answer = Some(item),
            HistoryKind::ToolCall => {
                if let Some(id) = &item.call_id {
                    self.calls.insert(id, item);
                }
            }
            HistoryKind::ToolResult => return self.result(item),
            _ => {}
        }
        None
    }

    fn result(&mut self, item: &'a TimelineItem) -> Option<Entry> {
        self.refused += usize::from(item.refused);
        self.failed += usize::from(item.failed && !item.refused);
        let call = item
            .call_id
            .as_deref()
            .and_then(|id| self.calls.get(id).copied());
        let tool = call?.tool.as_deref()?;
        if item.refused {
            return None;
        }
        if item.failed {
            self.failures
                .entry(tool)
                .or_insert(Failure { call, result: item });
            return None;
        }
        let failure = self.failures.remove(tool)?;
        if self.discoveries >= MAX_DISCOVERIES_PER_TURN {
            return None;
        }
        self.discoveries += 1;
        let mut body = format!("`{tool}` failed, then worked later in the turn\n");
        if let Some(input) = failure.call.and_then(call_input) {
            let _ = writeln!(body, "failed call: {input}");
        }
        let _ = writeln!(
            body,
            "error: {}",
            excerpt(&one_line(&failure.result.text), ERROR_BYTES)
        );
        if let Some(input) = call.and_then(call_input) {
            let _ = writeln!(body, "worked: {input}");
        }
        Some(Entry {
            signal: Signal::Discovery,
            reference: failure.result.reference.clone(),
            session_title: item.session_title.clone(),
            start_ms: failure.result.at_ms,
            at_ms: item.at_ms,
            body,
            salience: None,
        })
    }

    fn exchange(self, user: &TimelineItem) -> Entry {
        let interrupted = self.answer.is_some_and(|answer| answer.interrupted);
        let mut body = String::new();
        if let Some(answer) = self.answer {
            let mark = match interrupted {
                true => format!(" {INTERRUPTED}"),
                false => String::new(),
            };
            let _ = writeln!(
                body,
                "assistant{mark}: {}",
                excerpt(&answer.text, ASSISTANT_BYTES)
            );
        }
        if self.refused > 0 {
            let _ = writeln!(body, "({} {REFUSED})", self.refused);
        }
        if self.failed > 0 {
            let _ = writeln!(body, "({} {FAILED})", self.failed);
        }
        let _ = writeln!(body, "user: {}", excerpt(&user.text, USER_BYTES));
        Entry {
            signal: match interrupted || self.refused > 0 {
                true => Signal::Correction,
                false => Signal::Exchange,
            },
            reference: user.reference.clone(),
            session_title: user.session_title.clone(),
            start_ms: self.start_ms.unwrap_or(user.at_ms),
            at_ms: user.at_ms,
            body,
            salience: None,
        }
    }
}

/// The input of a tool call on one line, cut to [`CALL_BYTES`].
fn call_input(call: &TimelineItem) -> Option<String> {
    let (_, input) = call.text.split_once('\n')?;
    Some(excerpt(&one_line(input), CALL_BYTES))
}

/// Typed user messages in `items`, which is what a run waits for.
pub fn authored_messages(items: &[TimelineItem]) -> usize {
    items.iter().filter(|item| item.authored).count()
}

/// At most `limit` bytes of `text`, redacted, cut on whitespace.
fn excerpt(text: &str, limit: usize) -> String {
    let trimmed = text.trim();
    let cut = trimmed.floor_char_boundary(limit);
    if cut >= trimmed.len() {
        return redact_text(trimmed);
    }
    let head = &trimmed[..cut];
    let head = head
        .rsplit_once(char::is_whitespace)
        .map_or(head, |(head, _)| head);
    format!("{}{CUT_MARK}", redact_text(head))
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use caudra_storage::history_search::HistoryStream;
    use caudra_storage::id::ItemId;
    use test_case::test_case;

    use super::*;

    const TITLE: &str = "fix the flaky test";
    const ASK: &str = "use nextest, never cargo test";
    const ANSWER: &str = "Running cargo test now";
    const OTHER_ANSWER: &str = "The release notes are updated";
    const AUTOMATION: &str = "automation says hello";
    const SECRET: &str = "export OPENAI_API_KEY=sk-live-0123456789abcdefghijklmnop";
    const SECRET_VALUE: &str = "sk-live-0123456789abcdefghijklmnop";
    const SUMMARY: &str = "Compacted: the parser now streams its input";
    const SHELL: &str = "shell";
    const READ: &str = "read";
    const FAILING_COMMAND: &str = "cargo test -p caudra-storage";
    const WORKING_COMMAND: &str = "cargo nextest run -p caudra-storage";
    const ERROR: &str = "error: linking with cc failed: the js-guest wasm is missing";
    const UNTIL_MS: u64 = 1_000_000;
    static SESSION: LazyLock<SessionId> = LazyLock::new(SessionId::generate);

    fn item(kind: HistoryKind, at_ms: u64, text: &str) -> TimelineItem {
        TimelineItem {
            reference: HistoryRef {
                session: *SESSION,
                stream: HistoryStream::Main,
                item: ItemId::generate(),
            },
            session_title: TITLE.to_owned(),
            at_ms,
            kind,
            text: text.to_owned(),
            authored: kind == HistoryKind::User,
            interrupted: false,
            refused: false,
            failed: false,
            call_id: None,
            tool: None,
        }
    }

    fn in_session(mut item: TimelineItem, session: SessionId) -> TimelineItem {
        item.reference.session = session;
        item
    }

    /// A call of `tool` running `command` and its result at `at_ms`.
    fn call(
        tool: &str,
        command: &str,
        at_ms: u64,
        result: &str,
        failed: bool,
    ) -> [TimelineItem; 2] {
        let id = format!("{tool}-{at_ms}");
        let mut call = item(
            HistoryKind::ToolCall,
            at_ms,
            &format!("{tool}\n{{\"command\": \"{command}\"}}"),
        );
        call.call_id = Some(id.clone());
        call.tool = Some(tool.to_owned());
        let mut answer = item(HistoryKind::ToolResult, at_ms, result);
        answer.call_id = Some(id);
        answer.failed = failed;
        [call, answer]
    }

    fn exchange(at_ms: u64, user: &str) -> Entry {
        let mut entries = entries(&[item(HistoryKind::User, at_ms, user)]);
        entries.remove(0)
    }

    #[test]
    fn interleaved_sessions_pair_each_message_with_its_own_answer() {
        let (first, second) = (SessionId::generate(), SessionId::generate());
        let mut cut = in_session(item(HistoryKind::Assistant, 1, ANSWER), first);
        cut.interrupted = true;
        let items = [
            cut,
            in_session(item(HistoryKind::Assistant, 2, OTHER_ANSWER), second),
            in_session(item(HistoryKind::User, 3, ASK), first),
        ];

        let digest = Digest::build(&items, UNTIL_MS);

        assert!(digest.text.contains(ANSWER), "{}", digest.text);
        assert!(digest.text.contains(INTERRUPTED), "{}", digest.text);
        assert!(!digest.text.contains(OTHER_ANSWER), "{}", digest.text);
    }

    #[test]
    fn an_exchange_carries_the_answer_and_how_it_went() {
        let mut answer = item(HistoryKind::Assistant, 1, ANSWER);
        answer.interrupted = true;
        let mut refused = item(HistoryKind::ToolResult, 2, "");
        refused.refused = true;
        let user = item(HistoryKind::User, 3, ASK);

        let digest = Digest::build(&[answer, refused, user.clone()], UNTIL_MS);

        assert!(digest.text.contains(&user.reference.to_string()));
        assert!(digest.text.contains(INTERRUPTED));
        assert!(digest.text.contains(REFUSED));
        assert!(digest.text.contains(Signal::Correction.as_str()));
        assert!(digest.text.find(ANSWER) < digest.text.find(ASK));
        assert_eq!((digest.items, digest.through_ms), (1, UNTIL_MS));
        assert!(!digest.truncated);
    }

    #[test]
    fn a_failure_fixed_later_in_the_turn_is_a_discovery() {
        let mut items = Vec::new();
        items.extend(call(SHELL, FAILING_COMMAND, 1, ERROR, true));
        items.extend(call(READ, FAILING_COMMAND, 2, ANSWER, false));
        items.extend(call(SHELL, WORKING_COMMAND, 3, ANSWER, false));
        items.push(item(HistoryKind::User, 4, ASK));

        let found = entries(&items);

        let discovery = &found[0];
        assert_eq!(discovery.signal, Signal::Discovery);
        assert_eq!(discovery.reference, items[1].reference);
        assert_eq!((discovery.start_ms, discovery.at_ms), (1, 3));
        for expected in [SHELL, FAILING_COMMAND, ERROR, WORKING_COMMAND] {
            assert!(discovery.body.contains(expected), "{}", discovery.body);
        }
        assert_eq!(found[1].signal, Signal::Exchange);
        assert_eq!(found.len(), 2);
    }

    #[test_case(true ; "a_new_turn")]
    #[test_case(false ; "another_session")]
    fn a_failure_fixed_elsewhere_is_no_discovery(new_turn: bool) {
        let mut items = Vec::new();
        items.extend(call(SHELL, FAILING_COMMAND, 1, ERROR, true));
        let fix = call(SHELL, WORKING_COMMAND, 3, ANSWER, false);
        match new_turn {
            true => {
                items.push(item(HistoryKind::User, 2, ASK));
                items.extend(fix);
            }
            false => {
                let other = SessionId::generate();
                items.extend(fix.map(|item| in_session(item, other)));
            }
        }

        let found = entries(&items);

        assert!(found.iter().all(|entry| entry.signal != Signal::Discovery));
    }

    #[test]
    fn a_turn_keeps_at_most_its_cap_of_discoveries() {
        let items: Vec<TimelineItem> = (0..MAX_DISCOVERIES_PER_TURN + 2)
            .flat_map(|index| {
                let tool = format!("tool-{index}");
                let at = index as u64 * 2;
                let mut pair = call(&tool, FAILING_COMMAND, at, ERROR, true).to_vec();
                pair.extend(call(&tool, WORKING_COMMAND, at + 1, ANSWER, false));
                pair
            })
            .collect();

        assert_eq!(entries(&items).len(), MAX_DISCOVERIES_PER_TURN);
    }

    #[test]
    fn a_compaction_summary_is_an_item() {
        let found = entries(&[item(HistoryKind::Summary, 1, SUMMARY)]);
        assert_eq!(found[0].signal, Signal::Summary);
        assert!(found[0].body.contains(SUMMARY));
    }

    #[test]
    fn messages_no_person_typed_are_left_out() {
        let mut automation = item(HistoryKind::User, 1, AUTOMATION);
        automation.authored = false;
        let digest = Digest::build(&[automation.clone()], UNTIL_MS);
        assert_eq!(digest.items, 0);
        assert_eq!(authored_messages(&[automation]), 0);
    }

    #[test]
    fn secrets_are_redacted() {
        let digest = Digest::build(&[item(HistoryKind::User, 1, SECRET)], UNTIL_MS);
        assert!(!digest.text.contains(SECRET_VALUE), "{}", digest.text);
    }

    #[test_case(USER_BYTES ; "a_message_at_its_cap")]
    #[test_case(USER_BYTES * 4 ; "a_message_over_its_cap")]
    fn a_long_message_is_cut_to_its_cap(length: usize) {
        let long = "word ".repeat(length / 5);
        let digest = Digest::build(&[item(HistoryKind::User, 1, &long)], UNTIL_MS);
        assert!(digest.text.len() < USER_BYTES + ASSISTANT_BYTES);
    }

    #[test]
    fn the_budget_stops_before_the_exchange_that_overflows_it() {
        let long = "word ".repeat(USER_BYTES / 5);
        let items: Vec<TimelineItem> = (0..DIGEST_BYTES / USER_BYTES + 2)
            .map(|at| item(HistoryKind::User, at as u64 + 1, &long))
            .collect();

        let digest = Digest::build(&items, UNTIL_MS);

        assert!(digest.truncated);
        assert!(digest.text.len() <= DIGEST_BYTES);
        assert_eq!(digest.through_ms, items[digest.items].at_ms);
    }

    /// Plain exchanges, then one correction past the budget, each too long
    /// for what the budget has left.
    fn overflowing() -> Vec<Entry> {
        let long = "word ".repeat(USER_BYTES / 5);
        let count = DIGEST_BYTES / USER_BYTES + 2;
        let mut entries: Vec<Entry> = (0..count)
            .map(|at| exchange(at as u64 + 1, &long))
            .collect();
        let mut correction = exchange(count as u64 + 1, &format!("{ASK} {long}"));
        correction.signal = Signal::Correction;
        entries.push(correction);
        entries
    }

    #[test]
    fn a_correction_past_the_budget_takes_the_place_of_a_plain_exchange() {
        let entries = overflowing();
        let left_out = |digest: &Digest| {
            entries
                .iter()
                .filter(|entry| !digest.text.contains(&entry.reference.to_string()))
                .map(|entry| entry.start_ms)
                .min()
        };

        let digest = Digest::pack(entries.clone(), UNTIL_MS);

        assert!(digest.text.contains(ASK));
        assert!(digest.truncated);
        assert_eq!(Some(digest.through_ms), left_out(&digest));
    }

    #[test]
    fn salience_outranks_the_signal() {
        let mut entries = overflowing();
        let last = entries.len() - 1;
        entries[last].salience = Some(Salience {
            level: 0.0,
            routine: 1.0,
        });
        let middle = last - 2;
        entries[middle].salience = Some(Salience {
            level: 3.0,
            routine: 0.0,
        });
        let promoted = entries[middle].reference.to_string();

        let digest = Digest::pack(entries, UNTIL_MS);

        assert!(digest.text.contains(&promoted));
        assert!(!digest.text.contains(ASK));
    }

    #[test]
    fn the_oldest_half_is_read_whatever_its_salience() {
        let mut entries = overflowing();
        for (index, entry) in entries.iter_mut().enumerate() {
            let level = if index == 0 { 0.0 } else { 3.0 };
            entry.salience = Some(Salience {
                level,
                routine: 0.0,
            });
        }
        let oldest = entries[0].reference.to_string();

        let digest = Digest::pack(entries, UNTIL_MS);

        assert!(digest.text.contains(&oldest));
        assert!(digest.through_ms > 1);
    }

    #[test_case(&[0], Some(2) ; "the_first")]
    #[test_case(&[0, 1], Some(3) ; "the_newest_cited")]
    #[test_case(&[], None ; "none")]
    fn a_partial_read_moves_past_the_newest_cited_item(cited: &[usize], expected: Option<u64>) {
        let entries = vec![exchange(1, ASK), exchange(2, ANSWER)];
        let references: Vec<String> = entries
            .iter()
            .map(|entry| entry.reference.to_string())
            .collect();
        let digest = Digest::pack(entries, UNTIL_MS);
        let cited: HashSet<String> = cited
            .iter()
            .map(|index| references[*index].clone())
            .collect();

        assert_eq!(digest.read_through(&cited), expected);
    }
}
