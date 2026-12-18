//! Shell commands laid out for reading: one statement to a line, long `&&`/`||`
//! chains and pipelines broken after their operators, and the variables a long
//! command sets each on a line of its own, so its name starts one. Bash reads
//! the result as it read the source. Anything this does not follow is left as
//! written: what nests stays whole, as do the lines that open a heredoc.
//!
//! A port of `caudra-serve/web/client/src/highlight/shell-format.ts`; both read
//! the cases in `testdata/shell-format.json`. It scans bytes, since everything
//! it splits at is ASCII, and counts width in code points.

use std::collections::HashSet;
use std::mem;

use crate::heredoc::{closes, delimiter};

const MAX_SOURCE: usize = 16_384;
const MAX_WIDTH: usize = 80;
/// How many pipelines an `&&`/`||` chain needs before it breaks however short it is.
const MIN_CHAIN: usize = 3;
const INDENT: &str = "  ";
const CONTINUATION: &str = " \\";
/// What a `#` follows when it starts a comment.
const WORD_STARTS: &[u8] = b" \t\n;&|()";
/// What ends a keyword.
const WORD_ENDS: &[u8] = b" \t\n;&|()<>";
/// What ends a run of plain characters.
const PLAIN_ENDS: &[u8] = b" \t\n;&|()<>\"'`$\\";
/// Keywords that open a compound command, and the word that closes each.
const OPENERS: [(&[u8], &[u8]); 8] = [
    (b"if", b"fi"),
    (b"case", CASE_END),
    (b"for", b"done"),
    (b"select", b"done"),
    (b"while", b"done"),
    (b"until", b"done"),
    (b"{", b"}"),
    (b"[[", TEST_END),
];
/// Openers whose next word is not a command.
const NAMING: [&[u8]; 4] = [b"case", b"for", b"select", b"[["];
/// Keywords a command follows.
const LEADING: [&[u8]; 6] = [b"then", b"do", b"else", b"elif", b"!", b"time"];
const REDIRECTS: [&[u8]; 10] = [
    b"<<<", b"&>>", b"<&", b"<>", b">>", b">&", b">|", b"&>", b"<", b">",
];
const OPERATORS: [&str; 5] = ["&&", "||", "|&", "|", "&"];
const CHAINS: [&str; 2] = ["&&", "||"];
const PIPE: &str = "|";
const BACKGROUND: &str = "&";
const SEMICOLON: &str = ";";
const HEREDOC: &[u8] = b"<<";
const HERE_STRING: &[u8] = b"<<<";
const STRIP_TABS: &[u8] = b"-";
const ANSI: &[u8] = b"$'";
const CASE_TERMINATOR: &[u8] = b";;";
const CASE_FALLTHROUGH: &[u8] = b";;&";
const BOTH_REDIRECT: &[u8] = b"&>";
const ARITHMETIC_COMMAND: &[u8] = b"((";
const CASE_END: &[u8] = b"esac";
const TEST_END: &[u8] = b"]]";
const DOUBLE: u8 = b'"';
const SINGLE: u8 = b'\'';
const ESCAPE: u8 = b'\\';
const BACKTICK: u8 = b'`';
const EXPANSION_END: u8 = b'}';
const SUBSHELL: u8 = b'(';
const SUBSHELL_END: u8 = b')';
const SEPARATOR: u8 = b';';
const AMPERSAND: u8 = b'&';
const INPUT: u8 = b'<';
const OUTPUT: u8 = b'>';
const COMMENT: u8 = b'#';
const NEWLINE: u8 = b'\n';
const BLANKS: &[u8] = b" \t";
const NESTING: [(&[u8], Frame); 3] = [
    (b"$((", Frame::Arithmetic),
    (b"$(", Frame::Substitution),
    (b"${", Frame::Expansion),
];

/// What the scanner is inside: quotes, substitutions, or the word that closes
/// a compound command.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Frame {
    Double,
    Expansion,
    Backtick,
    Substitution,
    Arithmetic,
    ArithmeticCommand,
    Subshell,
    Closer(&'static [u8]),
}

