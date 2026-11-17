//! The secret label in front of a device's name. A device answers only at
//! `<label>.<name>.<location>.<device zone>`, while its certificate names
//! `*.<name>.<location>.<device zone>`, so certificate transparency logs never show a reachable
//! address. The relay keeps only the label's hash.

use std::{
    borrow::Cow,
    fmt::{self, Debug, Formatter, Write},
    str,
};

use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use thiserror::Error;

const LABEL_BYTES: usize = 16;
/// 128 bits in RFC 4648 base32 without padding.
pub const LABEL_CHARS: usize = 26;
const BASE32_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
const BITS_PER_CHAR: usize = 5;
const CHAR_MASK: u16 = 0b1_1111;
/// The bits of the last character past the 128 the label holds, zero in a canonical label.
const LAST_CHAR_PADDING: usize = 0b11;
const HASH_CHARS: usize = 64;
const WILDCARD_PREFIX: &str = "*.";
const NAME_HYPHEN: u8 = b'-';
/// What a log line shows in place of a device label.
pub const REDACTED_LABEL: &str = "<label>";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum LabelError {
    #[error("no randomness for a device label")]
    Random,
    #[error("a device label is {LABEL_CHARS} lowercase base32 characters")]
    Malformed,
    #[error("a device label hash is {HASH_CHARS} lowercase hex digits")]
    MalformedHash,
}

/// 128 random bits as 26 lowercase base32 characters. Its `Debug` never shows it, so it stays
/// out of logs.
#[derive(Clone, PartialEq, Eq)]
pub struct Label(String);

impl Label {
    pub fn generate() -> Result<Self, LabelError> {
        let mut bytes = [0; LABEL_BYTES];
        SystemRandom::new()
            .fill(&mut bytes)
            .map_err(|_| LabelError::Random)?;
        Ok(Self(base32(&bytes)))
    }

    /// Takes only the canonical encoding of 128 bits, so one label has one spelling.
    pub fn parse(text: &str) -> Result<Self, LabelError> {
        let alphabet_index = |byte: u8| BASE32_ALPHABET.iter().position(|&known| known == byte);
        let canonical = text.len() == LABEL_CHARS
            && text.bytes().all(|byte| alphabet_index(byte).is_some())
            && text
                .bytes()
                .last()
                .and_then(alphabet_index)
                .is_some_and(|last| last & LAST_CHAR_PADDING == 0);
        canonical
            .then(|| Self(text.to_owned()))
            .ok_or(LabelError::Malformed)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn hash(&self) -> LabelHash {
        LabelHash(hex(digest(&SHA256, self.0.as_bytes()).as_ref()))
    }

    /// `<label>.<host>`, the address a device answers at below its `host`.
    pub fn address(&self, host: &str) -> String {
        format!("{}.{host}", self.0)
    }
}

impl Debug for Label {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("Label(..)")
    }
}

/// The SHA-256 of a label's characters, as lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LabelHash(String);

impl LabelHash {
    pub fn parse(text: &str) -> Result<Self, LabelError> {
        let valid = text.len() == HASH_CHARS
            && text
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        valid
            .then(|| Self(text.to_owned()))
            .ok_or(LabelError::MalformedHash)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `label` hashes to this, in time that does not depend on where they differ.
    pub fn matches(&self, label: &str) -> bool {
        let presented = hex(digest(&SHA256, label.as_bytes()).as_ref());
        presented.as_bytes().ct_eq(self.0.as_bytes()).into()
    }
}

impl TryFrom<String> for LabelHash {
    type Error = LabelError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text)
    }
}

impl From<LabelHash> for String {
    fn from(hash: LabelHash) -> Self {
        hash.0
    }
}

/// `*.<host>`, the only name a device certificate holds.
pub fn wildcard(host: &str) -> String {
    format!("{WILDCARD_PREFIX}{host}")
}

