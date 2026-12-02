//! A DOCX file's tracked changes and comments, shown where they are in [CriticMarkup] in Markdown
//! and text:
//!
//! - An insertion is `{++text++}` and a deletion `{--text--}`, each followed by who made it and
//!   on which day when the file says, as in `{>>inserted by Ana Lima, 2026-11-03<<}` or
//!   `{>>deleted by Ana Lima<<}`. Moved text is a deletion where it was, `moved away by`, and an
//!   insertion where it went, `moved here by`. Neighbouring changes of one kind by the same
//!   person on the same day read as one.
//! - A comment follows the text it marks, as `{==marked text==}{>>Ana Lima: the comment<<}`, or
//!   stands alone as `{>>Ana Lima: the comment<<}` where it marks no text. Its replies follow it,
//!   each as `{>>Ben Ode (reply): the reply<<}`. A comment whose place does not show, such as one
//!   in a footnote, follows the document in a paragraph of its own.
//!
//! Changes to formatting are counted, not shown. Tracked changes in headers, footers and notes
//! show as accepted.
//!
//! office_oxide shows insertions as plain text, drops deletions, and lists comments after the
//! document. So before it reads the document, [`mark`] rewrites its main part: a deletion becomes
//! an insertion office_oxide keeps, and a marker run, text no document can foresee, goes where each
//! change and comment range starts and ends. The comments part is emptied. [`Marks::render`] then
//! replaces each marker in office_oxide's answer with the notation. The main part and the
//! comments parts are the ones office_oxide reads: found through the package's relationships, or
//! the main part without them through its content type, in the entry of their name or else the
//! first whose name matches it in any case.
//!
//! [CriticMarkup]: https://github.com/CriticMarkup/CriticMarkup-toolkit

use std::collections::HashMap;
use std::fmt::{Display, Write as _};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::Write as _;
use std::mem;

use memchr::memmem::Finder;
use office_oxide::core::markdown::escape_text;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesEnd, BytesRef, BytesStart, Event};
use quick_xml::{Reader, Writer, XmlVersion};
use serde::{Deserialize, Serialize};

use crate::package::Package;
use crate::{MAX_XML_DEPTH, OfficeError, Output};

const PACKAGE_RELATIONSHIPS: &str = "_rels/.rels";
const CONTENT_TYPES: &str = "[Content_Types].xml";
/// Where the relationships of a part are: this folder beside it, in a file of its name with this
/// extension.
const RELATIONSHIPS_FOLDER: &str = "_rels/";
const RELATIONSHIPS_EXTENSION: &str = ".rels";
const FOLDER_SEPARATOR: char = '/';
const PARENT_FOLDER: &str = "..";
const SAME_FOLDER: &str = ".";
const RELATIONSHIP: &str = "Relationship";
const TYPE: &str = "Type";
const TARGET: &str = "Target";
const TARGET_MODE: &str = "TargetMode";
const EXTERNAL: &str = "External";
const OVERRIDE: &str = "Override";
const PART_NAME: &str = "PartName";
const CONTENT_TYPE: &str = "ContentType";
/// The prefix of a strict document's relationship types, read as [`TRANSITIONAL_RELATIONSHIPS`].
const STRICT_RELATIONSHIPS: &str = "http://purl.oclc.org/ooxml/officeDocument/relationships/";
const TRANSITIONAL_RELATIONSHIPS: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/";
const MAIN_RELATIONSHIP: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument";
const COMMENTS_RELATIONSHIP: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments";
const COMMENTS_EXTENDED_RELATIONSHIP: &str =
    "http://schemas.microsoft.com/office/2011/relationships/commentsExtended";
