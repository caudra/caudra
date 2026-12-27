use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::str::FromStr;

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;
use uuid::Uuid;

use crate::words::DESCRIPTIVE_ID_MAX_LEN;

pub(crate) const ID_BYTES: usize = 16;
pub(crate) const UUID_VERSION_BYTE: usize = 6;
pub(crate) const UUID_VARIANT_BYTE: usize = 8;
const UUID_VERSION_SHIFT: u32 = 4;
const UUID_VARIANT_SHIFT: u32 = 6;
const UUID_V7: u8 = 7;
const UUID_RFC4122_VARIANT: u8 = 2;

/// Lowercase Crockford base32, the TypeID alphabet.
const TYPEID_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
const TYPEID_LEN: usize = 26;
const TYPEID_BITS_PER_CHAR: u32 = 5;
const TYPEID_TOP_SHIFT: u32 = 125;
const TYPEID_CHAR_MASK: u128 = 0b1_1111;
/// 26 characters carry 130 bits, so the first may only hold the top 3 of 128.
const TYPEID_MAX_FIRST_CHAR: u8 = b'7';
const LEGACY_BASE58_MAX_LEN: usize = 22;
/// A SHA-256 digest in unpadded base64url, the form node ids had.
const LEGACY_NODE_LEN: usize = 43;
pub const PREFIX_SEPARATOR: char = '_';
/// The longest body a messaging name may have, without its `peer_` prefix.
pub const MAX_PEER_NAME_BODY: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IdParseError {
    #[error("empty id")]
    Empty,
    #[error("expected a `{expected}_` id, got `{found}`")]
    WrongKind {
        expected: &'static str,
        found: String,
    },
    #[error("id body must be {TYPEID_LEN} lowercase base32 characters")]
    InvalidTypeId,
    #[error("invalid base58 character {0:?} at {1}")]
    InvalidBase58(char, usize),
    #[error("base58 string has a length that cannot decode to whole bytes")]
    InvalidBase58Length,
    #[error("id decoded to {0} bytes, expected {ID_BYTES}")]
    InvalidByteLen(usize),
    #[error(
        "`{body}` is not a `{kind}_` id: expected a lowercase ASCII alphanumeric slug with single hyphens (at most {DESCRIPTIVE_ID_MAX_LEN} bytes)"
    )]
    InvalidSlug { kind: &'static str, body: String },
}

/// What a kind of id is about, spelled as the prefix its ids print with.
pub trait IdKind: 'static {
    const PREFIX: &'static str;
    /// Whether ids of this kind were once bare, so parsing takes a body
    /// without the prefix and the base58 form such ids once had.
    const BARE: bool = true;

    /// The bytes of `s` when it is a spelling ids of this kind had before
    /// they were TypeIDs, other than the bare forms [`Self::BARE`] covers.
    fn legacy_bytes(_s: &str) -> Option<[u8; ID_BYTES]> {
        None
    }
}

