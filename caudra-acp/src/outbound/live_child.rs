use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use agent_client_protocol_schema::v1::SessionUpdate;
use caudra_agent::BatchToolStatus;
use caudra_agent::code::output::CodeCallStatus;
use caudra_agent::tools::native::batch::child_parent;
use serde_json::Value;

use super::Line;
use crate::child_work::META_SUBAGENT_ID;
use crate::structured::{PLAIN_ONLY, RUNNING_OUTPUT};
use crate::translate::{META_NAMESPACE, META_TOOL_NAME};

/// What a running subagent keeps of its child session's frames since its
/// latest message started, for a connection that joins mid-message. A
/// message's frames hold its calls' structured output inline, up to
/// [`INLINE_BYTES`](crate::structured::INLINE_BYTES) each, so this keeps a
/// message of a dozen such calls whole. Past it, a connection joining waits
/// for the next message.
pub(crate) const LIVE_CHILD_BYTES: usize = 4 * 1024 * 1024;
/// What every subagent of a session keeps together: four of them at
/// [`LIVE_CHILD_BYTES`]. A subagent whose frame would pass it keeps
/// nothing until its next message starts.
pub(crate) const LIVE_CHILDREN_BYTES: usize = 4 * LIVE_CHILD_BYTES;
const EVENT: &str = "event";
const EVENT_TYPE: &str = "type";
const CALL_ID: &str = "toolCallId";
const PARENT_ID: &str = "id";
const INDEX: &str = "index";
const BATCH_STATUS: &str = "/entry/status";
const CODE_STATUS: &str = "/call/status";
const SHELL_OUTPUT: &str = "shellOutput";
const TASK_OUTPUT: &str = "taskOutput";
const INVOCATION_ID: &str = "invocationId";
const BATCH_PROGRESS: &str = "batch_progress";
const CODE_PROGRESS: &str = "code_progress";
const CONTENT: &str = "content";
/// A call's content set for plain clients alone, which replaces only content
/// set that way.
const PLAIN_CONTENT: &str = "plainContent";
/// What a call's update may name besides its content and still only set
/// that content.
const CONTENT_ONLY_META: [&str; 4] = [META_TOOL_NAME, META_SUBAGENT_ID, PLAIN_ONLY, RUNNING_OUTPUT];

/// A frame a later one of the same kind replaces whole: a call's latest
/// shell tail or content, a background shell run's latest output, or one
/// nested call's state in a batch or code run, which a settled state keeps
/// as its reader does.
#[derive(Clone)]
pub(super) struct Superseded {
    kind: &'static str,
    call: String,
    index: Option<u64>,
    settled: bool,
}

impl Superseded {
    /// What the `_caudra/event` notice `params` replaces, if anything.
    pub(super) fn of(params: &Value) -> Option<Self> {
        let event = params.get(EVENT)?;
        let named = event.get(EVENT_TYPE)?.as_str()?;
        let kind = [SHELL_OUTPUT, TASK_OUTPUT, BATCH_PROGRESS, CODE_PROGRESS]
            .into_iter()
            .find(|kind| *kind == named)?;
        let status = |pointer| event.pointer(pointer).cloned();
        let (call, index, settled) = match kind {
            SHELL_OUTPUT => (event.get(CALL_ID)?, None, false),
            TASK_OUTPUT => (event.get(INVOCATION_ID)?, None, false),
            BATCH_PROGRESS => (
                event.get(PARENT_ID)?,
                Some(event.get(INDEX)?.as_u64()?),
                status(BATCH_STATUS)
                    .and_then(|status| serde_json::from_value::<BatchToolStatus>(status).ok())
                    .is_some_and(BatchToolStatus::is_terminal),
            ),
            _ => (
                event.get(PARENT_ID)?,
                Some(event.get(INDEX)?.as_u64()?),
                status(CODE_STATUS)
                    .and_then(|status| serde_json::from_value::<CodeCallStatus>(status).ok())
                    .is_some_and(CodeCallStatus::is_terminal),
            ),
        };
        Some(Self {
            kind,
            call: call.as_str()?.to_owned(),
            index,
            settled,
        })
    }

