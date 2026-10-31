//! Finds every URL a piece of CSS can fetch the way a browser tokenizes it, escapes decoded, so
//! `\75 rl(…)` is the `url(…)` it spells, and rewrites each one through a rule. Everything else
//! passes byte for byte.

use std::fmt::Write;

const URL: &str = "url";
/// Functions whose string arguments a browser fetches.
const URL_STRING_FUNCTIONS: &[&str] = &[
    URL,
    "src",
    "image",
    "-webkit-image",
    "image-set",
    "-webkit-image-set",
    "cross-fade",
    "-webkit-cross-fade",
];
const IMPORT: &str = "import";
/// What a URL the rule refuses becomes.
const INVALID_URL: &str = "about:invalid";
/// Old engines ran script from these. No current one does, and the copy keeps none of them.
const SCRIPTED: &[&str] = &["expression", "-moz-binding", "behavior"];
const NEUTRALIZED: &str = "invalid";
const MAX_HEX_DIGITS: usize = 6;

/// `css` with every URL it can fetch replaced by what `rule` makes of it, decoded, or by
/// [`INVALID_URL`] when `rule` refuses it.
pub(crate) fn rewrite(css: &str, rule: &mut dyn FnMut(&str) -> Option<String>) -> String {
    let mut rewriter = Rewriter {
        css,
        bytes: css.as_bytes(),
        at: 0,
        out: String::with_capacity(css.len()),
        functions: Vec::new(),
        import: false,
    };
    rewriter.run(rule);
    rewriter.out
}

struct Rewriter<'a> {
    css: &'a str,
    bytes: &'a [u8],
    at: usize,
    out: String,
    /// The functions and parentheses open around the scanner, innermost last, names lowercased.
    functions: Vec<String>,
    /// After `@import`, until a token other than whitespace or a comment.
    import: bool,
}

fn is_name_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_name(byte: u8) -> bool {
    is_name_start(byte) || byte.is_ascii_digit() || byte == b'-'
}

fn is_newline(byte: u8) -> bool {
    matches!(byte, b'\n' | b'\r' | b'\x0c')
}

fn is_whitespace(byte: u8) -> bool {
    is_newline(byte) || matches!(byte, b' ' | b'\t')
}

fn is_non_printable(byte: u8) -> bool {
    matches!(byte, 0x00..=0x08 | 0x0b | 0x0e..=0x1f | 0x7f)
}

/// `url` as a CSS string, quoted.
fn quoted(url: &str) -> String {
    let mut out = String::with_capacity(url.len() + 2);
    out.push('"');
    for character in url.chars() {
        match character {
            '"' | '\\' => {
                out.push('\\');
                out.push(character);
            }
            character if character.is_control() => {
                let _ = write!(out, "\\{:x} ", u32::from(character));
            }
            character => out.push(character),
        }
    }
    out.push('"');
    out
}