const CASE: Frame = Frame::Closer(CASE_END);

struct Span {
    start: usize,
    end: usize,
}

struct Operator {
    text: &'static str,
    start: usize,
    end: usize,
}

struct Command {
    start: usize,
    end: usize,
    words: Vec<Span>,
}

struct Statement {
    start: usize,
    end: usize,
    commands: Vec<Command>,
    /// What joins each command to the next: `&&`, `||`, `|` or `|&`.
    operators: Vec<Operator>,
    /// The `;` or `&` that ends it, when one does.
    separator: Option<Operator>,
}

struct Pipeline<'a> {
    commands: Vec<&'a Command>,
    pipes: Vec<&'a Operator>,
    /// The `&&` or `||` after it.
    chain: Option<&'a Operator>,
}

struct Edit {
    start: usize,
    end: usize,
    text: String,
}

struct Pending {
    delimiter: String,
    strip_tabs: bool,
}

/// `source` laid out for reading, or `None` when it reads well already, is
/// longer than this lays out, or is not whole shell this follows, such as a
/// draft that stops inside a quote.
pub fn format_shell(source: &str) -> Option<String> {
    if width(source) > MAX_SOURCE {
        return None;
    }
    let mut scanner = Scanner::new(source);
    if !scanner.scan() {
        return None;
    }
    let edits = layout(source, &scanner.statements, &scanner.frozen);
    (!edits.is_empty()).then(|| apply(source, edits))
}

/// Reads the statements of a shell source at its top level, outside
/// everything that nests.
struct Scanner<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
    stack: Vec<Frame>,
    command_start: bool,
    word_start: Option<usize>,
    words: Vec<Span>,
    commands: Vec<Command>,
    operators: Vec<Operator>,
    statements: Vec<Statement>,
    /// Where each line that opens a heredoc starts.
    frozen: HashSet<usize>,
    pending: Vec<Pending>,
}

