//! How Bash reads a source, found from the source alone: its comments, the words and operators of
//! its commands, where each command's name stands, and whether anything in it expands. A parser's
//! tree is checked against this reading before its structure is trusted, so the reading may only
//! err towards reading less: fewer comments, names and tokens, or no reading at all.

use std::mem::take;
use std::ops::Range;
use std::str;

use super::variables::plain_identifier;

const BLANKS: &[u8] = b" \t";
/// What may stand beside a line continuation without Bash joining it into a token.
const SEPARATORS: &[u8] = b" \t\n";
const METACHARACTERS: &[u8] = b" \t\n;&|()<>";
/// After an operator a line continuation joins nothing unless the next byte extends it: a
/// metacharacter, or the `-` of `<<-`, `<&-` and `>&-`.
const OPERATOR_SUFFIX: u8 = b'-';
/// The operators Bash reads at a metacharacter, longest first, so the first that matches is the
/// token.
const OPERATORS: [&[u8]; 26] = [
    b";;&", b"<<<", b"<<-", b"&>>", b"<&-", b">&-", b";;", b";&", b"&&", b"||", b"|&", b"<<",
    b">>", b"<&", b">&", b"<>", b">|", b"&>", b";", b"&", b"|", b"(", b")", b"<", b">", b"\n",
];
const HEREDOCS: [&[u8]; 2] = [b"<<", b"<<-"];
const TAB_STRIPPING_HEREDOC: &[u8] = b"<<-";
/// Redirections that close a descriptor and take no target.
const CLOSING_REDIRECTS: [&[u8]; 2] = [b"<&-", b">&-"];
const REDIRECT_STARTS: &[u8] = b"<>";
const BOTH_STREAMS_REDIRECT: &[u8] = b"&>";
const SUBSHELL_OPERATORS: [&[u8]; 2] = [b"(", b")"];
const NEWLINE: &[u8] = b"\n";
const CONTINUATION: &[u8] = b"\\\n";
/// Reserved words after which a command's name may still stand.
const COMMAND_PREFIXES: [&[u8]; 9] = [
    b"!", b"{", b"if", b"then", b"elif", b"else", b"while", b"until", b"do",
];
/// Reserved words that end a compound command, which only redirections may follow.
const COMPOUND_ENDS: [&[u8]; 4] = [b"}", b"fi", b"done", b"esac"];
/// The reserved words that delimit a brace group.
const BRACES: [&[u8]; 2] = [b"{", b"}"];
/// What starts a compound command or a function definition where a command's name may stand,
/// whose commands this reading does not follow. `((` opens arithmetic before it is a word.
const COMPOUND_COMMANDS: [&[u8]; 9] = [
    b"if",
    b"while",
    b"until",
    b"for",
    b"select",
    b"case",
    b"function",
    b"coproc",
    b"[[",
];
/// Inside a command substitution a `case` pattern's `)` reads as the substitution's end here.
const CASE_KEYWORD: &[u8] = b"case";
/// What a backslash escapes in a double-quoted heredoc delimiter; before anything else it stays.
const DOUBLE_QUOTED_ESCAPES: &[u8] = b"$`\"\\";
/// `$[`, the old arithmetic expansion, is not followed.
const OLD_ARITHMETIC: &[u8] = b"$[";

/// The reading of a source. Words, operators and names are those of commands, at the top level
/// and inside `$(`, `<(` and `>(` substitutions, never inside quotes, backticks, `${…}`,
/// arithmetic or heredoc bodies.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Reading {
    comments: Vec<Range<usize>>,
    /// Sorted by start. A word holding a substitution holds the substitution's words too.
    words: Vec<Range<usize>>,
    /// In source order: control operators, newlines among them, and redirection operators.
    operators: Vec<Range<usize>>,
    /// Where the backslash of each line continuation stands.
    continuations: Vec<usize>,
    /// Where each command's name starts: its first word after the assignments, redirections and
    /// reserved words that may come before it. Sorted.
    names: Vec<usize>,
    /// Where each `{` and `}` Bash reads as a reserved word stands. Sorted.
    braces: Vec<usize>,
    /// In the order of their operators.
    heredocs: Vec<HeredocReading>,
    /// Whether the source holds what the permission analysis cannot classify: a substitution,
    /// a parameter expansion in braces, arithmetic, a subshell or function parentheses, a
    /// compound command other than a brace group, or an assignment where a command's name may
    /// stand.
    opaque: bool,
}

/// Where a heredoc's parts stand.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HeredocReading {
    pub(crate) operator: Range<usize>,
    pub(crate) delimiter: Range<usize>,
    /// Whether the delimiter quotes anything, so the body expands nothing.
    pub(crate) quoted: bool,
    /// From the line after the operator's to the start of the terminator's line.
    pub(crate) body: Range<usize>,
    /// The delimiter that ends the body, after the tabs `<<-` strips.
    pub(crate) terminator: Range<usize>,
}

impl Reading {
    pub(super) fn comments(&self) -> &[Range<usize>] {
        &self.comments
    }

    pub(crate) fn word_at(&self, start: usize) -> Option<&Range<usize>> {
        self.words
            .binary_search_by_key(&start, |word| word.start)
            .ok()
            .map(|index| &self.words[index])
    }

    pub(crate) fn is_word(&self, start: usize, end: usize) -> bool {
        self.word_at(start).is_some_and(|word| word.end == end)
    }

    pub(super) fn is_operator(&self, start: usize, end: usize) -> bool {
        self.operators
            .binary_search_by_key(&start, |operator| operator.start)
            .is_ok_and(|index| self.operators[index].end == end)
    }