macro_rules! id_kinds {
    ($($(#[$doc:meta])* $kind:ident / $alias:ident => $prefix:literal $({ $($legacy:tt)* })?,)+) => {
        $(
            $(#[$doc])*
            #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
            pub enum $kind {}

            impl IdKind for $kind {
                const PREFIX: &'static str = $prefix;
                $($($legacy)*)?
            }

            pub type $alias = Id<$kind>;
        )+

        /// Every prefix an id kind prints with.
        pub const ID_PREFIXES: &[&str] = &[$($prefix),+];
    };
}

id_kinds! {
    /// A session, the root of a conversation or a subagent's.
    Session / SessionId => "ses",
    /// A user prompt and everything the agent did for it: the history group,
    /// ACP's `messageId`, and a turn's `prompt_id`.
    Message / MessageId => "msg",
    /// One history item inside a message group.
    Item / ItemId => "itm",
    /// A client that controls a session.
    Controller / ControllerId => "ctl",
    /// One run of a background job.
    Invocation / InvocationId => "inv",
    /// A background completion event.
    Event / EventId => "evt",
    /// A generation of a background transcript.
    Generation / GenerationId => "gen",
    /// One shell command execution.
    Execution / ExecutionId => "exec",
    /// One run of a script: `code` snippets, hooks' runs.
    ScriptRun / ScriptRunId => "run",
    /// One firing of a hook.
    Firing / FiringId => "fire",
    /// A question or permission request waiting for an answer.
    Request / RequestId => "req",
    /// A compaction of a session's history.
    Compaction / CompactionId => "cmp",
    /// A stashed prompt draft.
    Stash / StashId => "stash",
    /// An operation Caudra tracks by id: a permission state mutation, a
    /// workspace transfer or change, a stop.
    Operation / OperationId => "op",
    /// A permission rule.
    Rule / RuleId => "rule",
    /// A sandbox record.
    Sandbox / SandboxId => "sbx",
    /// An integration connection.
    Connection / ConnectionId => "conn",
    /// The holder of a lease.
    Owner / OwnerId => "own",
    /// A kanban board card.
    Card / CardId => "card",
    /// A kanban board lane.
    Lane / LaneId => "lane",
    /// A tool call Caudra minted itself.
    Call / CallId => "call",
    /// A messaging name the hub pinned to a machine.
    Agent / AgentId => "agt",
    /// A hub ingress token, which machines outside every session post mail with.
    MailToken / MailTokenId => "mtk",
    /// A structured request one agent makes of another.
    Commission / CommissionId => "com",
    /// A durable cursor an ingress token reads the hub's mail events through.
    Subscription / SubscriptionId => "sub",
    /// An interactive OAuth sign-in to an MCP server.
    SignIn / SignInId => "sgn",
    /// A shell variable or secret the hub keeps to lend its nodes.
    LentVariable / LentVariableId => "env",
    /// A skill, system prompt profile or command the hub keeps to assign its
    /// nodes.
    LibraryEntry / LibraryEntryId => "lib",
    /// An installed app: its namespace, state and run ledger.
    App / AppId => "app",
    /// One call of an app's tool.
    AppRun / AppRunId => "aprun",
    /// A computer: a microVM `caudra serve` starts from an OCI image.
    Computer / ComputerId => "pc" {
        const BARE: bool = false;
    },
    /// A space: projects and things that belong together, with their limits.
    Space / SpaceId => "spc" {
        const BARE: bool = false;
    },
    /// A firewall profile the hub keeps and assigns the computers of the machines it manages.
    HubFirewallProfile / HubFirewallProfileId => "fwp" {
        const BARE: bool = false;
    },
    /// A link node or hub, named by the first bytes of the SHA-256 of its
    /// Ed25519 key. Before, its id was that whole digest in base64url.
    Node / NodeId => "node" {
        const BARE: bool = false;

        fn legacy_bytes(s: &str) -> Option<[u8; ID_BYTES]> {
            if s.len() != LEGACY_NODE_LEN {
                return None;
            }
            let digest = BASE64_URL_SAFE_NO_PAD.decode(s).ok()?;
            digest.get(..ID_BYTES)?.try_into().ok()
        }
    },
}

/// A unique id: time-ordered UUIDv7 bytes that print as `<prefix>_<TypeID>`,
/// for example `ses_01jcz6vq8hf3t9xw2y5kbn4m7a`.
///
/// The body is the [TypeID](https://github.com/jetify-com/typeid) encoding:
/// 26 lowercase Crockford base32 characters, so the string sorts in the order
/// the bytes do. Storage keeps the 16 bytes; the prefix comes from the kind.
///
/// Parsing also takes a bare TypeID body and the bare base58 form ids had
/// before they were prefixed, since old transcripts, resume commands, and
/// clients still hold those. A prefix of another kind is refused.
///
/// Ids compare by their bytes, which is the order this process generated
/// them in, so "after a message" is `id > message`.
pub struct Id<K: IdKind>([u8; ID_BYTES], PhantomData<fn() -> K>);

impl<K: IdKind> Id<K> {
    #[allow(clippy::disallowed_methods)]
    pub fn generate() -> Self {
        Self::from_bytes(Uuid::now_v7().into_bytes())
    }

    pub fn as_bytes(&self) -> &[u8; ID_BYTES] {
        &self.0
    }

    pub const fn from_bytes(bytes: [u8; ID_BYTES]) -> Self {
        Self(bytes, PhantomData)
    }

    /// The same bytes as an id of another kind, for a value one kind mints
    /// and another reuses.
    pub fn cast<Other: IdKind>(self) -> Id<Other> {
        Id::from_bytes(self.0)
    }

    /// The UNIX millisecond the id was generated at, when it is a UUIDv7.
    pub fn created_ms(&self) -> Option<u64> {
        let bytes = &self.0;
        if bytes[UUID_VERSION_BYTE] >> UUID_VERSION_SHIFT != UUID_V7
            || bytes[UUID_VARIANT_BYTE] >> UUID_VARIANT_SHIFT != UUID_RFC4122_VARIANT
        {
            return None;
        }
        let timestamp = u64::from_be_bytes([
            0, 0, bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5],
        ]);
        (timestamp != 0).then_some(timestamp)
    }

    /// The body without the prefix.
    pub fn body(&self) -> String {
        encode_typeid(&self.0)
    }

    /// The base58 spelling ids had before they were prefixed, for names an
    /// older build must still recognise, such as lock files.
    pub fn legacy_base58(&self) -> String {
        bs58::encode(&self.0).into_string()
    }
}

impl<K: IdKind> Clone for Id<K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<K: IdKind> Copy for Id<K> {}

impl<K: IdKind> PartialEq for Id<K> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<K: IdKind> Eq for Id<K> {}

impl<K: IdKind> PartialOrd for Id<K> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<K: IdKind> Ord for Id<K> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.cmp(&other.0)
    }
}