impl<'a> Scanner<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            bytes: text.as_bytes(),
            at: 0,
            stack: Vec::new(),
            command_start: true,
            word_start: None,
            words: Vec::new(),
            commands: Vec::new(),
            operators: Vec::new(),
            statements: Vec::new(),
            frozen: HashSet::new(),
            pending: Vec::new(),
        }
    }

    fn scan(&mut self) -> bool {
        while self.at < self.bytes.len() {
            if !self.step() {
                return false;
            }
        }
        if !self.stack.is_empty() || !self.pending.is_empty() {
            return false;
        }
        self.end_word();
        if !self.words.is_empty() {
            return self.finish(None);
        }
        self.commands.is_empty()
    }

    fn step(&mut self) -> bool {
        match self.stack.last().copied() {
            Some(Frame::Double) => self.quoted(),
            Some(Frame::Expansion) => self.expansion(),
            top => self.command(top),
        }
    }

    fn quoted(&mut self) -> bool {
        match self.bytes[self.at] {
            DOUBLE => {
                self.stack.pop();
                self.at += 1;
            }
            ESCAPE => self.at += 2,
            _ => self.nest_or_step(),
        }
        true
    }

    fn nest_or_step(&mut self) {
        if !self.nest() {
            self.at += 1;
        }
    }

    fn expansion(&mut self) -> bool {
        match self.bytes[self.at] {
            EXPANSION_END => {
                self.stack.pop();
                self.at += 1;
            }
            ESCAPE => self.at += 2,
            DOUBLE => {
                self.stack.push(Frame::Double);
                self.at += 1;
            }
            SINGLE if !self.stack.contains(&Frame::Double) => return self.single(),
            _ => self.nest_or_step(),
        }
        true
    }

    fn command(&mut self, top: Option<Frame>) -> bool {
        let at = self.at;
        let byte = self.bytes[at];
        let outer = top.is_none();
        if byte == NEWLINE {
            return self.newline(outer);
        }
        if BLANKS.contains(&byte) {
            if outer {
                self.end_word();
            }
            self.at += 1;
            return true;
        }
        if byte == COMMENT && (at == 0 || WORD_STARTS.contains(&self.bytes[at - 1])) {
            self.at = self.line_end(at);
            return true;
        }
        if byte == ESCAPE {
            if at + 1 >= self.bytes.len() {
                return false;
            }
            self.plain(2);
            return true;
        }
        if byte == SINGLE || self.starts_with(at, ANSI) {
            self.touch();
            self.command_start = false;
            return self.single();
        }
        if byte == DOUBLE {
            self.touch();
            self.stack.push(Frame::Double);
            self.at += 1;
            self.command_start = false;
            return true;
        }
        if self.nest() {
            return true;
        }
        match byte {
            SUBSHELL => return self.open(top),
            SUBSHELL_END => return self.close(top),
            SEPARATOR => return self.semicolon(top),
            _ => {}
        }
        if byte == INPUT || byte == OUTPUT || self.starts_with(at, BOTH_REDIRECT) {
            return self.redirect(top);
        }
        let Some(operator) = OPERATORS
            .into_iter()
            .find(|candidate| self.starts_with(at, candidate.as_bytes()))
        else {
            return self.word(top);
        };
        if outer {
            return match CHAINS.contains(&operator) || operator.starts_with(PIPE) {
                true => self.join(operator),
                false => self.separate(operator),
            };
        }
        self.at += operator.len();
        self.command_start = true;
        true
    }

    /// Opens or closes what nests inside a word: substitutions, expansions and
    /// backticks.
    fn nest(&mut self) -> bool {
        if self.bytes[self.at] == BACKTICK {
            let closing = self.stack.last() == Some(&Frame::Backtick);
            self.touch();
            if closing {
                self.stack.pop();
            } else {
                self.stack.push(Frame::Backtick);
            }
            self.at += 1;
            self.command_start = !closing;
            return true;
        }
        let Some((opener, frame)) = NESTING
            .into_iter()
            .find(|(opener, _)| self.starts_with(self.at, opener))
        else {
            return false;
        };
        self.touch();
        self.stack.push(frame);
        self.at += opener.len();
        self.command_start = frame == Frame::Substitution;
        true
    }

    /// Skips a single-quoted or ANSI-C string, false when it never closes.
    fn single(&mut self) -> bool {
        let ansi = self.starts_with(self.at, ANSI);
        let mut index = self.at + if ansi { ANSI.len() } else { 1 };
        while index < self.bytes.len() {
            if ansi && self.bytes[index] == ESCAPE {
                index += 1;
            } else if self.bytes[index] == SINGLE {
                self.at = index + 1;
                return true;
            }
            index += 1;
        }
        false
    }

    fn open(&mut self, top: Option<Frame>) -> bool {
        if top == Some(CASE) {
            self.at += 1;
            return true;
        }
        self.touch();
        if self.command_start && self.starts_with(self.at, ARITHMETIC_COMMAND) {
            self.stack.push(Frame::ArithmeticCommand);
            self.at += ARITHMETIC_COMMAND.len();
            self.command_start = false;
            return true;
        }
        self.stack.push(Frame::Subshell);
        self.at += 1;
        self.command_start = true;
        true
    }

    fn close(&mut self, top: Option<Frame>) -> bool {
        if matches!(top, Some(CASE | Frame::Subshell | Frame::Substitution)) {
            if top != Some(CASE) {
                self.stack.pop();
            }
            self.at += 1;
            self.command_start = top != Some(Frame::Substitution);
            return true;
        }
        if matches!(top, Some(Frame::Arithmetic | Frame::ArithmeticCommand))
            && self.bytes.get(self.at + 1) == Some(&SUBSHELL_END)
        {
            self.stack.pop();
            self.at += 2;
            self.command_start = false;
            return true;
        }
        false
    }

    fn semicolon(&mut self, top: Option<Frame>) -> bool {
        let at = self.at;
        if self.starts_with(at, CASE_TERMINATOR) {
            if top != Some(CASE) {
                return false;
            }
            self.at += match self.starts_with(at, CASE_FALLTHROUGH) {
                true => CASE_FALLTHROUGH.len(),
                false => CASE_TERMINATOR.len(),
            };
        } else if top.is_none() {
            return self.separate(SEMICOLON);
        } else {
            self.at += match top == Some(CASE) && self.bytes.get(at + 1) == Some(&AMPERSAND) {
                true => 2,
                false => 1,
            };
        }
        self.command_start = true;
        true
    }

    fn redirect(&mut self, top: Option<Frame>) -> bool {
        let at = self.at;
        self.touch();
        self.command_start = false;
        let arithmetic = matches!(top, Some(Frame::Arithmetic | Frame::ArithmeticCommand));
        if !self.starts_with(at, HEREDOC) || self.starts_with(at, HERE_STRING) || arithmetic {
            self.at += REDIRECTS
                .into_iter()
                .find(|candidate| self.starts_with(at, candidate))
                .map_or(1, <[u8]>::len);
            return true;
        }
        self.at += HEREDOC.len();
        let strip_tabs = self.starts_with(self.at, STRIP_TABS);
        if strip_tabs {
            self.at += STRIP_TABS.len();
        }
        let delimiter = delimiter(&self.text[self.at..self.line_end(self.at)]);
        if delimiter.is_empty() {
            return false;
        }
        self.pending.push(Pending {
            delimiter,
            strip_tabs,
        });
        self.frozen.insert(line_start(self.text, at));
        true
    }

    fn word(&mut self, top: Option<Frame>) -> bool {
        let word = self.bare_word();
        if !word.is_empty()
            && matches!(top, Some(Frame::Closer(closer)) if closer == word)
            && (self.command_start || word == TEST_END)
        {
            self.stack.pop();
            self.at += word.len();
            self.command_start = false;
            return true;
        }
        if self.command_start && OPENERS.iter().any(|(_, closer)| *closer == word) {
            return false;
        }
        let closer = OPENERS
            .into_iter()
            .find(|(opener, _)| self.command_start && *opener == word);
        if let Some((_, closer)) = closer {
            self.touch();
            self.stack.push(Frame::Closer(closer));
            self.at += word.len();
            self.command_start = !NAMING.contains(&word);
            return true;
        }
        if self.command_start && LEADING.contains(&word) {
            self.touch();
            self.at += word.len();
            return true;
        }
        self.plain(1);
        true
    }

    /// The word of plain characters at the scanner, or nothing when it runs on
    /// into a quote or an expansion.
    fn bare_word(&self) -> &'a [u8] {
        let rest = &self.bytes[self.at..];
        let end = rest
            .iter()
            .position(|byte| PLAIN_ENDS.contains(byte))
            .unwrap_or(rest.len());
        match rest.get(end) {
            Some(byte) if !WORD_ENDS.contains(byte) => &[],
            _ => &rest[..end],
        }
    }

    fn plain(&mut self, length: usize) {
        self.touch();
        self.at += length;
        self.command_start = false;
    }

    fn newline(&mut self, outer: bool) -> bool {
        if outer {
            self.end_word();
            if !self.words.is_empty() && !self.finish(None) {
                return false;
            }
        }
        self.at += 1;
        self.command_start = true;
        self.bodies()
    }

    /// Skips the bodies of the heredocs the line just ended opened, false when
    /// one never closes.
    fn bodies(&mut self) -> bool {
        for heredoc in mem::take(&mut self.pending) {
            loop {
                if self.at >= self.bytes.len() {
                    return false;
                }
                let end = self.line_end(self.at);
                let line = &self.text[self.at..end];
                self.at = (end + 1).min(self.bytes.len());
                if closes(&heredoc.delimiter, heredoc.strip_tabs, line) {
                    break;
                }
            }
        }
        true
    }

    fn touch(&mut self) {
        if self.stack.is_empty() && self.word_start.is_none() {
            self.word_start = Some(self.at);
        }
    }

    fn end_word(&mut self) {
        if let Some(start) = self.word_start.take() {
            self.words.push(Span {
                start,
                end: self.at,
            });
        }
    }

    fn end_command(&mut self) -> bool {
        self.end_word();
        let (Some(first), Some(last)) = (self.words.first(), self.words.last()) else {
            return false;
        };
        let (start, end) = (first.start, last.end);
        self.commands.push(Command {
            start,
            end,
            words: mem::take(&mut self.words),
        });
        true
    }

    fn join(&mut self, text: &'static str) -> bool {
        if !self.end_command() {
            return false;
        }
        self.operators.push(Operator {
            text,
            start: self.at,
            end: self.at + text.len(),
        });
        self.at += text.len();
        self.command_start = true;
        true
    }

    fn separate(&mut self, text: &'static str) -> bool {
        let end = self.at + text.len();
        let separator = Operator {
            text,
            start: self.at,
            end,
        };
        if !self.finish(Some(separator)) {
            return false;
        }
        self.at = end;
        self.command_start = true;
        true
    }

    fn finish(&mut self, separator: Option<Operator>) -> bool {
        if !self.end_command() {
            return false;
        }
        let commands = mem::take(&mut self.commands);
        let (Some(first), Some(last)) = (commands.first(), commands.last()) else {
            return false;
        };
        let (start, end) = (first.start, last.end);
        self.statements.push(Statement {
            start,
            end,
            commands,
            operators: mem::take(&mut self.operators),
            separator,
        });
        true
    }

    fn starts_with(&self, at: usize, prefix: &[u8]) -> bool {
        self.bytes
            .get(at..)
            .is_some_and(|rest| rest.starts_with(prefix))
    }

    /// Where the line holding `at` ends: its newline, or the end of the text.
    fn line_end(&self, at: usize) -> usize {
        self.bytes[at..]
            .iter()
            .position(|&byte| byte == NEWLINE)
            .map_or(self.bytes.len(), |offset| at + offset)
    }
}