/// The content types of a DOCX file's main part: a document or a template, with or without macros.
const MAIN_CONTENT_TYPES: &[&str] = &[
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.template.main+xml",
    "application/vnd.ms-word.document.macroEnabled.main+xml",
    "application/vnd.ms-word.template.macroEnabledTemplate.main+xml",
];
/// The comments part office_oxide reads in place of the document's, with no comment to list.
const EMPTY_COMMENTS: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
const PARAGRAPH: &str = "p";
const RUN: &str = "r";
const TEXT: &str = "t";
const INSERTION: &str = "ins";
const DELETION: &str = "del";
const MOVED_TO: &str = "moveTo";
const MOVED_FROM: &str = "moveFrom";
const DELETED_TEXT: &str = "delText";
const DELETED_FIELD: &str = "delInstrText";
const FIELD: &str = "instrText";
const COMMENT: &str = "comment";
const COMMENT_RANGE_START: &str = "commentRangeStart";
const COMMENT_RANGE_END: &str = "commentRangeEnd";
const COMMENT_REFERENCE: &str = "commentReference";
const COMMENT_EXTENDED: &str = "commentEx";
const TAB: &str = "tab";
const BREAK: &str = "br";
const ID: &str = "id";
const AUTHOR: &str = "author";
const DATE: &str = "date";
const PARAGRAPH_ID: &str = "paraId";
const PARENT_PARAGRAPH_ID: &str = "paraIdParent";
/// The elements that change formatting, which are counted.
const FORMATTING_CHANGES: &[&str] = &[
    "rPrChange",
    "pPrChange",
    "sectPrChange",
    "tblPrChange",
    "trPrChange",
    "tcPrChange",
];
/// The elements that hold runs inside a paragraph, where a marker run may go.
const RUN_CONTAINERS: &[&str] = &[
    PARAGRAPH,
    "ins",
    DELETION,
    MOVED_TO,
    MOVED_FROM,
    "hyperlink",
    "smartTag",
    "sdtContent",
    "fldSimple",
    "customXml",
    "dir",
    "bdo",
];
/// What starts and ends a marker: characters from a private use plane. A document may hold them
/// too, so a marker's start is followed by a nonce drawn for each document, of
/// [`NONCE_DIGITS`] hexadecimal digits, which the document cannot foresee.
const MARKER_START: char = '\u{F0000}';
const MARKER_END: char = '\u{F0001}';
const NONCE_DIGITS: usize = 16;
/// The most digits a marker's index has: those of `usize::MAX`.
const MAX_INDEX_DIGITS: usize = 20;
const OPEN: char = 'o';
const CLOSE: char = 'c';
const RANGE_START: char = 's';
const RANGE_END: char = 'e';
const RANGE_BREAK: char = 'b';
const REFERENCE: char = 'r';
const DAY_END: char = 'T';
const REPLY: &str = " (reply)";
const INSERTION_OPEN: &str = "{++";
const INSERTION_CLOSE: &str = "++}";
const DELETION_OPEN: &str = "{--";
const DELETION_CLOSE: &str = "--}";
const RANGE_OPEN: &str = "{==";
const RANGE_CLOSE: &str = "==}";
const COMMENT_OPEN: &str = "{>>";
const COMMENT_CLOSE: &str = "<<}";
/// Each CriticMarkup delimiter, and it as text in a note: with a backslash before its brace.
const CRITIC_DELIMITERS: &[(&str, &str)] = &[
    ("{++", "\\{++"),
    ("{--", "\\{--"),
    ("{==", "\\{=="),
    ("{>>", "\\{>>"),
    ("{~~", "\\{~~"),
    ("++}", "++\\}"),
    ("--}", "--\\}"),
    ("==}", "==\\}"),
    ("<<}", "<<\\}"),
    ("~~}", "~~\\}"),
];
const PARAGRAPH_BREAK: &str = "\n\n";
const COMMENT_SEPARATOR: &str = " ";

/// How many comments and tracked changes a DOCX file holds. Each change counts once per element
/// that records it, as Word lists them: an inserted paragraph counts for its text and again for
/// its paragraph mark.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub comments: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub formatting_changes: usize,
}

/// A DOCX file read for its review: its counts, and its main part marked for office_oxide.
pub(crate) struct Marked {
    pub(crate) review: Review,
    pub(crate) marks: Marks,
    /// The entries of the parts read, none when the file has no main part.
    parts: Option<Parts>,
    document: Vec<u8>,
}

/// The entries of a DOCX file's main part and comments parts.
struct Parts {
    document: String,
    comments: Option<String>,
    comments_extended: Option<String>,
}

/// What each marker in a marked document stands for.
pub(crate) struct Marks {
    /// What every marker starts with: [`MARKER_START`] and the nonce.
    prefix: String,
    changes: Vec<Change>,
    comments: Vec<Comment>,
    breaks: Vec<Break>,
}

/// Where a comment's range meets the end of a paragraph it goes on past: it pauses there, or ends
/// there when what follows up to its end holds no run.
struct Break {
    comment: usize,
    ends: bool,
}

/// Where a token stands in a comment's range.
#[derive(Clone, Copy, PartialEq)]
enum Edge {
    Start,
    Pause,
    End,
}

#[derive(Clone, Copy, PartialEq)]
enum ChangeKind {
    Inserted,
    Deleted,
    MovedHere,
    MovedAway,
}

struct Change {
    kind: ChangeKind,
    author: Option<String>,
    /// The day, from the start of the date the file gives.
    day: Option<String>,
}