    /// Whether `bytes[start..end]` holds only blanks, newlines when `lines`, and line
    /// continuations.
    pub(super) fn trivia(&self, bytes: &[u8], start: usize, end: usize, lines: bool) -> bool {
        let Some(gap) = bytes.get(start..end) else {
            return false;
        };
        let mut offset = 0;
        while offset < gap.len() {
            offset += match gap[offset..] {
                [b' ' | b'\t', ..] => 1,
                [b'\n', ..] if lines => 1,
                [b'\\', b'\n', ..]
                    if self.continuations.binary_search(&(start + offset)).is_ok() =>
                {
                    CONTINUATION.len()
                }
                _ => return false,
            };
        }
        true
    }

    pub(crate) fn names(&self) -> &[usize] {
        &self.names
    }

    pub(crate) fn names_command(&self, start: usize) -> bool {
        self.names.binary_search(&start).is_ok()
    }

    pub(super) fn is_brace(&self, start: usize) -> bool {
        self.braces.binary_search(&start).is_ok()
    }

    pub(super) fn heredoc(&self, operator: usize) -> Option<&HeredocReading> {
        self.heredocs
            .binary_search_by_key(&operator, |heredoc| heredoc.operator.start)
            .ok()
            .map(|index| &self.heredocs[index])
    }

    pub(crate) const fn opaque(&self) -> bool {
        self.opaque
    }

    /// `source[range]` with its tokens as written and each run of blanks and line continuations
    /// between two of them read as one space, or `None` when anything else stands between them
    /// or a token crosses the end of `range`.
    pub(crate) fn scope_text(&self, source: &str, range: Range<usize>) -> Option<String> {
        let bytes = source.as_bytes();
        let first =
            |tokens: &[Range<usize>]| tokens.partition_point(|token| token.start < range.start);
        let mut words = self.words[first(&self.words)..].iter().peekable();
        let mut operators = self.operators[first(&self.operators)..].iter().peekable();
        let mut text = String::with_capacity(range.len());
        let mut offset = range.start;
        loop {
            let token = match (words.peek(), operators.peek()) {
                (Some(word), Some(operator)) if operator.start < word.start => operators.next(),
                (Some(_), _) => words.next(),
                (None, _) => operators.next(),
            };
            let Some(token) = token.filter(|token| token.start < range.end) else {
                break;
            };
            if token.start < offset {
                continue;
            }
            if token.end > range.end || !self.trivia(bytes, offset, token.start, false) {
                return None;
            }
            if token.start > offset && !text.is_empty() {
                text.push(' ');
            }
            text.push_str(source.get(token.clone())?);
            offset = token.end;
        }
        self.trivia(bytes, offset, range.end, false).then_some(text)
    }

    pub(super) fn retained_bytes(&self) -> usize {
        let ranges = self
            .comments
            .capacity()
            .saturating_add(self.words.capacity())
            .saturating_add(self.operators.capacity())
            .saturating_mul(size_of::<Range<usize>>());
        let offsets = self
            .continuations
            .capacity()
            .saturating_add(self.names.capacity())
            .saturating_add(self.braces.capacity())
            .saturating_mul(size_of::<usize>());
        let heredocs = self
            .heredocs
            .capacity()
            .saturating_mul(size_of::<HeredocReading>());
        ranges.saturating_add(offsets).saturating_add(heredocs)
    }
}

/// The variable `word` assigns, when it is an assignment: a name, an optional subscript, then
/// `=` or `+=`.
pub(crate) fn assigned_name(word: &[u8]) -> Option<&[u8]> {
    let (first, rest) = word.split_first()?;
    if !(first.is_ascii_alphabetic() || *first == b'_') {
        return None;
    }
    let length = 1 + rest
        .iter()
        .position(|byte| !(byte.is_ascii_alphanumeric() || *byte == b'_'))
        .unwrap_or(rest.len());
    let (name, mut rest) = word.split_at(length);
    if let Some(subscript) = rest.strip_prefix(b"[") {
        let close = subscript.iter().position(|byte| *byte == b']')?;
        rest = &subscript[close + 1..];
    }
    (rest.starts_with(b"=") || rest.starts_with(b"+=")).then_some(name)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Position {
    /// Where a command starts, the only place Bash reads reserved words.
    Start,
    /// Where a command's name may stand after an assignment or a redirection.
    Command,
    /// A redirection's target, before a command's name.
    Target,
    /// After a command's name.
    Arguments,
}

/// The command being read at one level: the source itself, or a substitution.
#[derive(Clone, Copy)]
struct Frame {
    word: Option<usize>,
    position: Position,
}

impl Frame {
    const START: Self = Self {
        word: None,
        position: Position::Start,
    };
}

#[derive(Clone, Copy)]
enum Context {
    /// Commands, with the parentheses opened inside them when they are a substitution's.
    Commands {
        substitution: Option<usize>,
    },
    /// `$((` or `((`, with the parentheses opened inside it. It holds no comments and no
    /// heredocs, and `<<` there is a shift.
    Arithmetic {
        parens: usize,
    },
    Single,
    /// `$'`, whose backslash escapes a quote.
    AnsiC,
    Double,
    Backtick,
    /// `${`, which the first unescaped `}` closes, `quoted` inside double quotes.
    Parameter {
        quoted: bool,
    },
    /// The parentheses of `name=(…)`, which stay in the assignment's word.
    Array,
}

struct Heredoc {
    delimiter: Vec<u8>,
    strip_tabs: bool,
    /// Whether the delimiter quotes anything, so the body joins no continued lines.
    quoted: bool,
    /// How deep in the context stack its operator stood.
    depth: usize,
    /// Its place in [`Reading::heredocs`].
    index: usize,
}

struct Reader<'source> {
    bytes: &'source [u8],
    offset: usize,
    stack: Vec<Context>,
    /// One per [`Context::Commands`] on the stack.
    frames: Vec<Frame>,
    heredocs: Vec<Heredoc>,
    reading: Reading,
}