impl<K: IdKind> Hash for Id<K> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl<K: IdKind> fmt::Debug for Id<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Id({self})")
    }
}

impl<K: IdKind> fmt::Display for Id<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{PREFIX_SEPARATOR}{}", K::PREFIX, self.body())
    }
}

impl<K: IdKind> FromStr for Id<K> {
    type Err = IdParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Some(bytes) = K::legacy_bytes(s) {
            return Ok(Self::from_bytes(bytes));
        }
        if K::BARE {
            return parse_bytes(K::PREFIX, s).map(Self::from_bytes);
        }
        let body = strip_kind_prefix(K::PREFIX, s)?;
        if body.len() == s.len() {
            return Err(IdParseError::WrongKind {
                expected: K::PREFIX,
                found: s.to_owned(),
            });
        }
        decode_typeid(body).map(Self::from_bytes)
    }
}

impl<K: IdKind> Serialize for Id<K> {
    fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        ser.collect_str(self)
    }
}

impl<'de, K: IdKind> Deserialize<'de> for Id<K> {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let s = String::deserialize(de)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// The body of `s` once its prefix, when it has one, is `prefix`.
pub fn strip_kind_prefix<'a>(prefix: &'static str, s: &'a str) -> Result<&'a str, IdParseError> {
    if s.is_empty() {
        return Err(IdParseError::Empty);
    }
    match s.split_once(PREFIX_SEPARATOR) {
        Some((found, body)) if found == prefix => Ok(body),
        Some(_) => Err(IdParseError::WrongKind {
            expected: prefix,
            found: s.to_string(),
        }),
        None => Ok(s),
    }
}

/// The bytes of an id of the kind `prefix` names, in any spelling it ever had.
pub fn parse_bytes(prefix: &'static str, s: &str) -> Result<[u8; ID_BYTES], IdParseError> {
    let body = strip_kind_prefix(prefix, s)?;
    if body.len() == s.len() && body.len() <= LEGACY_BASE58_MAX_LEN {
        return decode_base58(body);
    }
    decode_typeid(body)
}

/// The canonical spelling of an id of the kind `prefix` names, for a stored
/// string that may still be bare.
pub fn canonical(prefix: &'static str, s: &str) -> Result<String, IdParseError> {
    let bytes = parse_bytes(prefix, s)?;
    Ok(format!(
        "{prefix}{PREFIX_SEPARATOR}{}",
        encode_typeid(&bytes)
    ))
}

/// `s` spelled as the id of kind `K` it names, for one a client, a command
/// line or an old record may give in a legacy form. Anything else comes back
/// verbatim, so a lookup by it finds nothing.
pub fn canonical_id<K: IdKind>(s: &str) -> String {
    s.parse::<Id<K>>()
        .map_or_else(|_| s.to_owned(), |id| id.to_string())
}

/// Reads a string as [`canonical_id`] spells it, for a stored field that may
/// hold an id of kind `K` in a legacy form.
pub fn deserialize_canonical<'de, K: IdKind, D: Deserializer<'de>>(
    de: D,
) -> Result<String, D::Error> {
    Ok(canonical_id::<K>(&String::deserialize(de)?))
}

/// What a kind of readable id is about, and the bodies its ids may have.
pub trait SlugKind: 'static {
    const PREFIX: &'static str;
    /// Whether ids of this kind were once bare, so parsing takes a body without the prefix and
    /// the legacy id such ids once were.
    const BARE: bool = true;

    /// The canonical spelling of `body`, when an id of this kind may have
    /// it: a slug, or kept verbatim the bare legacy id such ids once were.
    fn canonical_body(body: &str) -> Option<String> {
        (is_slug(body) || (Self::BARE && parse_bytes(Self::PREFIX, body).is_ok()))
            .then(|| body.to_owned())
    }
}