impl Rewriter<'_> {
    fn byte(&self, at: usize) -> Option<u8> {
        self.bytes.get(at).copied()
    }

    fn starts_escape(&self, at: usize) -> bool {
        self.byte(at) == Some(b'\\') && self.byte(at + 1).is_some_and(|next| !is_newline(next))
    }

    fn starts_name(&self, at: usize) -> bool {
        match self.byte(at) {
            Some(b'-') => {
                self.byte(at + 1)
                    .is_some_and(|next| is_name_start(next) || next == b'-')
                    || self.starts_escape(at + 1)
            }
            Some(b'\\') => self.starts_escape(at),
            Some(byte) => is_name_start(byte),
            None => false,
        }
    }

    fn copy_from(&mut self, start: usize) {
        self.out.push_str(&self.css[start..self.at]);
    }

    fn skip_while(&mut self, keep: impl Fn(u8) -> bool) {
        while self.byte(self.at).is_some_and(&keep) {
            self.at += 1;
        }
    }

    /// The escape at the scanner, its backslash included.
    fn escape(&mut self) -> char {
        self.at += 1;
        let digits = self.bytes[self.at..]
            .iter()
            .take(MAX_HEX_DIGITS)
            .take_while(|byte| byte.is_ascii_hexdigit())
            .count();
        if digits == 0 {
            let character = self.css[self.at..]
                .chars()
                .next()
                .unwrap_or(char::REPLACEMENT_CHARACTER);
            self.at += character.len_utf8();
            return character;
        }
        let value = u32::from_str_radix(&self.css[self.at..self.at + digits], 16).unwrap_or(0);
        self.at += digits;
        match self.byte(self.at) {
            Some(b'\r') => {
                self.at += 1;
                if self.byte(self.at) == Some(b'\n') {
                    self.at += 1;
                }
            }
            Some(byte) if is_whitespace(byte) => self.at += 1,
            _ => {}
        }
        char::from_u32(value)
            .filter(|character| *character != '\0')
            .unwrap_or(char::REPLACEMENT_CHARACTER)
    }

    fn name(&mut self) -> String {
        let mut name = String::new();
        loop {
            match self.byte(self.at) {
                Some(byte) if is_name(byte) => {
                    let start = self.at;
                    self.skip_while(is_name);
                    name.push_str(&self.css[start..self.at]);
                }
                Some(b'\\') if self.starts_escape(self.at) => name.push(self.escape()),
                _ => return name,
            }
        }
    }

    /// The string at the scanner's quote, decoded, or `None` when a newline ends it early.
    fn string(&mut self) -> Option<String> {
        let quote = self.bytes[self.at];
        self.at += 1;
        let mut value = String::new();
        loop {
            match self.byte(self.at) {
                None => return Some(value),
                Some(byte) if byte == quote => {
                    self.at += 1;
                    return Some(value);
                }
                Some(byte) if is_newline(byte) => return None,
                Some(b'\\') => match self.byte(self.at + 1) {
                    None => self.at += 1,
                    Some(b'\r') => {
                        self.at += 2;
                        if self.byte(self.at) == Some(b'\n') {
                            self.at += 1;
                        }
                    }
                    Some(next) if is_newline(next) => self.at += 2,
                    Some(_) => value.push(self.escape()),
                },
                Some(_) => {
                    let start = self.at;
                    self.skip_while(|byte| byte != quote && byte != b'\\' && !is_newline(byte));
                    value.push_str(&self.css[start..self.at]);
                }
            }
        }
    }

    /// An unquoted `url(` token's value after its parenthesis, or `None` for a bad URL, which
    /// fetches nothing.
    fn url_token(&mut self) -> Option<String> {
        let mut value = String::new();
        loop {
            match self.byte(self.at) {
                None => return Some(value),
                Some(b')') => {
                    self.at += 1;
                    return Some(value);
                }
                Some(byte) if is_whitespace(byte) => {
                    self.skip_while(is_whitespace);
                    match self.byte(self.at) {
                        None => return Some(value),
                        Some(b')') => {
                            self.at += 1;
                            return Some(value);
                        }
                        Some(_) => return self.bad_url(),
                    }
                }
                Some(b'"' | b'\'' | b'(') => return self.bad_url(),
                Some(byte) if is_non_printable(byte) => return self.bad_url(),
                Some(b'\\') if self.starts_escape(self.at) => value.push(self.escape()),
                Some(b'\\') => return self.bad_url(),
                Some(_) => {
                    let start = self.at;
                    self.skip_while(|byte| {
                        !is_whitespace(byte)
                            && !is_non_printable(byte)
                            && !matches!(byte, b')' | b'"' | b'\'' | b'(' | b'\\')
                    });
                    value.push_str(&self.css[start..self.at]);
                }
            }
        }
    }

    fn bad_url(&mut self) -> Option<String> {
        loop {
            match self.byte(self.at) {
                None => return None,
                Some(b')') => {
                    self.at += 1;
                    return None;
                }
                Some(b'\\') if self.starts_escape(self.at) => {
                    self.escape();
                }
                Some(_) => {
                    self.at += 1;
                    self.skip_while(|byte| byte != b')' && byte != b'\\');
                }
            }
        }
    }

    fn wants_url(&self) -> bool {
        self.import
            || self
                .functions
                .last()
                .is_some_and(|function| URL_STRING_FUNCTIONS.contains(&function.as_str()))
    }

    fn push_url(&mut self, raw: Option<String>, rule: &mut dyn FnMut(&str) -> Option<String>) {
        let clean = raw
            .filter(|raw| !raw.trim().is_empty())
            .and_then(|raw| rule(&raw));
        self.out
            .push_str(&quoted(clean.as_deref().unwrap_or(INVALID_URL)));
    }

    fn run(&mut self, rule: &mut dyn FnMut(&str) -> Option<String>) {
        while let Some(byte) = self.byte(self.at) {
            let start = self.at;
            match byte {
                b'/' if self.byte(start + 1) == Some(b'*') => {
                    self.at = self.css[start + 2..]
                        .find("*/")
                        .map_or(self.bytes.len(), |end| start + 2 + end + 2);
                    self.copy_from(start);
                }
                b'"' | b'\'' => {
                    let value = self.string();
                    match self.wants_url() {
                        true => self.push_url(value, rule),
                        false => self.copy_from(start),
                    }
                    self.import = false;
                }
                b'@' if self.starts_name(start + 1) => {
                    self.at += 1;
                    let name = self.name();
                    self.copy_from(start);
                    self.import = name.eq_ignore_ascii_case(IMPORT);
                }
                _ if self.starts_name(start) => {
                    let name = self.name().to_ascii_lowercase();
                    self.import = false;
                    self.after_name(start, name, rule);
                }
                b'(' => {
                    self.at += 1;
                    self.copy_from(start);
                    self.functions.push(String::new());
                    self.import = false;
                }
                b')' => {
                    self.at += 1;
                    self.copy_from(start);
                    self.functions.pop();
                    self.import = false;
                }
                byte => {
                    self.at += 1;
                    self.copy_from(start);
                    self.import &= is_whitespace(byte);
                }
            }
        }
    }

    fn after_name(
        &mut self,
        start: usize,
        name: String,
        rule: &mut dyn FnMut(&str) -> Option<String>,
    ) {
        if SCRIPTED.contains(&name.as_str()) {
            self.out.push_str(NEUTRALIZED);
            return;
        }
        if self.byte(self.at) != Some(b'(') {
            self.copy_from(start);
            return;
        }
        self.at += 1;
        if name == URL {
            let open = self.at;
            self.skip_while(is_whitespace);
            self.out.push_str(URL);
            self.out.push('(');
            if !matches!(self.byte(self.at), Some(b'"' | b'\'')) {
                let value = self.url_token();
                self.push_url(value, rule);
                self.out.push(')');
                return;
            }
            self.out.push_str(&self.css[open..self.at]);
        } else {
            self.copy_from(start);
        }
        self.functions.push(name);
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const EVIL: &str = "http://evil.test/";

    /// Proxies http URLs as `R(url)` and refuses everything else.
    fn proxied(css: &str) -> String {
        rewrite(css, &mut |raw: &str| {
            raw.starts_with("http")
                .then(|| format!("R({raw})"))
                .or_else(|| raw.starts_with('#').then(|| raw.to_owned()))
        })
    }

    #[test_case("a{background:url(http://a.test/x.png)}", r#"a{background:url("R(http://a.test/x.png)")}"# ; "bare_url")]
    #[test_case("a{background:url( 'http://a.test/x.png' )}", r#"a{background:url( "R(http://a.test/x.png)" )}"# ; "quoted_url")]
    #[test_case(r"a{background:\75 rl(http://evil.test/esc)}", r#"a{background:url("R(http://evil.test/esc)")}"# ; "hex_escaped_function_name")]
    #[test_case(r"a{background:u\rl(http://evil.test/esc)}", r#"a{background:url("R(http://evil.test/esc)")}"# ; "letter_escaped_function_name")]
    #[test_case(r"a{background:URL(http://evil.test/up)}", r#"a{background:url("R(http://evil.test/up)")}"# ; "upper_case_function_name")]
    #[test_case(r"a{background:url(http\3a //evil.test/x)}", r#"a{background:url("R(http://evil.test/x)")}"# ; "escape_inside_the_url")]
    #[test_case(r#"a{background:url("jav\61script:alert(1)")}"#, r#"a{background:url("about:invalid")}"# ; "escaped_scheme_refused")]
    #[test_case("a{background:url(javascript:alert)}", r#"a{background:url("about:invalid")}"# ; "javascript_refused")]
    #[test_case("a{background:url(javascript:alert(1))}", r#"a{background:url("about:invalid"))}"# ; "parenthesis_makes_a_bad_url")]
    #[test_case("@import 'http://evil.test/i.css';", r#"@import "R(http://evil.test/i.css)";"# ; "import_string")]
    #[test_case(r"@\69mport 'http://evil.test/i.css';", r#"@\69mport "R(http://evil.test/i.css)";"# ; "escaped_import")]
    #[test_case("@import url(http://evil.test/i.css) screen;", r#"@import url("R(http://evil.test/i.css)") screen;"# ; "import_url")]
    #[test_case("b{background:image-set('http://evil.test/x.png' 1x, url(http://a.test/y.png) 2x)}", r#"b{background:image-set("R(http://evil.test/x.png)" 1x, url("R(http://a.test/y.png)") 2x)}"# ; "image_set")]
    #[test_case("b{background:-webkit-image-set(\"http://evil.test/x.png\" 1x)}", r#"b{background:-webkit-image-set("R(http://evil.test/x.png)" 1x)}"# ; "webkit_image_set")]
    #[test_case("c{width:expression(alert(1))}", "c{width:invalid(alert(1))}" ; "expression")]
    #[test_case("c{-moz-binding:url(http://evil.test/b.xml)}", r#"c{invalid:url("R(http://evil.test/b.xml)")}"# ; "moz_binding")]
    #[test_case("d{background:url(a b)}", r#"d{background:url("about:invalid")}"# ; "bad_url")]
    #[test_case("d{background:url()}", r#"d{background:url("about:invalid")}"# ; "empty_url")]
    #[test_case("e{fill:url(#gradient)}", r##"e{fill:url("#gradient")}"## ; "fragment_kept")]
    #[test_case("f{background:url(http://evil.test/unclosed", r#"f{background:url("R(http://evil.test/unclosed)")"# ; "unclosed_url")]
    fn css_urls_are_found_and_rewritten(css: &str, expected: &str) {
        assert_eq!(proxied(css), expected);
    }

    #[test_case("/* url(http://evil.test/c) */ a{content:'url(http://evil.test/s)'}" ; "comments_and_plain_strings")]
    #[test_case("a[href=\"http://evil.test/\"]{color:red}" ; "attribute_selector")]
    #[test_case(".grid{grid-template:repeat(2, 1fr) / auto;--x:calc(1px + 2em)}" ; "functions_without_urls")]
    #[test_case("p::before{content:\"日本\\\"\"}" ; "unicode_and_escaped_quote")]
    #[test_case("" ; "empty")]
    fn css_without_fetches_passes_unchanged(css: &str) {
        assert_eq!(proxied(css), css);
    }

    #[test]
    fn a_rewritten_url_is_quoted_safely() {
        let out = rewrite("a{background:url(x)}", &mut |_: &str| {
            Some(format!("{EVIL}\")}}body{{color:red"))
        });
        assert_eq!(
            out,
            r#"a{background:url("http://evil.test/\")}body{color:red")}"#
        );
    }
}
