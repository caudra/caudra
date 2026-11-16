//! `_caudra/session/changes` and `_caudra/session/changes/diff`: the files
//! each turn of a session changed, as its stored transcript tells it, and
//! what one turn did to one of them. `_caudra/diff` draws one edit's change
//! the same way, from the texts or the patch a client already holds.
//!
//! The source is the structured result each edit tool stored. A call that
//! may write without saying what, such as a shell command, a task or a code
//! snippet, leaves its turn marked, so a client can say the list may be
//! short. `source` names where the list came from, for when a turn's
//! workspace records can answer instead.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use agent_client_protocol_schema::v1::{AgentResponse, Error as AcpError, SessionId};
#[cfg(not(test))]
use caudra_agent::diff::diff;
#[cfg(test)]
use caudra_agent::diff::diff_untimed as diff;
use caudra_agent::diff::patch;
use caudra_agent::diff::wire::View;
use caudra_agent::tools::{ToolEffect, ToolRegistry};
use caudra_agent::{BatchToolStatus, ToolOutput};
use caudra_providers::{HistoryItem, HistoryItemKind, UserOrigin};
use caudra_storage::id::MessageId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use similar::{ChangeTag, TextDiff};

use crate::dispatch::ext_response;
use crate::errors::{invalid_params, invalid_target, parse_params};
use crate::outbound::Caller;
use crate::restore::read_history_from;
use crate::server::Server;

pub(crate) const SESSION_CHANGES: &str = "_caudra/session/changes";
pub(crate) const SESSION_CHANGES_DIFF: &str = "_caudra/session/changes/diff";
pub(crate) const DIFF: &str = "_caudra/diff";
pub(crate) const UNKNOWN_TURN: &str = "no prompt of this session has that message id";
pub(crate) const UNCHANGED_PATH: &str = "that turn changed no file at that path";
pub(crate) const UNKNOWN_CURSOR: &str = "the cursor names no turn of this session";
pub(crate) const TOO_LARGE: &str = "that change is too large to diff";
const TURNS_PER_PAGE: usize = 50;
const FILES_PER_TURN: usize = 500;
/// The most text one reply diffs and carries, summed over its edits.
pub(crate) const MAX_DIFF_BYTES: usize = 256 * 1024;
const NO_FILE: &str = "/dev/null";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChangesRequest {
    session_id: SessionId,
    /// The message id of the last turn the previous page held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cursor: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_id: Option<MessageId>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DiffRequest {
    session_id: SessionId,
    message_id: MessageId,
    path: String,
}