macro_rules! slug_kinds {
    ($($(#[$doc:meta])* $kind:ident / $alias:ident,)+) => {
        $(
            $(#[$doc])*
            #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
            pub enum $kind {}

            pub type $alias = SlugId<$kind>;
        )+
    };
}

slug_kinds! {
    /// A subagent or background job: `tsk_find-the-callers`.
    Task / TaskId,
    /// A saved tool output: `out_cargo-test`.
    Output / OutputId,
    /// A message between peer sessions: `pmsg_quiet-amber-otter`.
    PeerMessage / PeerMessageId,
    /// A tab of the built-in browser: `tab_github-pulls`.
    BrowserTab / BrowserTabId,
    /// A goal the browser driver pursues over several steps, which a later call resumes:
    /// `brn_sign-in-staging`.
    BrowserRun / BrowserRunId,
    /// A goal the decision engine pursues on a computer's desktop over several steps, which a
    /// later call resumes: `crn_save-hello`.
    ComputerRun / ComputerRunId,
    /// A session's messaging name: `peer_fix-login-bug`.
    PeerName / PeerNameId,
}

impl SlugKind for Task {
    const PREFIX: &'static str = "tsk";
}

impl SlugKind for BrowserTab {
    const PREFIX: &'static str = "tab";
    const BARE: bool = false;
}

impl SlugKind for BrowserRun {
    const PREFIX: &'static str = "brn";
    const BARE: bool = false;
}

impl SlugKind for ComputerRun {
    const PREFIX: &'static str = "crn";
    const BARE: bool = false;
}

impl SlugKind for PeerMessage {
    const PREFIX: &'static str = "pmsg";
}

impl SlugKind for PeerName {
    const PREFIX: &'static str = "peer";

    /// A slug of at most [`MAX_PEER_NAME_BODY`] bytes. Bare input is what a
    /// person types, so it gains the prefix.
    fn canonical_body(body: &str) -> Option<String> {
        (is_slug(body) && body.len() <= MAX_PEER_NAME_BODY).then(|| body.to_owned())
    }
}

impl SlugKind for Output {
    const PREFIX: &'static str = "out";

    /// A slug, or a legacy base58 id spelled exactly as it was minted.
    fn canonical_body(body: &str) -> Option<String> {
        let legacy =
            || decode_base58(body).is_ok_and(|bytes| bs58::encode(bytes).into_string() == body);
        (is_slug(body) || legacy()).then(|| body.to_owned())
    }
}

/// A readable id: its kind's prefix before a slug body, such as
/// `tsk_find-the-callers`.
///
/// Parsing also takes the bare body ids had before they were prefixed, since
/// old transcripts, models and command lines still use it. A prefix of
/// another kind is refused.
pub struct SlugId<K: SlugKind>(String, PhantomData<fn() -> K>);

impl<K: SlugKind> SlugId<K> {
    pub fn from_body(body: &str) -> Result<Self, IdParseError> {
        let body = K::canonical_body(body).ok_or_else(|| IdParseError::InvalidSlug {
            kind: K::PREFIX,
            body: body.to_owned(),
        })?;
        Ok(Self(
            format!("{}{PREFIX_SEPARATOR}{body}", K::PREFIX),
            PhantomData,
        ))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn body(&self) -> &str {
        &self.0[K::PREFIX.len() + PREFIX_SEPARATOR.len_utf8()..]
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

/// `s` spelled as the readable id of kind `K` it names, for one a model, a
/// client or an old record may give bare. Anything else comes back verbatim,
/// so a lookup by it finds nothing.
pub fn canonical_slug<K: SlugKind>(s: &str) -> String {
    s.parse::<SlugId<K>>()
        .map_or_else(|_| s.to_owned(), SlugId::into_string)
}

impl<K: SlugKind> Clone for SlugId<K> {
    fn clone(&self) -> Self {
        Self(self.0.clone(), PhantomData)
    }
}

impl<K: SlugKind> PartialEq for SlugId<K> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<K: SlugKind> Eq for SlugId<K> {}

impl<K: SlugKind> PartialOrd for SlugId<K> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<K: SlugKind> Ord for SlugId<K> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.cmp(&other.0)
    }
}

impl<K: SlugKind> Hash for SlugId<K> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl<K: SlugKind> fmt::Debug for SlugId<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SlugId({})", self.0)
    }
}

impl<K: SlugKind> fmt::Display for SlugId<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<K: SlugKind> FromStr for SlugId<K> {
    type Err = IdParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let body = strip_kind_prefix(K::PREFIX, s)?;
        if !K::BARE && body.len() == s.len() {
            return Err(IdParseError::WrongKind {
                expected: K::PREFIX,
                found: s.to_owned(),
            });
        }
        Self::from_body(body)
    }
}

impl<K: SlugKind> Serialize for SlugId<K> {
    fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        ser.serialize_str(&self.0)
    }
}