/// Reads `source` as Bash does, or `None` where this reading does not follow it: `$[`, a heredoc
/// delimiter that holds `$`, a backtick or a continued line, a heredoc still pending at a newline
/// inside double quotes, `$'…'`, `${…}`, backticks, arithmetic, an array or another substitution
/// than its own, a `$((` or `((` that closes as something other than arithmetic, a `#` or `(`
/// inside an array, a `case` inside a substitution, a line continuation inside a token, and a
/// source that ends inside a quote, an expansion, a substitution or a heredoc. Comments inside
/// backticks are left out, so a parser that reports one is not believed.
pub(crate) fn read(source: &str) -> Option<Reading> {
    let mut reader = Reader {
        bytes: source.as_bytes(),
        offset: 0,
        stack: vec![Context::Commands { substitution: None }],
        frames: vec![Frame::START],
        heredocs: Vec::new(),
        reading: Reading::default(),
    };
    while reader.offset < reader.bytes.len() {
        reader.step()?;
    }
    if reader.stack.len() != 1 || !reader.heredocs.is_empty() {
        return None;
    }
    reader.offset = reader.bytes.len();
    reader.end_word()?;
    let mut reading = reader.reading;
    reading.words.sort_unstable_by_key(|word| word.start);
    reading.names.sort_unstable();
    reading.braces.sort_unstable();
    Some(reading)
}

