//! Values from outside a script. The guest never holds their text: each one is an `Untrusted`
//! handle whose string form is an opaque token, `\u{E000}<nonce>:<id>\u{E001}`. `+`, template
//! literals, `String()` and `join` carry tokens along, so text built from outside values stays
//! untrusted until [`Handles::resolve`], the one place a host function reads script text, turns
//! the tokens back into what they stand for and reports whether any were there.

use std::borrow::Cow;
use std::collections::BTreeMap;

use regex::RegexBuilder;
use serde::de::{Deserializer, Error as _};
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value, json};

use crate::host::FailureKind;

/// The key of the one-entry object that marks an untrusted value in tagged JSON.
pub const UNTRUSTED_TAG: &str = "$untrusted";
/// The key of the one-entry object that stores a string mixing plain and untrusted text, as a
/// list of plain strings and `{"$untrusted": text}` segments.
pub const TEXT_TAG: &str = "$text";
/// The key of the one-entry object that hands the guest a handle, holding its token.
pub const HANDLE_TAG: &str = "$u";
/// Opens a token.
pub const TOKEN_OPEN: char = '\u{E000}';
/// Closes a token.
pub const TOKEN_CLOSE: char = '\u{E001}';
/// Opens a token inside `JSON.stringify` output, which resolves JSON-string-escaped.
pub const TOKEN_OPEN_JSON: char = '\u{E002}';
/// What a token delimiter in plain text from the host becomes, so it never forges a token.
pub const DELIMITER_REPLACEMENT: char = '\u{FFFD}';
pub const BROKEN_TOKEN: &str = "text holds a broken untrusted token: an untrusted value was cut \
    apart, for example by slice() or substring(); use the value's own methods, such as \
    value.slice(), instead";
pub const TOKEN_IN_KEY: &str = "an untrusted value cannot be a state key";
pub const TEXT_ITERATION: &str = "untrusted text cannot be iterated: for...of walks an untrusted array's items or an \
     untrusted object's keys";
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;
/// Values the methods of untrusted values may make in one firing.
pub const MAX_DERIVED_VALUES: usize = 65_536;
/// Bytes of text and JSON the methods of untrusted values may make in one firing.
pub const MAX_DERIVED_BYTES: usize = 16 * 1024 * 1024;
pub const DERIVED_EXCEEDED: &str = "the firing exceeded its limit of untrusted values made by \
    their methods: 65,536 values and 16 MiB";

const TOKEN_SEPARATOR: char = ':';
const NONCE_MIX: u64 = 0x5851_f42d_4c95_7f2d;
const SPLITMIX_GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;
const SPLITMIX_MIX_A: u64 = 0xbf58_476d_1ce4_e5b9;
const SPLITMIX_MIX_B: u64 = 0x94d0_49bb_1331_11eb;
const NOT_FOUND: i64 = -1;
const REGEX_SIZE_LIMIT: usize = 256 * 1024;
const REGEX_DFA_SIZE_LIMIT: usize = 1024 * 1024;
const INVALID_PATTERN: &str = "matches() was given an invalid pattern";
const TEXT_TOO_LARGE: &str = "untrusted text would exceed 1 MiB";

const LENGTH: &str = "length";
const IS_EMPTY: &str = "isEmpty";
const EQUALS: &str = "equals";
const CONTAINS: &str = "contains";
const HAS: &str = "has";
const STARTS_WITH: &str = "startsWith";
const ENDS_WITH: &str = "endsWith";
const INDEX_OF: &str = "indexOf";
const MATCHES: &str = "matches";
const ONE_OF: &str = "oneOf";
const PARSE_INT: &str = "parseInt";
const PARSE_FLOAT: &str = "parseFloat";
const PARSE_JSON: &str = "parseJson";
const NUMBER: &str = "number";
const BOOL: &str = "bool";
const IS_NULL: &str = "isNull";
const KIND: &str = "kind";
const TRIM: &str = "trim";
const TO_LOWER: &str = "toLowerCase";
const TO_UPPER: &str = "toUpperCase";
const SLICE: &str = "slice";
const REPLACE: &str = "replace";
const SPLIT: &str = "split";
const GET: &str = "get";
const AT: &str = "at";
const KEYS: &str = "keys";
const ITEMS: &str = "items";