/// The edits that give each statement a line of its own and break the long ones.
fn layout(text: &str, statements: &[Statement], frozen: &HashSet<usize>) -> Vec<Edit> {
    let mut edits = Vec::new();
    let mut indent = "";
    let mut previous: Option<&Statement> = None;
    for statement in statements {
        let joined = previous.and_then(|previous| {
            let separator = previous.separator.as_ref()?;
            let same_line = !text[separator.end..statement.start].contains('\n');
            (same_line && !frozen.contains(&line_start(text, separator.start)))
                .then_some((previous, separator))
        });
        match joined {
            Some((previous, separator)) => edits.push(Edit {
                start: previous.end,
                end: statement.start,
                text: format!(
                    "{}\n{indent}",
                    if separator.text == BACKGROUND {
                        " &"
                    } else {
                        ""
                    }
                ),
            }),
            None => indent = indent_of(text, statement.start),
        }
        let single = !text[statement.start..statement.end].contains('\n')
            && !frozen.contains(&line_start(text, statement.start));
        if single {
            edits.extend(arrange(text, statement, indent));
        }
        previous = Some(statement);
    }
    edits
}

/// The edits that break a statement standing on a line of its own after `indent`.
fn arrange(text: &str, statement: &Statement, indent: &str) -> Vec<Edit> {
    let mut edits = Vec::new();
    let pipelines = pipelines_of(statement);
    let flat = width(indent) + width(&text[statement.start..statement.end]);
    let chained = pipelines.len() > 1 && (pipelines.len() >= MIN_CHAIN || flat > MAX_WIDTH);
    for (index, pipeline) in pipelines.iter().enumerate() {
        let (Some(first), Some(last)) = (pipeline.commands.first(), pipeline.commands.last())
        else {
            continue;
        };
        let pipeline_indent = match chained && index > 0 {
            true => format!("{indent}{INDENT}"),
            false => indent.to_owned(),
        };
        let chain = match pipeline.chain {
            Some(operator) if chained => format!(" {}", operator.text),
            _ => String::new(),
        };
        let line_width = match chained {
            true => width(&pipeline_indent) + width(&text[first.start..last.end]) + width(&chain),
            false => flat,
        };
        if let Some(next) = pipelines.get(index + 1).filter(|_| !chain.is_empty()) {
            edits.push(Edit {
                start: last.end,
                end: next.commands[0].start,
                text: format!("{chain}\n{indent}{INDENT}"),
            });
        }
        let piped = pipeline.commands.len() > 1 && line_width > MAX_WIDTH;
        for (position, command) in pipeline.commands.iter().enumerate() {
            let command_indent = match piped && position > 0 {
                true => format!("{pipeline_indent}{INDENT}"),
                false => pipeline_indent.clone(),
            };
            let pipe = pipeline.pipes.get(position);
            let suffix = pipe.map_or_else(|| chain.clone(), |pipe| format!(" {}", pipe.text));
            let command_width = match piped {
                true => {
                    width(&command_indent)
                        + width(&text[command.start..command.end])
                        + width(&suffix)
                }
                false => line_width,
            };
            if piped
                && pipe.is_some()
                && let Some(next) = pipeline.commands.get(position + 1)
            {
                edits.push(Edit {
                    start: command.end,
                    end: next.start,
                    text: format!("{suffix}\n{pipeline_indent}{INDENT}"),
                });
            }
            if command_width > MAX_WIDTH {
                edits.extend(unassigned(text, command, &command_indent));
            }
        }
    }
    edits
}

