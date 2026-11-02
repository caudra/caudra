//! Reshapes a message longer than its connection's line limit into lines
//! within it, so a client that takes shorter lines, such as a browser, is
//! shown less of a message rather than cut off. Text a message streams is
//! split across chunks of the same message, losing nothing, while that
//! takes no more than twice the text and what the connection has room for.
//! Otherwise only what a message shows is cut, never what routes it: a tool
//! card drops its raw output where its content shows it, then each pass
//! cuts the one part that best takes up what is still over, a text keeping
//! its head, a list keeping the items that fit and saying how many more it
//! held, an image or audio clip turning into a notice. A message still too
//! long takes the place of the smallest of its kind that keeps what routes
//! it and says so, and an answer turns into an error to the same request.
//! A request the user answers is never shown in less: it is stood in for
//! whole, so its user can only decline or reject it. What cannot be routed
//! within the limit, or whose routing cannot be read, reaches the connection
//! not at all, and [`Fitted::outcome`] says which of these became of a
//! message.

use std::collections::BTreeMap;
use std::io;
use std::iter;
use std::mem;

use agent_client_protocol_schema::v1::RequestId;
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use tracing::warn;

use super::SESSION_UPDATE_METHOD;
use crate::asks::NATIVE_QUESTION;
use crate::errors::internal;
use crate::follow::ONCE_FIELDS;
use crate::translate::META_NAMESPACE;

/// Ends what a message too long for its connection shows in its place.
pub(crate) const NOT_SHOWN_IN_THE_BROWSER: &str = "not shown in the browser";
/// Under a stand-in's `_meta.caudra`: it replaced a request whose form or
/// call was not shown, so it can only be declined or rejected.
pub(crate) const REPLACED_FIELD: &str = "replaced";
/// Under a list owner's `_meta.caudra`: how many items its list held that
/// are not shown.
pub(crate) const OMITTED_FIELD: &str = "omitted";
/// The most one field that routes a message takes. A message routed by
/// more reaches no connection with a line limit, however short it is.
pub(crate) const MAX_ROUTING_BYTES: usize = 8 * 1024;
const JSONRPC_FIELD: &str = "jsonrpc";
const JSONRPC_VERSION: &str = "2.0";
const ID_FIELD: &str = "id";
const METHOD_FIELD: &str = "method";
const RESULT_FIELD: &str = "result";
const ERROR_FIELD: &str = "error";
const PARAMS_FIELD: &str = "params";
const UPDATE_FIELD: &str = "update";
const TOOL_CALL_FIELD: &str = "toolCall";
const OPTIONS_FIELD: &str = "options";
const KIND_OF_OPTION_FIELD: &str = "kind";
const KIND_FIELD: &str = "sessionUpdate";
const CONTENT_FIELD: &str = "content";
const RAW_OUTPUT_FIELD: &str = "rawOutput";
const TYPE_FIELD: &str = "type";
const TEXT_FIELD: &str = "text";
const DATA_FIELD: &str = "data";
const TITLE_FIELD: &str = "title";
const DESCRIPTION_FIELD: &str = "description";
const MESSAGE_FIELD: &str = "message";
const META_FIELD: &str = "_meta";
const ENTRIES_FIELD: &str = "entries";
const COMMANDS_FIELD: &str = "availableCommands";
const CONFIG_OPTIONS_FIELD: &str = "configOptions";
const MODELS_FIELD: &str = "models";
const GROUP_FIELD: &str = "group";
const SCHEMA_FIELD: &str = "requestedSchema";
const TEXT_TYPE: &str = "text";
const SELECT_TYPE: &str = "select";
const TOOL_CONTENT_TYPE: &str = "content";
const REQUEST_PERMISSION_METHOD: &str = "session/request_permission";
const ELICITATION_METHOD: &str = "elicitation/create";
const TOOL_CALL_KIND: &str = "tool_call";
const TOOL_CALL_UPDATE_KIND: &str = "tool_call_update";
const PLAN_KIND: &str = "plan";
const COMMANDS_KIND: &str = "available_commands_update";
const CONFIG_OPTIONS_KIND: &str = "config_option_update";
/// The updates that stream one message a chunk at a time.
const CHUNK_KINDS: [&str; 3] = [
    "user_message_chunk",
    "agent_message_chunk",
    "agent_thought_chunk",
];
/// Content that shows nothing once cut short.
const MEDIA_TYPES: [&str; 2] = ["image", "audio"];
/// The payload fields whose text a client is shown shortened. Every other
/// field, and so any field the protocol adds, is never cut.
const SHORTENED_FIELDS: [&str; 7] = [
    TEXT_FIELD,
    DATA_FIELD,
    "oldText",
    "newText",
    CONTENT_FIELD,
    TITLE_FIELD,
    DESCRIPTION_FIELD,
];
/// A tool's own input and output, all of which a client is shown cut short.
const RAW_FIELDS: [&str; 2] = ["rawInput", RAW_OUTPUT_FIELD];
/// The permission options a stand-in keeps: answering one approves nothing.
const REJECT_KINDS: [&str; 2] = ["reject_once", "reject_always"];
/// What routes a message, kept by the one standing in for it.
const ROUTING_FIELDS: [&str; 9] = [
    "sessionId",
    KIND_FIELD,
    "toolCallId",
    "messageId",
    "status",
    "kind",
    "mode",
    "elicitationId",
    "url",
];
/// How many parts are cut before a message still too long is stood in for.
const MAX_PASSES: usize = 32;
/// The least a part takes to be cut, more than any notice in its place.
const SMALLEST_CUT: usize = 256;
/// What a field adds to its object besides its key and value: quotes, a
/// colon and a comma.
const FIELD_OVERHEAD: usize = 4;
/// What a scalar is taken to hold while looking for what to cut.
const SCALAR_BYTES: usize = 8;
const OMITTED_COMMAND: &str = "…";
const OMITTED_PRIORITY: &str = "low";
const OMITTED_STATUS: &str = "pending";
/// The longest a character grows to in a JSON string: `\u00XX`.
const LONGEST_ESCAPE: usize = 6;
const MIB: f64 = 1024.0 * 1024.0;

/// What became of a message sent to a connection with a line limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Sent as it is, or shown in less: split, or cut short with a notice.
    Delivered,
    /// Sent as a stand-in that keeps what routes it and says it is not shown.
    Replaced,
    /// Not sent at all: what routes it takes more than the limit allows.
    Undeliverable,
}

/// What [`routable`] found of a line: every field that routes it within
/// [`MAX_ROUTING_BYTES`], which [`fit`] takes rather than reading again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Routable(());

/// A JSON object's fields as its line holds them, none of their values
/// built or descended into, however deep they nest.
type Fields<'a> = BTreeMap<String, &'a RawValue>;

/// A message as a connection with a line limit takes it.
pub(crate) struct Fitted {
    pub(crate) lines: Vec<String>,
    pub(crate) outcome: Outcome,
}

impl Fitted {
    fn delivered(lines: Vec<String>) -> Self {
        Self {
            lines,
            outcome: Outcome::Delivered,
        }
    }

    fn replaced(line: String) -> Self {
        Self {
            lines: vec![line],
            outcome: Outcome::Replaced,
        }
    }

    fn undeliverable(bytes: usize, max_line: usize, method: Option<&str>, why: &str) -> Self {
        warn!(
            bytes,
            max_line,
            method = method.unwrap_or_default(),
            why,
            "sent a connection nothing of a message its line limit cannot route"
        );
        Self {
            lines: Vec::new(),
            outcome: Outcome::Undeliverable,
        }
    }
}

/// `line`, which [`routable`] found `_routable`, as lines of at most
/// `max_line` bytes each, together no more than the `room` its connection
/// has, where the message it holds can be shown in less, and none where it
/// cannot be routed in that.
pub(crate) fn fit(line: &str, _routable: Routable, max_line: usize, room: usize) -> Fitted {
    let fitted = match serde_json::from_str::<Value>(line) {
        Ok(message) => fit_message(message, line.len(), max_line, room),
        Err(_) => match skeleton(line) {
            Some(skeleton) => stood_in(&skeleton, line.len(), max_line),
            None => Fitted::undeliverable(
                line.len(),
                max_line,
                None,
                "its routing is not JSON serde reads",
            ),
        },
    };
    if fitted.lines.iter().any(|fitted| fitted.len() > max_line) {
        return Fitted::undeliverable(line.len(), max_line, None, "its stand-in is over the limit");
    }
    fitted
}

fn fit_message(mut message: Value, bytes: usize, max_line: usize, room: usize) -> Fitted {
    if !is_answer(&message) && !asks_the_user(&message) {
        if let Some(chunks) = split_chunk(&mut message, max_line, room) {
            return Fitted::delivered(chunks);
        }
        shrink(&mut message, max_line);
        let shrunk = message.to_string();
        if shrunk.len() <= max_line {
            return Fitted::delivered(vec![shrunk]);
        }
    }
    stood_in(&message, bytes, max_line)
}

/// `message`, `bytes` long, in the least that routes it: an answer as an
/// error to the request it answers, anything else as its stand-in.
fn stood_in(message: &Value, bytes: usize, max_line: usize) -> Fitted {
    if is_answer(message) {
        let id = message.get(ID_FIELD).cloned().unwrap_or(Value::Null);
        return refusal(id, bytes, max_line);
    }
    match stand_in(message, bytes) {
        Some(stand_in) => Fitted::replaced(stand_in.to_string()),
        None => Fitted::undeliverable(
            bytes,
            max_line,
            method_of(message),
            "its routing is too long",
        ),
    }
}