struct Comment {
    id: String,
    author: Option<String>,
    text: String,
    /// The `paraId` of its last paragraph, which a reply names as its parent.
    last_paragraph: Option<String>,
    /// The comment that starts the thread it replies in.
    thread: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Marker {
    Open(usize),
    Close(usize),
    RangeStart(usize),
    RangeEnd(usize),
    /// The [`Break`] of this index.
    RangeBreak(usize),
    Reference(usize),
}

enum Token<'a> {
    Text(&'a str),
    Marker(Marker),
}

/// Reads the comments and tracked changes of the DOCX archive `bytes` and marks its main part.
pub(crate) fn mark(bytes: &[u8]) -> Result<Marked, OfficeError> {
    let mut package = Package::open(bytes)?;
    let Some(parts) = parts(&mut package)? else {
        return Ok(Marked {
            review: Review::default(),
            marks: Marks {
                prefix: String::new(),
                changes: Vec::new(),
                comments: Vec::new(),
                breaks: Vec::new(),
            },
            parts: None,
            document: Vec::new(),
        });
    };
    let comments = match &parts.comments {
        Some(part) => {
            let markup = package.read(part)?.unwrap_or_default();
            let extended = match &parts.comments_extended {
                Some(extended) => package.read(extended)?.map(|markup| (extended, markup)),
                None => None,
            };
            let extended = extended
                .as_ref()
                .map(|(part, markup)| (part.as_str(), markup.as_slice()));
            comments(part, &markup, extended)?
        }
        None => Vec::new(),
    };
    let markup = package.read(&parts.document)?.unwrap_or_default();
    let ids = comments
        .iter()
        .enumerate()
        .map(|(index, comment)| (comment.id.as_str(), index))
        .collect();
    let prefix = format!(
        "{MARKER_START}{:0width$x}",
        RandomState::new().build_hasher().finish(),
        width = NONCE_DIGITS
    );
    let mut rewriter = Rewriter::new(&parts.document, &prefix, &ids);
    rewriter.run(&markup)?;
    let Rewriter {
        writer,
        changes,
        breaks,
        mut review,
        ..
    } = rewriter;
    review.comments = comments.len();
    Ok(Marked {
        review,
        marks: Marks {
            prefix,
            changes,
            comments,
            breaks,
        },
        parts: Some(parts),
        document: writer.into_inner(),
    })
}

/// The entries of the main part and comments parts of the DOCX `package`, none without a main
/// part.
fn parts(package: &mut Package) -> Result<Option<Parts>, OfficeError> {
    let [main] = match read(package, PACKAGE_RELATIONSHIPS)? {
        Some((entry, markup)) => targets(&entry, &markup, "", [MAIN_RELATIONSHIP])?,
        None => [None],
    };
    let main = match main {
        Some(main) => Some(main),
        None => main_by_content_type(package)?,
    };
    let Some((main, document)) =
        main.and_then(|main| package.entry(&main).map(|entry| (main, entry)))
    else {
        return Ok(None);
    };
    let (folder, file) = main
        .rsplit_once(FOLDER_SEPARATOR)
        .map_or(("", main.as_str()), |(folder, file)| {
            (&main[..=folder.len()], file)
        });
    let relationships = format!("{folder}{RELATIONSHIPS_FOLDER}{file}{RELATIONSHIPS_EXTENSION}");
    let [comments, comments_extended] = match read(package, &relationships)? {
        Some((entry, markup)) => targets(
            &entry,
            &markup,
            folder,
            [COMMENTS_RELATIONSHIP, COMMENTS_EXTENDED_RELATIONSHIP],
        )?,
        None => [None, None],
    };
    Ok(Some(Parts {
        document,
        comments: comments.and_then(|part| package.entry(&part)),
        comments_extended: comments_extended.and_then(|part| package.entry(&part)),
    }))
}

/// The entry of the part `name` with what it unpacks to, or none when the package has no such
/// part.
fn read(package: &mut Package, name: &str) -> Result<Option<(String, Vec<u8>)>, OfficeError> {
    let Some(entry) = package.entry(name) else {
        return Ok(None);
    };
    Ok(package.read(&entry)?.map(|markup| (entry, markup)))
}

/// The main part the package's content types name, for a package without relationships that do.
fn main_by_content_type(package: &mut Package) -> Result<Option<String>, OfficeError> {
    let Some((entry, markup)) = read(package, CONTENT_TYPES)? else {
        return Ok(None);
    };
    let mut markup = Markup::new(&entry, &markup);
    loop {
        match markup.next()? {
            Event::Eof => return Ok(None),
            Event::Start(element) | Event::Empty(element)
                if element.local_name().as_ref() == OVERRIDE =>
            {
                let main = attribute(&element, CONTENT_TYPE)?
                    .is_some_and(|kind| MAIN_CONTENT_TYPES.contains(&kind.as_str()));
                if main && let Some(part) = attribute(&element, PART_NAME)? {
                    return Ok(Some(resolve("", &part)));
                }
            }
            _ => {}
        }
    }
}

/// The part the first relationship of each of `kinds` in the relationships part `markup` leads to,
/// with targets relative to `folder`, or none for a kind it lacks or whose first relationship
/// leads outside the package, as office_oxide reads them.
fn targets<const KINDS: usize>(
    part: &str,
    markup: &[u8],
    folder: &str,
    kinds: [&str; KINDS],
) -> Result<[Option<String>; KINDS], OfficeError> {
    let mut markup = Markup::new(part, markup);
    let mut found = [false; KINDS];
    let mut targets = [const { None }; KINDS];
    loop {
        match markup.next()? {
            Event::Eof => return Ok(targets),
            Event::Start(element) | Event::Empty(element)
                if element.local_name().as_ref() == RELATIONSHIP =>
            {
                let Some(kind) = attribute(&element, TYPE)? else {
                    continue;
                };
                let kind = match kind.strip_prefix(STRICT_RELATIONSHIPS) {
                    Some(name) => format!("{TRANSITIONAL_RELATIONSHIPS}{name}"),
                    None => kind,
                };
                let Some(index) = kinds.iter().position(|wanted| *wanted == kind) else {
                    continue;
                };
                if mem::replace(&mut found[index], true) {
                    continue;
                }
                let external = attribute(&element, TARGET_MODE)?
                    .is_some_and(|mode| mode.eq_ignore_ascii_case(EXTERNAL));
                targets[index] = attribute(&element, TARGET)?
                    .filter(|_| !external)
                    .map(|target| resolve(folder, &target));
            }
            _ => {}
        }
    }
}

/// The part `target` names from the folder `folder`, as a path in the package without a leading
/// slash: from the package's root when it starts with one.
fn resolve(folder: &str, target: &str) -> String {
    let path = match target.strip_prefix(FOLDER_SEPARATOR) {
        Some(absolute) => absolute.to_owned(),
        None => format!("{folder}{target}"),
    };
    let mut segments = Vec::new();
    for segment in path.split(FOLDER_SEPARATOR) {
        match segment {
            "" | SAME_FOLDER => {}
            PARENT_FOLDER => {
                segments.pop();
            }
            segment => segments.push(segment),
        }
    }
    segments.join("/")
}

impl Marked {
    /// The archive `bytes` that [`mark`] read, with its main part marked and its comments part
    /// emptied, or none when it has nothing to mark.
    pub(crate) fn package(&self, bytes: &[u8]) -> Result<Option<Vec<u8>>, OfficeError> {
        let Some(parts) = &self.parts else {
            return Ok(None);
        };
        if self.marks.changes.is_empty() && self.marks.comments.is_empty() {
            return Ok(None);
        }
        let mut replaced = vec![(parts.document.as_str(), self.document.as_slice())];
        if let Some(comments) = &parts.comments
            && !self.marks.comments.is_empty()
        {
            replaced.push((comments.as_str(), EMPTY_COMMENTS));
        }
        Package::open(bytes)?.replaced(&replaced).map(Some)
    }
}

impl Marks {
    /// `converted`, what office_oxide made of a marked document as `output`, with each marker
    /// replaced by what it stands for, and the comments no marker placed after it.
    pub(crate) fn render(&self, converted: &str, output: Output) -> String {
        let mut rendered = String::with_capacity(converted.len());
        let mut replies = vec![Vec::new(); self.comments.len()];
        for (index, comment) in self.comments.iter().enumerate() {
            if let Some(thread) = comment.thread {
                replies[thread].push(index);
            }
        }
        let mut shown = vec![false; self.comments.len()];
        let tokens = self.merged(self.tokens(converted));
        let mut ends = vec![false; self.comments.len()];
        for token in &tokens {
            if let Some((comment, Edge::End)) = self.edge(token) {
                ends[comment] = true;
            }
        }
        let mut open = vec![false; self.comments.len()];
        for token in tokens {
            if let Some((comment, edge)) = self.edge(&token) {
                if !self.starts_thread(comment) {
                    continue;
                }
                match edge {
                    Edge::Start if ends[comment] && !open[comment] => {
                        rendered.push_str(RANGE_OPEN);
                        open[comment] = true;
                    }
                    Edge::Start => {}
                    Edge::Pause | Edge::End => {
                        if mem::replace(&mut open[comment], false) {
                            rendered.push_str(RANGE_CLOSE);
                        }
                        if edge == Edge::End && !shown[comment] {
                            self.thread(&mut rendered, comment, &replies, &mut shown, output);
                        }
                    }
                }
                continue;
            }
            match token {
                Token::Text(text) => rendered.push_str(text),
                Token::Marker(Marker::Open(index)) => {
                    rendered.push_str(self.changes[index].kind.open());
                }
                Token::Marker(Marker::Close(index)) => {
                    self.changes[index].close(&mut rendered, output);
                }
                Token::Marker(Marker::Reference(index))
                    if self.starts_thread(index) && !shown[index] =>
                {
                    self.thread(&mut rendered, index, &replies, &mut shown, output);
                }
                Token::Marker(_) => {}
            }
        }
        for index in 0..self.comments.len() {
            if self.starts_thread(index) && !shown[index] {
                rendered.push_str(PARAGRAPH_BREAK);
                self.thread(&mut rendered, index, &replies, &mut shown, output);
            }
        }
        rendered
    }

