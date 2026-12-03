//! Field values, and the typed literals that `@type`/`@language` objects stand for.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;

use crate::error::Reason;
use crate::json;

const TYPE_KEY: &str = "@type";
const LANGUAGE_KEY: &str = "@language";
const VALUE_KEY: &str = "@value";
const VECTOR_TYPE: &str = "vector";
const PRIVATE_USE: &str = "x";
const MAX_EXTLANGS: usize = 3;

/// Keys in UTF-8 byte order, which is the order the writer needs.
pub type Fields = BTreeMap<String, Value>;

/// A JSON value with integers and floats kept apart and typed literals made atomic.
///
/// A float is always finite and never `-0.0` once it is part of a record or manifest.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Array(Vec<Value>),
    Object(Fields),
    Literal(Literal),
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            _ => None,
        }
    }

    pub fn to_json(&self) -> String {
        let mut out = String::new();
        json::write_value(&mut out, self);
        out
    }

    /// Checks floats and turns every object with an `@` key into a validated [`Literal`].
    pub(crate) fn normalise(&mut self) -> Result<(), Reason> {
        match self {
            Self::Float(number) if !number.is_finite() => return Err(Reason::NonFiniteFloat),
            Self::Float(number) => *number += 0.0,
            Self::Array(items) => items.iter_mut().try_for_each(Self::normalise)?,
            Self::Object(fields) if fields.keys().any(|key| key.starts_with('@')) => {
                *self = Self::Literal(Literal::from_fields(fields)?);
            }
            Self::Object(fields) => fields.values_mut().try_for_each(Self::normalise)?,
            Self::Null | Self::Bool(_) | Self::Int(_) | Self::String(_) | Self::Literal(_) => {}
        }
        Ok(())
    }
}