/// The stand-in for the message `line` holds, whatever its size, for a
/// request whose latest form could not be framed. `None` where what routes
/// it is too long, or cannot be built.
pub(crate) fn standing_in(line: &str) -> Option<String> {
    let message = serde_json::from_str::<Value>(line)
        .ok()
        .or_else(|| skeleton(line))?;
    stand_in(&message, line.len()).map(|stand_in| stand_in.to_string())
}

/// Whether a request asks the user, who approves or accepts only what they
/// are shown: shown in less, it is stood in for instead.
fn asks_the_user(message: &Value) -> bool {
    matches!(
        method_of(message),
        Some(REQUEST_PERMISSION_METHOD | ELICITATION_METHOD | NATIVE_QUESTION)
    )
}

/// Whether every field that routes the message `line` holds takes at most
/// [`MAX_ROUTING_BYTES`], as a connection with a line limit needs whether
/// or not the line fits it. Read from the line without building what it
/// shows, so a payload nested past the depth serde parses to does not hide
/// what routes it; a line whose routing cannot be read at all, as one that
/// is not JSON, is not routable, however short.
pub(crate) fn routable(line: &str) -> Option<Routable> {
    fields(line)
        .is_some_and(|message| routes(&message))
        .then_some(Routable(()))
}

fn fields(json: &str) -> Option<Fields<'_>> {
    serde_json::from_str(json).ok()
}

/// What routes an answer is the id it answers; what routes anything else
/// is what [`stand_in`] keeps: its own routing, its params', and that of
/// the update or tool call they hold.
fn routes(message: &Fields<'_>) -> bool {
    let answers = !message.contains_key(METHOD_FIELD)
        && (message.contains_key(RESULT_FIELD) || message.contains_key(ERROR_FIELD));
    if answers {
        return message.get(ID_FIELD).is_none_or(|id| within_cap(id));
    }
    if !keeps(message, &[JSONRPC_FIELD, ID_FIELD, METHOD_FIELD]) {
        return false;
    }
    let held = match message
        .get(METHOD_FIELD)
        .and_then(|method| serde_json::from_str::<String>(method.get()).ok())
        .as_deref()
    {
        Some(SESSION_UPDATE_METHOD) => Some(UPDATE_FIELD),
        Some(REQUEST_PERMISSION_METHOD) => Some(TOOL_CALL_FIELD),
        _ => None,
    };
    message
        .get(PARAMS_FIELD)
        .is_none_or(|params| object_keeps(params, held))
}

/// Whether `value`, where it is an object, keeps its routing within the
/// cap, and so does the object it holds under `held`.
fn object_keeps(value: &RawValue, held: Option<&str>) -> bool {
    if !value.get().starts_with('{') {
        return true;
    }
    let Some(fields) = fields(value.get()) else {
        return false;
    };
    keeps(&fields, &ROUTING_FIELDS)
        && held
            .and_then(|key| fields.get(key))
            .is_none_or(|inner| object_keeps(inner, None))
}

/// Whether each of `fields` that routes takes at most [`MAX_ROUTING_BYTES`].
fn keeps(fields: &Fields<'_>, routing: &[&str]) -> bool {
    fields.iter().all(|(key, value)| {
        if key == META_FIELD && value.get().len() > MAX_ROUTING_BYTES {
            return value.get().len() <= 2 * crate::structured::INLINE_BYTES + MAX_ROUTING_BYTES
                && serde_json::from_str::<Value>(value.get()).is_ok_and(|meta| {
                    crate::structured::routing_meta(&meta).to_string().len() <= MAX_ROUTING_BYTES
                });
        }
        !routes_by(key, value, routing) || within_cap(value)
    })
}

/// Whether the field `key` holding `value` routes its object, as [`routing`]
/// picks them among `routing`.
fn routes_by(key: &str, value: &RawValue, routing: &[&str]) -> bool {
    key == META_FIELD || routing.contains(&key) && !value.get().starts_with(['{', '['])
}

/// What [`stood_in`] reads of the message `line` holds, for one serde cannot
/// build whole, as one nested past its depth limit: what routes it, whether
/// it answers, and a permission request's options, each built on its own
/// from the field that holds it. [`routable`] found each that routes it
/// within [`MAX_ROUTING_BYTES`]; options longer are left out. `None` where
/// a field that routes it cannot be built either.
fn skeleton(line: &str) -> Option<Value> {
    let message = fields(line)?;
    let mut skeleton = built(&message, &[JSONRPC_FIELD, ID_FIELD, METHOD_FIELD])?;
    for answer in [RESULT_FIELD, ERROR_FIELD] {
        if message.contains_key(answer) {
            skeleton.insert(answer.to_owned(), Value::Null);
        }
    }
    if let Some(params) = message.get(PARAMS_FIELD) {
        let params = fields(params.get()).unwrap_or_default();
        let mut held = built(&params, &ROUTING_FIELDS)?;
        for card in [UPDATE_FIELD, TOOL_CALL_FIELD] {
            if let Some(card_fields) = params.get(card).and_then(|card| fields(card.get())) {
                held.insert(
                    card.to_owned(),
                    built(&card_fields, &ROUTING_FIELDS)?.into(),
                );
            }
        }
        if let Some(options) = params
            .get(OPTIONS_FIELD)
            .filter(|options| within_cap(options))
            .and_then(|options| serde_json::from_str::<Value>(options.get()).ok())
        {
            held.insert(OPTIONS_FIELD.to_owned(), options);
        }
        skeleton.insert(PARAMS_FIELD.to_owned(), held.into());
    }
    Some(skeleton.into())
}

/// Each of `fields` that routes, built. `None` where one cannot be.
fn built(fields: &Fields<'_>, routing: &[&str]) -> Option<Map<String, Value>> {
    fields
        .iter()
        .filter(|(key, value)| routes_by(key, value, routing))
        .map(|(key, value)| Some((key.clone(), serde_json::from_str(value.get()).ok()?)))
        .collect()
}

fn within_cap(value: &RawValue) -> bool {
    value.get().len() <= MAX_ROUTING_BYTES
}

fn method_of(message: &Value) -> Option<&str> {
    message.get(METHOD_FIELD).and_then(Value::as_str)
}

fn is_answer(message: &Value) -> bool {
    message.get(METHOD_FIELD).is_none()
        && (message.get(RESULT_FIELD).is_some() || message.get(ERROR_FIELD).is_some())
}

/// An error to the request the answer `bytes` long gives `id`, in its place.
fn refusal(id: Value, bytes: usize, max_line: usize) -> Fitted {
    if serialized_len(&id) > MAX_ROUTING_BYTES {
        return Fitted::undeliverable(bytes, max_line, None, "the id it answers is too long");
    }
    let id = serde_json::from_value::<RequestId>(id).unwrap_or(RequestId::Null);
    let text = format!(
        "The answer is {}, more than this connection takes ({})",
        mib(bytes),
        mib(max_line)
    );
    Fitted::replaced(
        json!({ JSONRPC_FIELD: JSONRPC_VERSION, ID_FIELD: id, ERROR_FIELD: internal(&text) })
            .to_string(),
    )
}

/// A text chunk as chunks of the same message, each within `max_line` and
/// together within `room`, while the rest of the message leaves at least
/// half of every chunk to its text. `None` leaves `message` as it was.
fn split_chunk(message: &mut Value, max_line: usize, room: usize) -> Option<Vec<String>> {
    if message.get(METHOD_FIELD)?.as_str()? != SESSION_UPDATE_METHOD {
        return None;
    }
    let update = message.get(PARAMS_FIELD)?.get(UPDATE_FIELD)?;
    let kind = update.get(KIND_FIELD)?.as_str()?;
    if !CHUNK_KINDS.contains(&kind)
        || update.get(CONTENT_FIELD)?.get(TYPE_FIELD)?.as_str()? != TEXT_TYPE
    {
        return None;
    }
    let text = mem::take(text_of(message)?);
    let envelope = message.to_string().len();
    let text_room = max_line
        .checked_sub(envelope)
        .filter(|&text_room| text_room >= LONGEST_ESCAPE.max(max_line / 2));
    let fits = text_room.filter(|&text_room| {
        pieces(&text, text_room)
            .map(|(_, escaped)| envelope + escaped)
            .sum::<usize>()
            <= room
    });
    let Some(text_room) = fits else {
        *text_of(message)? = text;
        return None;
    };
    let chunks = pieces(&text, text_room)
        .enumerate()
        .map(|(index, (piece, _))| {
            if index == 1 {
                drop_once_fields(message);
            }
            if let Some(chunk_text) = text_of(message) {
                piece.clone_into(chunk_text);
            }
            message.to_string()
        })
        .collect();
    Some(chunks)
}

/// Takes off `message` the marks a client acts on once, which its first
/// chunk already carried.
fn drop_once_fields(message: &mut Value) {
    if let Some(caudra) = message
        .get_mut(PARAMS_FIELD)
        .and_then(|params| params.get_mut(META_FIELD))
        .and_then(|meta| meta.get_mut(META_NAMESPACE))
        .and_then(Value::as_object_mut)
    {
        for field in ONCE_FIELDS {
            caudra.remove(field);
        }
    }
}

fn text_of(message: &mut Value) -> Option<&mut String> {
    match message
        .get_mut(PARAMS_FIELD)?
        .get_mut(UPDATE_FIELD)?
        .get_mut(CONTENT_FIELD)?
        .get_mut(TEXT_FIELD)?
    {
        Value::String(text) => Some(text),
        _ => None,
    }
}

/// `text` in pieces that take at most `room` bytes each once in JSON, each
/// with what it takes.
fn pieces(text: &str, room: usize) -> impl Iterator<Item = (&str, usize)> {
    let mut rest = text;
    iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut taken = 0;
        let mut end = rest.len();
        for (at, character) in rest.char_indices() {
            let escaped = escaped_len(character);
            if taken + escaped > room {
                end = at;
                break;
            }
            taken += escaped;
        }
        let (piece, after) = rest.split_at(end);
        rest = after;
        Some((piece, taken))
    })
}

