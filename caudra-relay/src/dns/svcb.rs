//! HTTPS records (RFC 9460) in the narrow form the zone writes, `1 . alpn="h3,h2"`, and the
//! forms hosts return for it. This is no general presentation-format parser: two records compare
//! equal only when they certainly mean the same, so content outside a small grammar reads as
//! unknown, which a plan shows and rewrites.
//!
//! Fields are separated by spaces. The priority is decimal digits, the target `.`, and each param
//! `key`, `key=value` or `key="value"`, with a value of letters, digits and `.:,_/+=-` only.

use std::{
    fmt,
    net::{Ipv4Addr, Ipv6Addr},
    str::FromStr,
};

use super::RecordData;

const MANDATORY: &str = "mandatory";
const ALPN: &str = "alpn";
const NO_DEFAULT_ALPN: &str = "no-default-alpn";
const PORT: &str = "port";
const IPV4_HINT: &str = "ipv4hint";
const IPV6_HINT: &str = "ipv6hint";
const KEYS: [&str; 6] = [MANDATORY, ALPN, NO_DEFAULT_ALPN, PORT, IPV4_HINT, IPV6_HINT];
/// The longest ALPN protocol ID, whose length the wire format holds in one byte.
const MAX_ALPN_ID: usize = 255;
const ROOT: &str = ".";
const FIELD_SEPARATOR: char = ' ';
const LIST_SEPARATOR: char = ',';
const PARAM_SEPARATOR: char = '=';
const QUOTE: char = '"';
/// Characters a value may hold besides ASCII letters and digits.
const VALUE_PUNCTUATION: &str = ".:,_/+=-";

/// Params by key, keys sorted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SvcParams(Vec<(&'static str, ParamValue)>);

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParamValue {
    /// `no-default-alpn`, which takes no value.
    Flag,
    /// `alpn` in its order of preference, or `mandatory` sorted, since the wire format sorts it.
    List(Vec<String>),
    Port(u16),
    Ipv4(Vec<Ipv4Addr>),
    Ipv6(Vec<Ipv6Addr>),
}

impl SvcParams {
    /// Sets `alpn` to the protocol IDs, most preferred first.
    pub fn with_alpn(mut self, ids: &[&str]) -> Self {
        let ids = ids.iter().map(|id| (*id).to_owned()).collect();
        self.insert(ALPN, ParamValue::List(ids));
        self
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Sets the param in key order, and returns whether the key was new.
    fn insert(&mut self, key: &'static str, value: ParamValue) -> bool {
        match self.0.binary_search_by(|(kept, _)| kept.cmp(&key)) {
            Ok(index) => {
                self.0[index].1 = value;
                false
            }
            Err(index) => {
                self.0.insert(index, (key, value));
                true
            }
        }
    }
}

/// Presentation format, every value quoted.
impl fmt::Display for SvcParams {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, (key, value)) in self.0.iter().enumerate() {
            if index > 0 {
                write!(formatter, "{FIELD_SEPARATOR}")?;
            }
            formatter.write_str(key)?;
            let value = match value {
                ParamValue::Flag => continue,
                ParamValue::List(items) => items.join(&LIST_SEPARATOR.to_string()),
                ParamValue::Port(port) => port.to_string(),
                ParamValue::Ipv4(addresses) => joined(addresses),
                ParamValue::Ipv6(addresses) => joined(addresses),
            };
            write!(formatter, "{PARAM_SEPARATOR}{QUOTE}{value}{QUOTE}")?;
        }
        Ok(())
    }
}

/// Reads HTTPS content in the grammar above, `None` for anything else.
pub fn parse_https(content: &str) -> Option<RecordData> {
    let mut fields = content
        .split(FIELD_SEPARATOR)
        .filter(|field| !field.is_empty());
    let priority = fields.next().filter(|field| is_digits(field))?;
    let target = target(fields.next()?)?;
    let mut params = SvcParams::default();
    for field in fields {
        let (key, value) = param(field)?;
        if !params.insert(key, value) {
            return None;
        }
    }
    Some(RecordData::Https {
        priority: priority.parse().ok()?,
        target,
        params,
    })
}

