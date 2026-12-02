//! Markdown as caudra_office writes it, turned into a Typst document that compiles whatever the
//! text holds. Headings, paragraphs, lists, tables, quotes, code, bold, italic, struck text,
//! links and CriticMarkup become their Typst forms. Every other character is escaped, so the
//! document's text never reads as Typst markup, and a construct left open reads as text. An
//! image keeps only its description.
//!
//! A tracked insertion is underlined in green, a deletion struck through in red, marked text
//! highlighted, and a comment follows in grey brackets.

const PRELUDE: &str = r##"#set page(paper: "a4", margin: 2.5cm)
#set text(size: 11pt)
#set table(inset: 6pt, stroke: 0.5pt + luma(160))
#show link: underline
#let inserted(body) = underline(text(fill: rgb("#1a7f37"), body))
#let deleted(body) = strike(text(fill: rgb("#cf222e"), body))
#let marked(body) = highlight(fill: rgb("#fff3b0"), body)
#let remark(body) = text(size: 0.85em, fill: rgb("#57606a"))[ \[#body\]]

"##;
const LIST_INDENT: usize = 2;
const MAX_HEADING_LEVEL: usize = 6;
const FENCE: &str = "```";
const QUOTE: char = '>';
const CELL: char = '|';
const ESCAPE: char = '\\';
const IMAGE_LABEL: &str = "Image: ";
const LABEL_CLOSE: &str = "]";
const TARGET_OPEN: &str = "(";
const TARGET_CLOSE: &str = ")";
/// What follows a link's label: its close and its target's open.
const LINK_MIDDLE: &str = "](";
/// The longest link target Typst takes, in bytes.
const MAX_LINK_BYTES: usize = 8000;

/// A span: its opener, its closer, the Typst function it becomes, and whether its text must not
/// start or end with a space, as emphasis in Markdown must not.
const SPANS: &[(&str, &str, &str, bool)] = &[
    ("{++", "++}", "inserted", false),
    ("{--", "--}", "deleted", false),
    ("{==", "==}", "marked", false),
    ("{>>", "<<}", "remark", false),
    ("**", "**", "strong", true),
    ("~~", "~~", "strike", true),
    ("*", "*", "emph", true),
];
/// Every closer of [`SPANS`] and of a link.
const CLOSERS: [&str; 9] = [
    "++}",
    "--}",
    "==}",
    "<<}",
    "**",
    "~~",
    "*",
    LABEL_CLOSE,
    TARGET_CLOSE,
];

/// The Typst document `markdown` reads as.
pub fn markdown_to_typst(markdown: &str) -> String {
    let mut out = String::from(PRELUDE);
    let lines: Vec<&str> = markdown.lines().collect();
    let mut index = 0;
    while index < lines.len() {
        let trimmed = lines[index].trim();
        index += 1;
        if trimmed.is_empty() {
            out.push('\n');
        } else if let Some(lang) = trimmed.strip_prefix(FENCE) {
            let code: Vec<&str> = lines[index..]
                .iter()
                .take_while(|line| line.trim() != FENCE)
                .copied()
                .collect();
            index = (index + code.len() + 1).min(lines.len());
            out.push_str("#raw(block: true, ");
            if !lang.trim().is_empty() {
                out.push_str(&format!("lang: {}, ", string(lang.trim())));
            }
            out.push_str(&string(&code.join("\n")));
            out.push_str(")\n");
        } else if trimmed.starts_with(CELL) && lines.get(index).is_some_and(|line| separator(line))
        {
            let rows: Vec<&str> = lines[index + 1..]
                .iter()
                .take_while(|line| line.trim().starts_with(CELL))
                .copied()
                .collect();
            index += rows.len() + 1;
            table(trimmed, &rows, &mut out);
        } else if let Some((level, text)) = heading(trimmed) {
            out.push_str(&"=".repeat(level));
            out.push(' ');
            inline(text, &mut out);
            out.push('\n');
        } else if rule(trimmed) {
            out.push_str("#line(length: 100%)\n");
        } else if trimmed.starts_with(QUOTE) {
            let quoted: Vec<&str> = lines[index - 1..]
                .iter()
                .map(|line| line.trim())
                .take_while(|line| line.starts_with(QUOTE))
                .map(|line| line[1..].strip_prefix(' ').unwrap_or(&line[1..]))
                .collect();
            index += quoted.len() - 1;
            out.push_str("#quote(block: true)[");
            inline(&quoted.join("\n"), &mut out);
            out.push_str("]\n");
        } else if let Some((marker, text)) = list_item(trimmed) {
            let depth =
                (lines[index - 1].len() - lines[index - 1].trim_start().len()) / LIST_INDENT;
            out.push_str(&" ".repeat(depth * LIST_INDENT));
            out.push_str(&marker);
            inline(text, &mut out);
            out.push('\n');
        } else {
            let mut paragraph = vec![trimmed];
            paragraph.extend(
                lines[index..]
                    .iter()
                    .map(|line| line.trim())
                    .take_while(|line| !line.is_empty() && !starts_block(line)),
            );
            index += paragraph.len() - 1;
            inline(&paragraph.join("\n"), &mut out);
            out.push('\n');
        }
    }
    out
}