impl Reader<'_> {
    fn step(&mut self) -> Option<()> {
        let bytes = self.bytes;
        let rest = &bytes[self.offset..];
        let byte = rest[0];
        let next = rest.get(1).copied();
        let context = *self.stack.last()?;
        if rest.starts_with(CONTINUATION) && !matches!(context, Context::Single | Context::AnsiC) {
            return self.continuations(matches!(context, Context::Commands { .. }));
        }
        match context {
            Context::Commands { substitution } => return self.commands(rest, substitution),
            Context::Arithmetic { parens } => return self.arithmetic(rest, parens),
            Context::Array => return self.array(rest),
            Context::Single => {
                if byte == b'\'' {
                    self.stack.pop();
                }
                self.offset += 1;
            }
            context @ (Context::AnsiC | Context::Backtick) => {
                let close = if matches!(context, Context::AnsiC) {
                    b'\''
                } else {
                    b'`'
                };
                match byte {
                    b'\\' => self.offset += 2,
                    _ if byte == close => {
                        self.stack.pop();
                        self.offset += 1;
                    }
                    b'\n' if !self.heredocs.is_empty() => return None,
                    _ => self.offset += 1,
                }
            }
            context @ (Context::Double | Context::Parameter { .. }) => {
                let quoted = match context {
                    Context::Parameter { quoted } => quoted,
                    _ => true,
                };
                match (byte, next) {
                    (b'\\', _) => self.offset += 2,
                    (b'"', _) if matches!(context, Context::Double) => {
                        self.stack.pop();
                        self.offset += 1;
                    }
                    (b'}', _) if matches!(context, Context::Parameter { .. }) => {
                        self.stack.pop();
                        self.offset += 1;
                    }
                    (b'"', _) => self.open(Context::Double, 1),
                    (b'$', Some(b'\'')) if !quoted => self.open(Context::AnsiC, 2),
                    (b'\'', _) if !quoted => self.open(Context::Single, 1),
                    (b'\n', _) if !self.heredocs.is_empty() => return None,
                    _ => {
                        if !self.expansion(rest, quoted)? {
                            self.offset += 1;
                        }
                    }
                }
            }
        }
        Some(())
    }

    /// Removes the line continuations starting here, as Bash does before it splits tokens, and
    /// stops reading where that joins what stands on either side into one token, which the
    /// recorded offsets would no longer describe. `commands` records them, between tokens.
    fn continuations(&mut self, commands: bool) -> Option<()> {
        let start = self.offset;
        while self.bytes[self.offset..].starts_with(CONTINUATION) {
            if commands {
                self.reading.continuations.push(self.offset);
            }
            self.offset += CONTINUATION.len();
        }
        let separated = |byte: Option<&u8>| byte.is_none_or(|byte| SEPARATORS.contains(byte));
        let before = start
            .checked_sub(1)
            .and_then(|offset| self.bytes.get(offset));
        let after = self.bytes.get(self.offset);
        let after_operator = commands
            && self
                .reading
                .operators
                .last()
                .is_some_and(|operator| operator.end == start)
            && after.is_some_and(|byte| !METACHARACTERS.contains(byte) && *byte != OPERATOR_SUFFIX);
        (separated(before) || separated(after) || after_operator).then_some(())
    }

    fn open(&mut self, context: Context, length: usize) {
        self.stack.push(context);
        self.offset += length;
    }

    fn open_commands(&mut self, length: usize) {
        self.reading.opaque = true;
        self.frames.push(Frame::START);
        self.open(
            Context::Commands {
                substitution: Some(0),
            },
            length,
        );
    }

    /// Opens the expansion `rest` starts with, if it starts with one.
    fn expansion(&mut self, rest: &[u8], quoted: bool) -> Option<bool> {
        if rest.starts_with(OLD_ARITHMETIC) {
            return None;
        }
        match rest {
            [b'$', b'(', b'(', ..] => self.open(Context::Arithmetic { parens: 0 }, 3),
            [b'$', b'(', ..] => self.open_commands(2),
            [b'$', b'{', ..] => self.open(Context::Parameter { quoted }, 2),
            [b'`', ..] => self.open(Context::Backtick, 1),
            _ => return Some(false),
        }
        self.reading.opaque = true;
        Some(true)
    }

    fn arithmetic(&mut self, rest: &[u8], parens: usize) -> Option<()> {
        let mut nest = |parens| {
            if let Some(Context::Arithmetic { parens: open }) = self.stack.last_mut() {
                *open = parens;
            }
        };
        match rest {
            [b'\\', ..] => self.offset += 2,
            [b'(', ..] => {
                nest(parens + 1);
                self.offset += 1;
            }
            [b')', ..] if parens > 0 => {
                nest(parens - 1);
                self.offset += 1;
            }
            [b')', b')', ..] => {
                self.stack.pop();
                self.offset += 2;
            }
            [b')', ..] => return None,
            [b'\'', ..] => self.open(Context::Single, 1),
            [b'"', ..] => self.open(Context::Double, 1),
            [b'\n', ..] if !self.heredocs.is_empty() => return None,
            _ => {
                if !self.expansion(rest, false)? {
                    self.offset += 1;
                }
            }
        }
        Some(())
    }

    /// An array's elements, where this reading follows no comment and no nested parentheses.
    fn array(&mut self, rest: &[u8]) -> Option<()> {
        match rest {
            [b'\\', ..] => self.offset += 2,
            [b')', ..] => {
                self.stack.pop();
                self.offset += 1;
            }
            [b'\'', ..] => self.open(Context::Single, 1),
            [b'"', ..] => self.open(Context::Double, 1),
            [b'$', b'\'', ..] => self.open(Context::AnsiC, 2),
            [b'#' | b'(', ..] => return None,
            [b'\n', ..] if !self.heredocs.is_empty() => return None,
            _ => {
                if !self.expansion(rest, false)? {
                    self.offset += 1;
                }
            }
        }
        Some(())
    }

    fn commands(&mut self, rest: &[u8], substitution: Option<usize>) -> Option<()> {
        let word = self.frames.last()?.word;
        let word_start = word.is_none();
        if substitution.is_some() && word_start && starts_word(rest, CASE_KEYWORD) {
            return None;
        }
        match rest {
            [b'#', ..] if word_start => {
                let end = line_end(self.bytes, self.offset);
                self.reading.comments.push(self.offset..end);
                self.offset = end;
            }
            [b' ' | b'\t', ..] => {
                self.end_word()?;
                self.offset += 1;
            }
            [b'<' | b'>', b'(', ..] => {
                self.begin_word()?;
                self.open_commands(2);
            }
            [b'(', ..]
                if word.is_some_and(|start| {
                    let text = &self.bytes[start..self.offset];
                    text.ends_with(b"=") && assigned_name(text).is_some()
                }) =>
            {
                self.open(Context::Array, 1);
            }
            [b'(', b'(', ..] if word_start => {
                self.begin_word()?;
                self.reading.opaque = true;
                self.open(Context::Arithmetic { parens: 0 }, 2);
            }
            [byte, ..] if METACHARACTERS.contains(byte) => {
                self.end_word()?;
                self.operator(rest, substitution)?;
            }
            [byte, next @ ..] => {
                self.begin_word()?;
                if !self.expansion(rest, false)? {
                    match (byte, next.first()) {
                        (b'\\', _) => self.offset += 2,
                        (b'\'', _) => self.open(Context::Single, 1),
                        (b'"', _) => self.open(Context::Double, 1),
                        (b'$', Some(b'\'')) => self.open(Context::AnsiC, 2),
                        _ => self.offset += 1,
                    }
                }
            }
            [] => return None,
        }
        Some(())
    }

    fn operator(&mut self, rest: &[u8], substitution: Option<usize>) -> Option<()> {
        match (rest.first(), substitution) {
            (Some(b')'), Some(0)) => {
                self.stack.pop();
                self.frames.pop();
                self.offset += 1;
                return Some(());
            }
            (Some(b'(' | b')'), Some(parens)) => {
                let parens = if rest[0] == b'(' {
                    parens + 1
                } else {
                    parens - 1
                };
                if let Some(Context::Commands { substitution }) = self.stack.last_mut() {
                    *substitution = Some(parens);
                }
            }
            _ => {}
        }
        let token = *OPERATORS
            .iter()
            .find(|operator| rest.starts_with(operator))?;
        let start = self.offset;
        self.offset += token.len();
        self.reading.operators.push(start..self.offset);
        let frame = self.frames.last_mut()?;
        let redirect =
            REDIRECT_STARTS.contains(&token[0]) || token.starts_with(BOTH_STREAMS_REDIRECT);
        if SUBSHELL_OPERATORS.contains(&token) {
            self.reading.opaque = true;
        }
        if !redirect {
            frame.position = Position::Start;
        } else if matches!(frame.position, Position::Start | Position::Command) {
            frame.position = if CLOSING_REDIRECTS.contains(&token) {
                Position::Command
            } else {
                Position::Target
            };
        }
        if HEREDOCS.contains(&token) {
            let (mut heredoc, delimiter) =
                heredoc_start(self.bytes, self.offset, token == TAB_STRIPPING_HEREDOC)?;
            heredoc.depth = self.stack.len();
            heredoc.index = self.reading.heredocs.len();
            self.reading.heredocs.push(HeredocReading {
                operator: start..self.offset,
                delimiter: delimiter.clone(),
                quoted: heredoc.quoted,
                body: Range::default(),
                terminator: Range::default(),
            });
            self.heredocs.push(heredoc);
            self.offset = delimiter.end;
            self.word(delimiter)?;
        }
        if token == NEWLINE && !self.heredocs.is_empty() {
            if self
                .heredocs
                .iter()
                .any(|heredoc| heredoc.depth != self.stack.len())
            {
                return None;
            }
            self.offset = skip_bodies(
                self.bytes,
                self.offset,
                take(&mut self.heredocs),
                &mut self.reading.heredocs,
            )?;
        }
        Some(())
    }

    fn begin_word(&mut self) -> Option<()> {
        self.frames.last_mut()?.word.get_or_insert(self.offset);
        Some(())
    }

    /// Ends the word in progress before any line continuations that close it, which Bash
    /// removes.
    fn end_word(&mut self) -> Option<()> {
        let Some(start) = self.frames.last_mut()?.word.take() else {
            return Some(());
        };
        let mut end = self.offset;
        let mut closing = self.reading.continuations.iter().rev();
        while closing
            .next()
            .is_some_and(|&continuation| continuation + CONTINUATION.len() == end)
        {
            end -= CONTINUATION.len();
        }
        self.word(start..end)?;
        Some(())
    }

    fn word(&mut self, word: Range<usize>) -> Option<()> {
        let bytes = self.bytes;
        let text = &bytes[word.clone()];
        let descriptor = descriptor(text, bytes.get(word.end));
        let position = self.frames.last()?.position;
        let reserved = position == Position::Start && !descriptor;
        if reserved && COMPOUND_COMMANDS.contains(&text) {
            self.reading.opaque = true;
        }
        if reserved && BRACES.contains(&text) {
            self.reading.braces.push(word.start);
        }
        let position = match position {
            Position::Target => Position::Command,
            Position::Arguments => Position::Arguments,
            _ if descriptor => position,
            Position::Start if COMMAND_PREFIXES.contains(&text) => Position::Start,
            _ if assigned_name(text).is_some() => {
                self.reading.opaque = true;
                Position::Command
            }
            Position::Start if COMPOUND_ENDS.contains(&text) => Position::Arguments,
            Position::Start | Position::Command => {
                self.reading.names.push(word.start);
                Position::Arguments
            }
        };
        self.frames.last_mut()?.position = position;
        self.reading.words.push(word);
        Some(())
    }
}