/// What `character` takes in a JSON string as serde_json writes it.
fn escaped_len(character: char) -> usize {
    match character {
        '"' | '\\' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t' => 2,
        '\0'..='\u{1f}' => LONGEST_ESCAPE,
        _ => character.len_utf8(),
    }
}

/// Cuts `message` toward `max_line` bytes, one part a pass for at most
/// [`MAX_PASSES`] passes, and says how many it took. Its size is measured
/// once and then less what each cut saved, so the passes together cost a
/// small multiple of the message.
fn shrink(message: &mut Value, max_line: usize) -> usize {
    if let Some(params) = message.get_mut(PARAMS_FIELD) {
        for card in [UPDATE_FIELD, TOOL_CALL_FIELD] {
            if let Some(card) = params.get_mut(card) {
                drop_shown_raw_output(card);
            }
        }
    }
    let mut size = serialized_len(message);
    for pass in 0..MAX_PASSES {
        let excess = size.saturating_sub(max_line);
        if excess == 0 {
            return pass;
        }
        let Some((chosen, path)) = choose(message, excess) else {
            return pass;
        };
        let saved = chosen
            .cut(message, &path, excess)
            .filter(|&saved| saved > 0);
        let Some(saved) = saved else {
            return pass;
        };
        size = size.saturating_sub(saved);
    }
    MAX_PASSES
}

/// The part of `message` to cut by `excess`, and the path to it.
fn choose(message: &Value, excess: usize) -> Option<(Candidate, Vec<OwnedStep>)> {
    let mut search = Search::new(excess);
    search.walk(message, Place::TOP);
    let chosen = search.chosen()?;
    let path = search.path_to(message, chosen.node)?;
    Some((chosen, path))
}

/// Drops a tool card's raw output where its content shows the output too.
fn drop_shown_raw_output(card: &mut Value) {
    let shown = card
        .get(CONTENT_FIELD)
        .and_then(Value::as_array)
        .is_some_and(|content| !content.is_empty());
    if shown && let Some(card) = card.as_object_mut() {
        card.remove(RAW_OUTPUT_FIELD);
    }
}

/// How a part is cut.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cut {
    /// Keeps its head and says how much more it held.
    Text,
    /// Turns into a notice of what it was.
    Media,
    /// Turns into a notice of how much it held.
    Whole,
    /// Keeps the items that fit and says how many more it held.
    List(Omission),
}

/// What says how many more items a cut list held.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Omission {
    PlanEntry,
    Command,
    ToolContent,
    /// A string, which any list of a tool's raw input or output can hold.
    Raw,
    /// A count under the `_meta.caudra` of what holds the list, which a
    /// client shows beside the items, for a list whose every item a client
    /// acts on, so that no item of its own stands in for the rest.
    Counted,
}

impl Omission {
    fn of(key: &str, owner: Option<&Map<String, Value>>) -> Option<Self> {
        let select = owner.is_some_and(|owner| {
            owner.get(TYPE_FIELD).and_then(Value::as_str) == Some(SELECT_TYPE)
                || owner.contains_key(GROUP_FIELD)
        });
        match key {
            ENTRIES_FIELD => Some(Self::PlanEntry),
            COMMANDS_FIELD => Some(Self::Command),
            CONTENT_FIELD => Some(Self::ToolContent),
            CONFIG_OPTIONS_FIELD | MODELS_FIELD => Some(Self::Counted),
            OPTIONS_FIELD if select => Some(Self::Counted),
            _ => None,
        }
    }

    fn marker(self, notice: String) -> Option<Value> {
        match self {
            Self::PlanEntry => Some(plan_entry(notice)),
            Self::Command => Some(command(notice)),
            Self::ToolContent => Some(tool_content(notice)),
            Self::Raw => Some(Value::String(notice)),
            Self::Counted => None,
        }
    }
}

/// Where a part sits in its message.
#[derive(Clone, Copy)]
struct Place<'a> {
    key: &'a str,
    owner: Option<&'a Map<String, Value>>,
    /// Within a tool's raw input or output.
    raw: bool,
    /// Within no part that could be cut.
    outermost: bool,
}

impl Place<'_> {
    const TOP: Self = Self {
        key: "",
        owner: None,
        raw: false,
        outermost: true,
    };

    fn cut_of(&self, value: &Value) -> Option<Cut> {
        let raw_field = !self.raw && RAW_FIELDS.contains(&self.key);
        let raw = self.raw || raw_field;
        match value {
            Value::String(_) if raw || SHORTENED_FIELDS.contains(&self.key) => Some(Cut::Text),
            Value::Object(block)
                if (self.raw || self.key == CONTENT_FIELD) && media_data(block).is_some() =>
            {
                Some(Cut::Media)
            }
            Value::Object(_) if raw_field => Some(Cut::Whole),
            Value::Array(_) if raw => Some(Cut::List(Omission::Raw)),
            Value::Array(_) => Omission::of(self.key, self.owner).map(Cut::List),
            _ => None,
        }
    }
}

/// A part to cut, named by its place in the walk rather than its path, so
/// weighing one costs the same however deep or long-keyed it sits.
struct Candidate {
    node: usize,
    size: usize,
    cut: Cut,
}

/// One step on the way to a part, borrowed from the message while walking.
#[derive(Clone, Copy)]
enum Step<'v> {
    Key(&'v str),
    Index(usize),
}

/// One step on the way to the part chosen, owned so the part can be cut.
enum OwnedStep {
    Key(String),
    Index(usize),
}

/// Looks for the part to cut: the smallest that alone takes up the excess,
/// else the largest, and how much every part that could be cut holds.
struct Search<'v> {
    excess: usize,
    chosen: Option<Candidate>,
    reducible: usize,
    /// How many parts the walk has come to, which numbers each.
    nodes: usize,
    /// The steps from the message to the part the walk is at.
    path: Vec<Step<'v>>,
    /// The part whose path the walk takes down, and the path once taken.
    sought: Option<usize>,
    found: Option<Vec<Step<'v>>>,
    /// The bytes of keys the walk took down for paths, which a test holds to
    /// the message's size.
    copied: usize,
}

impl<'v> Search<'v> {
    fn new(excess: usize) -> Self {
        Self {
            excess,
            chosen: None,
            reducible: 0,
            nodes: 0,
            path: Vec::new(),
            sought: None,
            found: None,
            copied: 0,
        }
    }

    /// The part to cut, unless all the parts that could be cut hold too
    /// little to take up the excess even at their longest escapes.
    fn chosen(&mut self) -> Option<Candidate> {
        let reducible = self.reducible.saturating_mul(LONGEST_ESCAPE);
        let excess = self.excess;
        self.chosen.take().filter(|_| reducible >= excess)
    }

    /// The path to the part numbered `node`, walking `message` again in the
    /// same order and taking down only that one path.
    fn path_to(&mut self, message: &'v Value, node: usize) -> Option<Vec<OwnedStep>> {
        self.nodes = 0;
        self.sought = Some(node);
        self.walk(message, Place::TOP);
        let found = self.found.take()?;
        Some(
            found
                .into_iter()
                .map(|step| match step {
                    Step::Key(key) => {
                        self.copied += key.len();
                        OwnedStep::Key(key.to_owned())
                    }
                    Step::Index(index) => OwnedStep::Index(index),
                })
                .collect(),
        )
    }

    /// About what `value` takes, while weighing every part within it.
    fn walk(&mut self, value: &'v Value, place: Place<'v>) -> usize {
        let node = self.nodes;
        self.nodes += 1;
        if self.sought == Some(node) {
            self.found = Some(self.path.clone());
        }
        let cut = place.cut_of(value);
        let inner = Place {
            raw: place.raw || RAW_FIELDS.contains(&place.key),
            outermost: place.outermost && cut.is_none(),
            ..place
        };
        let size = match value {
            Value::String(text) => text.len() + 2,
            Value::Object(block) if cut == Some(Cut::Media) => {
                media_data(block).map_or(0, str::len)
            }
            Value::Object(fields) => {
                let mut size = 2;
                for (key, field) in fields {
                    size += key.len() + FIELD_OVERHEAD;
                    if key == META_FIELD {
                        continue;
                    }
                    let place = Place {
                        key,
                        owner: Some(fields),
                        ..inner
                    };
                    self.path.push(Step::Key(key));
                    size += self.walk(field, place);
                    self.path.pop();
                }
                size
            }
            Value::Array(items) => {
                let mut size = 2;
                for (index, item) in items.iter().enumerate() {
                    let place = Place {
                        key: "",
                        owner: None,
                        ..inner
                    };
                    self.path.push(Step::Index(index));
                    size += self.walk(item, place) + 1;
                    self.path.pop();
                }
                size
            }
            _ => SCALAR_BYTES,
        };
        if let Some(cut) = cut
            && size > SMALLEST_CUT
        {
            if place.outermost {
                self.reducible += size;
            }
            self.offer(Candidate { node, size, cut });
        }
        size
    }

    fn offer(&mut self, candidate: Candidate) {
        let covers = |size: usize| size >= self.excess + SMALLEST_CUT;
        let better = self.chosen.as_ref().is_none_or(|chosen| {
            match (covers(candidate.size), covers(chosen.size)) {
                (true, true) => candidate.size < chosen.size,
                (false, false) => candidate.size > chosen.size,
                (covering, _) => covering,
            }
        });
        if better {
            self.chosen = Some(candidate);
        }
    }
}

fn value_at<'a>(message: &'a mut Value, path: &[OwnedStep]) -> Option<&'a mut Value> {
    path.iter().try_fold(message, |value, step| match step {
        OwnedStep::Key(key) => value.get_mut(key.as_str()),
        OwnedStep::Index(index) => value.get_mut(*index),
    })
}

