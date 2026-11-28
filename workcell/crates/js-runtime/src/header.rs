//! Reads `export const <variable> = <literal>;` from the top of a script without running it.

use std::iter::Peekable;
use std::ops::Range;
use std::str::Chars;
use std::time::{Duration, Instant};

use serde_json::{Map, Number, Value};
use workcell_syntax_runtime::{Grammar, Node, ParseOptions, SyntaxError, SyntaxRuntime};

use crate::Location;

/// Bounds a parse of untrusted source well above what a 64 KiB script takes on a loaded host.
const PARSE_DEADLINE: Duration = Duration::from_secs(1);
/// The fields the reader looks up by name, the only ones the syntax guest checks against native
/// tree-sitter.
const LOOKED_UP_FIELDS: &[&str] = &[
    "argument",
    "declaration",
    "key",
    "kind",
    "name",
    "operator",
    "value",
];
const MAX_DEPTH: usize = 64;
const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;
const MAX_CODE_POINT: u32 = 0x10_FFFF;
const HEX_RADIX: u32 = 16;
const OCTAL_RADIX: u32 = 8;
const BINARY_RADIX: u32 = 2;
const DECIMAL_RADIX: u32 = 10;
const HEX_ESCAPE_DIGITS: usize = 2;
const UNICODE_ESCAPE_DIGITS: usize = 4;
const RADIX_PREFIX_BYTES: usize = 2;
const NUMERIC_SEPARATOR: char = '_';
const BIGINT_SUFFIX: char = 'n';
const FLOAT_MARKERS: [char; 3] = ['.', 'e', 'E'];
const PROTO_KEY: &str = "__proto__";
const NON_FINITE_NAMES: [&str; 2] = ["NaN", "Infinity"];
const NEGATION: &str = "-";
const LINE_BREAK: char = '\n';
const EXPORT_KEYWORD: &str = "export";
const BLANK: char = ' ';
const FOUND_STRING: &str = "a string";
const FOUND_INTEGER: &str = "an integer";
const FOUND_FLOAT: &str = "a float";
const FOUND_BOOL: &str = "a boolean";
const FOUND_NULL: &str = "null";
const FOUND_HOLE: &str = "an array hole";
const FOUND_PROTO: &str = "a `__proto__` key, which sets the prototype";
const FOUND_BIGINT: &str = "a BigInt";
const FOUND_LEGACY_OCTAL: &str = "a legacy octal literal";
const FOUND_UNSAFE_INTEGER: &str = "an integer beyond 2^53 - 1";
const FOUND_MALFORMED_NUMBER: &str = "a malformed number";
const FOUND_OCTAL_ESCAPE: &str = "a legacy octal escape";
const FOUND_MALFORMED_ESCAPE: &str = "a malformed escape";
const FOUND_LONE_SURROGATE: &str = "a lone surrogate";

/// A scalar literal a header may hold. Arrays and objects of accepted literals are always accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarKind {
    String,
    /// A number written without a fraction or exponent, within `±(2^53 - 1)`.
    Integer,
    /// A number written with a fraction or exponent.
    Float,
    Bool,
    Null,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HeaderError {
    /// The sandboxed parser trapped, ran past its deadline, refused the source or returned output
    /// that failed validation, so the header is never read.
    #[error("the TypeScript parser failed: {0}")]
    Parser(#[from] SyntaxError),
    #[error("the header does not parse ({location})")]
    Parse { location: Location },
    #[error("the first statement does not export the header as a const")]
    NotFirst,
    #[error("the header holds {found}, which is not an accepted literal ({location})")]
    NonLiteral { found: String, location: Location },
    #[error("the header holds a number that is not finite ({location})")]
    NonFinite { location: Location },
    #[error("the header holds the key {key:?} twice ({location})")]
    DuplicateKey { key: String, location: Location },
    #[error("the header nests deeper than {MAX_DEPTH} levels ({location})")]
    TooDeep { location: Location },
}

/// A script's header: its value, and where the `export` keyword that declares it sits.
#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    pub value: Value,
    /// Byte range of the header's `export` keyword in the source.
    pub export: Range<usize>,
}