/// `.` only. A named target means another name with or without its final dot, depending on
/// whether the host reads it as relative, so it reads as unknown.
fn target(field: &str) -> Option<String> {
    (field == ROOT).then(|| ROOT.to_owned())
}

fn param(field: &str) -> Option<(&'static str, ParamValue)> {
    let (key, value) = match field.split_once(PARAM_SEPARATOR) {
        Some((key, value)) => (key, Some(unquoted(value)?)),
        None => (field, None),
    };
    let key = KEYS.into_iter().find(|known| *known == key)?;
    let value = match (key, value) {
        (NO_DEFAULT_ALPN, None | Some("")) => ParamValue::Flag,
        (_, None | Some("")) => return None,
        (ALPN, Some(ids)) => {
            let ids = list(ids)?;
            ids.iter()
                .all(|id| id.len() <= MAX_ALPN_ID)
                .then_some(ParamValue::List(ids))?
        }
        (MANDATORY, Some(keys)) => {
            let mut keys = list(keys)?;
            keys.sort();
            let known = keys
                .iter()
                .all(|named| *named != MANDATORY && KEYS.contains(&named.as_str()));
            let unique = keys.windows(2).all(|pair| pair[0] != pair[1]);
            (known && unique).then_some(ParamValue::List(keys))?
        }
        (PORT, Some(port)) if is_digits(port) => ParamValue::Port(port.parse().ok()?),
        (IPV4_HINT, Some(addresses)) => ParamValue::Ipv4(addresses_in(addresses)?),
        (IPV6_HINT, Some(addresses)) => ParamValue::Ipv6(addresses_in(addresses)?),
        _ => return None,
    };
    Some((key, value))
}

/// The value without the pair of quotes that may wrap it whole, when every character is one a
/// value may hold. Only quotes may hold an empty value.
fn unquoted(value: &str) -> Option<&str> {
    let inner = match value.strip_prefix(QUOTE) {
        Some(rest) => rest.strip_suffix(QUOTE)?,
        None if value.is_empty() => return None,
        None => value,
    };
    inner
        .chars()
        .all(|char| char.is_ascii_alphanumeric() || VALUE_PUNCTUATION.contains(char))
        .then_some(inner)
}

/// The comma-separated items, `None` when one is empty.
fn list(value: &str) -> Option<Vec<String>> {
    value
        .split(LIST_SEPARATOR)
        .map(|item| (!item.is_empty()).then(|| item.to_owned()))
        .collect()
}