/// A value from outside the script: peer text, model output, goal reasons, workflow reports,
/// HTTP bodies and session titles. A script can test it and pass it on, but text built from it
/// never becomes this session's instructions. In tagged JSON it is `{"$untrusted": value}`.
#[derive(Debug, Clone, PartialEq)]
pub enum Untrusted {
    Text(String),
    Json(Value),
}

/// Script text after [`Handles::resolve`]: what its tokens stand for, and whether it had any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub text: String,
    pub untrusted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{BROKEN_TOKEN}")]
pub struct BrokenToken;

/// Why an `Untrusted` method refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MethodError {
    #[error(transparent)]
    Broken(#[from] BrokenToken),
    /// A catchable `invalid_argument` failure.
    #[error("{0}")]
    Invalid(String),
    /// The firing's methods made [`MAX_DERIVED_VALUES`] or [`MAX_DERIVED_BYTES`]; it stops.
    #[error("{DERIVED_EXCEEDED}")]
    Exhausted,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Broken(#[from] BrokenToken),
    #[error("{TOKEN_IN_KEY}")]
    TokenInKey,
}

/// One piece of script text: plain, or a token standing for handle `id`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment<'a> {
    Plain(&'a str),
    Token { id: usize, escaped: bool },
}

/// The handles of one firing. The nonce comes from the firing's journaled seed, so a replay
/// mints the same tokens, while a token from another firing never resolves.
#[derive(Debug, Clone)]
pub struct Handles {
    nonce: String,
    values: Vec<Untrusted>,
    /// Handles minted as a host failure's message, which keep the failure's kind when rethrown.
    failures: BTreeMap<usize, FailureKind>,
    /// Handles the firing's method calls made, and their bytes.
    derived: usize,
    derived_bytes: usize,
}

impl Untrusted {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text(text.into())
    }

    /// What the value holds in memory: its text, or a structure's strings, keys and nodes.
    fn retained_bytes(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Json(value) => retained_bytes(value),
        }
    }

    /// The text, or a structure's compact JSON.
    pub fn to_text(&self) -> Cow<'_, str> {
        match self {
            Self::Text(text) => Cow::Borrowed(text),
            Self::Json(Value::String(text)) => Cow::Borrowed(text),
            Self::Json(value) => Cow::Owned(value.to_string()),
        }
    }

    /// The value as raw JSON, text as a string.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Text(text) => Value::String(text.clone()),
            Self::Json(value) => value.clone(),
        }
    }

    fn as_json(&self) -> Cow<'_, Value> {
        match self {
            Self::Text(text) => Cow::Owned(Value::String(text.clone())),
            Self::Json(value) => Cow::Borrowed(value),
        }
    }

    fn equals_text(&self, text: &str) -> bool {
        match self {
            Self::Text(own) => own == text,
            Self::Json(value) => value.as_str() == Some(text),
        }
    }

    /// Whether text has the substring, an array a string item equal to it, or an object the key.
    fn contains(&self, needle: &str) -> bool {
        match self {
            Self::Json(Value::Array(items)) => {
                items.iter().any(|item| item.as_str() == Some(needle))
            }
            Self::Json(Value::Object(entries)) => entries.contains_key(needle),
            other => other.to_text().contains(needle),
        }
    }

    /// The characters of text, the items of an array, or the keys of an object.
    fn count(&self) -> usize {
        match self {
            Self::Json(Value::Array(items)) => items.len(),
            Self::Json(Value::Object(entries)) => entries.len(),
            Self::Json(Value::Null) => 0,
            other => other.to_text().chars().count(),
        }
    }

    fn kind(&self) -> &'static str {
        match self.as_json().as_ref() {
            Value::String(_) => "string",
            Value::Number(_) => "number",
            Value::Bool(_) => "boolean",
            Value::Null => "null",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        }
    }
}

/// A string is text; anything else is a structure.
impl From<Value> for Untrusted {
    fn from(value: Value) -> Self {
        match value {
            Value::String(text) => Self::Text(text),
            other => Self::Json(other),
        }
    }
}