impl Header {
    /// `source` with the header's `export` keyword blanked, so it runs as the body of an async
    /// function with every line and column where it was.
    pub fn body(&self, source: &str) -> String {
        let mut body = source.to_owned();
        body.replace_range(
            self.export.clone(),
            &BLANK.to_string().repeat(self.export.len()),
        );
        body
    }
}

/// Reads the header without running the script: the first statement, after comments, a hashbang
/// and directives such as `"use strict"`, must be `export const <variable> = <literal>;`, built
/// from `scalars`, arrays and objects, optionally typed and wrapped in `as` or `satisfies`. Syntax
/// errors after the header are left to [`crate::Image::check_syntax`].
pub fn parse_header(
    source: &str,
    variable: &str,
    scalars: &[ScalarKind],
) -> Result<Header, HeaderError> {
    let runtime = SyntaxRuntime::shared()?;
    let options = ParseOptions {
        deadline: Some(Instant::now() + PARSE_DEADLINE),
        fields: Some(LOOKED_UP_FIELDS),
        ..ParseOptions::default()
    };
    let tree = runtime.parse(Grammar::TypeScript, source.as_bytes(), &options)?;
    let reader = Reader { source, scalars };
    let root = tree.root_node();
    let mut cursor = root.walk();
    let statement = root
        .named_children(&mut cursor)
        .find(|node| !reader.is_preamble(*node))
        .ok_or(HeaderError::NotFirst)?;
    if statement.has_error() {
        return Err(HeaderError::Parse {
            location: reader.location(first_error(statement)),
        });
    }
    let value = reader
        .header_value(statement, variable)
        .ok_or(HeaderError::NotFirst)?;
    let export = statement
        .child(0)
        .filter(|keyword| keyword.kind() == EXPORT_KEYWORD)
        .ok_or(HeaderError::NotFirst)?
        .byte_range();
    Ok(Header {
        value: reader.literal(value, 0)?,
        export,
    })
}

struct Reader<'a> {
    source: &'a str,
    scalars: &'a [ScalarKind],
}