/// One edit's change: both texts, or the patch that is all a call reported.
#[derive(Deserialize)]
#[serde(untagged)]
enum EditRequest {
    Texts {
        path: String,
        before: String,
        after: String,
    },
    Patch {
        patch: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Source {
    ToolOutputs,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ChangesPage {
    source: Source,
    turns: Vec<TurnChanges>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<MessageId>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TurnChanges {
    message_id: MessageId,
    files: Vec<FileChange>,
    omitted_files: usize,
    /// A call ran in this turn that may have written files it never named.
    may_miss_edits: bool,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct FileChange {
    path: String,
    kind: Kind,
    additions: usize,
    deletions: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Kind {
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FileDiff {
    source: Source,
    path: String,
    kind: Kind,
    /// One per edit, in the order the edits ran.
    edits: Vec<EditDiff>,
    /// An edit's own result was already cut short when it ran.
    truncated: bool,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum EditDiff {
    Shown(Box<View>),
    /// Past what is left of the reply's [`MAX_DIFF_BYTES`].
    TooLarge,
}

/// One edit a call reported, its diff left unwritten until asked for.
struct Edit<'a> {
    path: String,
    kind: Kind,
    additions: usize,
    deletions: usize,
    body: Body<'a>,
}

enum Body<'a> {
    Texts { before: &'a str, after: &'a str },
    Written(&'a [String]),
    Patch { patch: &'a str, truncated: bool },
}

/// A turn: the prompt that opened it and the calls made under it.
struct Turn<'a> {
    message: MessageId,
    calls: Vec<Call<'a>>,
}

struct Call<'a> {
    id: &'a str,
    name: &'a str,
    input: &'a Value,
}

/// What a session stored, read for its turns' changes.
struct Transcript<'a> {
    outputs: &'a HashMap<String, Arc<ToolOutput>>,
    registry: &'a ToolRegistry,
    cwd: &'a Path,
}

/// The turns of `items`, each opened by a prompt the user sent, under the
/// message id a client saw it with. A reminder or notice injected mid-turn
/// opens none. Calls before the first belong to none.
fn turns(items: &[HistoryItem]) -> Vec<Turn<'_>> {
    let mut turns: Vec<Turn<'_>> = Vec::new();
    for item in items {
        match &item.kind {
            HistoryItemKind::User {
                origin: UserOrigin::Turn,
                ..
            } if turns
                .last()
                .is_none_or(|turn| turn.message != item.group_id) =>
            {
                turns.push(Turn {
                    message: item.group_id,
                    calls: Vec::new(),
                });
            }
            HistoryItemKind::ToolCall {
                call_id,
                name,
                input,
                ..
            } => {
                if let Some(turn) = turns.last_mut() {
                    turn.calls.push(Call {
                        id: call_id,
                        name,
                        input,
                    });
                }
            }
            _ => {}
        }
    }
    turns
}

/// Whether a call of `effect` can change files without an edit result.
fn may_write(effect: ToolEffect) -> bool {
    matches!(
        effect,
        ToolEffect::Mutating | ToolEffect::Unknown | ToolEffect::Orchestrator
    )
}

impl<'a> Transcript<'a> {
    fn effect(&self, call: &Call<'_>) -> ToolEffect {
        self.registry
            .get(call.name)
            .map_or(ToolEffect::Unknown, |tool| {
                match tool.try_parse(call.input) {
                    Some(invocation) => tool.effect_for(invocation.as_ref()),
                    None => tool.effect,
                }
            })
    }

    /// The edits `turn`'s calls reported, in order, and whether one of its
    /// calls may have written without reporting it.
    fn edits(&self, turn: &Turn<'_>) -> (Vec<Edit<'a>>, bool) {
        let mut edits = Vec::new();
        let mut may_miss = false;
        for call in &turn.calls {
            let output = self.outputs.get(call.id).map(Arc::as_ref);
            may_miss |= self.scan(self.effect(call), output, &mut edits);
        }
        (edits, may_miss)
    }

    /// Adds what `output` reports to `edits`; true when a call of `effect`
    /// reported no edit it may have made. A batch answers for its children,
    /// and a patch that says it did not land made none.
    fn scan(
        &self,
        effect: ToolEffect,
        output: Option<&'a ToolOutput>,
        edits: &mut Vec<Edit<'a>>,
    ) -> bool {
        if let Some(ToolOutput::Batch { entries, .. }) = output
            && !entries.is_empty()
        {
            let mut may_miss = false;
            for entry in entries
                .iter()
                .filter(|entry| entry.status == BatchToolStatus::Success)
            {
                may_miss |= self.scan(entry.effect, entry.output.as_ref(), edits);
            }
            return may_miss;
        }
        if let Some(ToolOutput::Patch {
            applied: Some(false),
            ..
        }) = output
        {
            return false;
        }
        let before = edits.len();
        if let Some(output) = output {
            self.reported(output, edits);
        }
        edits.len() == before && may_write(effect)
    }

    fn reported(&self, output: &'a ToolOutput, edits: &mut Vec<Edit<'a>>) {
        match output {
            ToolOutput::Diff {
                path,
                before,
                after,
                ..
            } => {
                let (additions, deletions) = line_counts(before, after);
                edits.push(Edit {
                    path: self.shown(path),
                    kind: Kind::Modified,
                    additions,
                    deletions,
                    body: Body::Texts { before, after },
                });
            }
            ToolOutput::WriteCode { path, lines, .. } => edits.push(Edit {
                path: self.shown(path),
                kind: Kind::Added,
                additions: lines.len(),
                deletions: 0,
                body: Body::Written(lines),
            }),
            ToolOutput::Patch { files, .. } => edits.extend(files.iter().map(|file| Edit {
                path: self.shown(&file.path),
                kind: patch_kind(&file.patch),
                additions: file.additions,
                deletions: file.deletions,
                body: Body::Patch {
                    patch: &file.patch,
                    truncated: file.truncated,
                },
            })),
            _ => {}
        }
    }

    /// `path` as the session's directory spells it.
    fn shown(&self, path: &str) -> String {
        Path::new(path).strip_prefix(self.cwd).map_or_else(
            |_| path.to_owned(),
            |relative| relative.display().to_string(),
        )
    }

    fn changes(&self, turn: &Turn<'_>) -> TurnChanges {
        let (edits, may_miss_edits) = self.edits(turn);
        let mut files: Vec<FileChange> = Vec::new();
        for edit in edits {
            match files.iter_mut().find(|file| file.path == edit.path) {
                Some(file) => {
                    file.kind = merged(file.kind, edit.kind);
                    file.additions += edit.additions;
                    file.deletions += edit.deletions;
                }
                None => files.push(FileChange {
                    path: edit.path,
                    kind: edit.kind,
                    additions: edit.additions,
                    deletions: edit.deletions,
                }),
            }
        }
        let omitted_files = files.len().saturating_sub(FILES_PER_TURN);
        files.truncate(FILES_PER_TURN);
        TurnChanges {
            message_id: turn.message,
            files,
            omitted_files,
            may_miss_edits,
        }
    }

    /// The page after `cursor` of the turns that changed or may have
    /// changed files, oldest first.
    fn page(&self, turns: &[Turn<'_>], cursor: Option<MessageId>) -> Result<ChangesPage, String> {
        let start = match cursor {
            Some(cursor) => {
                turns
                    .iter()
                    .position(|turn| turn.message == cursor)
                    .ok_or(UNKNOWN_CURSOR)?
                    + 1
            }
            None => 0,
        };
        let mut changed = turns[start..]
            .iter()
            .map(|turn| self.changes(turn))
            .filter(|turn| !turn.files.is_empty() || turn.may_miss_edits);
        let page: Vec<TurnChanges> = changed.by_ref().take(TURNS_PER_PAGE).collect();
        let next_cursor = changed.next().and(page.last()).map(|turn| turn.message_id);
        Ok(ChangesPage {
            source: Source::ToolOutputs,
            turns: page,
            next_cursor,
        })
    }

    fn diff(&self, turn: &Turn<'_>, path: &str) -> Option<FileDiff> {
        let (edits, _) = self.edits(turn);
        let edits: Vec<Edit<'_>> = edits.into_iter().filter(|edit| edit.path == path).collect();
        let kind = edits.iter().map(|edit| edit.kind).reduce(merged)?;
        let mut left = MAX_DIFF_BYTES;
        let shown = edits
            .iter()
            .map(|edit| match edit.body.bytes() {
                bytes if bytes > left => EditDiff::TooLarge,
                bytes => {
                    left -= bytes;
                    EditDiff::Shown(Box::new(edit.body.view(&edit.path)))
                }
            })
            .collect();
        Some(FileDiff {
            source: Source::ToolOutputs,
            path: path.to_owned(),
            kind,
            edits: shown,
            truncated: edits.iter().any(|edit| {
                matches!(
                    edit.body,
                    Body::Patch {
                        truncated: true,
                        ..
                    }
                )
            }),
        })
    }
}

/// What a file that went through `earlier` and then `later` amounts to.
fn merged(earlier: Kind, later: Kind) -> Kind {
    match (earlier, later) {
        (_, Kind::Deleted) => Kind::Deleted,
        (Kind::Added, _) => Kind::Added,
        _ => Kind::Modified,
    }
}

fn patch_kind(patch: &str) -> Kind {
    let side = |marker: &str| {
        patch
            .lines()
            .find_map(|line| line.strip_prefix(marker))
            .is_some_and(|path| path.trim() == NO_FILE)
    };
    match (side("--- "), side("+++ ")) {
        (true, _) => Kind::Added,
        (_, true) => Kind::Deleted,
        _ => Kind::Modified,
    }
}

fn line_counts(before: &str, after: &str) -> (usize, usize) {
    TextDiff::from_lines(before, after).iter_all_changes().fold(
        (0, 0),
        |(added, removed), change| match change.tag() {
            ChangeTag::Insert => (added + 1, removed),
            ChangeTag::Delete => (added, removed + 1),
            ChangeTag::Equal => (added, removed),
        },
    )
}

impl Body<'_> {
    /// The bytes of text the edit's view carries, near enough to bound a reply.
    fn bytes(&self) -> usize {
        match self {
            Self::Texts { before, after } => before.len() + after.len(),
            Self::Written(lines) => lines.iter().map(|line| line.len() + 1).sum(),
            Self::Patch { patch, .. } => patch.len(),
        }
    }

    /// The edit as a client draws it, its texts named by `path`.
    fn view(&self, path: &str) -> View {
        let texts = |before: &str, after: String| {
            View::new(
                &diff(Some(Path::new(path)), before, &after),
                before.to_owned(),
                after,
            )
        };
        match *self {
            Self::Texts { before, after } => texts(before, after.to_owned()),
            Self::Written(lines) => {
                texts("", lines.iter().map(|line| format!("{line}\n")).collect())
            }
            Self::Patch { patch, .. } => patch::view(patch),
        }
    }
}

impl EditRequest {
    fn bytes(&self) -> usize {
        match self {
            Self::Texts { before, after, .. } => before.len() + after.len(),
            Self::Patch { patch } => patch.len(),
        }
    }

    fn view(&self) -> View {
        match self {
            Self::Texts {
                path,
                before,
                after,
            } => Body::Texts { before, after }.view(path),
            Self::Patch { patch } => patch::view(patch),
        }
    }
}

impl Server {
    pub(crate) fn session_changes(&self, caller: Caller, raw: &Value) {
        let request = match parse_params::<ChangesRequest>(raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        self.read_turns(
            caller,
            &request.session_id.clone(),
            move |transcript, turns| match request.message_id {
                Some(message) => {
                    let turn = turns
                        .iter()
                        .find(|turn| turn.message == message)
                        .ok_or_else(|| invalid_target(UNKNOWN_TURN))?;
                    ext_response(&ChangesPage {
                        source: Source::ToolOutputs,
                        turns: vec![transcript.changes(turn)],
                        next_cursor: None,
                    })
                }
                None => ext_response(
                    &transcript
                        .page(turns, request.cursor)
                        .map_err(|reason| invalid_params(&reason))?,
                ),
            },
        );
    }

    pub(crate) fn edit_diff(&self, caller: Caller, raw: &Value) {
        let request = match parse_params::<EditRequest>(raw) {
            Ok(request) if request.bytes() > MAX_DIFF_BYTES => {
                return self.respond(caller, Err(invalid_params(TOO_LARGE)));
            }
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let Some(connection) = self.connections.get(&caller.connection) else {
            return;
        };
        let outbound = connection.outbound.clone();
        smol::spawn(async move {
            let view = smol::unblock(move || request.view()).await;
            outbound.reply(caller, ext_response(&view));
        })
        .detach();
    }

    pub(crate) fn session_changes_diff(&self, caller: Caller, raw: &Value) {
        let request = match parse_params::<DiffRequest>(raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        self.read_turns(
            caller,
            &request.session_id.clone(),
            move |transcript, turns| {
                let turn = turns
                    .iter()
                    .find(|turn| turn.message == request.message_id)
                    .ok_or_else(|| invalid_target(UNKNOWN_TURN))?;
                let diff = transcript
                    .diff(turn, &request.path)
                    .ok_or_else(|| invalid_target(UNCHANGED_PATH))?;
                ext_response(&diff)
            },
        );
    }

    /// Answers `caller` with what `answer` makes of the turns of the session
    /// `sid` as stored, read off the server's thread.
    fn read_turns(
        &self,
        caller: Caller,
        sid: &SessionId,
        answer: impl FnOnce(&Transcript<'_>, &[Turn<'_>]) -> Result<AgentResponse, AcpError>
        + Send
        + 'static,
    ) {
        let state = match self.attached(sid, caller.connection) {
            Ok(state) => state,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let storage = state.owner.storage().clone();
        let session = state.owner.session().id();
        let registry = Arc::clone(&state.runtime.registry);
        let cwd = state.cwd.clone();
        let outbound = state.outbound.clone();
        smol::spawn(async move {
            let result = smol::unblock(move || {
                let stored = read_history_from(&storage, session)?;
                let transcript = Transcript {
                    outputs: &stored.outputs,
                    registry: &registry,
                    cwd: &cwd,
                };
                answer(&transcript, &turns(&stored.history))
            })
            .await;
            outbound.reply(caller, result);
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::tools::ToolAudience;
    use caudra_agent::tools::test_support::NamedMock;
    use caudra_providers::{ContentBlock, Message, Role};
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::test_support::{chat_fixture, history_items};

    const CWD: &str = "/work/project";
    const EDITED: &str = "src/lib.rs";
    const CREATED: &str = "src/new.rs";
    const REMOVED: &str = "src/old.rs";
    const SHELL: &str = "shell";
    const EDIT: &str = "file_edit";
    const READ: &str = "file_read";
    const BATCH: &str = "batch";
    const DELETION: &str = "--- a/src/old.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n";
    const SHOWN: &str = "an edit within the bound must be shown";
    const BOUNDED: &str = "an edit past the reply's bound must be left out, and the rest shown";
    /// What the fixtures name each turn, in place of the ids a test mints.
    const FIXTURE_MESSAGE_IDS: [&str; 3] = [
        "msg_01k8zpx2scfn79y451pb1x9sfp",
        "msg_01k8zpx2scfn79y451pb1x9sfq",
        "msg_01k8zpx2scfn79y451pb1x9sfr",
    ];

    fn registry() -> ToolRegistry {
        let registry = ToolRegistry::new();
        for (name, effect) in [
            (READ, ToolEffect::ReadOnly),
            (EDIT, ToolEffect::Mutating),
            (SHELL, ToolEffect::Mutating),
            (BATCH, ToolEffect::Orchestrator),
        ] {
            registry
                .register_audited(
                    Arc::new(NamedMock::new(name, ToolAudience::all())),
                    NamedMock::source(),
                    effect,
                )
                .unwrap();
        }
        registry
    }

    fn calls(calls: &[(&str, &str)]) -> Message {
        Message {
            role: Role::Assistant,
            content: calls
                .iter()
                .map(|(id, name)| ContentBlock::ToolUse {
                    id: (*id).into(),
                    name: (*name).into(),
                    input: json!({}),
                    thought_signature: None,
                })
                .collect(),
            ..Default::default()
        }
    }

    fn edit(before: &str, after: &str) -> ToolOutput {
        ToolOutput::Diff {
            path: format!("{CWD}/{EDITED}"),
            before: before.into(),
            after: after.into(),
            summary: String::new(),
        }
    }

    /// A batch that created one file and deleted another.
    fn batch() -> ToolOutput {
        serde_json::from_value(json!({"Batch": {"text": "", "entries": [
            {"tool": "file_write", "summary": CREATED, "status": "Success",
             "output": {"WriteCode": {"path": CREATED, "byte_count": 4, "lines": ["fn a() {}"]}}},
            {"tool": "file_apply_patch", "summary": REMOVED, "status": "Success",
             "output": {"Patch": {"files": [
                {"path": REMOVED, "patch": DELETION, "additions": 0, "deletions": 1}]}}},
        ]}}))
        .unwrap()
    }

    /// Three turns: one edits a file, one only reads, one runs a command
    /// and a batch that creates and deletes files.
    fn session() -> (Vec<HistoryItem>, HashMap<String, Arc<ToolOutput>>) {
        let items = history_items(&[
            Message::user("rename foo".into()),
            calls(&[("e1", EDIT), ("r1", READ)]),
            Message::user("look around".into()),
            calls(&[("r2", READ)]),
            Message::user("tidy up".into()),
            calls(&[("s1", SHELL), ("b1", BATCH)]),
        ]);
        let outputs = HashMap::from([
            ("e1".into(), Arc::new(edit("a\nb\n", "a\nc\n"))),
            ("b1".into(), Arc::new(batch())),
        ]);
        (items, outputs)
    }

    fn transcript<'a>(
        outputs: &'a HashMap<String, Arc<ToolOutput>>,
        registry: &'a ToolRegistry,
    ) -> Transcript<'a> {
        Transcript {
            outputs,
            registry,
            cwd: Path::new(CWD),
        }
    }

    fn change(path: &str, kind: Kind, additions: usize, deletions: usize) -> FileChange {
        FileChange {
            path: path.into(),
            kind,
            additions,
            deletions,
        }
    }

    #[test]
    fn a_page_lists_the_turns_that_changed_files_oldest_first() {
        let (items, outputs) = session();
        let registry = registry();
        let turns = turns(&items);
        let page = transcript(&outputs, &registry).page(&turns, None).unwrap();

        let listed: Vec<_> = page.turns.iter().map(|turn| turn.message_id).collect();
        assert_eq!(listed, [turns[0].message, turns[2].message]);
        assert_eq!(page.turns[0].files, [change(EDITED, Kind::Modified, 1, 1)]);
        assert!(!page.turns[0].may_miss_edits);
        assert_eq!(
            page.turns[1].files,
            [
                change(CREATED, Kind::Added, 1, 0),
                change(REMOVED, Kind::Deleted, 0, 1)
            ]
        );
        assert!(page.turns[1].may_miss_edits, "the command may have written");
        assert_eq!(page.next_cursor, None);
    }

    /// A patch that says it did not land changed no file, and leaves its turn
    /// off the page rather than listed as one that may have written.
    #[test_case(Some(true), 1 ; "landed")]
    #[test_case(None, 1 ; "stored_before_the_flag")]
    #[test_case(Some(false), 0 ; "did_not_land")]
    fn a_patch_lists_its_file_unless_it_did_not_land(applied: Option<bool>, listed: usize) {
        let items = history_items(&[Message::user("remove it".into()), calls(&[("p1", EDIT)])]);
        let patch = serde_json::from_value(json!({"Patch": {"applied": applied, "files": [
            {"path": REMOVED, "patch": DELETION, "additions": 0, "deletions": 1}]}}))
        .unwrap();
        let outputs = HashMap::from([("p1".into(), Arc::new(patch))]);
        let registry = registry();
        let turns = turns(&items);

        let page = transcript(&outputs, &registry).page(&turns, None).unwrap();

        assert_eq!(page.turns.len(), listed);
        for turn in &page.turns {
            assert_eq!(turn.files, [change(REMOVED, Kind::Deleted, 0, 1)]);
            assert!(!turn.may_miss_edits);
        }
    }

    #[test]
    fn a_notice_injected_mid_turn_keeps_the_edits_under_the_prompt() {
        let items = history_items(&[
            Message::user("rename foo".into()),
            Message::observation("a standing reminder".into()),
            calls(&[("e1", EDIT)]),
        ]);
        let outputs = HashMap::from([("e1".into(), Arc::new(edit("a\n", "b\n")))]);
        let registry = registry();
        let turns = turns(&items);

        let page = transcript(&outputs, &registry).page(&turns, None).unwrap();

        assert_eq!(turns.len(), 1);
        assert_eq!(page.turns[0].message_id, items[0].group_id);
        assert_eq!(page.turns[0].files, [change(EDITED, Kind::Modified, 1, 1)]);
    }

    #[test]
    fn the_cursor_resumes_after_the_turn_it_names() {
        let (items, outputs) = session();
        let registry = registry();
        let turns = turns(&items);
        let transcript = transcript(&outputs, &registry);

        let rest = transcript.page(&turns, Some(turns[0].message)).unwrap();
        let unknown = transcript.page(&turns, Some(MessageId::generate()));

        assert_eq!(rest.turns.len(), 1);
        assert_eq!(rest.turns[0].message_id, turns[2].message);
        assert_eq!(unknown.unwrap_err(), UNKNOWN_CURSOR);
    }

    #[test]
    fn a_full_page_names_where_the_next_one_starts() {
        let messages: Vec<Message> = (0..=TURNS_PER_PAGE)
            .flat_map(|turn| [Message::user(turn.to_string()), calls(&[("s", SHELL)])])
            .collect();
        let items = history_items(&messages);
        let registry = registry();
        let outputs = HashMap::new();
        let turns = turns(&items);

        let page = transcript(&outputs, &registry).page(&turns, None).unwrap();

        assert_eq!(page.turns.len(), TURNS_PER_PAGE);
        assert_eq!(page.next_cursor, Some(turns[TURNS_PER_PAGE - 1].message));
    }

    fn shown(edit: &EditDiff) -> &View {
        match edit {
            EditDiff::Shown(view) => view,
            EditDiff::TooLarge => panic!("{SHOWN}"),
        }
    }

    #[test]
    fn a_diff_shows_each_edit_of_the_path_in_order() {
        let items = history_items(&[
            Message::user("edit twice".into()),
            calls(&[("e1", EDIT), ("e2", EDIT)]),
        ]);
        let outputs = HashMap::from([
            ("e1".into(), Arc::new(edit("a\nb\n", "a\nc\n"))),
            ("e2".into(), Arc::new(edit("a\nc\n", "a\nc\nd\n"))),
        ]);
        let registry = registry();
        let turns = turns(&items);
        let transcript = transcript(&outputs, &registry);

        let diff = transcript.diff(&turns[0], EDITED).unwrap();

        let texts: Vec<_> = diff
            .edits
            .iter()
            .map(|edit| (shown(edit).before.as_str(), shown(edit).after.as_str()))
            .collect();
        assert_eq!(texts, [("a\nb\n", "a\nc\n"), ("a\nc\n", "a\nc\nd\n")]);
        assert_eq!(shown(&diff.edits[1]).structure.stat.added, 1);
        assert!(!diff.truncated);
        assert!(transcript.diff(&turns[0], CREATED).is_none());
    }

    #[test]
    fn an_edit_past_the_bound_is_left_out() {
        let items = history_items(&[
            Message::user("grow".into()),
            calls(&[("e1", EDIT), ("e2", EDIT)]),
        ]);
        let grown = "line\n".repeat(MAX_DIFF_BYTES);
        let outputs = HashMap::from([
            ("e1".into(), Arc::new(edit("", &grown))),
            ("e2".into(), Arc::new(edit("a\n", "b\n"))),
        ]);
        let registry = registry();
        let turns = turns(&items);

        let diff = transcript(&outputs, &registry)
            .diff(&turns[0], EDITED)
            .unwrap();

        assert!(matches!(diff.edits[0], EditDiff::TooLarge), "{BOUNDED}");
        assert_eq!(shown(&diff.edits[1]).after, "b\n", "{BOUNDED}");
    }

    #[test_case(Body::Written(&[String::from("fn a() {}")]), "", "fn a() {}\n", None ; "written")]
    #[test_case(Body::Patch { patch: DELETION, truncated: false }, "gone\n", "", Some(1) ; "patch")]
    fn an_edit_is_drawn_from_what_it_reported(
        body: Body<'_>,
        before: &str,
        after: &str,
        excerpt_from: Option<usize>,
    ) {
        let view = body.view(EDITED);

        assert_eq!((view.before.as_str(), view.after.as_str()), (before, after));
        assert_eq!(view.excerpt.map(|excerpt| excerpt.old[0][1]), excerpt_from);
    }

    #[test_case(json!({"path": EDITED, "before": "a\n", "after": "b\n"}), "b\n" ; "texts")]
    #[test_case(json!({"patch": "@@ -4 +4 @@\n-a\n+b\n"}), "b\n" ; "patch")]
    fn a_client_asks_for_one_edit(request: Value, after: &str) {
        let request: EditRequest = serde_json::from_value(request).unwrap();

        let view = request.view();

        assert_eq!(view.after, after);
        assert_eq!(view.structure.stat.added, 1);
    }

    #[test_case(Kind::Added, Kind::Modified, Kind::Added ; "created_then_edited")]
    #[test_case(Kind::Added, Kind::Deleted, Kind::Deleted ; "created_then_deleted")]
    #[test_case(Kind::Modified, Kind::Modified, Kind::Modified ; "edited_twice")]
    #[test_case(Kind::Deleted, Kind::Added, Kind::Modified ; "deleted_then_recreated")]
    fn a_file_changed_twice_reads_as_both(earlier: Kind, later: Kind, expected: Kind) {
        assert_eq!(merged(earlier, later), expected);
    }

    #[test_case("--- /dev/null\n+++ b/a\n", Kind::Added ; "added")]
    #[test_case(DELETION, Kind::Deleted ; "deleted")]
    #[test_case("--- a/a\n+++ b/a\n", Kind::Modified ; "modified")]
    fn a_patch_says_what_it_did_to_its_file(patch: &str, expected: Kind) {
        assert_eq!(patch_kind(patch), expected);
    }

    #[test]
    fn the_payloads_match_the_web_fixtures() {
        let (items, outputs) = session();
        let registry = registry();
        let turns = turns(&items);
        let transcript = transcript(&outputs, &registry);
        let page = transcript.page(&turns, None).unwrap();
        let diff = transcript.diff(&turns[0], EDITED).unwrap();
        let request = ChangesRequest {
            session_id: SessionId::new("ses_0vkjvr2phecyyz4a0pmkzqbyq8"),
            cursor: None,
            message_id: None,
        };
        let stable = |value: Value| {
            let text = turns
                .iter()
                .zip(FIXTURE_MESSAGE_IDS)
                .fold(value.to_string(), |text, (turn, id)| {
                    text.replace(&turn.message.to_string(), id)
                });
            serde_json::from_str::<Value>(&text).unwrap()
        };

        chat_fixture("session-changes-request", &json!(request));
        chat_fixture("session-changes", &stable(json!(page)));
        chat_fixture("session-changes-diff", &stable(json!(diff)));
    }
}