fn pipelines_of(statement: &Statement) -> Vec<Pipeline<'_>> {
    let mut commands = statement.commands.iter();
    let Some(first) = commands.next() else {
        return Vec::new();
    };
    let pipeline = |command| Pipeline {
        commands: vec![command],
        pipes: Vec::new(),
        chain: None,
    };
    let mut pipelines = vec![pipeline(first)];
    for (operator, next) in statement.operators.iter().zip(commands) {
        let Some(current) = pipelines.last_mut() else {
            break;
        };
        if CHAINS.contains(&operator.text) {
            current.chain = Some(operator);
            pipelines.push(pipeline(next));
        } else {
            current.pipes.push(operator);
            current.commands.push(next);
        }
    }
    pipelines
}

/// The edits that put each variable a command sets on a line of its own, when
/// a command name follows them.
fn unassigned(text: &str, command: &Command, indent: &str) -> Vec<Edit> {
    let words = &command.words;
    let count = words
        .iter()
        .take_while(|word| is_assignment(&text[word.start..word.end]))
        .count();
    if count == words.len() {
        return Vec::new();
    }
    words[..count]
        .iter()
        .zip(&words[1..])
        .map(|(word, next)| Edit {
            start: word.end,
            end: next.start,
            text: format!("{CONTINUATION}\n{indent}"),
        })
        .collect()
}