impl<'a> Reader<'a> {
    fn text(&self, node: Node<'_>) -> &'a str {
        &self.source[node.byte_range()]
    }

    fn location(&self, node: Node<'_>) -> Location {
        let start = node.start_byte();
        let line_start = self.source[..start]
            .rfind(LINE_BREAK)
            .map_or(0, |index| index + 1);
        let column = self.source[line_start..start].chars().count() + 1;
        Location {
            line: u32::try_from(node.start_position().row + 1).unwrap_or(u32::MAX),
            column: u32::try_from(column).unwrap_or(u32::MAX),
        }
    }

    fn accepts(&self, kind: ScalarKind) -> bool {
        self.scalars.contains(&kind)
    }

    fn is_preamble(&self, node: Node<'_>) -> bool {
        match node.kind() {
            "comment" | "hash_bang_line" => true,
            "expression_statement" => node
                .named_child(0)
                .is_some_and(|expression| expression.kind() == "string"),
            _ => false,
        }
    }

    fn header_value<'tree>(&self, statement: Node<'tree>, variable: &str) -> Option<Node<'tree>> {
        if statement.kind() != "export_statement" {
            return None;
        }
        let declaration = statement.child_by_field_name("declaration")?;
        let constant = declaration.kind() == "lexical_declaration"
            && declaration.child_by_field_name("kind")?.kind() == "const";
        if !constant {
            return None;
        }
        let mut cursor = declaration.walk();
        let mut declarators = declaration
            .named_children(&mut cursor)
            .filter(|node| node.kind() == "variable_declarator");
        let declarator = declarators.next()?;
        if declarators.next().is_some() {
            return None;
        }
        let name = declarator.child_by_field_name("name")?;
        if name.kind() != "identifier" || self.text(name) != variable {
            return None;
        }
        declarator.child_by_field_name("value")
    }

    fn non_literal(&self, node: Node<'_>, found: impl Into<String>) -> HeaderError {
        HeaderError::NonLiteral {
            found: found.into(),
            location: self.location(node),
        }
    }

    fn unexpected(&self, node: Node<'_>) -> HeaderError {
        let found = match node.kind() {
            "identifier" => format!("the identifier `{}`", self.text(node)),
            "undefined" => "undefined".to_owned(),
            "spread_element" => "a spread".to_owned(),
            "computed_property_name" => "a computed key".to_owned(),
            "shorthand_property_identifier" => "a shorthand property".to_owned(),
            "method_definition" => "a method".to_owned(),
            "call_expression" | "new_expression" => "a call".to_owned(),
            "template_substitution" => "a template substitution".to_owned(),
            kind => format!("an expression (`{kind}`)"),
        };
        self.non_literal(node, found)
    }

    fn literal(&self, node: Node<'_>, depth: usize) -> Result<Value, HeaderError> {
        if depth > MAX_DEPTH {
            return Err(HeaderError::TooDeep {
                location: self.location(node),
            });
        }
        match node.kind() {
            "as_expression" | "satisfies_expression" => match node.named_child(0) {
                Some(inner) => self.literal(inner, depth + 1),
                None => Err(self.unexpected(node)),
            },
            "object" => self.object(node, depth),
            "array" => self.array(node, depth),
            "string" | "template_string" => self.string(node),
            "number" => self.number(node, node, false),
            "unary_expression" => self.negative(node),
            "true" | "false" if self.accepts(ScalarKind::Bool) => {
                Ok(Value::Bool(node.kind() == "true"))
            }
            "true" | "false" => Err(self.non_literal(node, FOUND_BOOL)),
            "null" if self.accepts(ScalarKind::Null) => Ok(Value::Null),
            "null" => Err(self.non_literal(node, FOUND_NULL)),
            "identifier" if NON_FINITE_NAMES.contains(&self.text(node)) => {
                Err(HeaderError::NonFinite {
                    location: self.location(node),
                })
            }
            _ => Err(self.unexpected(node)),
        }
    }

    fn negative(&self, node: Node<'_>) -> Result<Value, HeaderError> {
        let negated = node
            .child_by_field_name("operator")
            .is_some_and(|operator| self.text(operator) == NEGATION);
        match node.child_by_field_name("argument") {
            Some(argument) if negated && argument.kind() == "number" => {
                self.number(node, argument, true)
            }
            Some(argument)
                if negated
                    && argument.kind() == "identifier"
                    && NON_FINITE_NAMES.contains(&self.text(argument)) =>
            {
                Err(HeaderError::NonFinite {
                    location: self.location(node),
                })
            }
            _ => Err(self.unexpected(node)),
        }
    }

    fn object(&self, node: Node<'_>, depth: usize) -> Result<Value, HeaderError> {
        let mut map = Map::new();
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "comment" => {}
                "pair" => {
                    let (Some(key_node), Some(value)) = (
                        child.child_by_field_name("key"),
                        child.child_by_field_name("value"),
                    ) else {
                        return Err(self.unexpected(child));
                    };
                    let key = match key_node.kind() {
                        "property_identifier" => self.text(key_node).to_owned(),
                        "string" => self.cooked(key_node)?,
                        _ => return Err(self.unexpected(key_node)),
                    };
                    if key == PROTO_KEY {
                        return Err(self.non_literal(key_node, FOUND_PROTO));
                    }
                    if map.contains_key(&key) {
                        return Err(HeaderError::DuplicateKey {
                            key,
                            location: self.location(key_node),
                        });
                    }
                    let value = self.literal(value, depth + 1)?;
                    map.insert(key, value);
                }
                _ => return Err(self.unexpected(child)),
            }
        }
        Ok(Value::Object(map))
    }

    fn array(&self, node: Node<'_>, depth: usize) -> Result<Value, HeaderError> {
        let mut items = Vec::new();
        let mut after_separator = true;
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            match child.kind() {
                "comment" | "[" | "]" => {}
                "," if after_separator => return Err(self.non_literal(child, FOUND_HOLE)),
                "," => after_separator = true,
                _ => {
                    items.push(self.literal(child, depth + 1)?);
                    after_separator = false;
                }
            }
        }
        Ok(Value::Array(items))
    }

    fn string(&self, node: Node<'_>) -> Result<Value, HeaderError> {
        let mut cursor = node.walk();
        if let Some(substitution) = node
            .named_children(&mut cursor)
            .find(|child| child.kind() == "template_substitution")
        {
            return Err(self.unexpected(substitution));
        }
        if !self.accepts(ScalarKind::String) {
            return Err(self.non_literal(node, FOUND_STRING));
        }
        self.cooked(node).map(Value::String)
    }

    /// The value of a string or template literal without substitutions.
    fn cooked(&self, node: Node<'_>) -> Result<String, HeaderError> {
        let text = self.text(node);
        let raw = &text[1..text.len() - 1];
        cook(raw, node.kind() == "template_string").map_err(|found| self.non_literal(node, found))
    }

    /// `node` is where errors point: the minus sign of a negative number, else the number itself.
    fn number(
        &self,
        node: Node<'_>,
        number: Node<'_>,
        negative: bool,
    ) -> Result<Value, HeaderError> {
        let text: String = self
            .text(number)
            .chars()
            .filter(|character| *character != NUMERIC_SEPARATOR)
            .collect();
        if text.ends_with(BIGINT_SUFFIX) {
            return Err(self.non_literal(node, FOUND_BIGINT));
        }
        let (radix, digits) = match text.get(..RADIX_PREFIX_BYTES) {
            Some("0x" | "0X") => (HEX_RADIX, &text[RADIX_PREFIX_BYTES..]),
            Some("0o" | "0O") => (OCTAL_RADIX, &text[RADIX_PREFIX_BYTES..]),
            Some("0b" | "0B") => (BINARY_RADIX, &text[RADIX_PREFIX_BYTES..]),
            _ => (DECIMAL_RADIX, text.as_str()),
        };
        if radix == DECIMAL_RADIX && text.contains(FLOAT_MARKERS) {
            if !self.accepts(ScalarKind::Float) {
                return Err(self.non_literal(node, FOUND_FLOAT));
            }
            let magnitude: f64 = text
                .parse()
                .map_err(|_| self.non_literal(node, FOUND_MALFORMED_NUMBER))?;
            let value = if negative { -magnitude } else { magnitude };
            return Number::from_f64(value).map(Value::Number).ok_or_else(|| {
                HeaderError::NonFinite {
                    location: self.location(node),
                }
            });
        }
        if radix == DECIMAL_RADIX && text.len() > 1 && text.starts_with('0') {
            return Err(self.non_literal(node, FOUND_LEGACY_OCTAL));
        }
        if !self.accepts(ScalarKind::Integer) {
            return Err(self.non_literal(node, FOUND_INTEGER));
        }
        let magnitude = i64::from_str_radix(digits, radix)
            .ok()
            .filter(|magnitude| *magnitude <= MAX_SAFE_INTEGER)
            .ok_or_else(|| self.non_literal(node, FOUND_UNSAFE_INTEGER))?;
        Ok(Value::from(if negative { -magnitude } else { magnitude }))
    }
}

