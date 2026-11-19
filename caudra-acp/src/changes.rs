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

use agent_client_protocol_schema::v1::{AgentResponse, Error as AcpError, SessionId, ToolKind};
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
use caudra_storage::tool_calls::ToolCallRecord;
use caudra_storage::tool_ledger::ToolOutcome;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use similar::{ChangeTag, TextDiff};

use crate::dispatch::ext_response;
use crate::errors::{invalid_params, invalid_target, parse_params};
use crate::outbound::Caller;
use crate::restore::read_history_from;
use crate::server::Server;
use crate::translate::tool_kind;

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
    #[serde(skip_serializing_if = "Option::is_none")]
    unreported_by: Option<Vec<UnreportedTool>>,
}

#[derive(Debug, PartialEq, Serialize)]
struct UnreportedTool {
    tool: String,
    count: usize,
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

#[derive(Default)]
struct TurnEdits<'a> {
    edits: Vec<Edit<'a>>,
    may_miss_edits: bool,
    unreported_by: Vec<UnreportedTool>,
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
    refused: bool,
    is_error: bool,
}

/// What a session stored, read for its turns' changes.
struct Transcript<'a> {
    outputs: &'a HashMap<String, Arc<ToolOutput>>,
    records: &'a HashMap<String, ToolCallRecord>,
    registry: &'a ToolRegistry,
    cwd: &'a Path,
}

/// The turns of `items`, each opened by a prompt the user sent, under the
/// message id a client saw it with. A reminder or notice injected mid-turn
/// opens none. Calls before the first belong to none.
fn turns(items: &[HistoryItem]) -> Vec<Turn<'_>> {
    let results: HashMap<_, _> = items
        .iter()
        .filter_map(|item| match &item.kind {
            HistoryItemKind::ToolResult {
                call_id,
                refused_calls,
                is_error,
                ..
            } => Some((call_id.as_str(), (refused_calls.as_slice(), *is_error))),
            _ => None,
        })
        .collect();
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
                        // [0] means the plain call itself was refused, or a batch's first child.
                        refused: results
                            .get(call_id.as_str())
                            .is_some_and(|(calls, _)| *calls == [0]),
                        is_error: results
                            .get(call_id.as_str())
                            .is_some_and(|(_, is_error)| *is_error),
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