/// Whether `word` starts `NAME=` or `NAME+=`.
fn is_assignment(word: &str) -> bool {
    let bytes = word.as_bytes();
    let name = bytes
        .iter()
        .position(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_')
        .unwrap_or(bytes.len());
    let rest = &bytes[name..];
    name > 0 && !bytes[0].is_ascii_digit() && (rest.starts_with(b"=") || rest.starts_with(b"+="))
}

fn apply(text: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|edit| edit.start);
    let mut formatted = String::with_capacity(text.len() + edits.len() * MAX_WIDTH);
    let mut from = 0;
    for edit in edits {
        formatted.push_str(&text[from..edit.start]);
        formatted.push_str(&edit.text);
        from = edit.end;
    }
    formatted.push_str(&text[from..]);
    formatted
}

fn line_start(text: &str, at: usize) -> usize {
    text.as_bytes()[..at]
        .iter()
        .rposition(|&byte| byte == NEWLINE)
        .map_or(0, |newline| newline + 1)
}

fn indent_of(text: &str, at: usize) -> &str {
    let start = line_start(text, at);
    let blanks = text.as_bytes()[start..]
        .iter()
        .take_while(|byte| BLANKS.contains(byte))
        .count();
    &text[start..start + blanks]
}

/// How many columns `text` takes, a code point to a column.
fn width(text: &str) -> usize {
    text.chars().count()
}