impl Serialize for Untrusted {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(1))?;
        match self {
            Self::Text(text) => map.serialize_entry(UNTRUSTED_TAG, text)?,
            Self::Json(value) => map.serialize_entry(UNTRUSTED_TAG, value)?,
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Untrusted {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut object = Map::deserialize(deserializer)?;
        let inner = object
            .remove(UNTRUSTED_TAG)
            .filter(|_| object.is_empty())
            .ok_or_else(|| D::Error::custom(format!("expected {{\"{UNTRUSTED_TAG}\": value}}")))?;
        Ok(inner.into())
    }
}

/// `text` with every token delimiter replaced, as plain text from the host reaches the guest.
pub fn plain_text(text: &str) -> Cow<'_, str> {
    if text.contains(is_delimiter) {
        Cow::Owned(text.replace(is_delimiter, &DELIMITER_REPLACEMENT.to_string()))
    } else {
        Cow::Borrowed(text)
    }
}

fn is_delimiter(character: char) -> bool {
    matches!(character, TOKEN_OPEN | TOKEN_CLOSE | TOKEN_OPEN_JSON)
}

/// The one-entry wrapper object `tag` would read.
pub(crate) fn wrapped<'a>(entries: &'a Map<String, Value>, tag: &str) -> Option<&'a Value> {
    entries.get(tag).filter(|_| entries.len() == 1)
}

impl Handles {
    pub fn new(seed: u64) -> Self {
        let mut mixed = seed ^ NONCE_MIX;
        mixed = mixed.wrapping_add(SPLITMIX_GAMMA);
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(SPLITMIX_MIX_A);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(SPLITMIX_MIX_B);
        mixed ^= mixed >> 31;
        Self {
            nonce: format!("{mixed:016x}"),
            values: Vec::new(),
            failures: BTreeMap::new(),
            derived: 0,
            derived_bytes: 0,
        }
    }

    /// Registers `value` and returns its token.
    pub fn adopt(&mut self, value: Untrusted) -> String {
        self.values.push(value);
        self.token(self.values.len() - 1)
    }

    /// A host failure's message as a handle that remembers the failure's kind.
    pub fn adopt_failure(&mut self, kind: FailureKind, message: &str) -> String {
        let token = self.adopt(Untrusted::text(message));
        self.failures.insert(self.values.len() - 1, kind);
        token
    }

    /// The failure kind of `text` when it is exactly the token of a failure's message.
    pub fn failure_kind(&self, text: &str) -> Option<FailureKind> {
        match self.segments(text).ok()?.as_slice() {
            [Segment::Token { id, .. }] => self.failures.get(id).copied(),
            _ => None,
        }
    }

    fn token(&self, id: usize) -> String {
        format!(
            "{TOKEN_OPEN}{}{TOKEN_SEPARATOR}{id}{TOKEN_CLOSE}",
            self.nonce
        )
    }

    fn handle(&mut self, value: Untrusted) -> Value {
        json!({ HANDLE_TAG: self.adopt(value) })
    }

    /// The handle a whole-token text stands for.
    pub fn get(&self, text: &str) -> Result<&Untrusted, BrokenToken> {
        match self.segments(text)?.as_slice() {
            [Segment::Token { id, .. }] => Ok(&self.values[*id]),
            _ => Err(BrokenToken),
        }
    }

    /// The choke point every string a host function takes passes through: tokens become the
    /// text they stand for (JSON-string-escaped for a `JSON.stringify` token), and the result is
    /// untrusted when there was any. A stray delimiter or a token of another firing refuses.
    pub fn resolve(&self, text: &str) -> Result<Resolved, BrokenToken> {
        let segments = self.segments(text)?;
        let untrusted = segments
            .iter()
            .any(|segment| matches!(segment, Segment::Token { .. }));
        let text = segments
            .into_iter()
            .map(|segment| match segment {
                Segment::Plain(plain) => Cow::Borrowed(plain),
                Segment::Token { id, escaped } => Cow::Owned(self.content(id, escaped)),
            })
            .collect();
        Ok(Resolved { text, untrusted })
    }