impl<'de, K: SlugKind> Deserialize<'de> for SlugId<K> {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let s = String::deserialize(de)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// Lowercase ASCII alphanumeric words joined by single hyphens, short enough
/// for a descriptive id.
fn is_slug(body: &str) -> bool {
    !body.is_empty()
        && body.len() <= DESCRIPTIVE_ID_MAX_LEN
        && body.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

fn encode_typeid(bytes: &[u8; ID_BYTES]) -> String {
    let value = u128::from_be_bytes(*bytes);
    (0..TYPEID_LEN as u32)
        .map(|index| {
            let shift = TYPEID_TOP_SHIFT - index * TYPEID_BITS_PER_CHAR;
            TYPEID_ALPHABET[((value >> shift) & TYPEID_CHAR_MASK) as usize] as char
        })
        .collect()
}

fn decode_typeid(body: &str) -> Result<[u8; ID_BYTES], IdParseError> {
    let chars = body.as_bytes();
    if chars.len() != TYPEID_LEN || chars[0] > TYPEID_MAX_FIRST_CHAR {
        return Err(IdParseError::InvalidTypeId);
    }
    let value = chars.iter().try_fold(0u128, |value, &char| {
        let digit = TYPEID_ALPHABET
            .iter()
            .position(|&candidate| candidate == char)
            .ok_or(IdParseError::InvalidTypeId)?;
        Ok((value << TYPEID_BITS_PER_CHAR) | digit as u128)
    })?;
    Ok(value.to_be_bytes())
}

fn decode_base58(s: &str) -> Result<[u8; ID_BYTES], IdParseError> {
    let bytes = bs58::decode(s).into_vec().map_err(|e| match e {
        bs58::decode::Error::InvalidCharacter { character, index } => {
            IdParseError::InvalidBase58(character, index)
        }
        bs58::decode::Error::NonAsciiCharacter { index } => {
            IdParseError::InvalidBase58('\u{FFFD}', index)
        }
        _ => IdParseError::InvalidBase58Length,
    })?;
    bytes
        .try_into()
        .map_err(|bytes: Vec<u8>| IdParseError::InvalidByteLen(bytes.len()))
}

/// A reference to a session as provided at an application boundary (ACP,
/// session resume, SDK mode).
///
/// Preserves the caller's exact string verbatim (a client that stored a bare
/// legacy id keeps receiving updates for it) so wire echo and client
/// correlation hold. The parsed [`SessionId`] is cached so [`id`](Self::id)
/// is infallible. Canonical when self-generated via [`from_id`](Self::from_id).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionRef {
    id: SessionId,
    raw: String,
}

impl SessionRef {
    pub fn from_id(id: SessionId) -> Self {
        Self {
            id,
            raw: id.to_string(),
        }
    }

    pub fn generate() -> Self {
        Self::from_id(SessionId::generate())
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }

    pub fn id(&self) -> SessionId {
        self.id
    }
}

impl From<SessionId> for SessionRef {
    fn from(id: SessionId) -> Self {
        Self::from_id(id)
    }
}

impl fmt::Display for SessionRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl FromStr for SessionRef {
    type Err = IdParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let id = s.parse::<SessionId>()?;
        Ok(Self {
            id,
            raw: s.to_string(),
        })
    }
}