#[cfg(test)]
mod tests {
    use serde_json::Value;
    use workcell_shell::bash::{
        BashFragmentValue, BashNodeKind, BashOperatorKind, BashProgram, BashWord, parse_bash,
    };

    use super::format_shell;

    /// Shared with the web client's original in `caudra-serve/web`, so the two
    /// cannot drift on how a command is laid out.
    const SHARED_CASES: &str = include_str!("../testdata/shell-format.json");
    const OVER_THE_LIMIT_UNIT: &str = "a; b ";
    const OVER_THE_LIMIT_REPEATS: usize = 4_000;

    fn cases() -> Vec<(String, String, Option<String>)> {
        let cases: Vec<Value> = serde_json::from_str(SHARED_CASES).unwrap();
        cases
            .into_iter()
            .map(|case| {
                (
                    case["name"].as_str().unwrap().to_owned(),
                    case["input"].as_str().unwrap().to_owned(),
                    case["output"].as_str().map(str::to_owned),
                )
            })
            .collect()
    }

    #[test]
    fn every_shared_case_lays_out_as_the_web_does() {
        for (name, input, output) in cases() {
            assert_eq!(format_shell(&input), output, "{name}");
        }
    }

    #[test]
    fn a_laid_out_command_stays_laid_out() {
        for (name, _, output) in cases() {
            if let Some(output) = output {
                assert_eq!(
                    format_shell(&output).unwrap_or_else(|| output.clone()),
                    output,
                    "{name}"
                );
            }
        }
    }

    /// What bash runs: every command's words and assignments, and the
    /// operators joining them. A line break ends a statement as `;` does, so
    /// separators are left out; merging two statements would change the words.
    fn runs(program: &BashProgram) -> Vec<String> {
        let fragments = |word: &BashWord| -> Vec<BashFragmentValue> {
            word.fragments
                .iter()
                .map(|fragment| fragment.value.clone())
                .collect()
        };
        let commands = program.commands().map(|(_, command)| {
            let words: Vec<_> = command.words.iter().map(fragments).collect();
            let assignments: Vec<_> = command
                .assignments
                .iter()
                .map(|assignment| (&assignment.name, fragments(&assignment.value)))
                .collect();
            format!("{words:?} {assignments:?}")
        });
        let operators = program
            .nodes()
            .iter()
            .flat_map(|node| match &node.structure {
                BashNodeKind::AndOr { operator, .. }
                | BashNodeKind::Background { operator, .. } => {
                    vec![&operator.kind]
                }
                BashNodeKind::Pipeline { operators, .. } => {
                    operators.iter().map(|operator| &operator.kind).collect()
                }
                _ => Vec::new(),
            });
        commands
            .chain(
                operators
                    .filter(|kind| {
                        !matches!(
                            kind,
                            BashOperatorKind::Semicolon | BashOperatorKind::Newline
                        )
                    })
                    .map(|kind| format!("{kind:?}")),
            )
            .collect()
    }

    #[test]
    fn bash_runs_a_laid_out_command_as_it_runs_the_original() {
        for (name, input, output) in cases() {
            let Some(output) = output else {
                continue;
            };
            let parsed = (parse_bash(&input), parse_bash(&output));
            match parsed {
                (Ok(original), Ok(laid_out)) => {
                    assert_eq!(runs(&laid_out), runs(&original), "{name}");
                }
                (original, laid_out) => {
                    assert_eq!(original.is_ok(), laid_out.is_ok(), "{name}");
                }
            }
        }
    }

    #[test]
    fn a_source_past_the_limit_is_left_as_written() {
        assert_eq!(
            format_shell(&OVER_THE_LIMIT_UNIT.repeat(OVER_THE_LIMIT_REPEATS)),
            None
        );
    }
}