/// The order of set members: strings by byte order, then everything else by its canonical text.
pub(crate) fn compare_set_items(left: &Value, right: &Value) -> Ordering {
    match (left, right) {
        (Value::String(left), Value::String(right)) => left.cmp(right),
        (Value::String(_), _) => Ordering::Less,
        (_, Value::String(_)) => Ordering::Greater,
        _ => left.to_json().cmp(&right.to_json()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Datatype {
    Date,
    DateTime,
    Decimal,
    Duration,
}

impl Datatype {
    pub fn name(self) -> &'static str {
        match self {
            Self::Date => "date",
            Self::DateTime => "datetime",
            Self::Decimal => "decimal",
            Self::Duration => "duration",
        }
    }

    fn from_name(name: &str) -> Result<Self, Reason> {
        match name {
            "date" => Ok(Self::Date),
            "datetime" => Ok(Self::DateTime),
            "decimal" => Ok(Self::Decimal),
            "duration" => Ok(Self::Duration),
            VECTOR_TYPE => Err(Reason::VectorValue),
            other => Err(Reason::UnknownDatatype(other.to_owned())),
        }
    }

    fn canonical(self, text: &str) -> Option<String> {
        match self {
            Self::Date => is_date(text).then(|| text.to_owned()),
            Self::DateTime => canonical_datetime(text),
            Self::Decimal => canonical_decimal(text),
            Self::Duration => is_duration(text).then(|| text.to_owned()),
        }
    }
}

impl fmt::Display for Datatype {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tag {
    Type(Datatype),
    Language(String),
}

/// `{"@type":T,"@value":S}` or `{"@language":L,"@value":S}`, validated and in canonical form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Literal {
    tag: Tag,
    value: String,
}

impl Literal {
    /// Validates `value` as a `datatype` and rewrites its safe spellings: `T`, `Z` and `+00:00`
    /// in datetimes, trailing fraction zeros of seconds, the sign of a zero decimal.
    pub fn typed(datatype: Datatype, value: &str) -> Result<Self, Reason> {
        let value = datatype
            .canonical(value)
            .ok_or_else(|| Reason::InvalidLiteral {
                datatype,
                value: value.to_owned(),
            })?;
        Ok(Self {
            tag: Tag::Type(datatype),
            value,
        })
    }

    /// Text in a language, with the BCP 47 tag in its canonical case.
    pub fn language(tag: &str, value: impl Into<String>) -> Result<Self, Reason> {
        let tag = canonical_language_tag(tag)
            .ok_or_else(|| Reason::InvalidLanguageTag(tag.to_owned()))?;
        Ok(Self {
            tag: Tag::Language(tag),
            value: value.into(),
        })
    }

    pub fn tag(&self) -> &Tag {
        &self.tag
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub(crate) fn tag_entry(&self) -> (&'static str, &str) {
        match &self.tag {
            Tag::Type(datatype) => (TYPE_KEY, datatype.name()),
            Tag::Language(language) => (LANGUAGE_KEY, language),
        }
    }

    fn from_fields(fields: &Fields) -> Result<Self, Reason> {
        let text = |key| fields.get(key).and_then(Value::as_str);
        let value = text(VALUE_KEY).filter(|_| fields.len() == 2);
        match (value, text(TYPE_KEY), text(LANGUAGE_KEY)) {
            (Some(value), Some(datatype), None) => {
                Self::typed(Datatype::from_name(datatype)?, value)
            }
            (Some(value), None, Some(language)) => Self::language(language, value),
            _ => Err(Reason::TypedValueShape),
        }
    }
}

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn two_digits(text: &str, max: u32) -> bool {
    text.len() == 2 && digits(text) && text.parse::<u32>().is_ok_and(|value| value <= max)
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `YYYY-MM-DD`, a real day of the proleptic Gregorian calendar.
pub fn is_date(text: &str) -> bool {
    let [year, month, day] = text.splitn(3, '-').collect::<Vec<_>>()[..] else {
        return false;
    };
    if !(year.len() == 4 && digits(year) && two_digits(month, 12) && two_digits(day, 31)) {
        return false;
    }
    let (year, month, day): (u32, u32, u32) = (
        year.parse().unwrap_or_default(),
        month.parse().unwrap_or_default(),
        day.parse().unwrap_or_default(),
    );
    month >= 1 && day >= 1 && day <= days_in_month(year, month)
}

/// `HH:MM:SS[.fraction]` then `Z` or `±HH:MM`, without leap seconds.
fn canonical_time(text: &str) -> Option<String> {
    let split = text.find(['Z', 'z', '+', '-']).unwrap_or(text.len());
    let (clock, offset) = text.split_at(split);
    let offset = match offset {
        "Z" | "z" | "+00:00" => "Z",
        offset
            if offset.len() == 6
                && offset.as_bytes()[3] == b':'
                && two_digits(&offset[1..3], 23)
                && two_digits(&offset[4..], 59) =>
        {
            offset
        }
        _ => return None,
    };
    let (hms, fraction) = clock
        .split_once('.')
        .map_or((clock, None), |(hms, fraction)| (hms, Some(fraction)));
    let [hour, minute, second] = hms.split(':').collect::<Vec<_>>()[..] else {
        return None;
    };
    let valid = two_digits(hour, 23)
        && two_digits(minute, 59)
        && two_digits(second, 59)
        && fraction.is_none_or(digits);
    if !valid {
        return None;
    }
    let fraction = fraction.unwrap_or_default().trim_end_matches('0');
    let dot = if fraction.is_empty() { "" } else { "." };
    Some(format!("{hms}{dot}{fraction}{offset}"))
}

/// RFC 3339 with a mandatory offset.
fn canonical_datetime(text: &str) -> Option<String> {
    let (date, time) = text.split_once(['T', 't'])?;
    is_date(date).then_some(())?;
    Some(format!("{date}T{}", canonical_time(time)?))
}

/// `-?(0|[1-9][0-9]*)(\.[0-9]+)?`. Trailing zeros carry scale and stay; a zero loses its sign.
fn canonical_decimal(text: &str) -> Option<String> {
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = unsigned
        .split_once('.')
        .map_or((unsigned, None), |(whole, fraction)| {
            (whole, Some(fraction))
        });
    let valid = digits(whole) && (whole == "0" || !whole.starts_with('0'));
    if !valid || !fraction.is_none_or(digits) {
        return None;
    }
    let zero = unsigned.bytes().all(|byte| byte == b'0' || byte == b'.');
    Some(if zero { unsigned } else { text }.to_owned())
}

/// ISO 8601 `PnYnMnDTnHnMnS` (each part optional, in order, at least one, a fraction only on
/// seconds) or `PnW` alone.
fn is_duration(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('P') else {
        return false;
    };
    let (date, time) = rest
        .split_once('T')
        .map_or((rest, None), |(date, time)| (date, Some(time)));
    if let Some(weeks) = date.strip_suffix('W') {
        return time.is_none() && digits(weeks);
    }
    let date_parts = duration_parts(date, &['Y', 'M', 'D']);
    let time_parts = time.map_or(Some(0), |time| {
        duration_parts(time, &['H', 'M', 'S']).filter(|count| *count > 0)
    });
    matches!((date_parts, time_parts), (Some(date), Some(time)) if date + time > 0)
}

/// How many `<number><designator>` parts `text` holds, with designators in the given order.
fn duration_parts(mut text: &str, designators: &[char]) -> Option<usize> {
    let mut count = 0;
    let mut next = 0;
    while !text.is_empty() {
        let end = text.find(|ch: char| !ch.is_ascii_digit() && ch != '.')?;
        let (number, rest) = text.split_at(end);
        let designator = rest.chars().next()?;
        next += designators[next..]
            .iter()
            .position(|candidate| *candidate == designator)?
            + 1;
        let (whole, fraction) = number
            .split_once('.')
            .map_or((number, None), |(whole, fraction)| (whole, Some(fraction)));
        if !digits(whole) || fraction.is_some_and(|fraction| designator != 'S' || !digits(fraction))
        {
            return None;
        }
        text = &rest[designator.len_utf8()..];
        count += 1;
    }
    Some(count)
}

/// A well-formed RFC 5646 language tag (grandfathered tags aside) in its canonical case:
/// language lower, script title, region upper.
pub fn canonical_language_tag(tag: &str) -> Option<String> {
    let mut subtags: Vec<String> = tag
        .to_ascii_lowercase()
        .split('-')
        .map(str::to_owned)
        .collect();
    let malformed = |subtag: &String| {
        subtag.is_empty()
            || subtag.len() > 8
            || !subtag.bytes().all(|byte| byte.is_ascii_alphanumeric())
    };
    if subtags.iter().any(malformed) {
        return None;
    }
    let alpha = |subtag: &str| subtag.bytes().all(|byte| byte.is_ascii_alphabetic());
    let numeric = |subtag: &str| subtag.bytes().all(|byte| byte.is_ascii_digit());
    let at = |index: usize, accept: &dyn Fn(&str) -> bool| {
        subtags.get(index).is_some_and(|subtag| accept(subtag))
    };
    let mut index = 0;
    let (mut script, mut region) = (None, None);
    if !at(0, &|subtag| subtag == PRIVATE_USE) {
        if !at(0, &|subtag| alpha(subtag) && subtag.len() >= 2) {
            return None;
        }
        index = 1;
        while subtags[0].len() <= 3
            && index <= MAX_EXTLANGS
            && at(index, &|subtag| subtag.len() == 3 && alpha(subtag))
        {
            index += 1;
        }
        if at(index, &|subtag| subtag.len() == 4 && alpha(subtag)) {
            script = Some(index);
            index += 1;
        }
        if at(index, &|subtag| {
            (subtag.len() == 2 && alpha(subtag)) || (subtag.len() == 3 && numeric(subtag))
        }) {
            region = Some(index);
            index += 1;
        }
        let variants = index;
        while at(index, &|subtag| {
            subtag.len() >= 5 || (subtag.len() == 4 && subtag.as_bytes()[0].is_ascii_digit())
        }) {
            if subtags[variants..index].contains(&subtags[index]) {
                return None;
            }
            index += 1;
        }
        let mut singletons = Vec::new();
        while at(index, &|subtag| subtag.len() == 1 && subtag != PRIVATE_USE) {
            if singletons.contains(&subtags[index]) {
                return None;
            }
            singletons.push(subtags[index].clone());
            index += 1;
            let start = index;
            while at(index, &|subtag| subtag.len() >= 2) {
                index += 1;
            }
            if index == start {
                return None;
            }
        }
    }
    if at(index, &|subtag| subtag == PRIVATE_USE) {
        if index + 1 == subtags.len() {
            return None;
        }
        index = subtags.len();
    }
    if index != subtags.len() {
        return None;
    }
    if let Some(script) = script {
        subtags[script][..1].make_ascii_uppercase();
    }
    if let Some(region) = region {
        subtags[region].make_ascii_uppercase();
    }
    Some(subtags.join("-"))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    fn normalised(input: &str) -> Result<String, Reason> {
        let mut value = json::parse(input).unwrap();
        value.normalise().map(|()| value.to_json())
    }

    fn invalid(datatype: Datatype, value: &str) -> Result<String, Reason> {
        Err(Reason::InvalidLiteral {
            datatype,
            value: value.into(),
        })
    }

    fn ok(text: &str) -> Result<String, Reason> {
        Ok(text.to_owned())
    }

    #[test_case(r#"{"@value":"2024-01-02t03:04:05.500+00:00","@type":"datetime"}"#, ok(r#"{"@type":"datetime","@value":"2024-01-02T03:04:05.5Z"}"#) ; "datetime case fraction and utc")]
    #[test_case(r#"{"@type":"datetime","@value":"2024-01-02T03:04:05.000z"}"#, ok(r#"{"@type":"datetime","@value":"2024-01-02T03:04:05Z"}"#) ; "all zero fraction dropped")]
    #[test_case(r#"{"@type":"datetime","@value":"2024-02-29T23:59:59-05:30"}"#, ok(r#"{"@type":"datetime","@value":"2024-02-29T23:59:59-05:30"}"#) ; "leap day with offset")]
    #[test_case(r#"{"@type":"datetime","@value":"2023-02-29T00:00:00Z"}"#, invalid(Datatype::DateTime, "2023-02-29T00:00:00Z") ; "no leap day in 2023")]
    #[test_case(r#"{"@type":"datetime","@value":"2024-01-02T24:00:00Z"}"#, invalid(Datatype::DateTime, "2024-01-02T24:00:00Z") ; "hour 24")]
    #[test_case(r#"{"@type":"datetime","@value":"2024-01-02T23:59:60Z"}"#, invalid(Datatype::DateTime, "2024-01-02T23:59:60Z") ; "leap second")]
    #[test_case(r#"{"@type":"datetime","@value":"2024-01-02T03:04:05"}"#, invalid(Datatype::DateTime, "2024-01-02T03:04:05") ; "datetime without offset")]
    #[test_case(r#"{"@type":"datetime","@value":"2024-01-02T03:04:05+24:00"}"#, invalid(Datatype::DateTime, "2024-01-02T03:04:05+24:00") ; "offset hour 24")]
    #[test_case(r#"{"@type":"date","@value":"1900-02-29"}"#, invalid(Datatype::Date, "1900-02-29") ; "no leap day in 1900")]
    #[test_case(r#"{"@type":"date","@value":"2000-02-29"}"#, ok(r#"{"@type":"date","@value":"2000-02-29"}"#) ; "leap day in 2000")]
    #[test_case(r#"{"@type":"date","@value":"2024-04-31"}"#, invalid(Datatype::Date, "2024-04-31") ; "april 31")]
    #[test_case(r#"{"@type":"date","@value":"2024-1-02"}"#, invalid(Datatype::Date, "2024-1-02") ; "one digit month")]
    #[test_case(r#"{"@type":"decimal","@value":"12.50"}"#, ok(r#"{"@type":"decimal","@value":"12.50"}"#) ; "decimal keeps scale")]
    #[test_case(r#"{"@type":"decimal","@value":"-0.00"}"#, ok(r#"{"@type":"decimal","@value":"0.00"}"#) ; "negative zero decimal")]
    #[test_case(r#"{"@type":"decimal","@value":"-1.5"}"#, ok(r#"{"@type":"decimal","@value":"-1.5"}"#) ; "negative decimal")]
    #[test_case(r#"{"@type":"decimal","@value":"012.5"}"#, invalid(Datatype::Decimal, "012.5") ; "decimal leading zero")]
    #[test_case(r#"{"@type":"decimal","@value":"1e5"}"#, invalid(Datatype::Decimal, "1e5") ; "decimal exponent")]
    #[test_case(r#"{"@type":"decimal","@value":"1."}"#, invalid(Datatype::Decimal, "1.") ; "decimal empty fraction")]
    #[test_case(r#"{"@type":"duration","@value":"P1Y2M3DT4H5M6.5S"}"#, ok(r#"{"@type":"duration","@value":"P1Y2M3DT4H5M6.5S"}"#) ; "full duration")]
    #[test_case(r#"{"@type":"duration","@value":"P2W"}"#, ok(r#"{"@type":"duration","@value":"P2W"}"#) ; "weeks")]
    #[test_case(r#"{"@type":"duration","@value":"PT"}"#, invalid(Datatype::Duration, "PT") ; "empty time part")]
    #[test_case(r#"{"@type":"duration","@value":"P"}"#, invalid(Datatype::Duration, "P") ; "no parts")]
    #[test_case(r#"{"@type":"duration","@value":"P1D2Y"}"#, invalid(Datatype::Duration, "P1D2Y") ; "parts out of order")]
    #[test_case(r#"{"@type":"duration","@value":"P1.5D"}"#, invalid(Datatype::Duration, "P1.5D") ; "fraction outside seconds")]
    #[test_case(r#"{"@type":"duration","@value":"P1W2D"}"#, invalid(Datatype::Duration, "P1W2D") ; "weeks mixed")]
    #[test_case(r#"{"@type":"duration","@value":"P1é"}"#, invalid(Datatype::Duration, "P1é") ; "multibyte designator")]
    #[test_case(r#"{"@type":"time","@value":"09:30:00"}"#, Err(Reason::UnknownDatatype("time".into())) ; "time is not a value type")]
    #[test_case(r#"{"@type":"vector","@value":"[0.1]"}"#, Err(Reason::VectorValue) ; "vector")]
    #[test_case(r#"{"@language":"EN-latn-gb-1996-u-ca-gregory-X-Private","@value":"colour"}"#, ok(r#"{"@language":"en-Latn-GB-1996-u-ca-gregory-x-private","@value":"colour"}"#) ; "language tag canonical case")]
    #[test_case(r#"{"@language":"zh-yue-HK","@value":"x"}"#, ok(r#"{"@language":"zh-yue-HK","@value":"x"}"#) ; "extended language subtag")]
    #[test_case(r#"{"@language":"de-419","@value":"x"}"#, ok(r#"{"@language":"de-419","@value":"x"}"#) ; "numeric region")]
    #[test_case(r#"{"@language":"x-whatever","@value":"x"}"#, ok(r#"{"@language":"x-whatever","@value":"x"}"#) ; "private use only")]
    #[test_case(r#"{"@language":"en-gb-gb","@value":"x"}"#, Err(Reason::InvalidLanguageTag("en-gb-gb".into())) ; "two regions")]
    #[test_case(r#"{"@language":"e","@value":"x"}"#, Err(Reason::InvalidLanguageTag("e".into())) ; "one letter language")]
    #[test_case(r#"{"@language":"en-a","@value":"x"}"#, Err(Reason::InvalidLanguageTag("en-a".into())) ; "empty extension")]
    #[test_case(r#"{"@language":"en-a-bb-a-cc","@value":"x"}"#, Err(Reason::InvalidLanguageTag("en-a-bb-a-cc".into())) ; "repeated singleton")]
    #[test_case(r#"{"@language":"de-1996-1996","@value":"x"}"#, Err(Reason::InvalidLanguageTag("de-1996-1996".into())) ; "repeated variant")]
    #[test_case(r#"{"@language":"en-x","@value":"x"}"#, Err(Reason::InvalidLanguageTag("en-x".into())) ; "empty private use")]
    #[test_case(r#"{"@type":"date"}"#, Err(Reason::TypedValueShape) ; "missing value")]
    #[test_case(r#"{"@value":"x"}"#, Err(Reason::TypedValueShape) ; "missing tag")]
    #[test_case(r#"{"@type":"date","@value":2024}"#, Err(Reason::TypedValueShape) ; "value not a string")]
    #[test_case(r#"{"@type":"date","@language":"en","@value":"2024-01-01"}"#, Err(Reason::TypedValueShape) ; "type and language")]
    #[test_case(r#"{"@type":"date","@value":"2024-01-01","note":"x"}"#, Err(Reason::TypedValueShape) ; "extra key")]
    #[test_case(r#"{"a":[{"b":{"@type":"date","@value":"2024-13-01"}}]}"#, invalid(Datatype::Date, "2024-13-01") ; "nested literal validated")]
    fn typed_values_are_validated_and_canonicalised(input: &str, expected: Result<String, Reason>) {
        assert_eq!(normalised(input), expected);
    }

    #[test_case(f64::NAN ; "nan")]
    #[test_case(f64::INFINITY ; "infinity")]
    fn non_finite_floats_are_refused(number: f64) {
        assert_eq!(
            Value::Float(number).normalise(),
            Err(Reason::NonFiniteFloat)
        );
    }

    #[test]
    fn negative_zero_float_loses_its_sign() {
        let mut value = Value::Float(-0.0);
        value.normalise().unwrap();
        assert_eq!(value.to_json(), "0.0");
    }
}