/// `text` with every part that could be a device label, in any case, replaced by
/// [`REDACTED_LABEL`], for a log line that shows an address or a Host field. A part is a run
/// of the characters a DNS name holds.
pub fn redact(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut redacted = String::new();
    let mut copied = 0;
    let mut start = 0;
    while start < bytes.len() {
        let end = bytes[start..]
            .iter()
            .position(|&byte| !is_name_byte(byte))
            .map_or(bytes.len(), |length| start + length);
        let part = &bytes[start..end];
        if part.len() == LABEL_CHARS
            && str::from_utf8(&part.to_ascii_lowercase())
                .is_ok_and(|part| Label::parse(part).is_ok())
        {
            redacted.push_str(&text[copied..start]);
            redacted.push_str(REDACTED_LABEL);
            copied = end;
        }
        start = end + 1;
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    redacted.push_str(&text[copied..]);
    Cow::Owned(redacted)
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == NAME_HYPHEN
}

fn base32(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(LABEL_CHARS);
    let mut buffer: u16 = 0;
    let mut buffered = 0;
    for &byte in bytes {
        buffer = buffer << 8 | u16::from(byte);
        buffered += 8;
        while buffered >= BITS_PER_CHAR {
            buffered -= BITS_PER_CHAR;
            text.push(char::from(
                BASE32_ALPHABET[usize::from(buffer >> buffered & CHAR_MASK)],
            ));
        }
    }
    if buffered > 0 {
        text.push(char::from(
            BASE32_ALPHABET[usize::from(buffer << (BITS_PER_CHAR - buffered) & CHAR_MASK)],
        ));
    }
    text
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(HASH_CHARS), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{LABEL_CHARS, Label, LabelError, LabelHash, base32, redact, wildcard};

    /// RFC 4648 base32 of sixteen 0xff bytes, lowercase and unpadded.
    const ALL_ONES: &str = "777777777777777777777777777";
    const ALL_ONES_LABEL: &str = "77777777777777777777777774";
    const ZEROS_LABEL: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaa";
    /// SHA-256 of [`ZEROS_LABEL`].
    const ZEROS_HASH: &str = "9976d549a25115dab4e36d0c1fb8f31cb07da87dd83275977360eb7dc09e88de";
    const HOST: &str = "quiet-otter-7f3k.eu.d.caudra.net";

    #[test_case(b"f", "my" ; "rfc_4648_one_byte")]
    #[test_case(b"foobar", "mzxw6ytboi" ; "rfc_4648_six_bytes")]
    #[test_case(&[0xff; 16], ALL_ONES_LABEL ; "sixteen_bytes")]
    fn base32_matches_rfc_4648_lowercase_unpadded(bytes: &[u8], text: &str) {
        assert_eq!(base32(bytes), text);
    }

    #[test]
    fn a_generated_label_is_26_canonical_characters_and_parses() {
        let label = Label::generate().unwrap();
        assert_eq!(label.as_str().len(), LABEL_CHARS);
        assert_eq!(Label::parse(label.as_str()), Ok(label.clone()));
        assert_ne!(Label::generate().unwrap(), label);
    }

    #[test_case(ZEROS_LABEL, true ; "zeros")]
    #[test_case(ALL_ONES_LABEL, true ; "ones")]
    #[test_case("77777777777777777777777777", false ; "padding_bits_set")]
    #[test_case(&ALL_ONES[..25], false ; "too_short")]
    #[test_case(ALL_ONES, false ; "too_long")]
    #[test_case("AAAAAAAAAAAAAAAAAAAAAAAAAA", false ; "upper_case")]
    #[test_case("aaaaaaaaaaaaaaaaaaaaaaaaa1", false ; "outside_the_alphabet")]
    #[test_case("", false ; "empty")]
    fn parse_takes_only_canonical_labels(text: &str, valid: bool) {
        let expected = if valid {
            Ok(Label(text.to_owned()))
        } else {
            Err(LabelError::Malformed)
        };
        assert_eq!(Label::parse(text), expected);
    }

    #[test]
    fn the_hash_is_the_hex_sha256_of_the_characters() {
        let hash = Label::parse(ZEROS_LABEL).unwrap().hash();
        assert_eq!(hash.as_str(), ZEROS_HASH);
        assert_eq!(LabelHash::parse(ZEROS_HASH), Ok(hash.clone()));
        assert!(hash.matches(ZEROS_LABEL));
        assert!(!hash.matches(ALL_ONES_LABEL));
        assert!(!hash.matches(""));
    }

    #[test_case(&ZEROS_HASH[1..] ; "short")]
    #[test_case(&ZEROS_HASH.to_uppercase() ; "upper_case")]
    #[test_case(&ZEROS_HASH.replace('a', "g") ; "not_hex")]
    fn a_malformed_hash_is_refused(text: &str) {
        assert_eq!(LabelHash::parse(text), Err(LabelError::MalformedHash));
        assert!(serde_json::from_value::<LabelHash>(text.into()).is_err());
    }

    #[test]
    fn the_hash_serializes_as_its_hex_string() {
        let hash = LabelHash::parse(ZEROS_HASH).unwrap();
        let json = serde_json::to_value(&hash).unwrap();
        assert_eq!(json, ZEROS_HASH);
        assert_eq!(serde_json::from_value::<LabelHash>(json).unwrap(), hash);
    }

    #[test]
    fn addresses_put_the_label_or_the_wildcard_before_the_host() {
        let label = Label::parse(ZEROS_LABEL).unwrap();
        assert_eq!(label.address(HOST), format!("{ZEROS_LABEL}.{HOST}"));
        assert_eq!(wildcard(HOST), format!("*.{HOST}"));
    }

    #[test_case("https://aaaaaaaaaaaaaaaaaaaaaaaaaa.quiet-otter-7f3k.eu.d.caudra.net/x", "https://<label>.quiet-otter-7f3k.eu.d.caudra.net/x" ; "url")]
    #[test_case("AAAAAAAAAAAAAAAAAAAAAAAAAA.quiet-otter-7f3k.eu.d.caudra.net:443", "<label>.quiet-otter-7f3k.eu.d.caudra.net:443" ; "upper_case_host_field")]
    #[test_case("feed: aaaaaaaaaaaaaaaaaaaaaaaaaa.a.test 77777777777777777777777774.b.test", "feed: <label>.a.test <label>.b.test" ; "two_labels")]
    #[test_case("quiet-otter-7f3k.eu.d.caudra.net", "quiet-otter-7f3k.eu.d.caudra.net" ; "bare_name")]
    #[test_case("x-aaaaaaaaaaaaaaaaaaaaaaaaaa.test", "x-aaaaaaaaaaaaaaaaaaaaaaaaaa.test" ; "longer_part")]
    #[test_case("ä.aaaaaaaaaaaaaaaaaaaaaaaaaa.é", "ä.<label>.é" ; "beside_multibyte_characters")]
    fn redact_hides_every_part_that_could_be_a_label(text: &str, redacted: &str) {
        assert_eq!(redact(text), redacted);
    }

    #[test]
    fn debug_never_shows_the_label() {
        let label = Label::parse(ZEROS_LABEL).unwrap();
        assert!(!format!("{label:?}").contains(ZEROS_LABEL));
    }
}