    /// `converted` split at each marker that stands for something in this document.
    fn tokens<'a>(&self, converted: &'a str) -> Vec<Token<'a>> {
        let finder = Finder::new(&self.prefix);
        let mut tokens = Vec::new();
        let (mut text, mut at) = (0, 0);
        while let Some(found) = finder.find(&converted.as_bytes()[at..]) {
            let start = at + found;
            at = start + self.prefix.len();
            if let Some((marker, length)) = self.marker(&converted[at..]) {
                tokens.push(Token::Text(&converted[text..start]));
                tokens.push(Token::Marker(marker));
                at += length;
                text = at;
            }
        }
        tokens.push(Token::Text(&converted[text..]));
        tokens
    }

    /// The marker `rest` starts with after its prefix, with the bytes it takes, when it names a
    /// change or comment of this document.
    fn marker(&self, rest: &str) -> Option<(Marker, usize)> {
        let kind = rest.chars().next().filter(char::is_ascii_lowercase)?;
        let digits = rest[1..]
            .bytes()
            .take(MAX_INDEX_DIGITS)
            .take_while(u8::is_ascii_digit)
            .count();
        let index: usize = rest[1..=digits].parse().ok()?;
        rest[1 + digits..].strip_prefix(MARKER_END)?;
        let length = 1 + digits + MARKER_END.len_utf8();
        let (marker, count) = match kind {
            OPEN => (Marker::Open(index), self.changes.len()),
            CLOSE => (Marker::Close(index), self.changes.len()),
            RANGE_START => (Marker::RangeStart(index), self.comments.len()),
            RANGE_END => (Marker::RangeEnd(index), self.comments.len()),
            RANGE_BREAK => (Marker::RangeBreak(index), self.breaks.len()),
            REFERENCE => (Marker::Reference(index), self.comments.len()),
            _ => return None,
        };
        (index < count).then_some((marker, length))
    }

    /// The comment whose range `token` starts, pauses or ends, and which of them it does.
    fn edge(&self, token: &Token) -> Option<(usize, Edge)> {
        match token {
            Token::Marker(Marker::RangeStart(comment)) => Some((*comment, Edge::Start)),
            Token::Marker(Marker::RangeEnd(comment)) => Some((*comment, Edge::End)),
            Token::Marker(Marker::RangeBreak(index)) => {
                let Break { comment, ends } = self.breaks[*index];
                Some((comment, if ends { Edge::End } else { Edge::Pause }))
            }
            _ => None,
        }
    }

    /// `tokens` with neighbouring changes that read as one joined, and changes and pieces of
    /// comment ranges that hold nothing left out.
    fn merged<'a>(&self, tokens: Vec<Token<'a>>) -> Vec<Token<'a>> {
        let mut kept: Vec<Token> = Vec::with_capacity(tokens.len());
        for token in tokens {
            if let (Some((started, Edge::Start)), Some((comment, edge))) = (
                kept.last().and_then(|last| self.edge(last)),
                self.edge(&token),
            ) && started == comment
                && edge != Edge::Start
            {
                kept.pop();
                if edge == Edge::End {
                    kept.push(token);
                }
                continue;
            }
            let joined = match (kept.last(), &token) {
                (_, Token::Text("")) => continue,
                (
                    Some(Token::Marker(Marker::Close(before))),
                    Token::Marker(Marker::Open(after)),
                ) => self.changes[*before].reads_as(&self.changes[*after]),
                (Some(Token::Marker(Marker::Open(open))), Token::Marker(Marker::Close(close))) => {
                    open == close
                }
                _ => false,
            };
            match joined {
                true => {
                    kept.pop();
                }
                false => kept.push(token),
            }
        }
        kept
    }

    fn starts_thread(&self, index: usize) -> bool {
        self.comments[index].thread.is_none()
    }

    /// Adds the comment `index` and its `replies` to `rendered`, and marks them `shown`.
    fn thread(
        &self,
        rendered: &mut String,
        index: usize,
        replies: &[Vec<usize>],
        shown: &mut [bool],
        output: Output,
    ) {
        for &comment in [index].iter().chain(&replies[index]) {
            self.comments[comment].show(rendered, comment != index, output);
            shown[comment] = true;
        }
    }
}