    /// What `update` replaces when all it does is set its call's content,
    /// which each such update replaces whole.
    pub(super) fn content(update: &SessionUpdate) -> Option<Self> {
        let SessionUpdate::ToolCallUpdate(call) = update else {
            return None;
        };
        let fields = &call.fields;
        let only_content = fields.content.is_some()
            && fields.kind.is_none()
            && fields.status.is_none()
            && fields.title.is_none()
            && fields.locations.is_none()
            && fields.raw_input.is_none()
            && fields.raw_output.is_none();
        let plain_meta = call.meta.as_ref().is_none_or(|meta| {
            meta.iter().all(|(namespace, fields)| {
                namespace == META_NAMESPACE
                    && fields.as_object().is_some_and(|fields| {
                        fields
                            .keys()
                            .all(|field| CONTENT_ONLY_META.contains(&field.as_str()))
                    })
            })
        });
        let only_plain = call
            .meta
            .as_ref()
            .and_then(|meta| meta.get(META_NAMESPACE)?.get(PLAIN_ONLY)?.as_bool())
            == Some(true);
        (only_content && plain_meta).then(|| Self {
            kind: if only_plain { PLAIN_CONTENT } else { CONTENT },
            call: call.tool_call_id.to_string(),
            index: None,
            settled: false,
        })
    }

    pub(super) fn replaces(&self, earlier: &Self) -> bool {
        self.kind == earlier.kind && self.call == earlier.call && self.index == earlier.index
    }
}

/// What a frame kept for joiners does: the call it starts, the call it is
/// about, which a joiner is shown only once it knows that call, and the
/// frame it replaces.
#[derive(Default)]
pub(super) struct LiveFrame<'a> {
    pub(super) starts: Option<&'a str>,
    pub(super) about: Option<&'a str>,
    pub(super) superseded: Option<Superseded>,
}

struct Kept {
    line: Line,
    superseded: Option<Superseded>,
}

/// The frames a running subagent's child session sent since its latest
/// message started, in order, but for those a later one replaced and those
/// about a call started before it, and the calls they started. Every other
/// update of a call stays, since a call's streamed arguments arrive as
/// fragments its reader appends.
#[derive(Default)]
struct LiveChild {
    kept: Vec<Kept>,
    bytes: usize,
    calls: HashSet<String>,
    overflowed: bool,
}

impl LiveChild {
    /// Keeps `line`, which `frame` describes, within `room` bytes. A
    /// replaced frame sits near the end, so the search for it is short. A
    /// settled nested call's state stays where a later one would move it
    /// back. Past `room` it keeps nothing until the next message starts.
    fn keep(&mut self, line: &Line, frame: LiveFrame<'_>, room: usize) {
        if self.overflowed
            || frame
                .about
                .is_some_and(|call| !known_call(&self.calls, call))
        {
            return;
        }
        if let Some(superseded) = &frame.superseded
            && let Some(earlier) = self.kept.iter().rposition(|kept| {
                kept.superseded
                    .as_ref()
                    .is_some_and(|earlier| superseded.replaces(earlier))
            })
        {
            if !superseded.settled
                && self.kept[earlier]
                    .superseded
                    .as_ref()
                    .is_some_and(|earlier| earlier.settled)
            {
                return;
            }
            self.bytes -= self.kept.remove(earlier).line.len();
        }
        if self.bytes + line.len() > room {
            *self = Self {
                overflowed: true,
                ..Self::default()
            };
            return;
        }
        self.bytes += line.len();
        if let Some(call) = frame.starts {
            self.calls.insert(call.to_owned());
        }
        self.kept.push(Kept {
            line: Arc::clone(line),
            superseded: frame.superseded,
        });
    }
}

/// What a session's running subagents keep for connections that join
/// mid-message, within [`LIVE_CHILDREN_BYTES`] together.
#[derive(Default)]
pub(super) struct LiveChildren {
    children: HashMap<String, LiveChild>,
    bytes: usize,
}

impl LiveChildren {
    /// Starts keeping what `subagent` streams afresh.
    pub(super) fn restart(&mut self, subagent: &str) {
        self.remove(subagent);
        self.children
            .insert(subagent.to_owned(), LiveChild::default());
    }

    pub(super) fn remove(&mut self, subagent: &str) {
        if let Some(live) = self.children.remove(subagent) {
            self.bytes -= live.bytes;
        }
    }

    pub(super) fn clear(&mut self) {
        self.children.clear();
        self.bytes = 0;
    }