    /// [`Self::resolve`] over every string and key of a payload, and whether any was untrusted.
    pub fn resolve_value(&self, value: &Value) -> Result<(Value, bool), BrokenToken> {
        Ok(match value {
            Value::String(text) => {
                let resolved = self.resolve(text)?;
                (Value::String(resolved.text), resolved.untrusted)
            }
            Value::Array(items) => {
                let mut untrusted = false;
                let items = items
                    .iter()
                    .map(|item| {
                        let (item, tainted) = self.resolve_value(item)?;
                        untrusted |= tainted;
                        Ok(item)
                    })
                    .collect::<Result<_, BrokenToken>>()?;
                (Value::Array(items), untrusted)
            }
            Value::Object(entries) => {
                let mut untrusted = false;
                let entries = entries
                    .iter()
                    .map(|(key, item)| {
                        let key = self.resolve(key)?;
                        let (item, tainted) = self.resolve_value(item)?;
                        untrusted |= key.untrusted || tainted;
                        Ok((key.text, item))
                    })
                    .collect::<Result<_, BrokenToken>>()?;
                (Value::Object(entries), untrusted)
            }
            other => (other.clone(), false),
        })
    }

    fn segments<'a>(&self, text: &'a str) -> Result<Vec<Segment<'a>>, BrokenToken> {
        let mut segments = Vec::new();
        let mut rest = text;
        while let Some(start) = rest.find(is_delimiter) {
            if start > 0 {
                segments.push(Segment::Plain(&rest[..start]));
            }
            let opener = rest[start..].chars().next().ok_or(BrokenToken)?;
            if opener == TOKEN_CLOSE {
                return Err(BrokenToken);
            }
            let body_start = start + opener.len_utf8();
            let body_len = rest[body_start..].find(TOKEN_CLOSE).ok_or(BrokenToken)?;
            let body = &rest[body_start..body_start + body_len];
            let (nonce, id) = body.split_once(TOKEN_SEPARATOR).ok_or(BrokenToken)?;
            let id = id
                .parse::<usize>()
                .ok()
                .filter(|id| nonce == self.nonce && *id < self.values.len())
                .ok_or(BrokenToken)?;
            segments.push(Segment::Token {
                id,
                escaped: opener == TOKEN_OPEN_JSON,
            });
            rest = &rest[body_start + body_len + TOKEN_CLOSE.len_utf8()..];
        }
        if !rest.is_empty() {
            segments.push(Segment::Plain(rest));
        }
        Ok(segments)
    }

    /// Stored JSON as the guest reads it: an `$untrusted` wrapper becomes a handle, a `$text`
    /// list a string with fresh tokens, a `$$` key loses one `$`, and plain strings lose their
    /// token delimiters.
    pub fn adopt_tagged(&mut self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(plain_text(text).into_owned()),
            Value::Array(items) => items.iter().map(|item| self.adopt_tagged(item)).collect(),
            Value::Object(entries) => {
                if let Some(inner) = wrapped(entries, UNTRUSTED_TAG) {
                    return self.handle(inner.clone().into());
                }
                if let Some(Value::Array(segments)) = wrapped(entries, TEXT_TAG) {
                    return Value::String(self.adopt_segments(segments));
                }
                entries
                    .iter()
                    .map(|(key, item)| {
                        let key = key
                            .strip_prefix('$')
                            .filter(|rest| rest.starts_with('$'))
                            .unwrap_or(key);
                        (plain_text(key).into_owned(), self.adopt_tagged(item))
                    })
                    .collect::<Map<_, _>>()
                    .into()
            }
            other => other.clone(),
        }
    }

    fn adopt_segments(&mut self, segments: &[Value]) -> String {
        segments
            .iter()
            .map(|segment| match segment {
                Value::String(plain) => plain_text(plain).into_owned(),
                Value::Object(entries) => match wrapped(entries, UNTRUSTED_TAG) {
                    Some(inner) => self.adopt(inner.clone().into()),
                    None => self.adopt(Untrusted::Json(segment.clone())),
                },
                other => self.adopt(Untrusted::Json(other.clone())),
            })
            .collect()
    }

    /// Guest JSON as storage keeps it: a string that is one token keeps the value it stands for
    /// in an `$untrusted` wrapper, a string mixing plain text and tokens becomes a `$text`
    /// segment list, a key starting with `$` gains another, and `null` entries are left out so
    /// that setting a key to `null` removes it.
    pub fn store(&self, value: &Value) -> Result<Value, StoreError> {
        Ok(match value {
            Value::String(text) => self.store_text(text)?,
            Value::Array(items) => items
                .iter()
                .map(|item| self.store(item))
                .collect::<Result<_, _>>()?,
            Value::Object(entries) => entries
                .iter()
                .filter(|(_, item)| !item.is_null())
                .map(|(key, item)| {
                    if key.contains(is_delimiter) {
                        return Err(StoreError::TokenInKey);
                    }
                    let key = match key.starts_with('$') {
                        true => format!("${key}"),
                        false => key.clone(),
                    };
                    Ok((key, self.store(item)?))
                })
                .collect::<Result<Map<_, _>, _>>()?
                .into(),
            other => other.clone(),
        })
    }

    fn store_text(&self, text: &str) -> Result<Value, BrokenToken> {
        let segments = self.segments(text)?;
        if let [Segment::Token { id, escaped: false }] = segments.as_slice() {
            return Ok(json!({ UNTRUSTED_TAG: self.values[*id].to_json() }));
        }
        if segments
            .iter()
            .all(|segment| matches!(segment, Segment::Plain(_)))
        {
            return Ok(Value::String(text.to_owned()));
        }
        let stored: Vec<Value> = segments
            .into_iter()
            .map(|segment| match segment {
                Segment::Plain(plain) => Value::String(plain.to_owned()),
                Segment::Token { id, escaped } => {
                    json!({ UNTRUSTED_TAG: self.content(id, escaped) })
                }
            })
            .collect();
        Ok(json!({ TEXT_TAG: stored }))
    }

    /// What token `id` resolves to: its text, JSON-string-escaped for a `JSON.stringify` token.
    fn content(&self, id: usize, escaped: bool) -> String {
        let text = self.values[id].to_text();
        if !escaped {
            return text.into_owned();
        }
        let quoted = Value::String(text.into_owned()).to_string();
        quoted[1..quoted.len() - 1].to_owned()
    }

    /// One method of the `Untrusted` class. `args` are script values, read through the choke
    /// point. Predicates, parsers and `oneOf` give plain values; the rest give new handles.
    pub fn call(
        &mut self,
        token: &str,
        method: &str,
        args: &[Value],
    ) -> Result<Value, MethodError> {
        let value = self.get(token)?.clone();
        let text_arg = |index: usize| -> Result<Resolved, MethodError> {
            match args.get(index) {
                Some(Value::String(text)) => Ok(self.resolve(text)?),
                Some(Value::Number(number)) => Ok(Resolved {
                    text: number.to_string(),
                    untrusted: false,
                }),
                _ => Err(MethodError::Invalid(format!(
                    "{method}() takes text as argument {}",
                    index + 1
                ))),
            }
        };
        let text = value.to_text();
        Ok(match method {
            LENGTH => json!(value.count()),
            IS_EMPTY => json!(value.count() == 0),
            EQUALS => {
                let other = args.first().unwrap_or(&Value::Null);
                match other.as_str().map(|text| self.get(text)) {
                    Some(Ok(other)) => json!(value.as_json() == other.as_json()),
                    _ => match other {
                        Value::String(_) => json!(value.equals_text(&text_arg(0)?.text)),
                        plain => json!(value.as_json().as_ref() == plain),
                    },
                }
            }
            CONTAINS | HAS => json!(value.contains(&text_arg(0)?.text)),
            STARTS_WITH => json!(text.starts_with(text_arg(0)?.text.as_str())),
            ENDS_WITH => json!(text.ends_with(text_arg(0)?.text.as_str())),
            INDEX_OF => json!(index_of(&text, &text_arg(0)?.text)),
            MATCHES => json!(matches(&text, &text_arg(0)?.text)?),
            ONE_OF => one_of(&text, args.first()),
            PARSE_INT => text
                .trim()
                .parse::<i64>()
                .map_or(Value::Null, |number| json!(number)),
            PARSE_FLOAT => text
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(Number::from_f64)
                .map_or(Value::Null, Value::Number),
            NUMBER => match value.as_json().as_ref() {
                Value::Number(number) => Value::Number(number.clone()),
                _ => Value::Null,
            },
            BOOL => match value.as_json().as_ref() {
                Value::Bool(flag) => Value::Bool(*flag),
                _ => Value::Null,
            },
            IS_NULL => json!(matches!(value, Untrusted::Json(Value::Null))),
            KIND => json!(value.kind()),
            PARSE_JSON => match serde_json::from_str::<Value>(&text) {
                Ok(parsed) => self.derive(Untrusted::Json(parsed))?,
                Err(_) => Value::Null,
            },
            TRIM => self.text_handle(text.trim())?,
            TO_LOWER => self.text_handle(&cased(&text, char::to_lowercase, str::to_lowercase)?)?,
            TO_UPPER => self.text_handle(&cased(&text, char::to_uppercase, str::to_uppercase)?)?,
            SLICE => {
                let start = integer_arg(args.first());
                let end = args
                    .get(1)
                    .filter(|end| !end.is_null())
                    .map(|end| integer_arg(Some(end)));
                self.text_handle(&slice(&text, start, end))?
            }
            REPLACE => {
                let from = text_arg(0)?.text;
                let to = text_arg(1)?.text;
                check_text_len(replaced_len(&text, &from, &to).ok_or_else(text_too_large)?)?;
                self.text_handle(&text.replace(from.as_str(), &to))?
            }
            SPLIT => {
                let separator = text_arg(0)?.text;
                self.derived_after(text.split(separator.as_str()).count(), text.len())?;
                let pieces = text
                    .split(separator.as_str())
                    .map(Untrusted::text)
                    .collect();
                self.derive_all(pieces)?
            }
            GET => {
                let key = text_arg(0)?.text;
                let field = match value.as_json().as_ref() {
                    Value::Object(entries) => entries.get(&key).cloned().unwrap_or(Value::Null),
                    _ => Value::Null,
                };
                self.derive(field.into())?
            }
            AT => {
                let index = integer_arg(args.first());
                let item = match value.as_json().as_ref() {
                    Value::Array(items) => position(index, items.len())
                        .and_then(|position| items.get(position).cloned())
                        .unwrap_or(Value::Null),
                    _ => Value::Null,
                };
                self.derive(item.into())?
            }
            KEYS => match value.as_json().as_ref() {
                Value::Object(entries) => self.derive_all(keys(entries))?,
                _ => Value::Array(Vec::new()),
            },
            ITEMS => match value.as_json().as_ref() {
                Value::Array(items) => {
                    self.derive_all(items.iter().cloned().map(Untrusted::from).collect())?
                }
                Value::Object(entries) => self.derive_all(keys(entries))?,
                Value::Null => Value::Array(Vec::new()),
                _ => return Err(MethodError::Invalid(TEXT_ITERATION.to_owned())),
            },
            other => {
                return Err(MethodError::Invalid(format!(
                    "Untrusted has no method {other}()"
                )));
            }
        })
    }

    fn text_handle(&mut self, text: &str) -> Result<Value, MethodError> {
        check_text_len(text.len())?;
        self.derive(Untrusted::text(text))
    }

    /// What the firing's methods will have made after `count` more values of `bytes` in all,
    /// unless that passes a limit.
    fn derived_after(&self, count: usize, bytes: usize) -> Result<(usize, usize), MethodError> {
        let derived = self
            .derived
            .checked_add(count)
            .filter(|derived| *derived <= MAX_DERIVED_VALUES);
        let derived_bytes = self
            .derived_bytes
            .checked_add(bytes)
            .filter(|derived_bytes| *derived_bytes <= MAX_DERIVED_BYTES);
        derived.zip(derived_bytes).ok_or(MethodError::Exhausted)
    }

    fn derive(&mut self, value: Untrusted) -> Result<Value, MethodError> {
        (self.derived, self.derived_bytes) = self.derived_after(1, value.retained_bytes())?;
        Ok(self.handle(value))
    }

    fn derive_all(&mut self, values: Vec<Untrusted>) -> Result<Value, MethodError> {
        let bytes = values.iter().map(Untrusted::retained_bytes).sum();
        (self.derived, self.derived_bytes) = self.derived_after(values.len(), bytes)?;
        Ok(values.into_iter().map(|value| self.handle(value)).collect())
    }
}