impl ChangeKind {
    fn of(local: &str) -> Option<Self> {
        match local {
            INSERTION => Some(Self::Inserted),
            DELETION => Some(Self::Deleted),
            MOVED_TO => Some(Self::MovedHere),
            MOVED_FROM => Some(Self::MovedAway),
            _ => None,
        }
    }

    fn open(self) -> &'static str {
        match self.removes() {
            true => DELETION_OPEN,
            false => INSERTION_OPEN,
        }
    }

    fn close(self) -> &'static str {
        match self.removes() {
            true => DELETION_CLOSE,
            false => INSERTION_CLOSE,
        }
    }

    fn removes(self) -> bool {
        matches!(self, Self::Deleted | Self::MovedAway)
    }

    fn verb(self) -> &'static str {
        match self {
            Self::Inserted => "inserted",
            Self::Deleted => "deleted",
            Self::MovedHere => "moved here",
            Self::MovedAway => "moved away",
        }
    }
}

impl Change {
    fn new(kind: ChangeKind, element: &BytesStart) -> Result<Self, OfficeError> {
        let day = attribute(element, DATE)?.map(|date| match date.split_once(DAY_END) {
            Some((day, _)) => day.to_owned(),
            None => date,
        });
        Ok(Self {
            kind,
            author: attribute(element, AUTHOR)?,
            day,
        })
    }

    /// Whether `other` follows this change as part of it.
    fn reads_as(&self, other: &Self) -> bool {
        self.kind == other.kind && self.author == other.author && self.day == other.day
    }

    /// Who made the change and when, as far as the file says, shown as `output`.
    fn attribution(&self, output: Output) -> Option<String> {
        let verb = self.kind.verb();
        let author = self.author.as_deref().map(|author| shown(author, output));
        let day = self.day.as_deref().map(|day| shown(day, output));
        match (author, day) {
            (Some(author), Some(day)) => Some(format!("{verb} by {author}, {day}")),
            (Some(author), None) => Some(format!("{verb} by {author}")),
            (None, Some(day)) => Some(format!("{verb} on {day}")),
            (None, None) => None,
        }
    }

    fn close(&self, rendered: &mut String, output: Output) {
        rendered.push_str(self.kind.close());
        if let Some(attribution) = self.attribution(output) {
            let _ = write!(rendered, "{COMMENT_OPEN}{attribution}{COMMENT_CLOSE}");
        }
    }
}

impl Comment {
    fn show(&self, rendered: &mut String, reply: bool, output: Output) {
        let author = self.author.as_deref().map(|author| shown(author, output));
        let _ = match (author, reply) {
            (Some(author), true) => write!(rendered, "{COMMENT_OPEN}{author}{REPLY}: "),
            (Some(author), false) => write!(rendered, "{COMMENT_OPEN}{author}: "),
            (None, _) => write!(rendered, "{COMMENT_OPEN}"),
        };
        let _ = write!(rendered, "{}{COMMENT_CLOSE}", shown(&self.text, output));
    }
}

/// `text` from the file as a note shows it as `output`: on one line, escaped in Markdown as
/// office_oxide escapes a document's text, so that it cannot end a table cell, a code span or the
/// note, and with a backslash before the brace of each CriticMarkup delimiter it holds.
pub(crate) fn shown(text: &str, output: Output) -> String {
    let line = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(COMMENT_SEPARATOR);
    let escaped = match output {
        Output::Markdown => escape_text(&line),
        Output::Text => line,
    };
    CRITIC_DELIMITERS
        .iter()
        .fold(escaped, |text, (delimiter, defused)| {
            text.replace(delimiter, defused)
        })
}

impl Marker {
    /// The marker as text, after `prefix`.
    fn code(self, prefix: &str) -> String {
        let (kind, index) = match self {
            Self::Open(index) => (OPEN, index),
            Self::Close(index) => (CLOSE, index),
            Self::RangeStart(index) => (RANGE_START, index),
            Self::RangeEnd(index) => (RANGE_END, index),
            Self::RangeBreak(index) => (RANGE_BREAK, index),
            Self::Reference(index) => (REFERENCE, index),
        };
        format!("{prefix}{kind}{index}{MARKER_END}")
    }
}

