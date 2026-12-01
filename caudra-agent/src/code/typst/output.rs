//! What a `typst` call reports: the structured output a card, the web's live view and a session
//! replay read, kept serde-stable because sessions store it.
//!
//! `ToolOutput::Typst` carries one [`TypstOutput`]. Its JSON is
//! `{ action, path, written?, media?, pages, shown?, previews?, templates?, errors, warnings, text }`:
//! `path` is the main file, `written` the files a compilation or `new` wrote and `media` a
//! compilation's versions in the media store, in the same order. `shown` names the pages a preview
//! rendered, and `previews` holds their images, kept in the media store, which the model sees
//! after the call's result. `templates` lists what `templates` found, and its `path` is the
//! project's templates folder.

use caudra_providers::ImageSource;
use caudra_storage::media::StoredMedia;
use caudra_typst::Diagnostic;
use caudra_typst::templates::Summary;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub(crate) const PAGE_NOUN: (&str, &str) = ("page", "pages");
/// The places of a diagnostic's trace a call reports: the outermost, nearest the main file.
const MAX_TRACE_ENTRIES: usize = 4;
const TRACE_FIELD: &str = "trace";
pub(crate) const ERROR_NOUN: (&str, &str) = ("error", "errors");
pub(crate) const WARNING_NOUN: (&str, &str) = ("warning", "warnings");
pub(crate) const FILE_NOUN: (&str, &str) = ("file", "files");
pub(crate) const TEMPLATE_NOUN: (&str, &str) = ("template", "templates");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TypstAction {
    Compile,
    Check,
    Preview,
    Templates,
    New,
}