impl<'de> Deserialize<'de> for SessionRef {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let s = String::deserialize(de)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

impl Serialize for SessionRef {
    fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        ser.serialize_str(&self.raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_case::test_case;

    /// Enough to generate many ids within one millisecond, where only the
    /// generator's counter keeps them in order.
    const MONOTONIC_SAMPLES: usize = 10_000;
    const NOT_MONOTONIC: &str = "ids generated in sequence must sort in that sequence";
    const NOT_LEXICAL: &str = "the string form must sort in the order the bytes do";
    const PREFIXED_LEN: usize = "ses_".len() + TYPEID_LEN;

    fn uuid_bytes(uuid: &str) -> [u8; ID_BYTES] {
        Uuid::parse_str(uuid).unwrap().into_bytes()
    }

    #[test]
    fn generate_is_v7() {
        let id = SessionId::generate();
        let uuid = Uuid::from_bytes(id.0);
        assert_eq!(uuid.get_version(), Some(uuid::Version::SortRand));
    }

    /// A change record is selected by comparing its id with a message's, which
    /// holds only while ids generated in one process never go backwards.
    #[test]
    fn generate_is_strictly_increasing() {
        let ids: Vec<SessionId> = (0..MONOTONIC_SAMPLES)
            .map(|_| SessionId::generate())
            .collect();
        assert!(
            ids.windows(2).all(|pair| pair[0] < pair[1]),
            "{NOT_MONOTONIC}"
        );
        assert!(
            ids.windows(2)
                .all(|pair| pair[0].to_string() < pair[1].to_string()),
            "{NOT_LEXICAL}"
        );
    }

    #[test]
    fn a_generated_id_knows_when_it_was_made() {
        let before = jiff::Timestamp::now().as_millisecond();
        let created = SessionId::generate().created_ms().unwrap();
        assert!(created as i64 >= before);
    }

    #[test_case(UUID_VERSION_BYTE ; "not_v7")]
    #[test_case(UUID_VARIANT_BYTE ; "not_rfc4122")]
    fn a_non_v7_id_has_no_creation_time(byte: usize) {
        let mut bytes = *SessionId::generate().as_bytes();
        bytes[byte] = 0;
        assert_eq!(SessionId::from_bytes(bytes).created_ms(), None);
    }

    #[test_case("00000000-0000-0000-0000-000000000000", "00000000000000000000000000" ; "nil")]
    #[test_case("00000000-0000-0000-0000-000000000001", "00000000000000000000000001" ; "one")]
    #[test_case("00000000-0000-0000-0000-00000000000a", "0000000000000000000000000a" ; "ten")]
    #[test_case("00000000-0000-0000-0000-000000000010", "0000000000000000000000000g" ; "sixteen")]
    #[test_case("00000000-0000-0000-0000-000000000020", "00000000000000000000000010" ; "thirty_two")]
    #[test_case("ffffffff-ffff-ffff-ffff-ffffffffffff", "7zzzzzzzzzzzzzzzzzzzzzzzzz" ; "max")]
    #[test_case("01890a5d-ac96-774b-bcce-b302099a8057", "01h455vb4pex5vsknk084sn02q" ; "uuid_v7")]
    fn matches_the_typeid_spec_vectors(uuid: &str, body: &str) {
        let id = SessionId::from_bytes(uuid_bytes(uuid));
        assert_eq!(id.to_string(), format!("ses_{body}"));
        assert_eq!(format!("ses_{body}").parse::<SessionId>().unwrap(), id);
    }

    #[test]
    fn prints_with_its_kind_prefix() {
        let id = MessageId::generate();
        let printed = id.to_string();
        assert_eq!(printed.len(), "msg_".len() + TYPEID_LEN);
        assert!(printed.starts_with("msg_"));
        assert_eq!(printed.parse::<MessageId>().unwrap(), id);
    }

    #[test]
    fn parses_a_bare_typeid_body() {
        let id = SessionId::generate();
        assert_eq!(id.body().parse::<SessionId>().unwrap(), id);
    }

    #[test_case([0; ID_BYTES] ; "all zero bytes")]
    #[test_case([0, 0, 0, 0, 0, 0, 0x70, 0, 0x80, 0, 0, 0, 0, 0, 0, 1] ; "leading zero bytes")]
    #[test_case(*SessionId::generate().as_bytes() ; "generated")]
    fn parses_legacy_base58(bytes: [u8; ID_BYTES]) {
        let id = SessionId::from_bytes(bytes);
        assert_eq!(id.legacy_base58().parse::<SessionId>().unwrap(), id);
    }

    #[test]
    fn canonical_rewrites_a_legacy_id() {
        let id = SessionId::generate();
        assert_eq!(
            canonical("ses", &id.legacy_base58()).unwrap(),
            id.to_string()
        );
        assert_eq!(canonical("ses", &id.to_string()).unwrap(), id.to_string());
    }

    #[test]
    fn refuses_another_kinds_prefix() {
        let printed = MessageId::generate().to_string();
        assert_eq!(
            printed.parse::<SessionId>(),
            Err(IdParseError::WrongKind {
                expected: "ses",
                found: printed,
            })
        );
    }

    #[test_case("01965087-4c71-7f00-8000-000000000000")]
    #[test_case("019650874c717f008000000000000000")]
    #[test_case("ses_8zzzzzzzzzzzzzzzzzzzzzzzzz" ; "typeid overflow")]
    #[test_case("ses_01H455VB4PEX5VSKNK084SN02Q" ; "uppercase typeid")]
    #[test_case("ses_01h455vb4pex5vsknk084sn02" ; "short typeid")]
    #[test_case("ses_" ; "empty body")]
    fn rejects_malformed(s: &str) {
        assert!(s.parse::<SessionId>().is_err());
    }

    #[test_case("" => matches Err(IdParseError::Empty))]
    #[test_case("O" => matches Err(IdParseError::InvalidBase58('O', 0)))]
    #[test_case("2j87v4grC" => matches Err(IdParseError::InvalidByteLen(_)))]
    fn rejects_bad(s: &str) -> Result<SessionId, IdParseError> {
        s.parse()
    }

    #[test]
    fn serde_is_the_prefixed_string() {
        let id = SessionId::generate();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, format!("\"{id}\""));
        assert_eq!(json.len(), PREFIXED_LEN + 2);
        let back: SessionId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);
    }