/// The events of an XML part, refused past [`MAX_XML_DEPTH`], with a document type declaration,
/// or cut short.
struct Markup<'a> {
    part: &'a str,
    reader: Reader<&'a [u8]>,
    depth: usize,
}

impl<'a> Markup<'a> {
    fn new(part: &'a str, markup: &'a [u8]) -> Self {
        Self {
            part,
            reader: Reader::from_reader(markup),
            depth: 0,
        }
    }

    fn next(&mut self) -> Result<Event<'a>, OfficeError> {
        let event = self
            .reader
            .read_event()
            .map_err(|error| self.malformed(error))?;
        match &event {
            Event::Start(_) => {
                self.depth += 1;
                if self.depth > MAX_XML_DEPTH {
                    return Err(OfficeError::TooDeep {
                        part: self.part.to_owned(),
                        limit: MAX_XML_DEPTH,
                    });
                }
            }
            Event::End(_) => self.depth = self.depth.saturating_sub(1),
            Event::DocType(_) => return Err(self.malformed("it declares a document type")),
            Event::Eof if self.depth > 0 => return Err(self.malformed("it ends inside an element")),
            _ => {}
        }
        Ok(event)
    }

    fn malformed(&self, error: impl Display) -> OfficeError {
        OfficeError::Malformed(format!("{}: {error}", self.part))
    }
}

/// The value of the attribute of `element` whose local name is `local`.
fn attribute(element: &BytesStart, local: &str) -> Result<Option<String>, OfficeError> {
    for attribute in element.attributes() {
        let attribute = attribute.map_err(malformed)?;
        if attribute.key.local_name().as_ref() == local {
            let value = attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(malformed)?;
            return Ok(Some(value.into_owned()));
        }
    }
    Ok(None)
}

/// The text an entity or a character reference in `part` stands for.
fn resolved(part: &str, reference: &BytesRef) -> Result<String, OfficeError> {
    if let Some(character) = reference.resolve_char_ref().map_err(malformed)? {
        return Ok(character.to_string());
    }
    resolve_predefined_entity(reference)
        .map(str::to_owned)
        .ok_or_else(|| malformed(format!("{part}: unknown entity &{};", &**reference)))
}

fn malformed(error: impl ToString) -> OfficeError {
    OfficeError::Malformed(error.to_string())
}

/// The comments the comments part `markup` holds, in order, threaded by the replies the extended
/// comments part `extended` records.
fn comments(
    part: &str,
    markup: &[u8],
    extended: Option<(&str, &[u8])>,
) -> Result<Vec<Comment>, OfficeError> {
    let mut markup = Markup::new(part, markup);
    let mut comments = Vec::new();
    let mut current: Option<Comment> = None;
    let mut in_text = false;
    loop {
        match markup.next()? {
            Event::Eof => break,
            Event::Start(element) if element.local_name().as_ref() == COMMENT => {
                current = Some(Comment {
                    id: attribute(&element, ID)?.unwrap_or_default(),
                    author: attribute(&element, AUTHOR)?,
                    text: String::new(),
                    last_paragraph: None,
                    thread: None,
                });
            }
            Event::Start(element) if element.local_name().as_ref() == TEXT => in_text = true,
            Event::Start(element) | Event::Empty(element) => {
                let Some(comment) = current.as_mut() else {
                    continue;
                };
                match element.local_name().as_ref() {
                    PARAGRAPH => {
                        comment.text.push_str(COMMENT_SEPARATOR);
                        comment.last_paragraph = attribute(&element, PARAGRAPH_ID)?;
                    }
                    TAB | BREAK => comment.text.push_str(COMMENT_SEPARATOR),
                    _ => {}
                }
            }
            Event::End(element) => match element.local_name().as_ref() {
                COMMENT => comments.extend(current.take()),
                TEXT => in_text = false,
                _ => {}
            },
            Event::Text(text) if in_text => {
                if let Some(comment) = current.as_mut() {
                    comment
                        .text
                        .push_str(&text.xml_content(XmlVersion::Implicit1_0));
                }
            }
            Event::GeneralRef(reference) if in_text => {
                if let Some(comment) = current.as_mut() {
                    comment.text.push_str(&resolved(part, &reference)?);
                }
            }
            _ => {}
        }
    }
    if let Some((part, extended)) = extended {
        thread(&mut comments, &parents(part, extended)?);
    }
    Ok(comments)
}

/// The paragraph each reply's last paragraph answers, by `paraId`, from the extended comments
/// part `markup`.
fn parents(part: &str, markup: &[u8]) -> Result<HashMap<String, String>, OfficeError> {
    let mut markup = Markup::new(part, markup);
    let mut parents = HashMap::new();
    loop {
        match markup.next()? {
            Event::Eof => return Ok(parents),
            Event::Start(element) | Event::Empty(element)
                if element.local_name().as_ref() == COMMENT_EXTENDED =>
            {
                if let (Some(paragraph), Some(parent)) = (
                    attribute(&element, PARAGRAPH_ID)?,
                    attribute(&element, PARENT_PARAGRAPH_ID)?,
                ) {
                    parents.insert(paragraph, parent);
                }
            }
            _ => {}
        }
    }
}

/// Sets the thread of each comment that replies to one before it, by the `parents` of their
/// last paragraphs.
fn thread(comments: &mut [Comment], parents: &HashMap<String, String>) {
    let mut by_paragraph = HashMap::new();
    for index in 0..comments.len() {
        let parent = comments[index]
            .last_paragraph
            .as_ref()
            .and_then(|paragraph| parents.get(paragraph))
            .and_then(|parent| by_paragraph.get(parent.as_str()))
            .copied();
        comments[index].thread =
            parent.map(|parent: usize| comments[parent].thread.unwrap_or(parent));
        if let Some(paragraph) = comments[index].last_paragraph.clone() {
            by_paragraph.entry(paragraph).or_insert(index);
        }
    }
}