/// Counts file edits recorded for the last prompt, only if the stored history
/// already includes the reply that triggered the notification.
pub fn reported_edit_counts(
    storage: &caudra_storage::StateDir,
    session: caudra_storage::id::SessionId,
    head: caudra_storage::id::ItemId,
) -> Option<(usize, usize, usize)> {
    let stored = read_history_from(storage, session).ok()?;
    if stored.history.last()?.id != head {
        return None;
    }
    let transcript = Transcript {
        outputs: &stored.outputs,
        records: &stored.records,
        registry: &ToolRegistry::new(),
        cwd: stored.cwd.as_deref()?,
    };
    let turns = turns(&stored.history);
    let reported = transcript.edits(turns.last()?);
    if reported.edits.is_empty() && reported.may_miss_edits {
        return None;
    }
    let mut paths = std::collections::HashSet::new();
    let (mut added, mut removed) = (0usize, 0usize);
    for edit in reported.edits {
        paths.insert(edit.path);
        added = added.saturating_add(edit.additions);
        removed = removed.saturating_add(edit.deletions);
    }
    Some((paths.len(), added, removed))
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
    fn edits(&self, turn: &Turn<'_>) -> TurnEdits<'a> {
        let mut found = TurnEdits::default();
        for call in &turn.calls {
            let output = self.outputs.get(call.id).map(Arc::as_ref);
            let outcome = self.records.get(call.id).and_then(|record| record.outcome);
            let batch =
                matches!(output, Some(ToolOutput::Batch { entries, .. }) if !entries.is_empty());
            let failed_edit =
                call.is_error && tool_kind(self.registry, call.name) == ToolKind::Edit;
            // Cancellation records do not distinguish a stopped run from an
            // approval prompt cancelled before it ran. A batch retains its
            // finished children even when the parent was cancelled.
            let counted = batch
                || (!failed_edit
                    && !call.refused
                    && !matches!(
                        outcome,
                        Some(
                            ToolOutcome::Denied
                                | ToolOutcome::Cancelled
                                | ToolOutcome::InvalidInput
                                | ToolOutcome::NotFound
                        )
                    ));
            found.may_miss_edits |= self.scan(
                call.name,
                self.effect(call),
                output,
                &mut found.edits,
                counted.then_some(&mut found.unreported_by),
            );
        }
        found
    }

    /// Adds what `output` reports to `edits`; true when a call of `effect`
    /// reported no edit it may have made. A batch answers for its children,
    /// and a patch that says it did not land made none.
    fn scan(
        &self,
        tool: &str,
        effect: ToolEffect,
        output: Option<&'a ToolOutput>,
        edits: &mut Vec<Edit<'a>>,
        mut unreported: Option<&mut Vec<UnreportedTool>>,
    ) -> bool {
        if let Some(ToolOutput::Batch { entries, .. }) = output
            && !entries.is_empty()
        {
            let mut may_miss = false;
            for entry in entries
                .iter()
                .filter(|entry| entry.status == BatchToolStatus::Success)
            {
                may_miss |= self.scan(
                    &entry.tool,
                    entry.effect,
                    entry.output.as_ref(),
                    edits,
                    unreported.as_deref_mut(),
                );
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
        let may_miss = edits.len() == before && may_write(effect);
        if may_miss
            && output.is_some()
            && let Some(unreported) = unreported
        {
            match unreported.iter_mut().find(|entry| entry.tool == tool) {
                Some(entry) => entry.count += 1,
                None => unreported.push(UnreportedTool {
                    tool: tool.to_owned(),
                    count: 1,
                }),
            }
        }
        may_miss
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
        let TurnEdits {
            edits,
            may_miss_edits,
            unreported_by,
        } = self.edits(turn);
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
            unreported_by: may_miss_edits.then_some(unreported_by),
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
        let edits: Vec<Edit<'_>> = self
            .edits(turn)
            .edits
            .into_iter()
            .filter(|edit| edit.path == path)
            .collect();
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
                    records: &stored.records,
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
    use std::sync::LazyLock;

    use caudra_agent::tools::ToolAudience;
    use caudra_agent::tools::test_support::NamedMock;
    use caudra_providers::{ContentBlock, Message, Role};
    use caudra_workcell::register_presentation;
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
    const WRITE: &str = "file_write";
    const PATCH: &str = "file_apply_patch";
    const READ: &str = "file_read";
    const BATCH: &str = "batch";
    const CODE: &str = "code";
    const TASK: &str = "task";
    const MCP: &str = "server.update";
    const RESULT: &str = "done";
    const CALL_ID: &str = "call";
    const UNREPORTED_BY: &str = "unreportedBy";
    static EMPTY_RECORDS: LazyLock<HashMap<String, ToolCallRecord>> = LazyLock::new(HashMap::new);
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
        register_presentation(&registry).unwrap();
        for (name, effect) in [
            (BATCH, ToolEffect::Orchestrator),
            (CODE, ToolEffect::Orchestrator),
            (TASK, ToolEffect::Orchestrator),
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
            ("s1".into(), Arc::new(ToolOutput::Plain(RESULT.into()))),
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
            records: &EMPTY_RECORDS,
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

    #[test_case(SHELL, true, None, false, false, 1 ; "shell_with_output")]
    #[test_case(SHELL, false, None, false, false, 0 ; "absent_output")]
    #[test_case(SHELL, true, Some(ToolOutcome::Denied), false, true, 0 ; "denied_record")]
    #[test_case(SHELL, true, None, true, true, 0 ; "denied_history")]
    #[test_case(SHELL, true, Some(ToolOutcome::Cancelled), false, true, 0 ; "cancelled_before_running")]
    #[test_case(SHELL, true, Some(ToolOutcome::InvalidInput), false, true, 0 ; "invalid_input")]
    #[test_case(SHELL, true, Some(ToolOutcome::Timeout), false, true, 1 ; "timed_out_with_output")]
    #[test_case(READ, true, None, false, false, 0 ; "read_only_tool")]
    #[test_case(CODE, true, None, false, false, 1 ; "code")]
    #[test_case(TASK, true, None, false, false, 1 ; "task")]
    #[test_case(MCP, true, None, false, false, 1 ; "unclassified_mcp")]
    #[test_case(EDIT, true, None, false, true, 0 ; "failed_edit")]
    #[test_case(WRITE, true, None, false, true, 0 ; "failed_write")]
    #[test_case(PATCH, true, None, false, true, 0 ; "failed_patch")]
    #[test_case(SHELL, true, Some(ToolOutcome::Other), false, true, 1 ; "errored_shell")]
    #[test_case(TASK, true, Some(ToolOutcome::Other), false, true, 1 ; "errored_task")]
    #[test_case(CODE, true, Some(ToolOutcome::Other), false, true, 1 ; "errored_code")]
    fn unreported_counts_only_calls_with_results(
        tool: &str,
        has_output: bool,
        outcome: Option<ToolOutcome>,
        refused: bool,
        is_error: bool,
        count: usize,
    ) {
        let result = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: CALL_ID.into(),
                content: RESULT.into(),
                is_error,
                output_ref: None,
            }],
            refused_tool_calls: if refused {
                [(CALL_ID.into(), vec![0])].into()
            } else {
                Default::default()
            },
            ..Default::default()
        };
        let items = history_items(&[
            Message::user(RESULT.into()),
            calls(&[(CALL_ID, tool)]),
            result,
        ]);
        let outputs = if has_output {
            HashMap::from([(CALL_ID.into(), Arc::new(ToolOutput::Plain(RESULT.into())))])
        } else {
            HashMap::new()
        };
        let records = HashMap::from([(
            CALL_ID.into(),
            ToolCallRecord {
                outcome,
                ..Default::default()
            },
        )]);
        let registry = registry();
        let transcript = Transcript {
            records: &records,
            ..transcript(&outputs, &registry)
        };

        let changes = transcript.changes(&turns(&items)[0]);

        let expected = if count == 0 {
            Vec::new()
        } else {
            vec![UnreportedTool {
                tool: tool.into(),
                count,
            }]
        };
        assert_eq!(
            changes.unreported_by.as_deref().unwrap_or_default(),
            expected
        );
        assert_eq!(
            json!(changes).get(UNREPORTED_BY),
            changes.may_miss_edits.then(|| json!(expected)).as_ref()
        );
    }

    #[test_case(ToolEffect::ReadOnly, BatchToolStatus::Success, true, 0 ; "read_only_shell")]
    #[test_case(ToolEffect::Mutating, BatchToolStatus::Success, true, 2 ; "shell_commands")]
    #[test_case(ToolEffect::Unknown, BatchToolStatus::Success, true, 2 ; "legacy_shell_effect")]
    #[test_case(ToolEffect::Mutating, BatchToolStatus::Error, true, 0 ; "failed_or_cancelled_child")]
    #[test_case(ToolEffect::Mutating, BatchToolStatus::Pending, false, 0 ; "pending_child")]
    #[test_case(ToolEffect::Mutating, BatchToolStatus::Success, false, 0 ; "missing_child_output")]
    fn batch_counts_children_by_their_stored_effect(
        effect: ToolEffect,
        status: BatchToolStatus,
        has_output: bool,
        count: usize,
    ) {
        let output = has_output.then(|| ToolOutput::Plain(RESULT.into()));
        let entry = json!({ "tool": SHELL, "summary": RESULT, "effect": effect, "status": status, "output": output });
        let batch = serde_json::from_value(
            json!({ "Batch": { "entries": [entry, entry], "text": RESULT } }),
        )
        .unwrap();
        let outputs = HashMap::from([(CALL_ID.into(), Arc::new(batch))]);
        let items = history_items(&[Message::user(RESULT.into()), calls(&[(CALL_ID, BATCH)])]);
        let registry = registry();

        let changes = transcript(&outputs, &registry).changes(&turns(&items)[0]);

        let expected = if count == 0 {
            Vec::new()
        } else {
            vec![UnreportedTool {
                tool: SHELL.into(),
                count,
            }]
        };
        assert_eq!(
            changes.unreported_by.as_deref().unwrap_or_default(),
            expected
        );
    }

    #[test_case(ToolOutput::Batch { entries: Vec::new(), text: RESULT.into() }, BATCH, 1 ; "legacy_batch")]
    #[test_case(edit("a\n", "b\n"), EDIT, 0 ; "reported_edit")]
    #[test_case(batch(), BATCH, 0 ; "reported_batch_edits")]
    fn reported_edits_are_not_counted_as_unreported(output: ToolOutput, tool: &str, count: usize) {
        let outputs = HashMap::from([(CALL_ID.into(), Arc::new(output))]);
        let items = history_items(&[Message::user(RESULT.into()), calls(&[(CALL_ID, tool)])]);
        let registry = registry();

        let changes = transcript(&outputs, &registry).changes(&turns(&items)[0]);

        assert_eq!(
            changes
                .unreported_by
                .iter()
                .flatten()
                .map(|entry| entry.count)
                .sum::<usize>(),
            count
        );
    }

    #[test_case(None ; "finished_batch")]
    #[test_case(Some(ToolOutcome::Cancelled) ; "cancelled_batch_keeps_finished_children")]
    fn a_batch_counts_its_finished_children_regardless_of_parent_outcome(
        outcome: Option<ToolOutcome>,
    ) {
        let output = ToolOutput::Plain(RESULT.into());
        let batch = serde_json::from_value(json!({"Batch": {"text": RESULT, "entries": [
            {"tool": SHELL, "summary": RESULT, "effect": ToolEffect::Mutating, "status": "Success", "output": output},
            {"tool": SHELL, "summary": RESULT, "effect": ToolEffect::Mutating, "status": "Error", "output": output},
            {"tool": EDIT, "summary": RESULT, "effect": ToolEffect::Mutating, "status": "Success", "output": edit("a\n", "b\n")}
        ]}})).unwrap();
        let outputs = HashMap::from([(CALL_ID.into(), Arc::new(batch))]);
        let records = HashMap::from([(
            CALL_ID.into(),
            ToolCallRecord {
                outcome,
                ..Default::default()
            },
        )]);
        let items = history_items(&[Message::user(RESULT.into()), calls(&[(CALL_ID, BATCH)])]);
        let registry = registry();
        let transcript = Transcript {
            records: &records,
            ..transcript(&outputs, &registry)
        };

        let changes = transcript.changes(&turns(&items)[0]);

        assert_eq!(
            changes.unreported_by,
            Some(vec![UnreportedTool {
                tool: SHELL.into(),
                count: 1
            }])
        );
        assert_eq!(changes.files, [change(EDITED, Kind::Modified, 1, 1)]);
    }

    #[test_case([(CALL_ID, SHELL), ("task", TASK), ("second_shell", SHELL)] ; "first_seen_order")]
    fn unreported_calls_group_by_tool_in_first_seen_order(called: [(&str, &str); 3]) {
        let items = history_items(&[Message::user(RESULT.into()), calls(&called)]);
        let outputs = called
            .iter()
            .map(|(id, _)| ((*id).into(), Arc::new(ToolOutput::Plain(RESULT.into()))))
            .collect();
        let registry = registry();

        let changes = transcript(&outputs, &registry).changes(&turns(&items)[0]);

        assert_eq!(
            changes.unreported_by,
            Some(vec![
                UnreportedTool {
                    tool: SHELL.into(),
                    count: 2
                },
                UnreportedTool {
                    tool: TASK.into(),
                    count: 1
                },
            ])
        );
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
