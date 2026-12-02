//! What a `docs` call reports: the structured output a card, the web's live view and a session
//! replay read, kept serde-stable because sessions store it.
//!
//! `ToolOutput::Docs` carries one [`DocsOutput`]. Its JSON is
//! `{ action, path, format, to?, written?, pages?, slides?, sheets?, lines?, comments?, changes?,
//! cut?, text }`: `path` is the document read and `format` its kind. `to` is what `read` gave or
//! `convert` wrote, and `written` the file `convert` wrote. `pages`, `slides` and `sheets` count
//! what `info` found, and `pages` what a conversion to PDF typeset. `lines` counts the lines
//! `read` gave, and `cut` says it left the rest out. `comments` and `changes` count a Word
//! document's comments and tracked insertions and deletions.

use caudra_office::Format;
use serde::{Deserialize, Serialize};

use crate::code::typst::output::{PAGE_NOUN, counted};

const SLIDE_NOUN: (&str, &str) = ("slide", "slides");
const SHEET_NOUN: (&str, &str) = ("sheet", "sheets");
const LINE_NOUN: (&str, &str) = ("line", "lines");
const COMMENT_NOUN: (&str, &str) = ("comment", "comments");
const CHANGE_NOUN: (&str, &str) = ("change", "changes");
const SEPARATOR: &str = ", ";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DocsAction {
    Info,
    Read,
    Convert,
}

impl DocsAction {
    pub const ALL: [Self; 3] = [Self::Info, Self::Read, Self::Convert];

    pub fn name(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Read => "read",
            Self::Convert => "convert",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.name() == name)
    }

    /// Whether the call writes files.
    pub fn writes(self) -> bool {
        self == Self::Convert
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DocsFormat {
    Docx,
    Doc,
    Pptx,
    Ppt,
    Xlsx,
    Xls,
}

impl DocsFormat {
    pub fn name(self) -> &'static str {
        match self {
            Self::Docx => "docx",
            Self::Doc => "doc",
            Self::Pptx => "pptx",
            Self::Ppt => "ppt",
            Self::Xlsx => "xlsx",
            Self::Xls => "xls",
        }
    }
}

impl From<Format> for DocsFormat {
    fn from(format: Format) -> Self {
        match format {
            Format::Docx => Self::Docx,
            Format::Doc => Self::Doc,
            Format::Pptx => Self::Pptx,
            Format::Ppt => Self::Ppt,
            Format::Xlsx => Self::Xlsx,
            Format::Xls => Self::Xls,
        }
    }
}

/// What `read` gives or `convert` writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DocsTarget {
    Markdown,
    Text,
    Pdf,
}

impl DocsTarget {
    pub const ALL: [Self; 3] = [Self::Markdown, Self::Text, Self::Pdf];

    pub fn name(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Text => "text",
            Self::Pdf => "pdf",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|target| target.name() == name)
    }

    /// The extension of a file this target writes.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Text => "txt",
            Self::Pdf => "pdf",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Markdown => "Markdown",
            Self::Text => "text",
            Self::Pdf => "PDF",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DocsOutput {
    pub action: DocsAction,
    /// The canonical path of the document read.
    pub path: String,
    pub format: DocsFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<DocsTarget>,
    /// The canonical path of the file `convert` wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slides: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheets: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<usize>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
    /// What the model read.
    pub text: String,
}

impl DocsOutput {
    /// What a card's header says: what `info` counted, the lines `read` gave, or what `convert`
    /// wrote.
    pub fn annotation(&self) -> String {
        let counts = [
            (self.pages, PAGE_NOUN),
            (self.slides, SLIDE_NOUN),
            (self.sheets, SHEET_NOUN),
            (self.lines, LINE_NOUN),
            (self.comments.filter(|count| *count > 0), COMMENT_NOUN),
            (self.changes.filter(|count| *count > 0), CHANGE_NOUN),
        ];
        let mut parts: Vec<String> = counts
            .into_iter()
            .filter_map(|(count, noun)| count.map(|count| counted(count, noun)))
            .collect();
        if self.action == DocsAction::Convert
            && let Some(to) = self.to
        {
            parts.insert(0, format!("to {}", to.label()));
        }
        if self.cut {
            parts.push("cut".to_owned());
        }
        match parts.is_empty() {
            true => self.format.name().to_uppercase(),
            false => parts.join(SEPARATOR),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;

    fn output(fields: Value) -> DocsOutput {
        let mut wire =
            json!({"action": "info", "path": "/project/plan.docx", "format": "docx", "text": ""});
        wire.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        serde_json::from_value(wire).unwrap()
    }

    #[test]
    fn an_output_keeps_its_wire_shape() {
        let wire = json!({
            "action": "convert",
            "path": "/project/plan.docx",
            "format": "docx",
            "to": "pdf",
            "written": "/project/plan.pdf",
            "pages": 3,
            "text": "Wrote plan.pdf",
        });
        let output: DocsOutput = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&output).unwrap(), wire);
    }

    #[test_case(json!({"pages": 3, "comments": 2, "changes": 0}), "3 pages, 2 comments" ; "a_word_document")]
    #[test_case(json!({"format": "pptx", "slides": 1}), "1 slide" ; "a_deck")]
    #[test_case(json!({"format": "xls"}), "XLS" ; "nothing_counted")]
    #[test_case(json!({"action": "read", "to": "markdown", "lines": 40, "cut": true}), "40 lines, cut" ; "a_cut_read")]
    #[test_case(json!({"action": "convert", "to": "markdown", "written": "/p/a.md"}), "to Markdown" ; "a_conversion")]
    #[test_case(json!({"action": "convert", "to": "pdf", "pages": 2}), "to PDF, 2 pages" ; "a_pdf")]
    fn a_card_header_counts_what_the_call_did(fields: Value, annotation: &str) {
        assert_eq!(output(fields).annotation(), annotation);
    }

    #[test_case(DocsAction::Info, false ; "info")]
    #[test_case(DocsAction::Read, false ; "read")]
    #[test_case(DocsAction::Convert, true ; "convert")]
    fn only_convert_writes(action: DocsAction, writes: bool) {
        assert_eq!(action.writes(), writes);
        assert_eq!(DocsAction::parse(action.name()), Some(action));
    }
}