/// What the main part is rewritten to as it is read.
enum Closing {
    Plain,
    Paragraph,
    Run,
    Change {
        index: usize,
        renamed: Option<String>,
    },
    Renamed(String),
}

/// Where a comment range whose start was met stands.
#[derive(Clone, Copy)]
enum Range {
    /// Its start waits for a run to go before, continuing the [`Break`] of the index given.
    Waiting(Option<usize>),
    Shown,
    /// It went past the end of a paragraph, at the [`Break`] of this index.
    Paused(usize),
}

struct Open {
    closing: Closing,
    /// Whether the element holds runs inside a paragraph.
    holds_runs: bool,
}

/// Rewrites the main part of a DOCX file as [`mark`] tells, and counts its tracked changes.
struct Rewriter<'c> {
    part: &'c str,
    /// What every marker starts with.
    marker_start: &'c str,
    writer: Writer<Vec<u8>>,
    /// The index of each comment by its id.
    comments: &'c HashMap<&'c str, usize>,
    changes: Vec<Change>,
    review: Review,
    open: Vec<Open>,
    paragraphs: usize,
    /// The namespace prefix of the root element, which marker runs take.
    prefix: Option<String>,
    /// Markers met where no run may go, which go before the next run.
    pending: Vec<Marker>,
    /// Markers met inside a run, which go after it.
    after_run: Vec<Marker>,
    /// The comment ranges started and not yet ended.
    ranges: Vec<(usize, Range)>,
    breaks: Vec<Break>,
}

impl<'c> Rewriter<'c> {
    fn new(part: &'c str, marker_start: &'c str, comments: &'c HashMap<&'c str, usize>) -> Self {
        Self {
            part,
            marker_start,
            writer: Writer::new(Vec::new()),
            comments,
            changes: Vec::new(),
            review: Review::default(),
            open: Vec::new(),
            paragraphs: 0,
            prefix: None,
            pending: Vec::new(),
            after_run: Vec::new(),
            ranges: Vec::new(),
            breaks: Vec::new(),
        }
    }

    fn run(&mut self, markup: &[u8]) -> Result<(), OfficeError> {
        let mut markup = Markup::new(self.part, markup);
        loop {
            match markup.next()? {
                Event::Eof => return Ok(()),
                Event::Start(element) => self.start(element)?,
                Event::Empty(element) => self.empty(element)?,
                Event::End(element) => self.end(element)?,
                event => self.write(event)?,
            }
        }
    }

    fn start(&mut self, mut element: BytesStart) -> Result<(), OfficeError> {
        if self.open.is_empty() && self.prefix.is_none() {
            self.prefix = element
                .name()
                .prefix()
                .map(|prefix| prefix.as_ref().to_owned());
        }
        let local = element.local_name().as_ref().to_owned();
        let holds_runs = RUN_CONTAINERS.contains(&local.as_str());
        let closing = match local.as_str() {
            PARAGRAPH => {
                self.paragraphs += 1;
                for (comment, range) in &mut self.ranges {
                    if let Range::Paused(at) = *range {
                        self.pending.push(Marker::RangeStart(*comment));
                        *range = Range::Waiting(Some(at));
                    }
                }
                Closing::Paragraph
            }
            RUN => {
                self.flush_pending()?;
                Closing::Run
            }
            DELETED_TEXT => Closing::Renamed(self.qualified(TEXT)),
            DELETED_FIELD => Closing::Renamed(self.qualified(FIELD)),
            local => {
                if let Some(kind) = ChangeKind::of(local) {
                    self.count(kind);
                    let index = self.changes.len();
                    self.changes.push(Change::new(kind, &element)?);
                    let renamed = kind.removes().then(|| self.qualified(INSERTION));
                    if let Some(name) = &renamed {
                        element.set_name(name);
                    }
                    self.write(Event::Start(element))?;
                    self.write_marker(Marker::Open(index))?;
                    self.open.push(Open {
                        closing: Closing::Change { index, renamed },
                        holds_runs,
                    });
                    return Ok(());
                }
                self.note_formatting(local);
                if let Some(marker) = self.range(local, &element)? {
                    self.meet(marker)?;
                }
                Closing::Plain
            }
        };
        if let Closing::Renamed(name) = &closing {
            element.set_name(name);
        }
        self.write(Event::Start(element))?;
        self.open.push(Open {
            closing,
            holds_runs,
        });
        Ok(())
    }

    fn empty(&mut self, element: BytesStart) -> Result<(), OfficeError> {
        let local = element.local_name().as_ref().to_owned();
        if local == RUN {
            self.flush_pending()?;
        }
        if let Some(kind) = ChangeKind::of(&local) {
            self.count(kind);
        }
        self.note_formatting(&local);
        let marker = match local.as_str() {
            COMMENT_REFERENCE => self.comment(&element)?.map(Marker::Reference),
            local => self.range(local, &element)?,
        };
        self.write(Event::Empty(element))?;
        match (marker, self.open.last()) {
            (
                Some(marker @ Marker::Reference(_)),
                Some(Open {
                    closing: Closing::Run,
                    ..
                }),
            ) => self.after_run.push(marker),
            (Some(marker), _) => self.meet(marker)?,
            (None, _) => {}
        }
        Ok(())
    }