fn keys(entries: &Map<String, Value>) -> Vec<Untrusted> {
    entries.keys().map(Untrusted::text).collect()
}

fn retained_bytes(value: &Value) -> usize {
    let own = match value {
        Value::String(text) => text.len(),
        Value::Array(items) => items.iter().map(retained_bytes).sum(),
        Value::Object(entries) => entries
            .iter()
            .map(|(key, item)| key.len() + retained_bytes(item))
            .sum(),
        _ => 0,
    };
    size_of::<Value>() + own
}

/// `convert(text)`, unless its result, measured by mapping each character first, would be too
/// large.
fn cased<I: Iterator<Item = char>>(
    text: &str,
    map: fn(char) -> I,
    convert: fn(&str) -> String,
) -> Result<String, MethodError> {
    check_text_len(text.chars().flat_map(map).map(char::len_utf8).sum())?;
    Ok(convert(text))
}

fn text_too_large() -> MethodError {
    MethodError::Invalid(TEXT_TOO_LARGE.to_owned())
}

fn check_text_len(len: usize) -> Result<(), MethodError> {
    match len > MAX_TEXT_BYTES {
        true => Err(text_too_large()),
        false => Ok(()),
    }
}

/// The length of `text.replace(from, to)`, or `None` past `usize`. An empty `from` matches
/// before every character and at the end.
fn replaced_len(text: &str, from: &str, to: &str) -> Option<usize> {
    let count = match from.is_empty() {
        true => text.chars().count() + 1,
        false => text.matches(from).count(),
    };
    (text.len() - count * from.len()).checked_add(count.checked_mul(to.len())?)
}

