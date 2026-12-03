//! The strict JSON reader and the canonical JSON writer.
//!
//! Hand-written rather than serde_json: the reader keeps integers and floats apart as the text
//! wrote them, refuses duplicate keys and numbers it would round, and the writer owns the
//! escaping and the key order.

use std::fmt::Write;

use crate::error::Reason;
use crate::value::{Fields, Value};

pub(crate) const MAX_DEPTH: usize = 64;

/// The column of the error counts characters, and a position inside a multibyte character
/// reports that character.
#[derive(Debug, PartialEq)]
pub(crate) struct SyntaxError {
    pub column: usize,
    pub reason: Reason,
}

pub(crate) fn parse(text: &str) -> Result<Value, SyntaxError> {
    let mut parser = Parser {
        text,
        bytes: text.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    let value = parser.value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(parser.error(Reason::TrailingCharacters));
    }
    Ok(value)
}

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn error(&self, reason: Reason) -> SyntaxError {
        let pos = self.pos.min(self.bytes.len());
        let starts = self.bytes[..pos]
            .iter()
            .filter(|byte| !is_continuation(**byte))
            .count();
        let at_boundary = self
            .bytes
            .get(pos)
            .is_none_or(|byte| !is_continuation(*byte));
        SyntaxError {
            column: starts + usize::from(at_boundary),
            reason,
        }
    }

    fn error_at(&mut self, pos: usize, reason: Reason) -> SyntaxError {
        self.pos = pos;
        self.error(reason)
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b' ' | b'\t') = self.peek() {
            self.pos += 1;
        }
    }

    fn keyword(&mut self, word: &str, value: Value) -> Result<Value, SyntaxError> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err(self.error(Reason::InvalidKeyword))
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, SyntaxError> {
        if depth > MAX_DEPTH {
            return Err(self.error(Reason::TooDeep));
        }
        match self.peek() {
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => self.string().map(Value::String),
            Some(b't') => self.keyword("true", Value::Bool(true)),
            Some(b'f') => self.keyword("false", Value::Bool(false)),
            Some(b'n') => self.keyword("null", Value::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(b'N' | b'I') => Err(self.error(Reason::NotANumber)),
            Some(_) => Err(self.error(Reason::UnexpectedCharacter)),
            None => Err(self.error(Reason::UnexpectedEnd)),
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, SyntaxError> {
        self.pos += 1;
        let mut fields = Fields::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Value::Object(fields));
        }
        loop {
            self.skip_ws();
            let key_pos = self.pos;
            if self.peek() != Some(b'"') {
                return Err(self.error(Reason::Expected("a string key")));
            }
            let key = self.string()?;
            if fields.contains_key(&key) {
                return Err(self.error_at(key_pos, Reason::DuplicateKey(key)));
            }
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(self.error(Reason::Expected("':'")));
            }
            self.pos += 1;
            self.skip_ws();
            let value = self.value(depth + 1)?;
            fields.insert(key, value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Value::Object(fields));
                }
                _ => return Err(self.error(Reason::Expected("',' or '}'"))),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Value, SyntaxError> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Value::Array(items));
        }
        loop {
            self.skip_ws();
            items.push(self.value(depth + 1)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Value::Array(items));
                }
                _ => return Err(self.error(Reason::Expected("',' or ']'"))),
            }
        }
    }

    fn string(&mut self) -> Result<String, SyntaxError> {
        self.pos += 1;
        let mut out = String::new();
        loop {
            let run_start = self.pos;
            while let Some(byte) = self.peek() {
                if byte == b'"' || byte == b'\\' || byte < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            out.push_str(&self.text[run_start..self.pos]);
            match self.peek() {
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => out.push(self.escape()?),
                Some(_) => return Err(self.error(Reason::RawControl)),
                None => return Err(self.error(Reason::UnterminatedString)),
            }
        }
    }

    fn escape(&mut self) -> Result<char, SyntaxError> {
        let start = self.pos;
        self.pos += 1;
        let escape = self.peek();
        self.pos += 1;
        Ok(match escape {
            Some(b'"') => '"',
            Some(b'\\') => '\\',
            Some(b'/') => '/',
            Some(b'b') => '\u{8}',
            Some(b'f') => '\u{c}',
            Some(b'n') => '\n',
            Some(b'r') => '\r',
            Some(b't') => '\t',
            Some(b'u') => self.unicode_escape()?,
            _ => return Err(self.error_at(start, Reason::InvalidEscape)),
        })
    }

    fn hex4(&mut self) -> Result<u32, SyntaxError> {
        let digits = self
            .bytes
            .get(self.pos..self.pos + 4)
            .filter(|digits| digits.iter().all(u8::is_ascii_hexdigit))
            .ok_or_else(|| self.error(Reason::BadUnicodeEscape))?;
        let code = digits.iter().fold(0, |code, digit| {
            code * 16 + char::from(*digit).to_digit(16).unwrap_or_default()
        });
        self.pos += 4;
        Ok(code)
    }

    fn unicode_escape(&mut self) -> Result<char, SyntaxError> {
        let high = self.hex4()?;
        let code = if (0xD800..0xDC00).contains(&high) {
            if !self.bytes[self.pos..].starts_with(b"\\u") {
                return Err(self.error(Reason::LoneSurrogate));
            }
            self.pos += 2;
            let low = self.hex4()?;
            if !(0xDC00..0xE000).contains(&low) {
                return Err(self.error(Reason::LoneSurrogate));
            }
            0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00)
        } else {
            high
        };
        char::from_u32(code).ok_or_else(|| self.error(Reason::LoneSurrogate))
    }

    fn digits(&mut self) -> usize {
        let start = self.pos;
        while let Some(b'0'..=b'9') = self.peek() {
            self.pos += 1;
        }
        self.pos - start
    }

    fn number(&mut self) -> Result<Value, SyntaxError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let int_start = self.pos;
        let int_digits = self.digits();
        if int_digits == 0 || (int_digits > 1 && self.bytes[int_start] == b'0') {
            return Err(self.error(Reason::InvalidNumber));
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            self.pos += 1;
            is_float = true;
            if self.digits() == 0 {
                return Err(self.error(Reason::InvalidNumber));
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.pos += 1;
            is_float = true;
            if let Some(b'+' | b'-') = self.peek() {
                self.pos += 1;
            }
            if self.digits() == 0 {
                return Err(self.error(Reason::InvalidNumber));
            }
        }
        let text = &self.text[start..self.pos];
        if !is_float {
            return text
                .parse()
                .map(Value::Int)
                .map_err(|_| self.error_at(start, Reason::IntegerOutOfRange));
        }
        let value: f64 = text
            .parse()
            .map_err(|_| self.error_at(start, Reason::InvalidNumber))?;
        if !value.is_finite() {
            return Err(self.error_at(start, Reason::FloatOverflow));
        }
        let mantissa = text.split(['e', 'E']).next().unwrap_or_default();
        if value == 0.0 && mantissa.bytes().any(|byte| matches!(byte, b'1'..=b'9')) {
            return Err(self.error_at(start, Reason::FloatUnderflow));
        }
        Ok(Value::Float(value + 0.0))
    }
}