    /// Whether what `subagent` streams goes through here, kept or not, so
    /// a joiner is shown it from the latest message start or waits.
    pub(super) fn tracks(&self, subagent: &str) -> bool {
        self.children.contains_key(subagent)
    }

    /// Whether it still keeps what `subagent` sends.
    pub(super) fn keeps(&self, subagent: &str) -> bool {
        self.children
            .get(subagent)
            .is_some_and(|live| !live.overflowed)
    }

    pub(super) fn keep(&mut self, subagent: &str, line: &Line, frame: LiveFrame<'_>) {
        let Some(live) = self.children.get_mut(subagent) else {
            return;
        };
        let others = self.bytes - live.bytes;
        live.keep(
            line,
            frame,
            LIVE_CHILD_BYTES.min(LIVE_CHILDREN_BYTES - others),
        );
        self.bytes = others + live.bytes;
    }

    /// The frames a connection joining now is sent of `subagent`, and the
    /// calls they start, unless it keeps nothing of it.
    pub(super) fn shown(&self, subagent: &str) -> Option<(Vec<Line>, HashSet<String>)> {
        let live = self
            .children
            .get(subagent)
            .filter(|live| !live.overflowed)?;
        Some((
            live.kept
                .iter()
                .map(|kept| Arc::clone(&kept.line))
                .collect(),
            live.calls.clone(),
        ))
    }
}