/// The outermost error or missing node under `node`, which has an error.
fn first_error(node: Node<'_>) -> Node<'_> {
    let mut current = node;
    while !current.is_error() && !current.is_missing() {
        let mut cursor = current.walk();
        let Some(child) = current
            .children(&mut cursor)
            .find(|child| child.has_error() || child.is_missing())
        else {
            break;
        };
        current = child;
    }
    current
}

/// Applies JavaScript's string escapes (strict mode) to `raw`, the text between the quotes.
fn cook(raw: &str, template: bool) -> Result<String, &'static str> {
    let mut units = Vec::with_capacity(raw.len());
    let mut characters = raw.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\r' if template => {
                characters.next_if_eq(&'\n');
                push_char(&mut units, LINE_BREAK);
            }
            '\\' => escape(&mut characters, &mut units)?,
            other => push_char(&mut units, other),
        }
    }
    String::from_utf16(&units).map_err(|_| FOUND_LONE_SURROGATE)
}

fn escape(characters: &mut Peekable<Chars<'_>>, units: &mut Vec<u16>) -> Result<(), &'static str> {
    let escaped = match characters.next().ok_or(FOUND_MALFORMED_ESCAPE)? {
        'n' => '\n',
        't' => '\t',
        'r' => '\r',
        'b' => '\u{8}',
        'f' => '\u{c}',
        'v' => '\u{b}',
        '0' if !characters.peek().is_some_and(char::is_ascii_digit) => '\0',
        '0'..='9' => return Err(FOUND_OCTAL_ESCAPE),
        'x' => {
            let code = hex_digits(characters, HEX_ESCAPE_DIGITS)?;
            return push_code_point(units, code);
        }
        'u' => {
            let code = match characters.next_if_eq(&'{') {
                Some(_) => braced_code_point(characters)?,
                None => hex_digits(characters, UNICODE_ESCAPE_DIGITS)?,
            };
            return push_code_point(units, code);
        }
        '\r' => {
            characters.next_if_eq(&'\n');
            return Ok(());
        }
        '\n' | '\u{2028}' | '\u{2029}' => return Ok(()),
        other => other,
    };
    push_char(units, escaped);
    Ok(())
}

fn hex_digit(character: Option<char>) -> Result<u32, &'static str> {
    character
        .and_then(|character| character.to_digit(HEX_RADIX))
        .ok_or(FOUND_MALFORMED_ESCAPE)
}