fn integer_arg(value: Option<&Value>) -> i64 {
    value
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_f64().map(|float| float as i64))
        })
        .unwrap_or_default()
}

/// A position counted from the end when negative, as `Array.prototype.at` does.
fn position(index: i64, len: usize) -> Option<usize> {
    usize::try_from(index).ok().or_else(|| {
        usize::try_from(index.unsigned_abs())
            .ok()
            .and_then(|back| len.checked_sub(back))
    })
}

/// `String.prototype.slice` on characters: negative bounds count from the end.
fn slice(text: &str, start: i64, end: Option<i64>) -> String {
    let len = text.chars().count();
    let bound = |index: i64| match usize::try_from(index) {
        Ok(index) => index.min(len),
        Err(_) => len.saturating_sub(usize::try_from(index.unsigned_abs()).unwrap_or(usize::MAX)),
    };
    let (start, end) = (bound(start), end.map_or(len, bound));
    text.chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

/// The character position of the first match, or -1.
fn index_of(text: &str, needle: &str) -> i64 {
    text.find(needle).map_or(NOT_FOUND, |byte| {
        i64::try_from(text[..byte].chars().count()).unwrap_or(NOT_FOUND)
    })
}

fn matches(text: &str, pattern: &str) -> Result<bool, MethodError> {
    let regex = RegexBuilder::new(pattern)
        .size_limit(REGEX_SIZE_LIMIT)
        .dfa_size_limit(REGEX_DFA_SIZE_LIMIT)
        .build()
        .map_err(|error| MethodError::Invalid(format!("{INVALID_PATTERN}: {error}")))?;
    Ok(regex.is_match(text))
}

/// The script's own string that equals `text`, or `null`. A choice holding a token is never
/// returned, so the answer is always text the script wrote.
fn one_of(text: &str, choices: Option<&Value>) -> Value {
    choices
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find(|choice| !choice.contains(is_delimiter) && *choice == text)
        .map_or(Value::Null, |choice| Value::String(choice.to_owned()))
}

#[cfg(test)]
mod tests;