impl Candidate {
    /// Cuts the part of `message` at `path` by about `excess` bytes, or as
    /// far as it goes, and says how many bytes it saved.
    fn cut(&self, message: &mut Value, path: &[OwnedStep], excess: usize) -> Option<usize> {
        let (scope_path, key) = match self.cut {
            Cut::List(Omission::Counted) => match path.split_last()? {
                (OwnedStep::Key(key), parent) => (parent, Some(key.as_str())),
                (OwnedStep::Index(_), _) => return None,
            },
            _ => (path, None),
        };
        let scope = value_at(message, scope_path)?;
        let before = serialized_len(scope);
        match self.cut {
            Cut::Text => shorten(scope, excess),
            Cut::Media => *scope = media_notice(scope)?,
            Cut::Whole => *scope = Value::String(cut_short(before)),
            Cut::List(Omission::Counted) => {
                let items = scope.get_mut(key?)?.as_array_mut()?;
                let dropped = drop_tail(items, excess);
                count_omitted(scope, dropped);
            }
            Cut::List(omission) => {
                let items = scope.as_array_mut()?;
                let notice = omitted(drop_tail(items, excess));
                items.extend(omission.marker(notice));
            }
        }
        Some(before.saturating_sub(serialized_len(scope)))
    }
}

/// Drops items from the end of `items` until they took `excess` bytes and
/// room for what says so, and says how many it dropped.
fn drop_tail(items: &mut Vec<Value>, excess: usize) -> usize {
    let wanted = excess + SMALLEST_CUT;
    let mut cut = 0;
    let mut dropped = 0;
    while cut < wanted
        && let Some(item) = items.pop()
    {
        cut += serialized_len(&item) + 1;
        dropped += 1;
    }
    dropped
}

/// The `_meta.caudra` of the object `owner`, made in place of whatever
/// else either holds.
fn caudra_meta(owner: &mut Map<String, Value>) -> Option<&mut Map<String, Value>> {
    let meta = owner.entry(META_FIELD).or_insert_with(|| json!({}));
    if !meta.is_object() {
        *meta = json!({});
    }
    let caudra = meta
        .as_object_mut()?
        .entry(META_NAMESPACE)
        .or_insert_with(|| json!({}));
    if !caudra.is_object() {
        *caudra = json!({});
    }
    caudra.as_object_mut()
}

/// Counts `dropped` more items of `owner`'s list as not shown.
fn count_omitted(owner: &mut Value, dropped: usize) {
    let Some(caudra) = owner.as_object_mut().and_then(caudra_meta) else {
        return;
    };
    let before = caudra
        .get(OMITTED_FIELD)
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let dropped = u64::try_from(dropped).unwrap_or(u64::MAX);
    caudra.insert(
        OMITTED_FIELD.to_owned(),
        before.saturating_add(dropped).into(),
    );
}

fn media_data(block: &Map<String, Value>) -> Option<&str> {
    let kind = block.get(TYPE_FIELD)?.as_str()?;
    MEDIA_TYPES
        .contains(&kind)
        .then(|| block.get(DATA_FIELD)?.as_str())
        .flatten()
}

/// Shortens the string `part` by at least `excess` bytes, or to nothing,
/// keeping its head and saying how much more it held.
fn shorten(part: &mut Value, excess: usize) {
    let Value::String(text) = part else {
        return;
    };
    let before = text.len();
    let mut kept = before.saturating_sub(excess + SMALLEST_CUT);
    while !text.is_char_boundary(kept) {
        kept -= 1;
    }
    text.truncate(kept);
    text.push('\n');
    text.push_str(&cut_short(before - kept));
}

/// A text block saying what the image or audio `block` was.
fn media_notice(block: &Value) -> Option<Value> {
    let fields = block.as_object()?;
    let kind = fields.get(TYPE_FIELD)?.as_str()?;
    let bytes = media_data(fields)?.len();
    Some(text_block(not_shown(kind, bytes)))
}

/// The smallest message of `message`'s kind that keeps what routes it and
/// says that what it held, `bytes` long, is not shown. `None` once a field
/// that routes it takes more than [`MAX_ROUTING_BYTES`].
fn stand_in(message: &Value, bytes: usize) -> Option<Value> {
    let notice = not_shown(MESSAGE_FIELD, bytes);
    let mut stand_in = routing(message, &[JSONRPC_FIELD, ID_FIELD, METHOD_FIELD])?;
    let params = message.get(PARAMS_FIELD);
    let mut kept = match params {
        Some(params) => routing(params, &ROUTING_FIELDS)?,
        None => Map::new(),
    };
    match method_of(message) {
        Some(SESSION_UPDATE_METHOD) => {
            if let Some(update) = params.and_then(|params| params.get(UPDATE_FIELD)) {
                kept.insert(UPDATE_FIELD.to_owned(), smallest_update(update, notice)?);
            }
        }
        Some(REQUEST_PERMISSION_METHOD) => {
            let mut tool_call = match params.and_then(|params| params.get(TOOL_CALL_FIELD)) {
                Some(card) => routing(card, &ROUTING_FIELDS)?,
                None => Map::new(),
            };
            tool_call.insert(TITLE_FIELD.to_owned(), notice.into());
            kept.insert(TOOL_CALL_FIELD.to_owned(), tool_call.into());
            let rejects: Vec<Value> = params
                .and_then(|params| params.get(OPTIONS_FIELD))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|option| {
                    option
                        .get(KIND_OF_OPTION_FIELD)
                        .and_then(Value::as_str)
                        .is_some_and(|kind| REJECT_KINDS.contains(&kind))
                })
                .cloned()
                .collect();
            kept.insert(OPTIONS_FIELD.to_owned(), rejects.into());
            caudra_meta(&mut kept)?.insert(REPLACED_FIELD.to_owned(), true.into());
        }
        Some(ELICITATION_METHOD) => {
            kept.insert(MESSAGE_FIELD.to_owned(), notice.into());
            kept.insert(
                SCHEMA_FIELD.to_owned(),
                json!({ TYPE_FIELD: "object", "properties": {} }),
            );
            caudra_meta(&mut kept)?.insert(REPLACED_FIELD.to_owned(), true.into());
        }
        Some(NATIVE_QUESTION) => {
            kept.insert(MESSAGE_FIELD.to_owned(), notice.into());
            caudra_meta(&mut kept)?.insert(REPLACED_FIELD.to_owned(), true.into());
        }
        _ => {}
    }
    if params.is_some() {
        stand_in.insert(PARAMS_FIELD.to_owned(), kept.into());
    }
    Some(stand_in.into())
}

/// The smallest update of `update`'s kind that keeps what routes it and
/// shows `notice`.
fn smallest_update(update: &Value, notice: String) -> Option<Value> {
    let mut kept = routing(update, &ROUTING_FIELDS)?;
    let shown = match update.get(KIND_FIELD).and_then(Value::as_str) {
        Some(kind) if CHUNK_KINDS.contains(&kind) => Some((CONTENT_FIELD, text_block(notice))),
        Some(TOOL_CALL_KIND) => Some((TITLE_FIELD, notice.into())),
        Some(TOOL_CALL_UPDATE_KIND) => Some((CONTENT_FIELD, json!([tool_content(notice)]))),
        Some(PLAN_KIND) => Some((ENTRIES_FIELD, json!([plan_entry(notice)]))),
        Some(COMMANDS_KIND) => Some((COMMANDS_FIELD, json!([command(notice)]))),
        Some(CONFIG_OPTIONS_KIND) => Some((CONFIG_OPTIONS_FIELD, json!([]))),
        _ => None,
    };
    if let Some((field, shown)) = shown {
        kept.insert(field.to_owned(), shown);
    }
    Some(kept.into())
}

/// The fields of `value` among `fields` that hold no object or list, and
/// its metadata, which can name what a message belongs to. `None` once one
/// of them takes more than [`MAX_ROUTING_BYTES`].
fn routing(value: &Value, fields: &[&str]) -> Option<Map<String, Value>> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, field)| {
            key.as_str() == META_FIELD
                || fields.contains(&key.as_str()) && !(field.is_object() || field.is_array())
        })
        .map(|(key, field)| {
            (serialized_len(field) <= MAX_ROUTING_BYTES).then(|| (key.clone(), field.clone()))
        })
        .collect()
}

fn text_block(text: String) -> Value {
    json!({ TYPE_FIELD: TEXT_TYPE, TEXT_FIELD: text })
}

fn tool_content(notice: String) -> Value {
    json!({ TYPE_FIELD: TOOL_CONTENT_TYPE, CONTENT_FIELD: text_block(notice) })
}

fn plan_entry(notice: String) -> Value {
    json!({ CONTENT_FIELD: notice, "priority": OMITTED_PRIORITY, "status": OMITTED_STATUS })
}

fn command(notice: String) -> Value {
    json!({ "name": OMITTED_COMMAND, DESCRIPTION_FIELD: notice })
}

fn omitted(count: usize) -> String {
    format!("… {count} more {NOT_SHOWN_IN_THE_BROWSER}")
}

/// Says `bytes` more were not shown.
fn cut_short(bytes: usize) -> String {
    format!("… {} {NOT_SHOWN_IN_THE_BROWSER}", mib(bytes))
}

/// Says the `kind` that took `bytes` was not shown.
fn not_shown(kind: &str, bytes: usize) -> String {
    format!("[{kind}, {}, {NOT_SHOWN_IN_THE_BROWSER}]", mib(bytes))
}

fn mib(bytes: usize) -> String {
    format!("{:.1} MiB", bytes as f64 / MIB)
}