/// Whether Bash reads `word`, followed by `next`, as the descriptor of a redirection: digits
/// that fit an `int`, or `{name}`, right before `<` or `>`.
pub(crate) fn descriptor(word: &[u8], next: Option<&u8>) -> bool {
    if !next.is_some_and(|next| REDIRECT_STARTS.contains(next)) {
        return false;
    }
    let text = str::from_utf8(word).unwrap_or_default();
    match text
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
    {
        Some(name) => plain_identifier(name),
        None => text.bytes().all(|byte| byte.is_ascii_digit()) && text.parse::<i32>().is_ok(),
    }
}

fn starts_word(rest: &[u8], word: &[u8]) -> bool {
    rest.strip_prefix(word).is_some_and(|after| {
        after
            .first()
            .is_none_or(|byte| METACHARACTERS.contains(byte))
    })
}

fn line_end(bytes: &[u8], offset: usize) -> usize {
    bytes[offset..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(bytes.len(), |newline| offset + newline)
}

/// The heredoc whose operator ends at `offset`, and its delimiter word. A delimiter that holds
/// `$`, a backtick or a continued line, or none at all, is not followed.
fn heredoc_start(
    bytes: &[u8],
    mut offset: usize,
    strip_tabs: bool,
) -> Option<(Heredoc, Range<usize>)> {
    while bytes.get(offset).is_some_and(|byte| BLANKS.contains(byte)) {
        offset += 1;
    }
    let start = offset;
    let mut delimiter = Vec::new();
    let mut quote = None;
    let mut quoted = false;
    while let Some(&byte) = bytes.get(offset) {
        match (quote, byte) {
            (Some(open), _) if byte == open => quote = None,
            (Some(b'"') | None, b'\\') if bytes.get(offset + 1) == Some(&b'\n') => return None,
            (None, b'\\') => {
                quoted = true;
                offset += 1;
                delimiter.push(*bytes.get(offset)?);
            }
            (Some(b'"'), b'\\') => {
                let escaped = *bytes.get(offset + 1)?;
                if DOUBLE_QUOTED_ESCAPES.contains(&escaped) {
                    offset += 1;
                    delimiter.push(escaped);
                } else {
                    delimiter.push(byte);
                }
            }
            (Some(b'"') | None, b'$' | b'`') => return None,
            (None, b'\'' | b'"') => {
                quoted = true;
                quote = Some(byte);
            }
            (None, _) if METACHARACTERS.contains(&byte) => break,
            _ => delimiter.push(byte),
        }
        offset += 1;
    }
    (quote.is_none() && !delimiter.is_empty()).then_some((
        Heredoc {
            delimiter,
            strip_tabs,
            quoted,
            depth: 0,
            index: 0,
        },
        start..offset,
    ))
}

/// Skips the bodies of `heredocs`, in order, from the line starting at `offset`, and records
/// where each body and terminator stands in `readings`. An unquoted body joins a line ending in
/// an unescaped backslash to the next before it looks for the delimiter, and `<<-` strips the
/// tabs that start the joined line. A body the source ends inside is not followed.
fn skip_bodies(
    bytes: &[u8],
    mut offset: usize,
    heredocs: Vec<Heredoc>,
    readings: &mut [HeredocReading],
) -> Option<usize> {
    let mut line = Vec::new();
    for heredoc in heredocs {
        let body = offset;
        let mut line_start = offset;
        line.clear();
        let terminator = loop {
            if offset >= bytes.len() {
                return None;
            }
            let end = line_end(bytes, offset);
            let physical = &bytes[offset..end];
            offset = (end + 1).min(bytes.len());
            let escapes = physical
                .iter()
                .rev()
                .take_while(|byte| **byte == b'\\')
                .count();
            if !heredoc.quoted && end < bytes.len() && escapes % 2 == 1 {
                line.extend_from_slice(&physical[..physical.len() - 1]);
                continue;
            }
            line.extend_from_slice(physical);
            let tabs = if heredoc.strip_tabs {
                line.iter().take_while(|byte| **byte == b'\t').count()
            } else {
                0
            };
            if line[tabs..] == heredoc.delimiter {
                break line_start + tabs..end;
            }
            line.clear();
            line_start = offset;
        };
        let reading = readings.get_mut(heredoc.index)?;
        reading.body = body..line_start;
        reading.terminator = terminator;
    }
    Some(offset)
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use test_case::test_case;

    use super::{HeredocReading, assigned_name, descriptor, read};

    #[test_case("# a", Some(0..3); "whole_line")]
    #[test_case("echo hi # x\nrm -rf ~", Some(8..11); "ends_at_its_line")]
    #[test_case("echo a#b", None; "inside_a_word")]
    #[test_case("echo \\\n# b", Some(7..10); "after_a_continuation_between_words")]
    #[test_case("echo '# a'", None; "single_quoted")]
    #[test_case("echo \"# a\" # b", Some(11..14); "double_quoted")]
    #[test_case("echo $'\\' # a' # b", Some(15..18); "ansi_c_quoted")]
    #[test_case("echo \"$(echo # a\n)\"", Some(13..16); "in_a_substitution_in_quotes")]
    #[test_case("echo $(( 2#11 )) # a", Some(17..20); "after_arithmetic")]
    #[test_case("(( 2#11 )) # a", Some(11..14); "after_an_arithmetic_command")]
    #[test_case("echo $(( 1 << 2 ))\n# a", Some(19..22); "shift_inside_arithmetic")]
    #[test_case("echo ${x:-{a} # b}", Some(14..18); "after_the_first_brace_closes_a_parameter")]
    #[test_case("echo ${x#y} $#", None; "parameter_operators")]
    #[test_case("echo `echo # a`", None; "inside_backticks")]
    #[test_case("echo <(true)#x; echo after", None; "after_a_process_substitution")]
    #[test_case("echo a>(true)#x", None; "after_a_process_substitution_inside_a_word")]
    #[test_case("(true)#x", Some(6..8); "after_a_subshell")]
    #[test_case("case a in a)#x\necho;; esac", Some(12..14); "after_a_case_pattern")]
    #[test_case("cat <<EOF\n# a\nEOF\n# b", Some(18..21); "heredoc_body")]
    #[test_case("cat <<-'E F'\n\t# a\n\tE F\n# b", Some(23..26); "quoted_tab_stripped_heredoc")]
    #[test_case("cat <<'E'\na\\\nE\n# b", Some(15..18); "quoted_heredoc_keeps_a_trailing_backslash")]
    #[test_case("cat <<\"E\\F\"\nEF\nE\\F\n# b", Some(19..22); "double_quoted_delimiter_keeps_a_backslash")]
    #[test_case("cat <<\"E\\$F\"\nE\\$F\nE$F\n# b", Some(22..25); "double_quoted_delimiter_drops_an_escaping_backslash")]
    #[test_case("cat <<E\\F\nE\\F\nEF\n# b", Some(17..20); "unquoted_delimiter_drops_a_backslash")]
    #[test_case("cat <<E 'a\nb'\n# a\nE\n# b", Some(20..23); "heredoc_after_a_newline_in_single_quotes")]
    #[test_case("cat <<EOF\na\\\nEOF\n# $(echo EXEC)\nEOF\n# b", Some(36..39); "unquoted_heredoc_joins_continued_lines")]
    #[test_case("cat <<EOF\n\\\nEOF\n# b", Some(16..19); "a_joined_line_can_be_the_delimiter")]
    #[test_case("cat <<EOF\na\\\\\nEOF\n# b", Some(18..21); "an_escaped_backslash_joins_nothing")]
    #[test_case("cat <<-EOF\n\ta\\\n\tEOF\n# x\nEOF\n# b", Some(28..31); "tabs_strip_only_where_a_joined_line_starts")]
    #[test_case("a=(1 2) # b", Some(8..11); "after_an_array")]
    #[test_case("cat <<<'# a' # b", Some(13..16); "herestring")]
    #[test_case("echo \"$(cat <<E\n# a\nE\n)\" # b", Some(25..28); "heredoc_in_a_substitution_in_quotes")]
    fn comments_are_where_bash_reads_them(source: &str, expected: Option<Range<usize>>) {
        let reading = read(source).expect("a reading");
        assert_eq!(reading.comments(), Vec::from_iter(expected));
    }

    #[test_case("cat <<$X\n# a\n"; "expanding_delimiter")]
    #[test_case("cat <<E \"\n\"\nE\n"; "heredoc_body_inside_quotes")]
    #[test_case("echo $(case a in a) echo \" # \";; esac)"; "case_in_a_substitution")]
    #[test_case("echo $[ 1 ]"; "old_arithmetic")]
    #[test_case("echo $((echo b) )"; "substitution_of_a_subshell")]
    #[test_case("((echo a) )"; "nested_subshells")]
    #[test_case("cat <<E $(echo\n)\nE\n"; "heredoc_pending_inside_another_substitution")]
    #[test_case("a=(1 # )\n)"; "comment_in_an_array")]
    #[test_case("echo a\\\nb"; "continuation_inside_a_word")]
    #[test_case("echo a\\\n#b"; "continuation_before_a_hash_inside_a_word")]
    #[test_case("echo \"$\\\n((1+2))\""; "continuation_joining_arithmetic_in_quotes")]
    #[test_case("echo $\\\n{HOME}"; "continuation_joining_a_parameter")]
    #[test_case("A\\\n=1 cmd"; "continuation_joining_an_assignment")]
    #[test_case("a &\\\n& b"; "continuation_joining_an_operator")]
    #[test_case("cat <<\\\n-E\n\tx\n\tE\n"; "continuation_joining_tab_stripping")]
    #[test_case("echo >&\\\n-"; "continuation_joining_a_close")]
    #[test_case("echo 2\\\n>x"; "continuation_joining_a_descriptor")]
    #[test_case("echo 'x"; "unterminated_single_quote")]
    #[test_case("echo \"x"; "unterminated_double_quote")]
    #[test_case("echo $'x"; "unterminated_ansi_c_quote")]
    #[test_case("echo `x"; "unterminated_backticks")]
    #[test_case("echo $(x"; "unterminated_substitution")]
    #[test_case("echo ${x"; "unterminated_parameter")]
    #[test_case("echo $((1"; "unterminated_arithmetic")]
    #[test_case("a=(1"; "unterminated_array")]
    #[test_case("cat <<E"; "heredoc_without_a_body")]
    #[test_case("cat <<E\nx\n"; "heredoc_without_a_terminator")]
    #[test_case("echo \"x\\"; "trailing_backslash_in_quotes")]
    fn sources_it_cannot_follow_have_no_reading(source: &str) {
        assert_eq!(read(source), None);
    }

    #[test_case("echo \\\n  hi"; "between_words")]
    #[test_case("git\\\n status"; "closing_a_word")]
    #[test_case("a |\\\nb"; "after_a_pipe")]
    #[test_case("a &&\\\nb"; "after_a_list_operator")]
    #[test_case("cat >\\\nout"; "after_a_redirection")]
    #[test_case("echo \"a \\\nb\""; "after_a_blank_in_quotes")]
    #[test_case("echo a\\\n"; "at_the_end")]
    #[test_case("echo $'a\\\nb'"; "kept_in_ansi_c_quotes")]
    fn continuations_that_join_no_token_are_read(source: &str) {
        assert!(read(source).is_some());
    }

    #[test_case("2", b'>', true; "digits")]
    #[test_case("0002", b'<', true; "leading_zeros")]
    #[test_case("2147483647", b'>', true; "largest_int")]
    #[test_case("2147483648", b'>', false; "past_an_int")]
    #[test_case("99999999999999999999", b'>', false; "past_any_integer")]
    #[test_case("{fd}", b'>', true; "named")]
    #[test_case("{_1}", b'<', true; "named_with_an_underscore")]
    #[test_case("{1a}", b'>', false; "named_with_a_leading_digit")]
    #[test_case("{a-b}", b'>', false; "named_with_a_dash")]
    #[test_case("{}", b'>', false; "unnamed")]
    #[test_case("tag", b'>', false; "word")]
    #[test_case("2", b'&', false; "before_both_streams")]
    fn descriptors_are_what_bash_reads_before_a_redirection(word: &str, next: u8, expected: bool) {
        assert_eq!(descriptor(word.as_bytes(), Some(&next)), expected);
    }

    #[test_case("{ a; } && { b; }", &[0, 5, 10, 15]; "brace_groups")]
    #[test_case("echo { }; {", &[10]; "arguments_are_not_braces")]
    #[test_case("2>x { a; }", &[9]; "not_after_a_redirection")]
    #[test_case("! { a; }", &[2, 7]; "after_a_bang")]
    fn braces_are_reserved_words_where_a_command_starts(source: &str, expected: &[usize]) {
        assert_eq!(read(source).expect("a reading").braces, expected);
    }

    #[test_case("cat <<-'E'\n\tx\n\tE\nrest", 4..7, 7..10, true, 11..14, 15..16; "quoted_tab_stripped")]
    #[test_case("cat <<E\nE", 4..6, 6..7, false, 8..8, 8..9; "empty_at_the_end")]
    #[test_case("cat <<E\na\\\nE\nE\n", 4..6, 6..7, false, 8..13, 13..14; "joined_line")]
    fn heredocs_are_where_bash_reads_them(
        source: &str,
        operator: Range<usize>,
        delimiter: Range<usize>,
        quoted: bool,
        body: Range<usize>,
        terminator: Range<usize>,
    ) {
        let reading = read(source).expect("a reading");
        assert_eq!(
            reading.heredoc(operator.start),
            Some(&HeredocReading {
                operator,
                delimiter,
                quoted,
                body,
                terminator,
            })
        );
    }

    #[test_case("git\\\n   status --short", Some("git status --short"); "continuation_and_blanks")]
    #[test_case("cat a\t\tb  >out 2>&1", Some("cat a b >out 2>&1"); "redirections_keep_their_spacing")]
    #[test_case("cat 'a  b' \"c\td\"", Some("cat 'a  b' \"c\td\""); "quoted_blanks")]
    #[test_case("cat x\r", Some("cat x\r"); "carriage_return")]
    #[test_case("cat x\u{a0}y", Some("cat x\u{a0}y"); "no_break_space")]
    #[test_case("cat $(a  b) c", Some("cat $(a  b) c"); "substitution")]
    #[test_case("cat a # b", None; "comment")]
    fn scope_text_folds_only_what_bash_reads_as_blanks(source: &str, expected: Option<&str>) {
        let reading = read(source).expect("a reading");
        assert_eq!(
            reading.scope_text(source, 0..source.len()).as_deref(),
            expected
        );
    }

    #[test_case("echo hi\nrm -rf ~", &[0..4, 5..7, 8..10, 11..14, 15..16]; "newline_separates")]
    #[test_case("echo hi; rm", &[0..4, 5..7, 9..11]; "semicolon_separates")]
    #[test_case("echo 'a b' c\\ d", &[0..4, 5..10, 11..15]; "quoted_blanks_join")]
    #[test_case("echo a\\\\\nrm", &[0..4, 5..8, 9..11]; "escaped_backslash_ends_before_a_newline")]
    #[test_case("git\\\n status", &[0..3, 6..12]; "continuation_closing_a_word")]
    #[test_case("declare -a a=(1 \"2 3\") x", &[0..7, 8..10, 11..22, 23..24]; "array_assignment")]
    #[test_case("echo $(rm -rf ~)", &[0..4, 5..16, 7..9, 10..13, 14..15]; "substitution_words")]
    #[test_case("2>/dev/null cmd", &[0..1, 2..11, 12..15]; "descriptor_and_target")]
    fn words_are_what_bash_splits(source: &str, expected: &[Range<usize>]) {
        let reading = read(source).expect("a reading");
        let mut expected = expected.to_vec();
        expected.sort_by_key(|word| word.start);
        assert_eq!(reading.words, expected);
    }

    #[test_case("echo hi; rm -rf ~", &[0, 9]; "after_a_separator")]
    #[test_case("A=1 >out 2>&1 cmd arg", &[14]; "after_assignments_and_redirections")]
    #[test_case("if a; then b; fi && { c; } | ! d", &[3, 11, 22, 31]; "after_reserved_words")]
    #[test_case("echo $(rm -rf ~) `id`", &[0, 7]; "inside_substitutions_not_backticks")]
    #[test_case("cat <<EOF a\nrm\nEOF\nb", &[0, 19]; "never_in_a_heredoc_body")]
    #[test_case("a 2>x b", &[0]; "never_an_argument")]
    #[test_case("exec 3>&- cmd", &[0]; "closing_takes_no_target")]
    #[test_case(">&- cmd", &[4]; "closing_before_the_name")]
    #[test_case(">x if; A=1 }", &[3, 11]; "reserved_words_after_a_redirection_or_an_assignment")]
    fn names_follow_what_may_precede_them(source: &str, expected: &[usize]) {
        assert_eq!(read(source).expect("a reading").names(), expected);
    }

    #[test_case("echo $(id)", true; "command_substitution")]
    #[test_case("echo \"`id`\"", true; "backticks_in_quotes")]
    #[test_case("cat <(id)", true; "process_substitution")]
    #[test_case("echo ${HOME}", true; "braced_parameter")]
    #[test_case("echo $(( 1 ))", true; "arithmetic")]
    #[test_case("(cd x)", true; "subshell")]
    #[test_case("f() { id; }", true; "function")]
    #[test_case("PATH=x ls", true; "leading_assignment")]
    #[test_case("echo $HOME a=b '$(id)'", false; "plain_parameter_assignment_operand_and_quotes")]
    #[test_case("cat <<'E'\n$(id)\nE\n", false; "quoted_heredoc_body")]
    #[test_case("case x in esac", true; "case")]
    #[test_case("function f { :; }", true; "function_keyword")]
    #[test_case("for x in a; do :; done", true; "for")]
    #[test_case("select x in a; do :; done", true; "select")]
    #[test_case("if a; then b; fi", true; "if")]
    #[test_case("while a; do b; done", true; "while")]
    #[test_case("until a; do b; done", true; "until")]
    #[test_case("coproc cat", true; "coproc")]
    #[test_case("a && [[ -f x ]]", true; "conditional")]
    #[test_case("echo case for function [[ if", false; "reserved_words_as_arguments")]
    #[test_case("{ a; }", false; "brace_group")]
    fn opacity_comes_from_the_source(source: &str, opaque: bool) {
        assert_eq!(read(source).expect("a reading").opaque(), opaque);
    }

    #[test_case("echo hi ; rm &", &[8..9, 13..14]; "semicolon_and_background")]
    #[test_case("a&&b|&c", &[1..3, 4..6]; "longest_first")]
    #[test_case("a 2>&1 &>x <&- >|y", &[3..5, 7..9, 11..14, 15..17]; "redirections")]
    #[test_case("echo ';' \"|\" \\&", &[]; "quoted_metacharacters")]
    fn operators_are_unquoted_metacharacters(source: &str, expected: &[Range<usize>]) {
        assert_eq!(read(source).expect("a reading").operators, expected);
    }

    #[test_case("echo \\\nhi", &[5]; "between_words")]
    #[test_case("echo a\\\\\nrm", &[]; "escaped_backslash")]
    #[test_case("echo '\\\n'", &[]; "single_quoted")]
    fn continuations_are_unescaped(source: &str, expected: &[usize]) {
        assert_eq!(read(source).expect("a reading").continuations, expected);
    }

    #[test_case("A=1", Some("A"); "plain")]
    #[test_case("A+=1", Some("A"); "append")]
    #[test_case("a_1[x y]=1", Some("a_1"); "subscript")]
    #[test_case("1A=1", None; "leading_digit")]
    #[test_case("\"A\"=1", None; "quoted_name")]
    #[test_case("--a=1", None; "option")]
    #[test_case("A[1=1", None; "unclosed_subscript")]
    fn assignments_start_with_a_name(word: &str, expected: Option<&str>) {
        assert_eq!(assigned_name(word.as_bytes()), expected.map(str::as_bytes));
    }
}