impl TypstAction {
    pub const ALL: [Self; 5] = [
        Self::Compile,
        Self::Check,
        Self::Preview,
        Self::Templates,
        Self::New,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Compile => "compile",
            Self::Check => "check",
            Self::Preview => "preview",
            Self::Templates => "templates",
            Self::New => "new",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.name() == name)
    }

    /// Whether the call writes files.
    pub fn writes(self) -> bool {
        matches!(self, Self::Compile | Self::New)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TypstOutput {
    pub action: TypstAction,
    /// The main file's canonical path.
    pub path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub written: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media: Vec<StoredMedia>,
    /// The pages the document has, or 0 when it did not compile.
    pub pages: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shown: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previews: Vec<ImageSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub templates: Vec<Summary>,
    pub errors: usize,
    pub warnings: usize,
    /// What the model read.
    pub text: String,
}

impl TypstOutput {
    /// What a card's header says: the pages, or the errors that kept the document from
    /// compiling, and the warnings; the templates found, or the files a template created.
    pub fn annotation(&self) -> String {
        match self.action {
            TypstAction::Templates => return counted(self.templates.len(), TEMPLATE_NOUN),
            TypstAction::New => return counted(self.written.len(), FILE_NOUN),
            _ => {}
        }
        let mut parts = Vec::new();
        match (self.errors, self.action) {
            (0, TypstAction::Preview) => parts.push(format!(
                "{} of {}",
                self.shown.len(),
                counted(self.pages, PAGE_NOUN)
            )),
            (0, _) => parts.push(counted(self.pages, PAGE_NOUN)),
            (errors, _) => parts.push(counted(errors, ERROR_NOUN)),
        }
        if self.warnings > 0 {
            parts.push(counted(self.warnings, WARNING_NOUN));
        }
        parts.join(", ")
    }
}

/// What a snippet, or the web's preview, receives of one diagnostic:
/// `{ file, line, column, message, hints }`, the place null when it points nowhere.
pub fn diagnostic_value(diagnostic: &Diagnostic) -> Value {
    let location = diagnostic.location.as_ref();
    let mut value = Map::new();
    value.insert("file".into(), json!(location.map(|at| &at.file)));
    value.insert("line".into(), json!(location.map(|at| at.start.line)));
    value.insert("column".into(), json!(location.map(|at| at.start.column)));
    value.insert("message".into(), json!(diagnostic.message));
    value.insert(
        "hints".into(),
        json!(
            diagnostic
                .hints
                .iter()
                .map(|hint| &hint.message)
                .collect::<Vec<_>>()
        ),
    );
    Value::Object(value)
}

/// [`diagnostic_value`] with `trace`: the `file:line` places the calls, show rules and imports
/// that led to the diagnostic passed through, as [`trace`] gives them.
pub fn traced_value(diagnostic: &Diagnostic) -> Value {
    let mut value = diagnostic_value(diagnostic);
    value[TRACE_FIELD] = json!(trace(diagnostic));
    value
}

/// Each place a diagnostic's trace passed through as `file:line`, innermost first as Typst
/// gives them, a place repeated in a row once, and only the outermost [`MAX_TRACE_ENTRIES`], so
/// an error in an included file or a package still names where the main file called it.
pub(crate) fn trace(diagnostic: &Diagnostic) -> Vec<String> {
    let mut places: Vec<String> = diagnostic
        .trace
        .iter()
        .filter_map(|entry| entry.location.as_ref())
        .map(|at| format!("{}:{}", at.file, at.start.line))
        .collect();
    places.dedup();
    places.split_off(places.len().saturating_sub(MAX_TRACE_ENTRIES))
}

/// `count` with the singular or plural of `noun`, such as `1 page` or `3 pages`.
pub(crate) fn counted(count: usize, (one, many): (&str, &str)) -> String {
    match count {
        1 => format!("1 {one}"),
        count => format!("{count} {many}"),
    }
}

#[cfg(test)]
mod tests {
    use caudra_typst::{Location, Position, Severity, TraceEntry};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;

    const HASH: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    fn output(fields: Value) -> TypstOutput {
        let mut wire = json!({
            "action": "compile", "path": "/project/report.typ", "pages": 6, "errors": 0,
            "warnings": 0, "text": "",
        });
        wire.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        serde_json::from_value(wire).unwrap()
    }

    #[test]
    fn an_output_keeps_its_wire_shape() {
        let wire = json!({
            "action": "preview",
            "path": "/project/report.typ",
            "pages": 6,
            "shown": [1, 2],
            "previews": [{"type": "media", "media_type": "image/png", "sha256": HASH, "bytes": 5, "width": 2, "height": 1}],
            "errors": 0,
            "warnings": 1,
            "text": "Previewed report.typ",
        });
        let output: TypstOutput = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&output).unwrap(), wire);
    }

    #[test_case(json!({}), "6 pages" ; "a_compiled_document")]
    #[test_case(json!({"pages": 1, "warnings": 2}), "1 page, 2 warnings" ; "with_warnings")]
    #[test_case(json!({"pages": 0, "errors": 1}), "1 error" ; "a_failed_compilation")]
    #[test_case(json!({"action": "preview", "shown": [1, 2]}), "2 of 6 pages" ; "a_preview")]
    #[test_case(json!({"action": "new", "pages": 0, "written": ["/p/a.typ", "/p/b.typ"]}), "2 files" ; "a_new_document")]
    #[test_case(json!({"action": "templates", "pages": 0, "templates": [{"name": "cv", "description": "", "source": "builtin"}]}), "1 template" ; "a_listing")]
    fn a_card_header_counts_pages_or_errors(fields: Value, annotation: &str) {
        assert_eq!(output(fields).annotation(), annotation);
    }

    fn traced(places: &[(&str, usize)]) -> Diagnostic {
        let at = |file: &str, line: usize| Location {
            file: file.to_owned(),
            start: Position { line, column: 1 },
            end: Position { line, column: 2 },
        };
        Diagnostic {
            severity: Severity::Error,
            location: None,
            message: String::new(),
            hints: Vec::new(),
            trace: places
                .iter()
                .map(|&(file, line)| TraceEntry {
                    message: String::new(),
                    location: Some(at(file, line)),
                })
                .collect(),
        }
    }

    #[test_case(&[("chapter.typ", 3), ("main.typ", 2)], &["chapter.typ:3", "main.typ:2"] ; "every_place")]
    #[test_case(&[("lib.typ", 4), ("lib.typ", 4), ("main.typ", 9)], &["lib.typ:4", "main.typ:9"] ; "a_repeated_place_once")]
    #[test_case(&[("a.typ", 1), ("b.typ", 2), ("c.typ", 3), ("d.typ", 4), ("main.typ", 5)], &["b.typ:2", "c.typ:3", "d.typ:4", "main.typ:5"] ; "the_outermost_places")]
    fn a_trace_names_where_the_main_file_called(places: &[(&str, usize)], expected: &[&str]) {
        assert_eq!(trace(&traced(places)), expected);
    }

    #[test_case(TypstAction::Compile, true ; "compile")]
    #[test_case(TypstAction::Check, false ; "check")]
    #[test_case(TypstAction::Preview, false ; "preview")]
    #[test_case(TypstAction::Templates, false ; "templates")]
    #[test_case(TypstAction::New, true ; "new")]
    fn only_compile_and_new_write(action: TypstAction, writes: bool) {
        assert_eq!(action.writes(), writes);
        assert_eq!(TypstAction::parse(action.name()), Some(action));
    }
}