/// What `value` takes as serde_json writes it.
fn serialized_len(value: &Value) -> usize {
    let mut measured = Measured::default();
    let _ = serde_json::to_writer(&mut measured, value);
    measured.0
}

/// Counts what is written to it.
#[derive(Default)]
struct Measured(usize);

impl io::Write for Measured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use caudra_agent::types::{ShellOutput, ToolDoneEvent, ToolOutput};
    use serde::Serialize;
    use test_case::test_case;

    use super::*;
    use crate::translate::tool_done;

    /// A browser connection's limit.
    const LIMIT: usize = 8 * 1024 * 1024;
    const SMALL_LIMIT: usize = 256;
    const TOOL_RESULT_BYTES: usize = 17 * 1024 * 1024;
    /// Each side of a diff within the limit, and both together over it.
    const DIFF_SIDE_BYTES: usize = 5 * 1024 * 1024;
    const IMAGE_BYTES: usize = 10 * 1024 * 1024;
    /// The plan that served whole takes more than a browser's limit.
    const PLAN_ENTRIES: usize = 160_000;
    /// As many items as take a list past the limit.
    const LIST_ITEMS: usize = 240_000;
    const SHORT_STRING_BYTES: usize = 80;
    const SHORT_STRINGS: usize = 16 * 1024 * 1024 / SHORT_STRING_BYTES;
    /// Each long enough to be cut, and too many to cut one by one.
    const MEDIUM_STRING_BYTES: usize = 300;
    const MEDIUM_STRINGS: usize = 40_000;
    const OVER_LIMIT: &str = "a fitted line is over the limit";
    const MESSAGE_ID: &str = "m-1";
    const TOOL_ID: &str = "t-1";
    /// Longer than any notice and any other part some shapes hold, as a cut
    /// once took a long id for text.
    const LONG_ID_BYTES: usize = 1000;
    const ANSWERED_ID: i64 = 7;
    const ASKED_ID: i64 = 9;
    const CWD: &str = "/project";
    /// Characters JSON escapes, in one, two and six bytes, and wide ones.
    const MIXED_TEXT: &str = "plain \"quoted\" back\\slash\nnew\u{1}line é 漢字 ";
    const MIXED_REPEATS: usize = 40;
    /// Past the 128 levels serde reads.
    const NESTING: usize = 200;
    /// Where [`deep_and_flat`] nests a template past what serde parses.
    const DEEP: &str = "DEEP";
    const CALL_ID: &str = "c";
    const SPLIT_LIMIT: usize = 4096;
    const LONG_KEY_BYTES: usize = 2 * 1024 * 1024;
    const ONE_OF_ENTRIES: usize = 4000;

    fn long_id() -> String {
        "i".repeat(LONG_ID_BYTES)
    }

    fn notification(update: impl Serialize) -> String {
        json!({
            JSONRPC_FIELD: JSONRPC_VERSION,
            METHOD_FIELD: SESSION_UPDATE_METHOD,
            PARAMS_FIELD: { "sessionId": long_id(), UPDATE_FIELD: update },
        })
        .to_string()
    }

    fn request(method: &str, params: Value) -> String {
        json!({ JSONRPC_FIELD: JSONRPC_VERSION, ID_FIELD: ASKED_ID, METHOD_FIELD: method, PARAMS_FIELD: params })
            .to_string()
    }

    fn fitted(line: &str, limit: usize) -> Vec<Value> {
        assert!(line.len() > limit, "the test's line already fits");
        let fitted = fit(line, routed(line), limit, usize::MAX);
        assert_ne!(fitted.outcome, Outcome::Undeliverable, "nothing was sent");
        lines_of(&fitted, limit)
    }

    fn routed(line: &str) -> Routable {
        routable(line).expect("the test's line routes")
    }

    fn lines_of(fitted: &Fitted, limit: usize) -> Vec<Value> {
        fitted
            .lines
            .iter()
            .map(|fitted| {
                assert!(fitted.len() <= limit, "{OVER_LIMIT}: {}", fitted.len());
                serde_json::from_str(fitted).unwrap()
            })
            .collect()
    }

    fn done(output: ToolOutput) -> String {
        let event = ToolDoneEvent {
            output,
            is_error: false,
            ..ToolDoneEvent::error(TOOL_ID.to_owned(), String::new())
        };
        notification(tool_done(&event, Path::new(CWD), None))
    }

    fn shell(stdout: String) -> ToolOutput {
        ToolOutput::Shell(ShellOutput {
            model_text: stdout.clone(),
            relative_workdir: ".".into(),
            timeout_ms: 0,
            duration_ms: 0,
            exit_code: Some(0),
            signal: None,
            timed_out: false,
            output_limit_exceeded: false,
            final_sequence: 0,
            stdout_utf8_bytes: 0,
            stderr_utf8_bytes: 0,
            stdout,
            stderr: String::new(),
            stdout_capture_truncated: false,
            stderr_capture_truncated: false,
            stdout_preview_truncated: false,
            stderr_preview_truncated: false,
            stdout_redraws_collapsed: 0,
            stderr_redraws_collapsed: 0,
            filter: None,
        })
    }

    fn short_strings() -> Vec<String> {
        (0..SHORT_STRINGS)
            .map(|index| format!("{index:0>SHORT_STRING_BYTES$}"))
            .collect()
    }

    fn keyed(count: usize, item: impl Fn(usize) -> Value) -> Map<String, Value> {
        (0..count)
            .map(|index| (format!("k{index}"), item(index)))
            .collect()
    }

    fn plan() -> String {
        let entries: Vec<Value> = (0..PLAN_ENTRIES)
            .map(|index| json!({ CONTENT_FIELD: format!("step {index}"), "priority": "medium", "status": "pending" }))
            .collect();
        notification(json!({ KIND_FIELD: PLAN_KIND, ENTRIES_FIELD: entries }))
    }

    fn commands() -> String {
        let commands: Vec<Value> = (0..LIST_ITEMS)
            .map(
                |index| json!({ "name": format!("command-{index}"), DESCRIPTION_FIELD: "runs it" }),
            )
            .collect();
        notification(json!({ KIND_FIELD: COMMANDS_KIND, COMMANDS_FIELD: commands }))
    }

    fn config_options() -> String {
        let options: Vec<Value> = (0..LIST_ITEMS)
            .map(|index| json!({ "value": format!("model-{index}"), "name": format!("Model {index}") }))
            .collect();
        let option = json!({
            ID_FIELD: "model",
            "name": "Model",
            TYPE_FIELD: SELECT_TYPE,
            "currentValue": "model-0",
            OPTIONS_FIELD: options,
        });
        notification(json!({ KIND_FIELD: CONFIG_OPTIONS_KIND, CONFIG_OPTIONS_FIELD: [option] }))
    }

    fn catalog() -> String {
        let models: Vec<Value> = (0..LIST_ITEMS)
            .map(|index| json!({ ID_FIELD: format!("provider/model-{index}"), "name": format!("Model {index}") }))
            .collect();
        json!({
            JSONRPC_FIELD: JSONRPC_VERSION,
            METHOD_FIELD: "_caudra/models/changed",
            PARAMS_FIELD: { MODELS_FIELD: models, "defaultModel": "provider/model-0" },
        })
        .to_string()
    }

    fn structured_raw_input() -> String {
        let input = keyed(SHORT_STRINGS, |index| {
            format!("{index:0>SHORT_STRING_BYTES$}").into()
        });
        notification(json!({
            KIND_FIELD: TOOL_CALL_KIND,
            "toolCallId": long_id(),
            TITLE_FIELD: "edits",
            "status": "pending",
            "rawInput": input,
        }))
    }

    fn raw_output_strings() -> String {
        notification(json!({
            KIND_FIELD: TOOL_CALL_UPDATE_KIND,
            "toolCallId": long_id(),
            "status": "completed",
            RAW_OUTPUT_FIELD: short_strings(),
        }))
    }

    fn tool_contents() -> String {
        let content: Vec<Value> = short_strings().into_iter().map(tool_content).collect();
        notification(json!({
            KIND_FIELD: TOOL_CALL_UPDATE_KIND,
            "toolCallId": long_id(),
            "status": "completed",
            CONTENT_FIELD: content,
        }))
    }

    fn elicitation_schema() -> String {
        let properties = keyed(
            SHORT_STRINGS,
            |index| json!({ TYPE_FIELD: "string", DESCRIPTION_FIELD: format!("{index:0>SHORT_STRING_BYTES$}") }),
        );
        request(
            ELICITATION_METHOD,
            json!({
                "sessionId": long_id(),
                "mode": "form",
                MESSAGE_FIELD: "Which?",
                SCHEMA_FIELD: {
                    TYPE_FIELD: "object",
                    TITLE_FIELD: "t".repeat(MEDIUM_STRING_BYTES),
                    "properties": properties,
                },
            }),
        )
    }

    fn permission_of_long_ids() -> String {
        let input = keyed(SHORT_STRINGS, |index| {
            format!("{index:0>SHORT_STRING_BYTES$}").into()
        });
        permission_on(json!({ "toolCallId": long_id(), TITLE_FIELD: "runs it", "rawInput": input }))
    }

    /// A tool card whose bulk is in what is never cut.
    fn locations() -> String {
        let locations: Vec<Value> = (0..LIST_ITEMS)
            .map(|index| json!({ "path": format!("{CWD}/file-{index:0>40}.rs"), "line": index }))
            .collect();
        notification(json!({
            KIND_FIELD: TOOL_CALL_UPDATE_KIND,
            "toolCallId": long_id(),
            "status": "in_progress",
            "locations": locations,
        }))
    }

    /// Long enough to cut, each where no list holds it, beside a long id
    /// and metadata that are never cut.
    fn medium_descriptions() -> String {
        let properties = keyed(
            MEDIUM_STRINGS,
            |_| json!({ TYPE_FIELD: "string", DESCRIPTION_FIELD: "d".repeat(MEDIUM_STRING_BYTES) }),
        );
        request(
            ELICITATION_METHOD,
            json!({
                "sessionId": long_id(),
                "mode": "form",
                MESSAGE_FIELD: "Which?",
                SCHEMA_FIELD: { "properties": properties },
                META_FIELD: { TEXT_FIELD: long_id() },
            }),
        )
    }

    /// What routes `message`, which a cut must leave as it was, but for what
    /// Caudra says under `_meta.caudra` of what it does not show.
    fn routes(message: &Value) -> Value {
        let params = &message[PARAMS_FIELD];
        let update = &params[UPDATE_FIELD];
        let tool_call = &params[TOOL_CALL_FIELD];
        let mut meta = params[META_FIELD].clone();
        if let Some(fields) = meta.as_object_mut() {
            fields.remove(META_NAMESPACE);
            if fields.is_empty() {
                meta = Value::Null;
            }
        }
        json!([
            message[ID_FIELD],
            message[METHOD_FIELD],
            params["sessionId"],
            params[OPTIONS_FIELD],
            meta,
            update[KIND_FIELD],
            update["toolCallId"],
            update["messageId"],
            update["status"],
            tool_call["toolCallId"],
        ])
    }

    #[test_case("user_message_chunk" ; "prompt")]
    #[test_case("agent_message_chunk" ; "reply")]
    #[test_case("agent_thought_chunk" ; "thought")]
    fn text_over_the_limit_goes_whole_in_chunks_of_the_same_message(kind: &str) {
        let text = MIXED_TEXT.repeat(MIXED_REPEATS);
        let line = notification(json!({
            KIND_FIELD: kind,
            CONTENT_FIELD: { TYPE_FIELD: TEXT_TYPE, TEXT_FIELD: text },
            "messageId": MESSAGE_ID,
        }));

        let chunks = fitted(&line, 2 * (SMALL_LIMIT + LONG_ID_BYTES));

        assert!(chunks.len() > 1, "{chunks:#?}");
        let updates: Vec<&Value> = chunks
            .iter()
            .map(|chunk| &chunk[PARAMS_FIELD][UPDATE_FIELD])
            .collect();
        assert!(
            updates
                .iter()
                .all(|update| update[KIND_FIELD] == kind && update["messageId"] == MESSAGE_ID)
        );
        let joined: String = updates
            .iter()
            .map(|update| update[CONTENT_FIELD][TEXT_FIELD].as_str().unwrap())
            .collect();
        assert_eq!(joined, text);
    }

    #[test_case(ToolOutput::Plain("x".repeat(TOOL_RESULT_BYTES).into()) ; "tool_result")]
    #[test_case(shell("x".repeat(TOOL_RESULT_BYTES)) ; "shell_output")]
    #[test_case(ToolOutput::Diff {
        path: format!("{CWD}/big.txt"),
        before: "b".repeat(DIFF_SIDE_BYTES),
        after: "a".repeat(DIFF_SIDE_BYTES),
        summary: String::new(),
    } ; "diff_whose_sides_together_are_over")]
    fn tool_card_over_the_limit_shows_shortened_with_a_notice(output: ToolOutput) {
        let line = done(output);

        let cards = fitted(&line, LIMIT);

        let [card] = cards.as_slice() else {
            panic!("one card: {}", cards.len());
        };
        let update = &card[PARAMS_FIELD][UPDATE_FIELD];
        assert_eq!(update["toolCallId"], TOOL_ID);
        assert!(
            update.get(RAW_OUTPUT_FIELD).is_none(),
            "the raw output duplicates the content"
        );
        let shown = &update[CONTENT_FIELD][0];
        assert!(
            shown.to_string().contains(NOT_SHOWN_IN_THE_BROWSER),
            "no notice"
        );
        if shown[TYPE_FIELD] == "diff" {
            assert!(shown["oldText"].is_string() && shown["newText"].is_string());
        }
    }

    #[test]
    fn image_over_the_limit_turns_into_a_notice() {
        let line = notification(json!({
            KIND_FIELD: "user_message_chunk",
            CONTENT_FIELD: { TYPE_FIELD: "image", DATA_FIELD: "A".repeat(IMAGE_BYTES), "mimeType": "image/png" },
            "messageId": MESSAGE_ID,
        }));

        let shown = fitted(&line, LIMIT);

        let content = &shown[0][PARAMS_FIELD][UPDATE_FIELD][CONTENT_FIELD];
        assert_eq!(content[TYPE_FIELD], TEXT_TYPE);
        assert!(
            content[TEXT_FIELD]
                .as_str()
                .unwrap()
                .contains(NOT_SHOWN_IN_THE_BROWSER)
        );
    }

    #[test]
    fn answer_over_the_limit_turns_into_an_error_to_the_same_request() {
        let line = json!({
            JSONRPC_FIELD: JSONRPC_VERSION,
            ID_FIELD: ANSWERED_ID,
            RESULT_FIELD: { "sessions": "x".repeat(2 * SMALL_LIMIT) },
        })
        .to_string();

        let answered = fitted(&line, SMALL_LIMIT);

        assert_eq!(answered[0][ID_FIELD], ANSWERED_ID);
        assert!(answered[0].get(RESULT_FIELD).is_none());
        assert!(answered[0][ERROR_FIELD]["message"].is_string());
    }

    /// Every shape a host sends over a browser's limit reaches it as one
    /// line within the limit that routes as the original did and says what
    /// it does not show, so the socket's size close is never reached.
    #[test_case(plan() ; "plan")]
    #[test_case(commands() ; "available_commands")]
    #[test_case(config_options() ; "config_option_list")]
    #[test_case(catalog() ; "model_catalog")]
    #[test_case(structured_raw_input() ; "structured_raw_input")]
    #[test_case(raw_output_strings() ; "raw_output_of_short_strings")]
    #[test_case(tool_contents() ; "tool_content_of_short_texts")]
    #[test_case(elicitation_schema() ; "elicitation_schema")]
    #[test_case(locations() ; "tool_card_of_uncut_fields")]
    #[test_case(medium_descriptions() ; "parts_too_many_to_cut_in_the_passes")]
    fn every_shape_over_the_limit_fits_in_one_line_that_routes_the_same(line: String) {
        let original: Value = serde_json::from_str(&line).unwrap();

        let shown = fitted(&line, LIMIT);

        let [shown] = shown.as_slice() else {
            panic!("one line: {}", shown.len());
        };
        assert_eq!(routes(shown), routes(&original));
        assert!(
            shown.to_string().contains(NOT_SHOWN_IN_THE_BROWSER) || omitted_count(shown) > 0,
            "no notice"
        );
    }

    /// The items `_meta.caudra` counts as not shown anywhere in `value`.
    fn omitted_count(value: &Value) -> u64 {
        match value {
            Value::Object(fields) => {
                let own = fields
                    .get(META_FIELD)
                    .and_then(|meta| meta.get(META_NAMESPACE))
                    .and_then(|caudra| caudra.get(OMITTED_FIELD))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                own + fields.values().map(omitted_count).sum::<u64>()
            }
            Value::Array(items) => items.iter().map(omitted_count).sum(),
            _ => 0,
        }
    }

    /// A list keeps the head that fits and shows how many more it held in
    /// an item of its own shape.
    #[test_case(plan(), "/params/update/entries" ; "plan")]
    #[test_case(commands(), "/params/update/availableCommands" ; "available_commands")]
    #[test_case(raw_output_strings(), "/params/update/rawOutput" ; "raw_output")]
    #[test_case(tool_contents(), "/params/update/content" ; "tool_content")]
    fn a_list_over_the_limit_keeps_its_head_and_counts_the_rest(line: String, list: &str) {
        let original: Value = serde_json::from_str(&line).unwrap();

        let shown = fitted(&line, LIMIT);

        let kept = shown[0].pointer(list).and_then(Value::as_array).unwrap();
        let items = original.pointer(list).and_then(Value::as_array).unwrap();
        let (marker, head) = kept.split_last().unwrap();
        assert!(!head.is_empty(), "nothing kept");
        assert_eq!(head, &items[..head.len()]);
        let omitted = omitted(items.len() - head.len());
        assert!(
            marker.to_string().contains(&omitted),
            "{marker} lacks {omitted}"
        );
    }

    /// A list whose every item a client acts on keeps the head that fits,
    /// with no item standing in for the rest, and counts the rest under its
    /// owner's `_meta.caudra`, where the client shows the count.
    #[test_case(config_options(), "/params/update/configOptions/0", OPTIONS_FIELD ; "config_option_list")]
    #[test_case(catalog(), "/params", MODELS_FIELD ; "model_catalog")]
    fn a_list_of_choices_over_the_limit_counts_the_rest_on_its_owner(
        line: String,
        owner: &str,
        list: &str,
    ) {
        let original: Value = serde_json::from_str(&line).unwrap();

        let shown = fitted(&line, LIMIT);

        let shown_owner = shown[0].pointer(owner).unwrap();
        let kept = shown_owner[list].as_array().unwrap();
        let items = original.pointer(owner).unwrap()[list].as_array().unwrap();
        assert!(!kept.is_empty(), "nothing kept");
        assert_eq!(kept.as_slice(), &items[..kept.len()]);
        let omitted = shown_owner[META_FIELD][META_NAMESPACE][OMITTED_FIELD].as_u64();
        assert_eq!(omitted, u64::try_from(items.len() - kept.len()).ok());
    }

    /// The worst shapes are cut in one pass each, so cutting them costs a
    /// small multiple of what they take.
    #[test_case(plan() ; "plan")]
    #[test_case(raw_output_strings() ; "raw_output_of_short_strings")]
    #[test_case(structured_raw_input() ; "structured_raw_input")]
    #[test_case(tool_contents() ; "tool_content_of_short_texts")]
    fn the_worst_shapes_are_cut_in_one_pass(line: String) {
        let mut message: Value = serde_json::from_str(&line).unwrap();

        assert_eq!(shrink(&mut message, LIMIT), 1);
        assert!(message.to_string().len() <= LIMIT, "{OVER_LIMIT}");
    }

    /// Parts too short together to take up the excess are given up on
    /// without a pass, and too many to cut stop the passes at their cap.
    #[test_case(elicitation_schema(), 0 ; "parts_too_short_to_cut")]
    #[test_case(medium_descriptions(), MAX_PASSES ; "parts_too_many_to_cut")]
    fn parts_that_cannot_fit_end_the_passes(line: String, passes: usize) {
        let mut message: Value = serde_json::from_str(&line).unwrap();

        assert_eq!(shrink(&mut message, LIMIT), passes);
        let shown = message.to_string();
        assert!(shown.len() > LIMIT);
        assert_eq!(shown.matches(NOT_SHOWN_IN_THE_BROWSER).count(), passes);
    }

    /// Asserts a connection taking lines of `limit` is sent nothing of
    /// `line`: it does not route, or routes but fits in nothing.
    fn undeliverable(line: &str, limit: usize) {
        assert!(line.len() > limit, "the test's line already fits");
        let Some(routing) = routable(line) else {
            return;
        };
        let fitted = fit(line, routing, limit, usize::MAX);
        assert_eq!(fitted.outcome, Outcome::Undeliverable);
        assert!(fitted.lines.is_empty(), "{:?}", fitted.lines);
    }

    #[test]
    fn a_message_too_long_even_in_its_stand_in_is_undeliverable() {
        let line = json!({
            JSONRPC_FIELD: JSONRPC_VERSION,
            ID_FIELD: long_id(),
            RESULT_FIELD: {},
        })
        .to_string();

        undeliverable(&line, SMALL_LIMIT);
    }

    fn over_routing() -> String {
        "r".repeat(MAX_ROUTING_BYTES + 1)
    }

    fn tool_card_of_uncut_fields(routing: &str, value: String) -> String {
        let mut card = serde_json::from_str::<Value>(&locations()).unwrap();
        card[PARAMS_FIELD][UPDATE_FIELD][routing] = value.into();
        card.to_string()
    }

    /// Routing longer than [`MAX_ROUTING_BYTES`] is never kept by a
    /// stand-in, however much the limit leaves for it.
    #[test_case(tool_card_of_uncut_fields("toolCallId", over_routing()) ; "tool_call_id")]
    #[test_case(tool_card_of_uncut_fields("url", over_routing()) ; "url")]
    #[test_case(json!({ JSONRPC_FIELD: JSONRPC_VERSION, ID_FIELD: over_routing(), RESULT_FIELD: "x".repeat(LIMIT) }).to_string() ; "answered_id")]
    fn routing_over_its_limit_is_undeliverable(line: String) {
        undeliverable(&line, LIMIT);
    }

    /// Routing within [`MAX_ROUTING_BYTES`] is kept whole.
    #[test]
    fn routing_at_its_limit_is_kept_by_the_stand_in() {
        let routing = "r".repeat(MAX_ROUTING_BYTES - 2);
        let line = tool_card_of_uncut_fields("toolCallId", routing.clone());

        let fitted = fit(&line, routed(&line), LIMIT, usize::MAX);

        assert_eq!(fitted.outcome, Outcome::Replaced);
        let shown = lines_of(&fitted, LIMIT);
        assert_eq!(shown[0][PARAMS_FIELD][UPDATE_FIELD]["toolCallId"], routing);
    }

    /// Nested past what serde reads.
    fn nested(depth: usize) -> String {
        format!("{}{}", "[".repeat(depth), "]".repeat(depth))
    }

    /// `template` with the value [`DEEP`] it holds nested past what serde
    /// parses, and with text as long in its place.
    fn deep_and_flat(template: &str) -> (String, String) {
        let placeholder = format!(r#""{DEEP}""#);
        let deep = template.replace(&placeholder, &nested(NESTING));
        let text = format!(r#""{}""#, "x".repeat(2 * NESTING - 2));
        let flat = template.replace(&placeholder, &text);
        assert!(serde_json::from_str::<Value>(&deep).is_err());
        assert_eq!(deep.len(), flat.len());
        (deep, flat)
    }

    /// Depth alone changes nothing about a request or an answer too long to
    /// show: one nested past what serde parses is stood in for, or refused,
    /// in the same line as one as long that holds text there.
    #[test_case(permission_on(json!({ "toolCallId": "c", TITLE_FIELD: "t".repeat(LIMIT), "rawInput": DEEP })) ; "a_permission")]
    #[test_case(request(ELICITATION_METHOD, json!({
        "sessionId": "s",
        MESSAGE_FIELD: "m".repeat(LIMIT),
        SCHEMA_FIELD: { TYPE_FIELD: "object", "properties": { "answer": { TYPE_FIELD: "string", "default": DEEP } } },
    })) ; "a_form")]
    #[test_case(json!({ JSONRPC_FIELD: JSONRPC_VERSION, ID_FIELD: ANSWERED_ID, RESULT_FIELD: { "deep": DEEP, "pad": "x".repeat(LIMIT) } }).to_string() ; "an_answer")]
    fn a_message_nested_past_what_serde_parses_is_stood_in_for_as_one_that_is_not(
        template: String,
    ) {
        let (deep, flat) = deep_and_flat(&template);

        let [deep, flat] = [deep, flat].map(|line| fit(&line, routed(&line), LIMIT, usize::MAX));

        assert_eq!([deep.outcome, flat.outcome], [Outcome::Replaced; 2]);
        assert_eq!(lines_of(&deep, LIMIT), lines_of(&flat, LIMIT));
    }

    /// A message whose routing itself nests past what serde parses cannot
    /// be stood in for by one that routes as it does, so it is sent nothing.
    #[test]
    fn a_message_whose_routing_serde_cannot_build_is_undeliverable() {
        let card = tool_card_of_uncut_fields(META_FIELD, DEEP.to_owned());
        let line = card.replace(&format!(r#""{DEEP}""#), &nested(NESTING));

        undeliverable(&line, LIMIT);
        assert!(routable(&line).is_some());
    }

    /// A tool card nested past what serde parses, too long to show, is
    /// stood in for by one that routes as it does.
    #[test]
    fn a_tool_card_serde_cannot_read_is_stood_in_for() {
        let line = deep_card(CALL_ID);

        let fitted = fit(&line, routed(&line), LIMIT, usize::MAX);

        assert_eq!(fitted.outcome, Outcome::Replaced);
        let update = &lines_of(&fitted, LIMIT)[0][PARAMS_FIELD][UPDATE_FIELD];
        assert_eq!(update["toolCallId"], CALL_ID);
        assert_eq!(update[KIND_FIELD], TOOL_CALL_UPDATE_KIND);
        assert!(update.to_string().contains(NOT_SHOWN_IN_THE_BROWSER));
    }

    /// A form whose field's description alone is too long, which could be
    /// cut short.
    fn form_of_a_long_description() -> String {
        let answer = json!({ TYPE_FIELD: "string", DESCRIPTION_FIELD: "d".repeat(2 * LIMIT) });
        request(
            ELICITATION_METHOD,
            json!({
                "sessionId": "s",
                MESSAGE_FIELD: "Which?",
                SCHEMA_FIELD: { TYPE_FIELD: "object", "properties": { "answer": answer } },
            }),
        )
    }

    /// A form too long to show, even one that could be cut short, is stood
    /// in for by one marked as replaced, which a client can only decline.
    #[test_case(elicitation_schema() ; "fields_too_short_to_cut")]
    #[test_case(form_of_a_long_description() ; "a_description_that_could_be_cut")]
    fn a_form_stood_in_for_is_marked_replaced(line: String) {
        let fitted = fit(&line, routed(&line), LIMIT, usize::MAX);

        assert_eq!(fitted.outcome, Outcome::Replaced);
        let shown = lines_of(&fitted, LIMIT);
        assert_eq!(
            shown[0][PARAMS_FIELD][META_FIELD][META_NAMESPACE][REPLACED_FIELD],
            true
        );
    }

    /// A permission request on `tool_call`, offering every kind of option.
    fn permission_on(tool_call: Value) -> String {
        let options: Vec<Value> = ["allow_once", "allow_always", "reject_once", "reject_always"]
            .into_iter()
            .map(|kind| json!({ "optionId": kind, "name": kind, KIND_OF_OPTION_FIELD: kind }))
            .collect();
        request(
            REQUEST_PERMISSION_METHOD,
            json!({ "sessionId": long_id(), TOOL_CALL_FIELD: tool_call, OPTIONS_FIELD: options }),
        )
    }

    /// A permission request whose card holds what is never cut.
    fn permission_of_uncut_fields() -> String {
        let locations: Vec<Value> = (0..LIST_ITEMS)
            .map(|index| json!({ "path": format!("{CWD}/file-{index:0>40}.rs") }))
            .collect();
        permission_on(json!({ "toolCallId": "c", "locations": locations }))
    }

    /// A permission request whose title and input could be cut short.
    fn permission_of_long_input() -> String {
        permission_on(json!({
            "toolCallId": "c",
            TITLE_FIELD: "t".repeat(LIMIT),
            "rawInput": { "command": "x".repeat(LIMIT) },
        }))
    }

    /// A permission request too long to show, even one that could be cut
    /// short, is stood in for by one marked as replaced that offers only its
    /// rejections, since the call it asks about is not shown whole, and
    /// routes as the original did.
    #[test_case(permission_of_uncut_fields() ; "fields_never_cut")]
    #[test_case(permission_of_long_input() ; "an_input_that_could_be_cut")]
    #[test_case(permission_of_long_ids() ; "long_ids")]
    fn a_permission_stood_in_for_offers_only_its_rejections(line: String) {
        let original: Value = serde_json::from_str(&line).unwrap();

        let fitted = fit(&line, routed(&line), LIMIT, usize::MAX);

        assert_eq!(fitted.outcome, Outcome::Replaced);
        let shown = &lines_of(&fitted, LIMIT)[0];
        assert_eq!(shown[ID_FIELD], original[ID_FIELD]);
        assert_eq!(shown[METHOD_FIELD], original[METHOD_FIELD]);
        let params = &shown[PARAMS_FIELD];
        assert_eq!(params["sessionId"], original[PARAMS_FIELD]["sessionId"]);
        assert_eq!(
            params[TOOL_CALL_FIELD]["toolCallId"],
            original[PARAMS_FIELD][TOOL_CALL_FIELD]["toolCallId"]
        );
        let kinds: Vec<&Value> = params[OPTIONS_FIELD]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| &option[KIND_OF_OPTION_FIELD])
            .collect();
        assert_eq!(kinds, REJECT_KINDS);
        assert_eq!(params[META_FIELD][META_NAMESPACE][REPLACED_FIELD], true);
    }

    /// A tool card routed by `call` whose input nests past the depth serde
    /// parses to, as its own lines are written.
    fn deep_card(call: &str) -> String {
        let card = tool_card_of_uncut_fields("toolCallId", call.to_owned());
        let input = format!(r#","rawInput":{}}}}}}}"#, nested(NESTING));
        let line = format!("{}{input}", card.strip_suffix("}}}").unwrap());
        assert!(serde_json::from_str::<Value>(&line).is_err());
        line
    }

    /// What routes a message is checked whether or not it fits, and whether
    /// or not what it shows nests past what serde parses: only routing past
    /// [`MAX_ROUTING_BYTES`], or routing that cannot be read, makes a line
    /// unroutable.
    #[test_case(tool_card_of_uncut_fields("toolCallId", "r".repeat(MAX_ROUTING_BYTES - 2)) => true ; "routing_at_the_cap")]
    #[test_case(tool_card_of_uncut_fields("toolCallId", over_routing()) => false ; "a_call_id_past_the_cap")]
    #[test_case(json!({ JSONRPC_FIELD: JSONRPC_VERSION, ID_FIELD: over_routing(), RESULT_FIELD: {} }).to_string() => false ; "an_answered_id_past_the_cap")]
    #[test_case(json!({ JSONRPC_FIELD: JSONRPC_VERSION, ID_FIELD: 1, RESULT_FIELD: over_routing() }).to_string() => true ; "an_answer_long_but_for_its_id")]
    #[test_case(json!({ JSONRPC_FIELD: JSONRPC_VERSION, ID_FIELD: over_routing(), METHOD_FIELD: REQUEST_PERMISSION_METHOD, PARAMS_FIELD: {} }).to_string() => false ; "a_request_id_past_the_cap")]
    #[test_case(tool_card_of_uncut_fields(META_FIELD, over_routing()) => false ; "a_meta_past_the_cap")]
    #[test_case(deep_card(&"r".repeat(MAX_ROUTING_BYTES - 2)) => true ; "a_deep_input_routed_at_the_cap")]
    #[test_case(deep_card(&over_routing()) => false ; "a_deep_input_routed_past_the_cap")]
    #[test_case("x".repeat(2 * MAX_ROUTING_BYTES) => false ; "a_line_that_is_not_json")]
    #[test_case("not JSON".to_owned() => false ; "a_short_line_that_is_not_json")]
    #[test_case(format!(r#"{{"{METHOD_FIELD}":"{SESSION_UPDATE_METHOD}","{PARAMS_FIELD}":"#) => false ; "a_short_line_cut_off")]
    #[test_case(format!(r#"{{"{METHOD_FIELD}":"{SESSION_UPDATE_METHOD}","{PARAMS_FIELD}":{}}}"#, nested(NESTING)) => true ; "a_short_deep_line")]
    fn a_line_is_unroutable_only_by_routing_past_the_cap(line: String) -> bool {
        routable(&line).is_some()
    }

    /// One property name of a form, MiBs long, over thousands of parts that
    /// could each be cut.
    fn long_keyed_form() -> String {
        let entries: Vec<Value> = (0..ONE_OF_ENTRIES)
            .map(|index| json!({ "const": format!("v{index}"), TITLE_FIELD: "t".repeat(MEDIUM_STRING_BYTES) }))
            .collect();
        request(
            ELICITATION_METHOD,
            json!({
                "sessionId": long_id(),
                "mode": "form",
                MESSAGE_FIELD: "Which?",
                SCHEMA_FIELD: { "properties": { "k".repeat(LONG_KEY_BYTES): { "oneOf": entries } } },
            }),
        )
    }

    /// Weighing every part under a long key copies that key only for the
    /// part chosen, so one pass costs what the message takes, not what it
    /// takes for each part.
    #[test]
    fn choosing_among_parts_under_a_long_key_copies_it_once() {
        let line = long_keyed_form();
        let message: Value = serde_json::from_str(&line).unwrap();
        let mut search = Search::new(line.len() - SMALL_LIMIT);

        search.walk(&message, Place::TOP);
        let chosen = search.chosen().expect("a part to cut");
        let path = search.path_to(&message, chosen.node).expect("its path");

        assert!(path.len() > 1, "the part is under the key");
        assert!(search.nodes > ONE_OF_ENTRIES, "{}", search.nodes);
        assert!(
            search.copied <= LONG_KEY_BYTES + SMALL_LIMIT,
            "{} bytes of keys copied",
            search.copied
        );
    }

    #[test]
    fn a_cut_lands_on_the_part_chosen() {
        let line = long_keyed_form();
        let mut message: Value = serde_json::from_str(&line).unwrap();
        let excess = MEDIUM_STRING_BYTES - SMALLEST_CUT;

        let (chosen, path) = choose(&message, excess).expect("a part to cut");
        let saved = chosen.cut(&mut message, &path, excess);

        assert_eq!(chosen.cut, Cut::Text);
        assert!(saved.is_some_and(|saved| saved > 0), "{saved:?}");
        let cut = value_at(&mut message, &path).and_then(|part| part.as_str().map(str::to_owned));
        assert!(cut.is_some_and(|cut| cut.contains(NOT_SHOWN_IN_THE_BROWSER)));
    }

    fn chunk(text: String, prompt_id: &str) -> String {
        json!({
            JSONRPC_FIELD: JSONRPC_VERSION,
            METHOD_FIELD: SESSION_UPDATE_METHOD,
            PARAMS_FIELD: {
                "sessionId": "s",
                UPDATE_FIELD: {
                    KIND_FIELD: "agent_message_chunk",
                    CONTENT_FIELD: { TYPE_FIELD: TEXT_TYPE, TEXT_FIELD: text },
                },
                META_FIELD: { META_NAMESPACE: { "promptId": prompt_id } },
            },
        })
        .to_string()
    }

    /// Text whose message leaves less than half of each line to it is cut
    /// short in one line, not split into many lines each mostly envelope.
    #[test]
    fn text_beside_an_envelope_near_the_limit_is_shortened_not_split() {
        let line = chunk(
            "x".repeat(4 * SPLIT_LIMIT),
            &"p".repeat(SPLIT_LIMIT * 3 / 4),
        );

        let fitted = fit(&line, routed(&line), SPLIT_LIMIT, usize::MAX);

        assert_eq!(fitted.outcome, Outcome::Delivered);
        let shown = lines_of(&fitted, SPLIT_LIMIT);
        let [shown] = shown.as_slice() else {
            panic!("one line: {}", shown.len());
        };
        let text = shown[PARAMS_FIELD][UPDATE_FIELD][CONTENT_FIELD][TEXT_FIELD]
            .as_str()
            .unwrap();
        assert!(text.contains(NOT_SHOWN_IN_THE_BROWSER), "{text}");
    }

    /// Text is split only into what its connection has room for, and the
    /// split takes no more than about twice the text.
    #[test_case(usize::MAX, true ; "room_for_the_split")]
    #[test_case(2 * SPLIT_LIMIT, false ; "room_for_less_than_the_split")]
    fn text_is_split_only_within_room(room: usize, split: bool) {
        let text = "x".repeat(4 * SPLIT_LIMIT);
        let line = chunk(text.clone(), "p");

        let fitted = fit(&line, routed(&line), SPLIT_LIMIT, room);

        let bytes: usize = fitted.lines.iter().map(String::len).sum();
        assert!(bytes <= room, "{bytes} bytes");
        assert!(bytes <= 2 * text.len(), "{bytes} bytes");
        assert_eq!(fitted.lines.len() > 1, split, "{}", fitted.lines.len());
    }

    /// A message that is still too long is stood in for by the smallest of
    /// its kind, which keeps what routes it.
    #[test]
    fn a_tool_card_that_cannot_be_cut_is_stood_in_for_keeping_its_call() {
        let shown = fitted(&locations(), LIMIT);

        let update = &shown[0][PARAMS_FIELD][UPDATE_FIELD];
        assert_eq!(update["toolCallId"], long_id());
        assert_eq!(update["status"], "in_progress");
        assert!(update.get("locations").is_none());
        assert!(
            update[CONTENT_FIELD][0]
                .to_string()
                .contains(NOT_SHOWN_IN_THE_BROWSER),
            "{update}"
        );
    }

    #[test]
    fn a_line_over_the_limit_that_is_not_json_is_undeliverable() {
        undeliverable(&"x".repeat(2 * SMALL_LIMIT), SMALL_LIMIT);
    }
}