/// Whether `line`, trimmed, starts a block other than a paragraph.
fn starts_block(line: &str) -> bool {
    line.starts_with(FENCE)
        || line.starts_with(CELL)
        || line.starts_with(QUOTE)
        || heading(line).is_some()
        || rule(line)
        || list_item(line).is_some()
}

fn heading(line: &str) -> Option<(usize, &str)> {
    let level = line.bytes().take_while(|&byte| byte == b'#').count();
    let text = &line[level..];
    let spaced = text.is_empty() || text.starts_with(' ');
    ((1..=MAX_HEADING_LEVEL).contains(&level) && spaced).then(|| (level, text.trim()))
}

fn rule(line: &str) -> bool {
    let compact: String = line.chars().filter(|char| *char != ' ').collect();
    compact.len() >= 3
        && ['-', '*', '_']
            .iter()
            .any(|mark| compact.chars().all(|char| char == *mark))
}

/// The Typst marker of a list item and its text: `- ` for a bullet, and `<n>. ` for a number.
fn list_item(line: &str) -> Option<(String, &str)> {
    if let Some(text) = ["- ", "* ", "+ "]
        .iter()
        .find_map(|bullet| line.strip_prefix(bullet))
    {
        return Some(("- ".to_owned(), text));
    }
    if matches!(line, "-" | "*" | "+") {
        return Some(("- ".to_owned(), ""));
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    let text = line[digits..]
        .strip_prefix(". ")
        .or_else(|| line[digits..].strip_prefix(") "))?;
    let number: u64 = line[..digits].parse().ok()?;
    Some((format!("{number}. "), text))
}

/// Whether `line` is a table's `| --- | :-: |` row.
fn separator(line: &str) -> bool {
    let cells = cells(line);
    !cells.is_empty()
        && cells.iter().all(|cell| {
            cell.contains('-') && cell.chars().all(|char| matches!(char, '-' | ':' | ' '))
        })
}

/// The cells of the table row `line`, split at each `|` not escaped.
fn cells(line: &str) -> Vec<&str> {
    let line = line.trim();
    let line = line.strip_prefix(CELL).unwrap_or(line);
    let line = match line.strip_suffix(CELL) {
        Some(inner) if !inner.ends_with(ESCAPE) => inner,
        _ => line,
    };
    let mut cells = Vec::new();
    let (mut start, mut escaped) = (0, false);
    for (at, char) in line.char_indices() {
        match char {
            _ if escaped => escaped = false,
            ESCAPE => escaped = true,
            CELL => {
                cells.push(line[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
    }
    cells.push(line[start..].trim());
    cells
}

fn table(header: &str, rows: &[&str], out: &mut String) {
    let header = cells(header);
    let rows: Vec<Vec<&str>> = rows.iter().map(|row| cells(row)).collect();
    let columns = rows
        .iter()
        .map(Vec::len)
        .chain([header.len()])
        .max()
        .unwrap_or(1);
    let row = |cells: &[&str], out: &mut String| {
        for column in 0..columns {
            out.push('[');
            inline(cells.get(column).copied().unwrap_or_default(), out);
            out.push_str("], ");
        }
    };
    out.push_str(&format!("#table(columns: {columns}, table.header("));
    row(&header, out);
    out.push_str("), ");
    for cells in &rows {
        row(cells, out);
    }
    out.push_str(")\n");
}

/// Writes `text` as Typst markup, its spans as Typst functions and every other character as
/// itself, escaped where Typst would read it as markup. A span's text holds no closer of its own
/// kind, so spans nest at most once per kind.
fn inline(text: &str, out: &mut String) {
    Inline::new(text).write(0, text.len(), out);
}

/// A text [`inline`] writes, with where each of [`CLOSERS`] stands in it outside a backslash
/// escape, found in one pass, and for each how far the search for it has come. Openers are met in
/// order, so each search goes on from where the last stopped, and finding every span takes time in
/// proportion to the text.
struct Inline<'a> {
    text: &'a str,
    closers: [Vec<usize>; CLOSERS.len()],
    searched: [usize; CLOSERS.len()],
}

impl<'a> Inline<'a> {
    fn new(text: &'a str) -> Self {
        let bytes = text.as_bytes();
        let mut closers = [const { Vec::new() }; CLOSERS.len()];
        let mut at = 0;
        while at < bytes.len() {
            probe();
            if bytes[at] == ESCAPE as u8 {
                at += 2;
                continue;
            }
            for (positions, closer) in closers.iter_mut().zip(CLOSERS) {
                if bytes[at..].starts_with(closer.as_bytes()) {
                    positions.push(at);
                }
            }
            at += 1;
        }
        Self {
            text,
            closers,
            searched: [0; CLOSERS.len()],
        }
    }

    /// Writes the text from `start` to `end`.
    fn write(&mut self, start: usize, end: usize, out: &mut String) {
        let mut at = start;
        while let Some(char) = self.text[at..end].chars().next() {
            if let Some(next) = self.span(at, end, out) {
                at = next;
                continue;
            }
            let escaped = self.text[at + char.len_utf8()..end]
                .chars()
                .next()
                .filter(|next| char == ESCAPE && next.is_ascii_punctuation());
            literal(escaped.unwrap_or(char), out);
            at += char.len_utf8() + escaped.map_or(0, char::len_utf8);
        }
    }

    /// Writes the span that starts at `at` and closes before `end`, giving where it ends, or
    /// nothing when no span that closes starts there.
    fn span(&mut self, at: usize, end: usize, out: &mut String) -> Option<usize> {
        let rest = &self.text[at..end];
        for &(open, close, function, flanking) in SPANS {
            if !rest.starts_with(open) {
                continue;
            }
            let inner = at + open.len();
            let Some(closed) = self.closing(inner, end, close) else {
                continue;
            };
            let text = &self.text[inner..closed];
            if text.is_empty() || (flanking && (text.starts_with(' ') || text.ends_with(' '))) {
                continue;
            }
            out.push_str(&format!("#{function}["));
            self.write(inner, closed, out);
            out.push(']');
            return Some(closed + close.len());
        }
        if let Some(after) = rest.strip_prefix('`') {
            let code = after.find('`')?;
            out.push_str(&format!("#raw({})", string(&after[..code])));
            return Some(at + code + 2);
        }
        let (image, label) = match rest.strip_prefix("![") {
            Some(_) => (true, at + 2),
            None => (false, at + rest.strip_prefix('[').map(|_| 1)?),
        };
        let label_end = self.closing(label, end, LABEL_CLOSE)?;
        let target = label_end + LABEL_CLOSE.len() + TARGET_OPEN.len();
        if !self.text[label_end..end].starts_with(LINK_MIDDLE) {
            return None;
        }
        let target_end = self.closing(target, end, TARGET_CLOSE)?;
        let url = &self.text[target..target_end];
        if image {
            out.push_str("#remark[");
            inline(IMAGE_LABEL, out);
            self.write(label, label_end, out);
            out.push(']');
        } else if linkable(url) {
            out.push_str(&format!("#link({})[", string(url)));
            self.write(label, label_end, out);
            out.push(']');
        } else {
            self.write(label, label_end, out);
        }
        Some(target_end + TARGET_CLOSE.len())
    }

    /// Where `close` first stands from `start`, ending by `end`, outside a backslash escape.
    fn closing(&mut self, start: usize, end: usize, close: &str) -> Option<usize> {
        let kind = CLOSERS.iter().position(|closer| *closer == close)?;
        let positions = &self.closers[kind];
        let searched = &mut self.searched[kind];
        if *searched > 0 && positions[*searched - 1] >= start {
            *searched = positions.partition_point(|&position| position < start);
        }
        while positions
            .get(*searched)
            .is_some_and(|&position| position < start)
        {
            probe();
            *searched += 1;
        }
        positions
            .get(*searched)
            .copied()
            .filter(|&position| position + close.len() <= end)
    }
}

/// Whether Typst takes `url` as a link's target: neither empty nor longer than it allows, and
/// without control characters, which [`string`] leaves out.
fn linkable(url: &str) -> bool {
    !url.is_empty() && url.len() <= MAX_LINK_BYTES && !url.chars().any(char::is_control)
}

/// Counts a step of finding spans, for the test that their number stays in proportion to the
/// text.
fn probe() {
    #[cfg(test)]
    tests::PROBES.with(|probes| probes.set(probes.get() + 1));
}

fn literal(char: char, out: &mut String) {
    match char {
        '\n' => out.push_str("\\\n"),
        '\t' => out.push(' '),
        char if char.is_control() => {}
        char if char.is_ascii_punctuation() => {
            out.push(ESCAPE);
            out.push(char);
        }
        char => out.push(char),
    }
}

/// `text` as a Typst string literal.
fn string(text: &str) -> String {
    let mut literal = String::with_capacity(text.len() + 2);
    literal.push('"');
    for char in text.chars() {
        match char {
            '"' | '\\' => {
                literal.push(ESCAPE);
                literal.push(char);
            }
            '\n' => literal.push_str("\\n"),
            '\t' => literal.push_str("\\t"),
            char if char.is_control() => {}
            char => literal.push(char),
        }
    }
    literal.push('"');
    literal
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::fs;

    use caudra_office::{Format, Output};
    use caudra_typst::{Compiled, Now, OutputOptions, PackageDirs, Request};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    /// Made from `review.docx` by hand: comments in a table cell, across paragraphs and ending
    /// between them, with notes that hold `|`, code fences and CriticMarkup closers, and an
    /// insertion around a deletion.
    const REVIEW_EDGES: &[u8] =
        include_bytes!("../../../../caudra-office/fixtures/review-edges.docx");
    const MAIN: &str = "main.typ";
    const PACKAGE_CACHE: &str = "cache";
    const PDF_MAGIC: &[u8] = b"%PDF-";
    /// How many times over each opener a text of nothing but openers repeats.
    const OPENERS: usize = 20_000;
    /// The most steps finding spans may take per byte of text.
    const MAX_PROBES_PER_BYTE: usize = 3;

    thread_local! {
        pub(super) static PROBES: Cell<usize> = const { Cell::new(0) };
    }

    /// The PDF `typst` compiles to, compiled in this process with the embedded fonts only.
    fn pdf(typst: &str) -> Compiled {
        let folder = TempDir::new().unwrap();
        fs::write(folder.path().join(MAIN), typst).unwrap();
        let compiled = caudra_typst::compile(&Request {
            root: folder.path().to_owned(),
            main: MAIN.to_owned(),
            inputs: BTreeMap::new(),
            now: Now::current(),
            output: OutputOptions::default(),
            packages: PackageDirs {
                cache: folder.path().join(PACKAGE_CACHE),
                data: None,
            },
            system_fonts: false,
        })
        .unwrap();
        assert!(compiled.succeeded(), "{:?}", compiled.diagnostics);
        assert!(compiled.output[0].starts_with(PDF_MAGIC));
        compiled
    }

    fn body(markdown: &str) -> String {
        markdown_to_typst(markdown)
            .strip_prefix(PRELUDE)
            .unwrap()
            .to_owned()
    }

    #[test_case("# Title", "= Title\n" ; "a_heading")]
    #[test_case("plain #text $5 = @a <b>", "plain \\#text \\$5 \\= \\@a \\<b\\>\n" ; "markup_characters_as_text")]
    #[test_case("**bold** and *it*", "#strong[bold] and #emph[it]\n" ; "emphasis")]
    #[test_case("a * b * c", "a \\* b \\* c\n" ; "stars_with_spaces_as_text")]
    #[test_case("**open", "\\*\\*open\n" ; "an_open_span_as_text")]
    #[test_case("[site](https://a.b/c?d=\"e\")", "#link(\"https://a.b/c?d=\\\"e\\\"\")[site]\n" ; "a_link")]
    #[test_case("![A chart]()", "#remark[Image\\: A chart]\n" ; "an_image_as_its_description")]
    #[test_case("[x]()", "x\n" ; "a_link_without_a_target_as_its_label")]
    #[test_case("[x](a\u{7}b)", "x\n" ; "a_link_to_a_control_character_as_its_label")]
    #[test_case("use `a\"b`", "use #raw(\"a\\\"b\")\n" ; "code")]
    #[test_case("Page &\\[Page\\]", "Page \\&\\[Page\\]\n" ; "markdown_escapes")]
    #[test_case("- one\n  - two\n1. three", "- one\n  - two\n1. three\n" ; "lists")]
    #[test_case("*first\nsecond*", "#emph[first\\\nsecond]\n" ; "a_line_break_in_a_span")]
    #[test_case("> **Notes:**\n> said", "#quote(block: true)[#strong[Notes\\:]\\\nsaid]\n" ; "a_quote")]
    #[test_case("---", "#line(length: 100%)\n" ; "a_rule")]
    #[test_case("```rust\nlet a = 1;\n```", "#raw(block: true, lang: \"rust\", \"let a = 1;\")\n" ; "a_code_block")]
    #[test_case("| not a table\ntext", "\\| not a table\\\ntext\n" ; "a_row_without_a_separator_as_text")]
    fn markdown_becomes_typst(markdown: &str, typst: &str) {
        assert_eq!(body(markdown), typst);
    }

    #[test]
    fn critic_markup_becomes_styled_text() {
        assert_eq!(
            body("a{++ new++}{>>inserted by Ana<<} {--old--} {==fee==}"),
            "a#inserted[ new]#remark[inserted by Ana] #deleted[old] #marked[fee]\n"
        );
    }

    #[test]
    fn a_table_gets_a_header_and_pads_short_rows() {
        assert_eq!(
            body("| A | B \\| C |\n| --- | --- |\n| 1 |"),
            "#table(columns: 2, table.header([A], [B \\| C], ), [1], [], )\n"
        );
    }

    #[test]
    fn a_link_typst_refuses_compiles_as_its_label() {
        let markdown = format!("[x]() and [y]({})", "a".repeat(MAX_LINK_BYTES + 1));
        let typst = markdown_to_typst(&markdown);
        assert!(typst.ends_with("x and y\n"), "{typst}");
        pdf(&typst);
    }

    /// Openers that never close, each of which once searched the rest of the paragraph.
    #[test]
    fn finding_spans_takes_steps_in_proportion_to_the_text() {
        let markdown = ["[", "**", "{==", "![", "*"]
            .map(|opener| opener.repeat(OPENERS))
            .concat();
        PROBES.with(|probes| probes.set(0));
        let typst = markdown_to_typst(&markdown);
        let probes = PROBES.with(Cell::get);
        assert!(probes <= MAX_PROBES_PER_BYTE * markdown.len(), "{probes}");
        assert!(typst.contains("\\[\\[\\*\\*"));
    }

    /// A Word file's review through Markdown to PDF: each piece of a range across paragraphs is
    /// highlighted, and no note breaks out of its table cell or its brackets.
    #[test]
    fn a_reviewed_document_compiles_to_pdf() {
        let markdown =
            caudra_office::convert(REVIEW_EDGES.to_vec(), Format::Docx, Output::Markdown).unwrap();
        let typst = markdown_to_typst(&markdown);
        for expected in [
            "[Hosting], [#marked[EUR 40]#remark[Carol Counsel\\: per month \\| per seat]], ",
            "Scope #marked[covers hosting]\n",
            "#marked[and support]#remark[Eve \\`\\`\\`x\\: Does this close \\<\\<\\} early\\? \\=\\=\\} too] only\\.",
            "Notice #marked[by post]#remark[Dan Partner\\: Registered post only\\.]\n",
            "#inserted[#deleted[gone]#remark[deleted by Bob Reviewer\\, 2026\\-11\\-30]]",
        ] {
            assert!(typst.contains(expected), "{expected}\n{typst}");
        }
        assert_eq!(pdf(&typst).page_count, 1);
    }

    #[test]
    fn a_span_inside_one_of_its_own_kind_reads_as_text() {
        assert_eq!(
            body("{++a {++b++} c++}"),
            "#inserted[a \\{\\+\\+b] c\\+\\+\\}\n"
        );
    }
}