fn hex_digits(characters: &mut Peekable<Chars<'_>>, count: usize) -> Result<u32, &'static str> {
    (0..count).try_fold(0, |code, _| {
        Ok(code * HEX_RADIX + hex_digit(characters.next())?)
    })
}

fn braced_code_point(characters: &mut Peekable<Chars<'_>>) -> Result<u32, &'static str> {
    let mut code = hex_digit(characters.next())?;
    loop {
        match characters.next() {
            Some('}') => return Ok(code),
            next => {
                code = code * HEX_RADIX + hex_digit(next)?;
                if code > MAX_CODE_POINT {
                    return Err(FOUND_MALFORMED_ESCAPE);
                }
            }
        }
    }
}

/// Surrogate code units stay separate, so an escaped pair joins and a lone one fails at the end.
fn push_code_point(units: &mut Vec<u16>, code: u32) -> Result<(), &'static str> {
    match u16::try_from(code) {
        Ok(unit) => units.push(unit),
        Err(_) => push_char(units, char::from_u32(code).ok_or(FOUND_MALFORMED_ESCAPE)?),
    }
    Ok(())
}

fn push_char(units: &mut Vec<u16>, character: char) {
    units.extend_from_slice(character.encode_utf16(&mut [0; 2]));
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const VARIABLE: &str = "meta";
    const STRINGS: [ScalarKind; 1] = [ScalarKind::String];
    const SCALARS: [ScalarKind; 5] = [
        ScalarKind::String,
        ScalarKind::Integer,
        ScalarKind::Float,
        ScalarKind::Bool,
        ScalarKind::Null,
    ];
    const VALID_HEADER: &str = "the header is valid";
    const NON_LITERAL_SOURCE: &str = "export const meta = { a: x };";
    const NON_LITERAL_LINE: u32 = 1;
    const NON_LITERAL_COLUMN: u32 = 26;
    const DUPLICATE_SOURCE: &str = "export const meta = {\n  a: 1,\n  \"a\": 2,\n};";
    const DUPLICATE_LINE: u32 = 3;
    const DUPLICATE_COLUMN: u32 = 3;

    /// The body after the header calls a function nothing defines, so a header that parses
    /// proves the script never ran.
    fn header(literal: &str, scalars: &[ScalarKind]) -> Result<Value, HeaderError> {
        value(
            &format!("export const {VARIABLE} = {literal};\nundefined_host_call();"),
            scalars,
        )
    }

    fn value(source: &str, scalars: &[ScalarKind]) -> Result<Value, HeaderError> {
        parse_header(source, VARIABLE, scalars).map(|header| header.value)
    }

    fn found(result: Result<Value, HeaderError>) -> String {
        match result {
            Err(HeaderError::NonLiteral { found, .. }) => found,
            other => panic!("expected a non-literal, got {other:?}"),
        }
    }

    #[test_case(r#""text""# => json!("text"); "string")]
    #[test_case("'single'" => json!("single"); "single_quoted")]
    #[test_case("`template`" => json!("template"); "template_without_substitutions")]
    #[test_case("`two\r\nlines`" => json!("two\nlines"); "template_normalises_line_ends")]
    #[test_case(r#""\n\t\x41\u0042\u{43}\uD83D\uDE00\u{1F600}\0\'""# => json!("\n\tABC\u{1F600}\u{1F600}\0'"); "escapes")]
    #[test_case("\"line \\\ncontinued\"" => json!("line continued"); "line_continuation")]
    #[test_case("42" => json!(42); "integer")]
    #[test_case("-42" => json!(-42); "negative_integer")]
    #[test_case("0x1F" => json!(31); "hex")]
    #[test_case("0o17" => json!(15); "octal")]
    #[test_case("0b101" => json!(5); "binary")]
    #[test_case("1_000" => json!(1000); "separators")]
    #[test_case("9007199254740991" => json!(9_007_199_254_740_991_i64); "max_safe_integer")]
    #[test_case("1.5" => json!(1.5); "float")]
    #[test_case("-0.25" => json!(-0.25); "negative_float")]
    #[test_case("1e3" => json!(1000.0); "exponent")]
    #[test_case(".5" => json!(0.5); "leading_dot")]
    #[test_case("true" => json!(true); "bool")]
    #[test_case("null" => json!(null); "null")]
    #[test_case(r#"[1, "a", [false],]"# => json!([1, "a", [false]]); "array")]
    #[test_case(r#"{ b: -1, "a-b": { c: 2.5 }, default: [], }"# => json!({ "b": -1, "a-b": { "c": 2.5 }, "default": [] }); "nested_object")]
    #[test_case("{ a: 1 /* note */, // why\n b: [/* none */] }" => json!({ "a": 1, "b": [] }); "comments_inside")]
    #[test_case(r#"{ a: "x" } as const"# => json!({ "a": "x" }); "as_const")]
    #[test_case(r#"{ a: "x" } satisfies Meta"# => json!({ "a": "x" }); "satisfies")]
    #[test_case(r#"{ a: ["x"] as const } as const satisfies Meta"# => json!({ "a": ["x"] }); "nested_wrappers")]
    fn every_accepted_literal_kind_converts(literal: &str) -> Value {
        header(literal, &SCALARS).expect(VALID_HEADER)
    }

    #[test_case("export const meta: Meta = { a: 1 };"; "type_annotation")]
    #[test_case("// one\n/* two */\n\nexport const meta = { a: 1 };"; "comments_before")]
    #[test_case("\"use strict\";\nexport const meta = { a: 1 };"; "directive_before")]
    #[test_case("#!/usr/bin/env caudra\nexport const meta = { a: 1 };"; "hashbang_before")]
    #[test_case("export const meta = { a: 1 };\n)))"; "syntax_errors_after_the_header")]
    fn header_forms_are_accepted(source: &str) {
        assert_eq!(value(source, &SCALARS), Ok(json!({ "a": 1 })));
    }

    #[test_case("42" => FOUND_INTEGER; "integer")]
    #[test_case("1.5" => FOUND_FLOAT; "float")]
    #[test_case("true" => FOUND_BOOL; "bool")]
    #[test_case("null" => FOUND_NULL; "null")]
    #[test_case(r#"{ a: ["x", 1] }"# => FOUND_INTEGER; "nested_integer")]
    fn scalar_kinds_outside_the_accepted_set_are_rejected(literal: &str) -> String {
        found(header(literal, &STRINGS))
    }

    #[test_case("{ ...base }" => "a spread"; "spread")]
    #[test_case("[...items]" => "a spread"; "array_spread")]
    #[test_case("{ [key]: 1 }" => "a computed key"; "computed_key")]
    #[test_case("{ 1: 1 }" => "an expression (`number`)"; "numeric_key")]
    #[test_case("{ key }" => "a shorthand property"; "shorthand")]
    #[test_case("{ run() {} }" => "a method"; "method")]
    #[test_case("args" => "the identifier `args`"; "identifier")]
    #[test_case("undefined" => "undefined"; "undefined")]
    #[test_case("make()" => "a call"; "call")]
    #[test_case("tag`x`" => "a call"; "tagged_template")]
    #[test_case("`x${1}`" => "a template substitution"; "substitution")]
    #[test_case("1 + 2" => "an expression (`binary_expression`)"; "arithmetic")]
    #[test_case(r#""a" + "b""# => "an expression (`binary_expression`)"; "concatenation")]
    #[test_case("args.x" => "an expression (`member_expression`)"; "property")]
    #[test_case("+1" => "an expression (`unary_expression`)"; "unary_plus")]
    #[test_case("[1, , 2]" => FOUND_HOLE; "hole")]
    #[test_case("[, 1]" => FOUND_HOLE; "leading_hole")]
    #[test_case("{ __proto__: {} }" => FOUND_PROTO; "proto_key")]
    #[test_case(r#"{ "__proto__": {} }"# => FOUND_PROTO; "quoted_proto_key")]
    #[test_case("10n" => FOUND_BIGINT; "bigint")]
    #[test_case("017" => FOUND_LEGACY_OCTAL; "legacy_octal")]
    #[test_case("9007199254740992" => FOUND_UNSAFE_INTEGER; "unsafe_integer")]
    #[test_case(r#""\1""# => FOUND_OCTAL_ESCAPE; "octal_escape")]
    #[test_case(r#""\uD83D""# => FOUND_LONE_SURROGATE; "lone_surrogate")]
    #[test_case(r#""\u{110000}""# => FOUND_MALFORMED_ESCAPE; "code_point_out_of_range")]
    fn expressions_are_not_literals(literal: &str) -> String {
        found(header(literal, &SCALARS))
    }

    #[test]
    fn a_non_literal_reports_where_it_is() {
        assert_eq!(
            value(NON_LITERAL_SOURCE, &SCALARS),
            Err(HeaderError::NonLiteral {
                found: "the identifier `x`".to_owned(),
                location: Location {
                    line: NON_LITERAL_LINE,
                    column: NON_LITERAL_COLUMN,
                },
            })
        );
    }

    #[test]
    fn a_duplicate_key_reports_the_second_one() {
        assert_eq!(
            value(DUPLICATE_SOURCE, &SCALARS),
            Err(HeaderError::DuplicateKey {
                key: "a".to_owned(),
                location: Location {
                    line: DUPLICATE_LINE,
                    column: DUPLICATE_COLUMN,
                },
            })
        );
    }

    #[test_case("1e999"; "overflowing_float")]
    #[test_case("NaN"; "nan")]
    #[test_case("Infinity"; "infinity")]
    #[test_case("-Infinity"; "negative_infinity")]
    fn non_finite_numbers_are_rejected(literal: &str) {
        assert!(matches!(
            header(literal, &SCALARS),
            Err(HeaderError::NonFinite { .. })
        ));
    }

    #[test]
    fn nesting_past_the_limit_is_rejected() {
        let literal = format!(
            "{}1{}",
            "[".repeat(MAX_DEPTH + 1),
            "]".repeat(MAX_DEPTH + 1)
        );
        assert!(matches!(
            header(&literal, &SCALARS),
            Err(HeaderError::TooDeep { .. })
        ));
    }

    #[test_case("const other = 1;\nexport const meta = 1;"; "later_statement")]
    #[test_case("export let meta = 1;"; "let")]
    #[test_case("const meta = 1;"; "not_exported")]
    #[test_case("export const other = 1;"; "other_variable")]
    #[test_case("export const meta = 1, other = 2;"; "two_bindings")]
    #[test_case("export const { meta } = source;"; "destructuring")]
    #[test_case("export default { name: \"x\" };"; "default_export")]
    #[test_case("import x from \"y\";\nexport const meta = 1;"; "import_first")]
    #[test_case("meta = 1;"; "assignment")]
    #[test_case("// only a comment"; "no_statement")]
    #[test_case(""; "empty")]
    fn the_header_must_be_the_first_statement(source: &str) {
        assert_eq!(value(source, &SCALARS), Err(HeaderError::NotFirst));
    }

    #[test_case("export const meta = { a: 1 };\nreturn meta.a;", "       const meta = { a: 1 };\nreturn meta.a;"; "plain")]
    #[test_case("// x\n\"use strict\";\nexport const meta = { a: 1 } as const;", "// x\n\"use strict\";\n       const meta = { a: 1 } as const;"; "after_a_preamble")]
    fn the_body_blanks_only_the_export_keyword(source: &str, body: &str) {
        let header = parse_header(source, VARIABLE, &SCALARS).expect(VALID_HEADER);

        assert_eq!(header.body(source), body);
    }

    /// A parser that dies on a script must refuse its header, again when the runtime refuses the
    /// source it remembers trapping, while the next script parses on a fresh instance.
    #[cfg(debug_assertions)]
    #[test]
    fn a_script_that_traps_the_parser_has_no_header_and_the_next_one_still_parses() {
        use workcell_syntax_runtime::TrapKind;
        use workcell_syntax_runtime::fault::{Fault, inject};

        const TRAPPING_MARKER: &str = "header-trap-marker";
        const HEADER: &str = "export const meta = { a: 1 };";
        inject(TRAPPING_MARKER, Fault::Every);
        let trapping = format!("{HEADER}\n// {TRAPPING_MARKER}");
        let kind = TrapKind::Other;
        assert_eq!(
            value(&trapping, &SCALARS),
            Err(HeaderError::Parser(SyntaxError::Trapped { kind }))
        );
        assert_eq!(
            value(&trapping, &SCALARS),
            Err(HeaderError::Parser(SyntaxError::Remembered { kind }))
        );
        assert_eq!(value(HEADER, &SCALARS), Ok(json!({ "a": 1 })));
    }

    #[test_case("export const meta = { a: };"; "missing_value")]
    #[test_case("export const meta = {"; "unterminated_object")]
    #[test_case("export const meta = [1 2];"; "missing_comma")]
    fn parse_errors_in_the_header_are_reported(source: &str) {
        assert!(matches!(
            value(source, &SCALARS),
            Err(HeaderError::Parse { .. })
        ));
    }
}