/// Whether `call` is one of `calls`, or a batch or code run's nested call
/// under one, named `<call>:<n>`.
pub(super) fn known_call(calls: &HashSet<String>, mut call: &str) -> bool {
    loop {
        if calls.contains(call) {
            return true;
        }
        let Some(parent) = child_parent(call) else {
            return false;
        };
        call = parent;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::iter;
    use std::sync::Arc;

    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        BATCH_PROGRESS, CALL_ID, CODE_PROGRESS, EVENT, EVENT_TYPE, INDEX, LIVE_CHILD_BYTES,
        LIVE_CHILDREN_BYTES, Line, LiveChildren, LiveFrame, PARENT_ID, SHELL_OUTPUT, Superseded,
        known_call,
    };
    use crate::translate;

    const CALL: &str = "call-1";
    const OTHER: &str = "call-2";
    const CHILD: &str = "child";
    const TOOL: &str = "shell";
    const RUNNING: &str = "Running";
    const SUCCESS: &str = "Success";
    /// The quotes around a JSON string.
    const QUOTES: usize = 2;
    const TAILS: usize = 8;

    fn line(value: &Value) -> Line {
        Arc::from(value.to_string())
    }

    /// A line of exactly half of what one child keeps.
    fn half() -> Line {
        line(&json!("x".repeat(LIVE_CHILD_BYTES / 2 - QUOTES)))
    }

    fn notice(event: Value) -> Value {
        json!({ "sessionId": CHILD, EVENT: event })
    }

    fn batch_step(index: u64, status: &str) -> Value {
        json!({ EVENT_TYPE: BATCH_PROGRESS, PARENT_ID: CALL, INDEX: index, "entry": { "status": status } })
    }

    fn kept(events: impl IntoIterator<Item = Value>) -> Vec<Line> {
        let mut live = LiveChildren::default();
        live.restart(CHILD);
        for event in events {
            let params = notice(event);
            live.keep(
                CHILD,
                &line(&params),
                LiveFrame {
                    superseded: Superseded::of(&params),
                    ..LiveFrame::default()
                },
            );
        }
        live.shown(CHILD).unwrap().0
    }

    #[test_case(json!({ EVENT_TYPE: SHELL_OUTPUT, CALL_ID: CALL }), json!({ EVENT_TYPE: SHELL_OUTPUT, CALL_ID: CALL }) => 1 ; "the_same_calls_tail")]
    #[test_case(json!({ EVENT_TYPE: SHELL_OUTPUT, CALL_ID: CALL }), json!({ EVENT_TYPE: SHELL_OUTPUT, CALL_ID: OTHER }) => 2 ; "another_calls_tail")]
    #[test_case(batch_step(0, RUNNING), batch_step(0, SUCCESS) => 1 ; "the_same_batch_child")]
    #[test_case(batch_step(0, RUNNING), batch_step(1, RUNNING) => 2 ; "another_batch_child")]
    #[test_case(json!({ EVENT_TYPE: CODE_PROGRESS, PARENT_ID: CALL, INDEX: 0 }), batch_step(0, RUNNING) => 2 ; "another_kind")]
    fn a_later_notice_replaces_only_its_own_kind_and_call(earlier: Value, later: Value) -> usize {
        kept([earlier, later]).len()
    }

    #[test_case(batch_step(0, SUCCESS), batch_step(0, RUNNING) => batch_step(0, SUCCESS) ; "a_settled_batch_child_never_runs_again")]
    #[test_case(
        json!({ EVENT_TYPE: CODE_PROGRESS, PARENT_ID: CALL, INDEX: 0, "call": { "status": "success" } }),
        json!({ EVENT_TYPE: CODE_PROGRESS, PARENT_ID: CALL, INDEX: 0, "call": { "status": "running" } })
        => json!({ EVENT_TYPE: CODE_PROGRESS, PARENT_ID: CALL, INDEX: 0, "call": { "status": "success" } })
        ; "a_settled_code_call_never_runs_again"
    )]
    #[test_case(batch_step(0, RUNNING), batch_step(0, SUCCESS) => batch_step(0, SUCCESS) ; "a_running_batch_child_settles")]
    fn a_nested_calls_state_keeps_settling_forward(earlier: Value, later: Value) -> Value {
        let [shown] = kept([earlier, later]).try_into().unwrap();
        let mut shown: Value = serde_json::from_str(&shown).unwrap();
        shown[EVENT].take()
    }

    /// One child past its own cap, or past what every child keeps once the
    /// others fill it, keeps nothing, and the others keep theirs.
    #[test_case(0 ; "past_its_own_cap")]
    #[test_case(LIVE_CHILDREN_BYTES / LIVE_CHILD_BYTES ; "past_what_every_child_keeps")]
    fn past_the_cap_it_keeps_nothing(full_others: usize) {
        let mut live = LiveChildren::default();
        let others: Vec<String> = (0..full_others).map(|n| format!("{OTHER}-{n}")).collect();
        let filled = if others.is_empty() {
            vec![CHILD]
        } else {
            others.iter().map(String::as_str).collect()
        };
        live.restart(CHILD);
        for child in filled {
            live.restart(child);
            live.keep(child, &half(), LiveFrame::default());
            live.keep(child, &half(), LiveFrame::default());
        }
        live.keep(CHILD, &line(&json!(CALL)), LiveFrame::default());
        assert!(live.shown(CHILD).is_none());
        assert!(others.iter().all(|other| live.shown(other).is_some()));
    }

    /// A call's content set again and again past the cap keeps only the
    /// latest, as its reader shows only that.
    #[test]
    fn a_calls_content_keeps_only_the_latest() {
        let mut live = LiveChildren::default();
        live.restart(CHILD);
        let started = line(&json!(CALL));
        live.keep(
            CHILD,
            &started,
            LiveFrame {
                starts: Some(CALL),
                ..LiveFrame::default()
            },
        );
        let tail = "x".repeat(LIVE_CHILD_BYTES / TAILS);
        let latest = translate::tool_output(CALL, Some(TOOL), CALL);
        let tails = iter::repeat_n(translate::tool_output(CALL, Some(TOOL), &tail), TAILS);
        for update in tails.chain([latest.clone()]) {
            live.keep(
                CHILD,
                &line(&json!(update)),
                LiveFrame {
                    about: Some(CALL),
                    superseded: Superseded::content(&update),
                    ..LiveFrame::default()
                },
            );
        }
        assert_eq!(
            live.shown(CHILD).map(|(kept, _)| kept),
            Some(vec![started, line(&json!(latest))])
        );
    }

    #[test_case(CALL => true ; "the_call")]
    #[test_case("call-1:0" => true ; "a_nested_call")]
    #[test_case("call-1:0:2" => true ; "a_call_nested_twice")]
    #[test_case("call-10" => false ; "a_call_sharing_its_prefix")]
    #[test_case("other:call-1" => false ; "a_call_ending_in_it")]
    #[test_case("call-1:unrelated" => false ; "a_nonnumeric_suffix")]
    #[test_case("call-1:" => false ; "an_empty_suffix")]
    fn nested_calls_count_as_known(call: &str) -> bool {
        known_call(&HashSet::from([CALL.to_owned()]), call)
    }
}