    #[test]
    fn ref_round_trips_through_its_string_form() {
        let session_ref = SessionRef::generate();
        assert_eq!(
            session_ref.as_str().parse::<SessionRef>().unwrap(),
            session_ref
        );
    }

    #[test]
    fn ref_echoes_a_legacy_id_verbatim() {
        let id = SessionId::generate();
        let session_ref: SessionRef = id.legacy_base58().parse().unwrap();
        assert_eq!(session_ref.as_str(), id.legacy_base58());
        assert_eq!(session_ref.id(), id);
    }

    #[test]
    fn ref_from_id_is_canonical() {
        let id = SessionId::generate();
        let session_ref = SessionRef::from(id);
        assert_eq!(session_ref.as_str(), id.to_string());
        assert_eq!(session_ref.id(), id);
    }

    #[test]
    fn cast_keeps_the_bytes() {
        let message = MessageId::generate();
        assert_eq!(message.cast::<Item>().as_bytes(), message.as_bytes());
    }

    const LEGACY_NODE: &str = "aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo0";
    const NODE: &str = "node_38phrs88j1p40fz73ewyzqpehv";

    #[test_case(LEGACY_NODE ; "legacy_fingerprint")]
    #[test_case(NODE ; "prefixed")]
    fn a_node_id_reads_its_legacy_fingerprint_as_its_first_bytes(raw: &str) {
        let id: NodeId = raw.parse().unwrap();
        assert_eq!(id.to_string(), NODE);
        assert_eq!(serde_json::from_value::<NodeId>(raw.into()).unwrap(), id);
        assert_eq!(serde_json::to_value(id).unwrap(), NODE);
    }

    #[test_case("ses_38phrs88j1p40fz73ewyzqpehv" ; "foreign_prefix")]
    #[test_case("38phrs88j1p40fz73ewyzqpehv" ; "bare_typeid")]
    #[test_case("aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo!" ; "legacy_bad_character")]
    #[test_case("aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo1" ; "legacy_trailing_bits")]
    #[test_case("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" ; "legacy_repeated_trailing_bits")]
    #[test_case("aLRxlCJBsQD_nG7nv3s6O5meCw9QWEyLt6OaKRAMFo" ; "legacy_short")]
    #[test_case("laptop" ; "label")]
    #[test_case("node_" ; "empty_body")]
    fn a_node_id_refuses(raw: &str) {
        assert!(raw.parse::<NodeId>().is_err());
    }

    #[test_case(LEGACY_NODE, NODE ; "legacy")]
    #[test_case("self", "self" ; "unparseable")]
    fn canonical_id_spells_what_it_can(raw: &str, expected: &str) {
        assert_eq!(canonical_id::<Node>(raw), expected);
    }

    const TASK_SLUG: &str = "find-the-callers";
    const LEGACY_OUTPUT: &str = "CNK1hV6GWoysH3KQMm5wv";

    #[test_case("tsk_find-the-callers" ; "prefixed")]
    #[test_case(TASK_SLUG ; "bare")]
    fn a_task_id_reads_with_or_without_its_prefix(raw: &str) {
        let id: TaskId = raw.parse().unwrap();
        assert_eq!(id.as_str(), format!("tsk_{TASK_SLUG}"));
        assert_eq!(id.body(), TASK_SLUG);
        assert_eq!(serde_json::from_value::<TaskId>(raw.into()).unwrap(), id);
        assert_eq!(serde_json::to_value(&id).unwrap(), id.as_str());
    }

    #[test_case("out_find-the-callers" ; "foreign_prefix")]
    #[test_case("toolu_01abc" ; "unknown_prefix")]
    #[test_case("tsk_Find-the-callers" ; "uppercase")]
    #[test_case("tsk_find--callers" ; "double_hyphen")]
    #[test_case("tsk_" ; "empty_body")]
    #[test_case("" ; "empty")]
    fn a_task_id_refuses(raw: &str) {
        assert!(raw.parse::<TaskId>().is_err());
    }