fn addresses_in<Address: FromStr>(value: &str) -> Option<Vec<Address>> {
    value
        .split(LIST_SEPARATOR)
        .map(|address| address.parse().ok())
        .collect()
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn joined<Item: fmt::Display>(items: &[Item]) -> String {
    items
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(&LIST_SEPARATOR.to_string())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{MAX_ALPN_ID, SvcParams, parse_https};
    use crate::dns::{HTTPS, RecordData};

    const H3_H2: [&str; 2] = ["h3", "h2"];
    const WRITTEN: &str = r#"1 . alpn="h3,h2""#;

    fn written() -> RecordData {
        RecordData::Https {
            priority: 1,
            target: ".".into(),
            params: SvcParams::default().with_alpn(&H3_H2),
        }
    }

    #[test_case(WRITTEN ; "quoted")]
    #[test_case("1 . alpn=h3,h2" ; "unquoted")]
    #[test_case(r#"  1   .  alpn="h3,h2"  "# ; "extra_spaces")]
    fn the_written_record_reads_back_in_every_form_hosts_return(content: &str) {
        assert_eq!(parse_https(content), Some(written()));
        assert_eq!(written().to_string(), WRITTEN);
    }

    #[test_case("1 . port=443 alpn=h3", r#"1 . alpn="h3" port="443""# ; "reordered_keys")]
    #[test_case("1 . alpn=h3 mandatory=port,alpn port=443", "1 . alpn=h3 mandatory=alpn,port port=443" ; "reordered_mandatory")]
    #[test_case(r#"1 . alpn=h3 no-default-alpn="""#, "1 . alpn=h3 no-default-alpn" ; "empty_flag_value")]
    #[test_case("1 . ipv6hint=2001:db8:0::1 ipv4hint=192.0.2.1", "1 . ipv4hint=192.0.2.1 ipv6hint=2001:db8::1" ; "address_hints")]
    fn equivalent_forms_read_alike(first: &str, second: &str) {
        let read = parse_https(first);
        assert!(matches!(read, Some(RecordData::Https { .. })));
        assert_eq!(read, parse_https(second));
        let shown = read.map(|data| data.to_string()).unwrap_or_default();
        assert_eq!(parse_https(&shown), parse_https(second));
    }

    #[test]
    fn alpn_order_is_a_preference() {
        assert_ne!(parse_https("1 . alpn=h3,h2"), parse_https("1 . alpn=h2,h3"));
    }

    #[test_case("1 . alpn=h3;note" ; "comment")]
    #[test_case(r#"1 . al"p"n=h3"# ; "quotes_inside_a_key")]
    #[test_case(r#"1 " " alpn=h3"# ; "quoted_target")]
    #[test_case(r#""1" . alpn=h3"# ; "quoted_priority")]
    #[test_case(r#"1 . "alpn=h3""# ; "quoted_param")]
    #[test_case(r"1 . port=\05243" ; "escape")]
    #[test_case(r"1 . alpn=h3,h\2" ; "escape_in_a_list")]
    #[test_case(r#"1 . alpn="h3"# ; "open_quote")]
    #[test_case("1 . no-default-alpn=" ; "empty_unquoted_flag_value")]
    #[test_case(r#"1 . alpn=h"3""# ; "quotes_inside_a_value")]
    #[test_case("1 . key1=h3,h2" ; "generic_key")]
    #[test_case("1 . ALPN=h3" ; "upper_case_key")]
    #[test_case("1 . ech=AEX+DQ==" ; "ech")]
    #[test_case("1 . color=red" ; "unknown_key")]
    #[test_case("1\t. alpn=h3" ; "tab")]
    #[test_case("1 . alpn=h3 (" ; "parenthesis")]
    #[test_case("1 . alpn=h3 alpn=h2" ; "repeated_key")]
    #[test_case("1 . alpn=h3,,h2" ; "empty_id")]
    #[test_case("1 . alpn" ; "alpn_without_ids")]
    #[test_case(r#"1 . alpn="""# ; "empty_alpn")]
    #[test_case("1 . alpn= " ; "empty_unquoted_value")]
    #[test_case("1 . alpn=h3 mandatory=alpn,alpn" ; "repeated_mandatory_key")]
    #[test_case("1 . mandatory=mandatory" ; "mandatory_naming_itself")]
    #[test_case("1 . no-default-alpn=h3" ; "flag_with_a_value")]
    #[test_case("1 . port=+443" ; "signed_port")]
    #[test_case("1 . port=65536" ; "port_above_u16")]
    #[test_case("1 . ipv4hint=192.0.2.256" ; "bad_address")]
    #[test_case("+1 . alpn=h3" ; "signed_priority")]
    #[test_case("65536 . alpn=h3" ; "priority_above_u16")]
    #[test_case("1 svc.caudra.net alpn=h3" ; "relative_target")]
    #[test_case("1 svc.caudra.net. alpn=h3" ; "absolute_target")]
    #[test_case("0 svc.caudra.net." ; "alias_mode")]
    #[test_case("1" ; "no_target")]
    #[test_case("1 . =h3" ; "empty_key")]
    fn content_outside_the_grammar_is_not_read(content: &str) {
        assert_eq!(parse_https(content), None);
    }

    #[test]
    fn alpn_ids_fit_one_length_byte() {
        let longest = "a".repeat(MAX_ALPN_ID);
        assert!(parse_https(&format!("1 . alpn={longest}")).is_some());
        assert_eq!(parse_https(&format!("1 . alpn={longest}a")), None);
    }

    #[test]
    fn unread_content_is_kept_as_the_host_shows_it() {
        let content = "1 . alpn=h3;note";
        assert_eq!(
            RecordData::parse(HTTPS, content, None),
            RecordData::Other {
                kind: HTTPS.into(),
                content: content.into(),
            }
        );
    }
}