    fn end(&mut self, element: BytesEnd) -> Result<(), OfficeError> {
        let Some(open) = self.open.pop() else {
            return Err(malformed(format!(
                "{}: an end tag closes no element",
                self.part
            )));
        };
        match open.closing {
            Closing::Change { index, renamed } => {
                self.write_marker(Marker::Close(index))?;
                match renamed {
                    Some(name) => self.write(Event::End(BytesEnd::new(name))),
                    None => self.write(Event::End(element)),
                }
            }
            Closing::Renamed(name) => self.write(Event::End(BytesEnd::new(name))),
            Closing::Run => {
                self.write(Event::End(element))?;
                for marker in mem::take(&mut self.after_run) {
                    self.place(marker)?;
                }
                Ok(())
            }
            Closing::Paragraph => {
                self.paragraphs -= 1;
                self.end_paragraph()?;
                self.write(Event::End(element))
            }
            Closing::Plain => self.write(Event::End(element)),
        }
    }

    /// Counts the element `local` names when it changes formatting.
    fn note_formatting(&mut self, local: &str) {
        if FORMATTING_CHANGES.contains(&local) {
            self.review.formatting_changes += 1;
        }
    }

    /// The marker of the comment range start or end `element`, whose local name is `local`.
    fn range(&self, local: &str, element: &BytesStart) -> Result<Option<Marker>, OfficeError> {
        let marker: fn(usize) -> Marker = match local {
            COMMENT_RANGE_START => Marker::RangeStart,
            COMMENT_RANGE_END => Marker::RangeEnd,
            _ => return Ok(None),
        };
        Ok(self.comment(element)?.map(marker))
    }

    /// The comment the `id` of `element` names.
    fn comment(&self, element: &BytesStart) -> Result<Option<usize>, OfficeError> {
        Ok(attribute(element, ID)?.and_then(|id| self.comments.get(id.as_str()).copied()))
    }

    fn count(&mut self, kind: ChangeKind) {
        match kind.removes() {
            true => self.review.deletions += 1,
            false => self.review.insertions += 1,
        }
    }

    /// Places the comment range start or end `marker`, keeping track of the range so that it
    /// pauses at the end of each paragraph it goes past.
    fn meet(&mut self, marker: Marker) -> Result<(), OfficeError> {
        let Marker::RangeEnd(comment) = marker else {
            let placed = self.place(marker)?;
            if let Marker::RangeStart(comment) = marker {
                let range = match placed {
                    true => Range::Shown,
                    false => Range::Waiting(None),
                };
                self.ranges.push((comment, range));
            }
            return Ok(());
        };
        let Some(at) = self.ranges.iter().position(|(open, _)| *open == comment) else {
            return self.place(marker).map(drop);
        };
        let resumes = match self.ranges.remove(at).1 {
            Range::Shown => None,
            Range::Paused(at) => Some(at),
            Range::Waiting(resumes) => {
                self.pending
                    .retain(|pending| *pending != Marker::RangeStart(comment));
                resumes
            }
        };
        match resumes {
            Some(at) => {
                self.breaks[at].ends = true;
                Ok(())
            }
            None => self.place(marker).map(drop),
        }
    }

    /// Writes `marker` where a run may go, or keeps it for the next run, saying whether it wrote
    /// it.
    fn place(&mut self, marker: Marker) -> Result<bool, OfficeError> {
        let placed = self.paragraphs > 0 && self.open.last().is_some_and(|open| open.holds_runs);
        match placed {
            true => self.write_marker(marker)?,
            false => self.pending.push(marker),
        }
        Ok(placed)
    }

    fn flush_pending(&mut self) -> Result<(), OfficeError> {
        for marker in mem::take(&mut self.pending) {
            self.write_marker(marker)?;
            if let Marker::RangeStart(comment) = marker {
                for (open, range) in &mut self.ranges {
                    if *open == comment && matches!(range, Range::Waiting(_)) {
                        *range = Range::Shown;
                    }
                }
            }
        }
        Ok(())
    }

    /// Writes what must go before the end of a paragraph: the markers kept for a run that are no
    /// range's start, and a break for each range shown in it.
    fn end_paragraph(&mut self) -> Result<(), OfficeError> {
        let (starts, kept): (Vec<Marker>, Vec<Marker>) = mem::take(&mut self.pending)
            .into_iter()
            .partition(|marker| matches!(marker, Marker::RangeStart(_)));
        self.pending = starts;
        for marker in kept {
            self.write_marker(marker)?;
        }
        for index in 0..self.ranges.len() {
            let (comment, Range::Shown) = self.ranges[index] else {
                continue;
            };
            let at = self.breaks.len();
            self.breaks.push(Break {
                comment,
                ends: false,
            });
            self.write_marker(Marker::RangeBreak(at))?;
            self.ranges[index].1 = Range::Paused(at);
        }
        Ok(())
    }

    fn write_marker(&mut self, marker: Marker) -> Result<(), OfficeError> {
        let (run, text) = (self.qualified(RUN), self.qualified(TEXT));
        write!(
            self.writer.get_mut(),
            "<{run}><{text}>{}</{text}></{run}>",
            marker.code(self.marker_start)
        )
        .map_err(malformed)
    }

    fn write(&mut self, event: Event) -> Result<(), OfficeError> {
        self.writer.write_event(event).map_err(malformed)
    }

    fn qualified(&self, local: &str) -> String {
        match &self.prefix {
            Some(prefix) => format!("{prefix}:{local}"),
            None => local.to_owned(),
        }
    }
}