    #[test_case("tab_github-pulls", Ok("github-pulls") ; "prefixed")]
    #[test_case("github-pulls", Err(IdParseError::WrongKind { expected: "tab", found: "github-pulls".to_owned() }) ; "bare")]
    #[test_case("tsk_github-pulls", Err(IdParseError::WrongKind { expected: "tab", found: "tsk_github-pulls".to_owned() }) ; "foreign_prefix")]
    #[test_case("tab_0123456789abcdef0123456789ABCDEF", Err(IdParseError::InvalidSlug { kind: "tab", body: "0123456789abcdef0123456789ABCDEF".to_owned() }) ; "chromium_target")]
    fn a_tab_id_needs_its_prefix(raw: &str, body: Result<&str, IdParseError>) {
        assert_eq!(
            raw.parse::<BrowserTabId>().map(|id| id.body().to_owned()),
            body.map(str::to_owned)
        );
    }

    #[test_case("brn_sign-in-staging", Ok("sign-in-staging") ; "prefixed")]
    #[test_case("sign-in-staging", Err(IdParseError::WrongKind { expected: "brn", found: "sign-in-staging".to_owned() }) ; "bare")]
    #[test_case("tab_sign-in-staging", Err(IdParseError::WrongKind { expected: "brn", found: "tab_sign-in-staging".to_owned() }) ; "foreign_prefix")]
    fn a_run_id_needs_its_prefix(raw: &str, body: Result<&str, IdParseError>) {
        assert_eq!(
            raw.parse::<BrowserRunId>().map(|id| id.body().to_owned()),
            body.map(str::to_owned)
        );
    }

    const PEER_NAME: &str = "peer_fix-login-bug";

    #[test_case("fix-login-bug" ; "bare")]
    #[test_case(PEER_NAME ; "prefixed")]
    fn a_peer_name_reads_with_or_without_its_prefix(raw: &str) {
        let name: PeerNameId = raw.parse().unwrap();
        assert_eq!(name.as_str(), PEER_NAME);
        assert_eq!(name.as_str().parse::<PeerNameId>().unwrap(), name);
    }

    #[test]
    fn a_peer_name_refuses_another_kinds_prefix() {
        assert_eq!(
            "tsk_fix-login-bug".parse::<PeerNameId>(),
            Err(IdParseError::WrongKind {
                expected: "peer",
                found: "tsk_fix-login-bug".to_owned(),
            })
        );
    }

    #[test_case(0, true ; "at_bound")]
    #[test_case(1, false ; "above_bound")]
    fn a_peer_name_body_holds_at_most_its_bound(extra: usize, valid: bool) {
        let body = "a".repeat(MAX_PEER_NAME_BODY + extra);
        assert_eq!(body.parse::<PeerNameId>().is_ok(), valid);
        assert_eq!(format!("peer_{body}").parse::<PeerNameId>().is_ok(), valid);
    }

    #[test_case("" ; "empty")]
    #[test_case("peer_" ; "empty_body")]
    #[test_case("a--b" ; "double_hyphen")]
    #[test_case("-ab" ; "leading_hyphen")]
    #[test_case("Fix" ; "uppercase")]
    fn a_peer_name_refuses(raw: &str) {
        assert!(raw.parse::<PeerNameId>().is_err());
    }

    #[test_case(0, true ; "at_bound")]
    #[test_case(1, false ; "above_bound")]
    fn a_slug_body_holds_at_most_the_descriptive_length(extra: usize, valid: bool) {
        let body = "a".repeat(DESCRIPTIVE_ID_MAX_LEN + extra);
        assert_eq!(TaskId::from_body(&body).is_ok(), valid);
    }

    #[test_case(LEGACY_OUTPUT, true ; "legacy_base58")]
    #[test_case("1CNK1hV6GWoysH3KQMm5wv", false ; "legacy_extra_zero")]
    fn an_output_id_keeps_a_legacy_body_spelled_as_minted(body: &str, valid: bool) {
        let parsed = body.parse::<OutputId>();
        assert_eq!(parsed.is_ok(), valid);
        if let Ok(id) = parsed {
            assert_eq!(id.as_str(), format!("out_{LEGACY_OUTPUT}"));
        }
    }

    #[test_case("tsk_find-the-callers", "tsk_find-the-callers" ; "prefixed")]
    #[test_case(TASK_SLUG, "tsk_find-the-callers" ; "bare")]
    #[test_case("toolu_01abc", "toolu_01abc" ; "unparseable")]
    fn canonical_slug_spells_what_it_can(raw: &str, expected: &str) {
        assert_eq!(canonical_slug::<Task>(raw), expected);
    }
}