fn is_continuation(byte: u8) -> bool {
    byte & 0xC0 == 0x80
}

pub(crate) fn write_value(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Int(number) => {
            let _ = write!(out, "{number}");
        }
        Value::Float(number) => out.push_str(ryu::Buffer::new().format_finite(*number)),
        Value::String(text) => write_string(out, text),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_value(out, item);
            }
            out.push(']');
        }
        Value::Object(fields) => {
            out.push('{');
            write_fields(out, fields, false);
            out.push('}');
        }
        Value::Literal(literal) => {
            let (key, tag) = literal.tag_entry();
            out.push_str("{\"");
            out.push_str(key);
            out.push_str("\":");
            write_string(out, tag);
            out.push_str(",\"@value\":");
            write_string(out, literal.value());
            out.push('}');
        }
    }
}

/// Writes `"key":value` pairs in key order, each preceded by a comma when `leading_comma` holds
/// and otherwise only between pairs.
pub(crate) fn write_fields(out: &mut String, fields: &Fields, leading_comma: bool) {
    for (index, (key, value)) in fields.iter().enumerate() {
        if leading_comma || index > 0 {
            out.push(',');
        }
        write_string(out, key);
        out.push(':');
        write_value(out, value);
    }
}

pub(crate) fn write_string(out: &mut String, text: &str) {
    out.push('"');
    let mut run_start = 0;
    for (index, byte) in text.bytes().enumerate() {
        let escape = match byte {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0x08 => "\\b",
            0x0c => "\\f",
            0..0x20 => "",
            _ => continue,
        };
        out.push_str(&text[run_start..index]);
        if escape.is_empty() {
            let _ = write!(out, "\\u{byte:04x}");
        } else {
            out.push_str(escape);
        }
        run_start = index + 1;
    }
    out.push_str(&text[run_start..]);
    out.push('"');
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    fn canonical(text: &str) -> String {
        let mut out = String::new();
        write_value(&mut out, &parse(text).unwrap());
        out
    }

    #[test_case("1", "1" ; "integer")]
    #[test_case("-0", "0" ; "negative zero integer")]
    #[test_case("1.0", "1.0" ; "float stays a float")]
    #[test_case("-0.0", "0.0" ; "negative zero float")]
    #[test_case("-0e5", "0.0" ; "negative zero with exponent")]
    #[test_case("1.50", "1.5" ; "trailing fraction zero")]
    #[test_case("1E2", "100.0" ; "upper case exponent")]
    #[test_case("1e300", "1e300" ; "large float")]
    #[test_case("1e-7", "1e-7" ; "small float")]
    #[test_case("12345678901234567", "12345678901234567" ; "integer beyond f64 precision")]
    #[test_case("-9223372036854775808", "-9223372036854775808" ; "i64 minimum")]
    fn numbers_canonicalise(input: &str, expected: &str) {
        assert_eq!(canonical(input), expected);
    }

    #[test_case(r#""\u00e9""#, "\"é\"" ; "non ascii unescaped")]
    #[test_case(r#""\/""#, "\"/\"" ; "solidus unescaped")]
    #[test_case(r#""\u0001""#, "\"\\u0001\"" ; "control as lowercase u escape")]
    #[test_case(r#""\u001F""#, "\"\\u001f\"" ; "upper case hex lowered")]
    #[test_case(r#""\b\f\n\r\t""#, r#""\b\f\n\r\t""# ; "short escapes kept")]
    #[test_case(r#""\"\\""#, r#""\"\\""# ; "quote and backslash")]
    #[test_case(r#""\ud83d\ude00""#, "\"😀\"" ; "surrogate pair joined")]
    #[test_case("\"\u{7f}\u{2028}\"", "\"\u{7f}\u{2028}\"" ; "del and line separator raw")]
    fn strings_use_minimal_escapes(input: &str, expected: &str) {
        assert_eq!(canonical(input), expected);
    }

    #[test_case(r#"{"b":1,"a":{"d":2,"c":3}}"#, r#"{"a":{"c":3,"d":2},"b":1}"# ; "keys sorted at every level")]
    #[test_case(r#"{"é":1,"z":2,"Z":3}"#, r#"{"Z":3,"z":2,"é":1}"# ; "keys in utf8 byte order")]
    #[test_case(" [ 1 ,\t2 ] ", "[1,2]" ; "whitespace dropped")]
    fn structure_canonicalises(input: &str, expected: &str) {
        assert_eq!(canonical(input), expected);
    }

    #[test_case(r#"{"a":1,"a":2}"#, Reason::DuplicateKey("a".into()) ; "duplicate key")]
    #[test_case("99999999999999999999", Reason::IntegerOutOfRange ; "integer beyond i64")]
    #[test_case("1e400", Reason::FloatOverflow ; "float overflow")]
    #[test_case("1e-400", Reason::FloatUnderflow ; "float underflow")]
    #[test_case("NaN", Reason::NotANumber ; "nan")]
    #[test_case("Infinity", Reason::NotANumber ; "infinity")]
    #[test_case(r#""\ud800""#, Reason::LoneSurrogate ; "lone high surrogate")]
    #[test_case(r#""\udc00""#, Reason::LoneSurrogate ; "lone low surrogate")]
    #[test_case(r#""\ud800\u0041""#, Reason::LoneSurrogate ; "high surrogate without low")]
    #[test_case(r#""\u+041""#, Reason::BadUnicodeEscape ; "signed hex")]
    #[test_case(r#""\u04""#, Reason::BadUnicodeEscape ; "short unicode escape")]
    #[test_case(r#""\x""#, Reason::InvalidEscape ; "unknown escape")]
    #[test_case("\"a\tb\"", Reason::RawControl ; "raw tab in string")]
    #[test_case("\"abc", Reason::UnterminatedString ; "unterminated")]
    #[test_case("01", Reason::InvalidNumber ; "leading zero")]
    #[test_case("1.", Reason::InvalidNumber ; "empty fraction")]
    #[test_case("tru", Reason::InvalidKeyword ; "truncated keyword")]
    #[test_case("{} x", Reason::TrailingCharacters ; "trailing text")]
    #[test_case("[1 2]", Reason::Expected("',' or ']'") ; "missing comma")]
    #[test_case("{1:2}", Reason::Expected("a string key") ; "non string key")]
    fn rejects_what_would_lose_data(input: &str, reason: Reason) {
        assert_eq!(parse(input).unwrap_err().reason, reason);
    }

    #[test]
    fn nesting_is_bounded() {
        let deep = format!("{}{}", "[".repeat(MAX_DEPTH + 2), "]".repeat(MAX_DEPTH + 2));
        assert_eq!(parse(&deep).unwrap_err().reason, Reason::TooDeep);
    }

    #[test_case("{\"é\":1, \"é\":2}", 9 ; "duplicate key after a multibyte key")]
    #[test_case("\"\\é\"", 2 ; "invalid escape before a multibyte character")]
    #[test_case("\"é\\u00\"", 5 ; "short unicode escape after a multibyte character")]
    #[test_case("[\"日本\", 1e400]", 8 ; "overflow after multibyte text")]
    fn error_columns_count_characters(input: &str, column: usize) {
        assert_eq!(parse(input).unwrap_err().column, column);
    }
}
