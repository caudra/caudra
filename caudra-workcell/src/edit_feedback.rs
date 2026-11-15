//! What an edit did to the code it touched, for `[code_intel] edit_feedback`.
//!
//! Both sides are parsed from the bytes on disk, before and after the edit, without the code-intel
//! hub. Only `symbols` asks the hub, for the uses of a changed name across the last indexed tree.
//! Two syntax trees of a file can only say what changed in its syntax and its definitions, and the
//! text says so. A call that misses its budget or is cancelled leaves the result as it was.

use std::collections::{BTreeMap, HashMap};
use std::fmt::{Display, Write};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use caudra_agent::counted;
use caudra_agent::tools::{ToolContext, ToolExecResult};
use caudra_code_intel::{RootHandle, hub, relative_to};
use caudra_config::EditFeedback;
use workcell_code_intel::{FileView, PositionEncoding, Snapshot, SymbolKind, query};

use crate::ANNOTATION_SEPARATOR;

/// Tests run unoptimized beside other tests, so only a hang may miss their budget.
#[cfg(not(test))]
const SYNTAX_BUDGET_PER_FILE: Duration = Duration::from_millis(20);
#[cfg(not(test))]
const SYMBOLS_BUDGET_PER_FILE: Duration = Duration::from_millis(50);
#[cfg(test)]
const SYNTAX_BUDGET_PER_FILE: Duration = Duration::from_secs(10);
#[cfg(test)]
const SYMBOLS_BUDGET_PER_FILE: Duration = Duration::from_secs(10);
const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// A change wider than this is a rewrite, and a syntax delta across it would be noise.
const MAX_FILES: usize = 20;
const MAX_ERRORS: usize = 10;
const MAX_SYMBOLS: usize = 20;
const MAX_SNIPPET_CHARS: usize = 80;
const ELLIPSIS: char = '…';
const SYNTAX_HEADER: &str = "Code intel (syntax only, tree-sitter):";
const SYMBOLS_HEADER: &str = "Code intel (syntax and definitions from tree-sitter, references matched by name rather than by type):";
const SYMBOLS_LABEL: &str = "Definitions:";
const ERROR_NOUN: &str = "syntax error";
const SYMBOL_NOUN: &str = "definition";
const INTRODUCED: &str = "introduced";
const RESOLVED: &str = "resolved";
const CHANGED: &str = "changed";
const REFERENCE_NOUN: &str = "reference";
const BY_NAME: &str = "by name";
const ADDED_MARK: char = '+';
const REMOVED_MARK: char = '-';
const CHANGED_MARK: char = '~';
const SUFFIX_SEPARATOR: &str = "\n\n";

/// The targets as they were before an edit ran.
pub(crate) struct Baseline {
    /// Canonical.
    root: PathBuf,
    /// The hub's index of the root, for `symbols` only.
    index: Option<RootHandle>,
    mode: EditFeedback,
    keys: Vec<String>,
    views: HashMap<String, Option<FileView>>,
}

/// Reads `targets` before an edit, or `None` when feedback is off or cannot be had in budget.
pub(crate) async fn baseline(ctx: &ToolContext, targets: &[PathBuf]) -> Option<Baseline> {
    let config = &ctx.config.code_intel;
    let mode = config.edit_feedback;
    if mode == EditFeedback::Off || targets.len() > MAX_FILES || ctx.cancel.is_cancelled() {
        return None;
    }
    let root = fs::canonicalize(ctx.permissions.project_cwd())
        .inspect_err(|error| skipped("baseline", targets.len(), error))
        .ok()?;
    let keys: Vec<String> = targets
        .iter()
        .filter(|target| fits(target))
        .filter_map(|target| relative_to(&root, target))
        .collect();
    if keys.is_empty() {
        return None;
    }
    let deadline = deadline(ctx, mode, keys.len())?;
    let views = read(&root, &keys, deadline).await?;
    let index = (mode == EditFeedback::Symbols)
        .then(|| {
            hub()
                .root(&root, config.max_files)
                .inspect_err(|error| skipped("baseline", keys.len(), error))
                .ok()
        })
        .flatten();
    Some(Baseline {
        root,
        index,
        mode,
        keys,
        views,
    })
}

/// `result` with what the applied edit changed, when a baseline was taken and there is any.
/// `moves` pairs each moved file's old path with its new one.
pub(crate) async fn with_feedback(
    baseline: Option<Baseline>,
    ctx: &ToolContext,
    moves: &[(PathBuf, PathBuf)],
    result: ToolExecResult,
) -> ToolExecResult {
    let Some(baseline) = baseline else {
        return result;
    };
    match baseline.compare(ctx, moves).await {
        Some(feedback) => feedback.attach(result),
        None => result,
    }
}

impl Baseline {
    async fn compare(self, ctx: &ToolContext, moves: &[(PathBuf, PathBuf)]) -> Option<Feedback> {
        if ctx.cancel.is_cancelled() {
            return None;
        }
        let deadline = deadline(ctx, self.mode, self.keys.len())?;
        let after = read(&self.root, &self.keys, deadline).await?;
        let moved_from: HashMap<String, String> = moves
            .iter()
            .filter_map(|(from, to)| {
                Some((relative_to(&self.root, to)?, relative_to(&self.root, from)?))
            })
            .collect();
        let snapshot = self.index.as_ref().and_then(RootHandle::snapshot_if_warm);
        let mut feedback = Feedback::new(self.mode);
        for key in &self.keys {
            let Some(Some(after)) = after.get(key) else {
                continue;
            };
            let before = self
                .views
                .get(moved_from.get(key).unwrap_or(key))
                .and_then(Option::as_ref);
            feedback.compare(before, after, snapshot.as_deref());
        }
        (!feedback.is_empty()).then_some(feedback)
    }
}

/// A file being created has no size yet, and one over the bound is left out.
fn fits(target: &Path) -> bool {
    fs::metadata(target)
        .ok()
        .is_none_or(|metadata| metadata.len() <= MAX_FILE_BYTES)
}

fn deadline(ctx: &ToolContext, mode: EditFeedback, files: usize) -> Option<Instant> {
    let per_file = match mode {
        EditFeedback::Symbols => SYMBOLS_BUDGET_PER_FILE,
        EditFeedback::Off | EditFeedback::Syntax => SYNTAX_BUDGET_PER_FILE,
    };
    let budget = per_file.saturating_mul(u32::try_from(files).unwrap_or(u32::MAX));
    Some(capped(ctx.deadline.remaining().ok()?, budget))
}

/// Each target parsed from disk, `None` for one that is missing or unparseable, or `None` for all
/// once `deadline` passes.
async fn read(
    root: &Path,
    keys: &[String],
    deadline: Instant,
) -> Option<HashMap<String, Option<FileView>>> {
    let root = root.to_path_buf();
    let keys = keys.to_vec();
    let files = keys.len();
    let views = smol::unblock(move || {
        let mut views = HashMap::with_capacity(keys.len());
        for key in keys {
            if Instant::now() >= deadline {
                return None;
            }
            let view = fs::read_to_string(root.join(&key))
                .ok()
                .and_then(|text| FileView::parse(&key, text));
            views.insert(key, view);
        }
        Some(views)
    })
    .await;
    if views.is_none() {
        tracing::debug!(files, "edit feedback skipped: over its budget");
    }
    views
}

fn skipped(phase: &'static str, files: usize, error: &dyn Display) {
    tracing::debug!(phase, files, %error, "edit feedback skipped");
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SyntaxError {
    path: String,
    line: usize,
    message: String,
    snippet: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Added,
    Removed,
    Changed,
}

impl Change {
    const fn mark(self) -> char {
        match self {
            Self::Added => ADDED_MARK,
            Self::Removed => REMOVED_MARK,
            Self::Changed => CHANGED_MARK,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SymbolChange {
    change: Change,
    path: String,
    line: usize,
    kind: SymbolKind,
    name: String,
    signature: Option<String>,
    /// Uses of the name across the last indexed tree, when the index was already warm.
    references: Option<usize>,
}

/// One definition of a file, as the comparison keys it.
struct Definition<'a> {
    owner: Option<&'a str>,
    name: &'a str,
    kind: SymbolKind,
    signature: Option<&'a str>,
    line: usize,
}

type DefinitionKey<'a> = (Option<&'a str>, &'a str, SymbolKind);

#[derive(Debug)]
pub(crate) struct Feedback {
    mode: EditFeedback,
    introduced: Vec<SyntaxError>,
    resolved: usize,
    symbols: Vec<SymbolChange>,
}

impl Feedback {
    const fn new(mode: EditFeedback) -> Self {
        Self {
            mode,
            introduced: Vec::new(),
            resolved: 0,
            symbols: Vec::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.introduced.is_empty() && self.resolved == 0 && self.symbols.is_empty()
    }

    fn compare(
        &mut self,
        before: Option<&FileView>,
        after: &FileView,
        snapshot: Option<&Snapshot>,
    ) {
        self.compare_syntax(before, after);
        if self.mode == EditFeedback::Symbols {
            self.compare_definitions(before, after, snapshot);
        }
    }

    /// An error counts as introduced only when no error before the edit had the same message on
    /// a line of the same text, so lines the edit merely moved keep their errors to themselves.
    fn compare_syntax(&mut self, before: Option<&FileView>, after: &FileView) {
        let mut earlier: HashMap<(String, String), usize> = HashMap::new();
        for error in before.map(syntax_errors).unwrap_or_default() {
            *earlier.entry((error.message, error.snippet)).or_default() += 1;
        }
        for error in syntax_errors(after) {
            match earlier.get_mut(&(error.message.clone(), error.snippet.clone())) {
                Some(count) if *count > 0 => *count -= 1,
                _ => self.introduced.push(SyntaxError {
                    snippet: shortened(&error.snippet, MAX_SNIPPET_CHARS),
                    ..error
                }),
            }
        }
        self.resolved += earlier.values().sum::<usize>();
    }

    fn compare_definitions(
        &mut self,
        before: Option<&FileView>,
        after: &FileView,
        snapshot: Option<&Snapshot>,
    ) {
        let earlier = before.map(definitions).unwrap_or_default();
        let later = definitions(after);
        let references = |name: &str| snapshot.map(|snapshot| references(snapshot, after, name));
        let mut record = |change: Change, definition: &Definition<'_>| {
            self.symbols.push(SymbolChange {
                change,
                path: after.path.to_string(),
                line: definition.line,
                kind: definition.kind,
                name: definition.name.to_owned(),
                signature: definition.signature.map(str::to_owned),
                references: (change != Change::Added)
                    .then(|| references(definition.name))
                    .flatten(),
            });
        };
        for (key, now) in &later {
            match earlier.get(key) {
                None => record(Change::Added, &now[0]),
                Some(then) => {
                    if let Some(changed) = now.iter().find(|definition| {
                        then.iter().all(|old| old.signature != definition.signature)
                    }) {
                        record(Change::Changed, changed);
                    }
                }
            }
        }
        for (key, then) in &earlier {
            if !later.contains_key(key) {
                record(Change::Removed, &then[0]);
            }
        }
    }

    fn annotation(&self) -> String {
        let mut parts = Vec::new();
        if !self.introduced.is_empty() {
            parts.push(format!(
                "{} {INTRODUCED}",
                counted(self.introduced.len(), ERROR_NOUN)
            ));
        }
        if self.resolved > 0 {
            parts.push(if self.introduced.is_empty() {
                format!("{} {RESOLVED}", counted(self.resolved, ERROR_NOUN))
            } else {
                format!("{} {RESOLVED}", self.resolved)
            });
        }
        if !self.symbols.is_empty() {
            parts.push(format!(
                "{} {CHANGED}",
                counted(self.symbols.len(), SYMBOL_NOUN)
            ));
        }
        parts.join(ANNOTATION_SEPARATOR)
    }

    fn text(&self) -> String {
        let header = match self.mode {
            EditFeedback::Symbols => SYMBOLS_HEADER,
            EditFeedback::Off | EditFeedback::Syntax => SYNTAX_HEADER,
        };
        let mut text = format!("{header} {}", self.annotation());
        for error in self.introduced.iter().take(MAX_ERRORS) {
            let _ = write!(
                text,
                "\n{}:{}: {} | {}",
                error.path, error.line, error.message, error.snippet
            );
        }
        more(&mut text, self.introduced.len(), MAX_ERRORS, ERROR_NOUN);
        if !self.symbols.is_empty() {
            let _ = write!(text, "\n{SYMBOLS_LABEL}");
        }
        for symbol in self.symbols.iter().take(MAX_SYMBOLS) {
            let _ = write!(
                text,
                "\n{} {} {} {}:{}",
                symbol.change.mark(),
                kind_label(symbol.kind),
                symbol.name,
                symbol.path,
                symbol.line
            );
            if symbol.change == Change::Changed
                && let Some(signature) = &symbol.signature
            {
                let _ = write!(text, " `{}`", shortened(signature, MAX_SNIPPET_CHARS));
            }
            if let Some(references) = symbol.references {
                let _ = write!(text, ", {} {BY_NAME}", counted(references, REFERENCE_NOUN));
            }
        }
        more(&mut text, self.symbols.len(), MAX_SYMBOLS, SYMBOL_NOUN);
        text
    }

    fn attach(self, mut result: ToolExecResult) -> ToolExecResult {
        let text = self.text();
        let suffix = match result.model_suffix.take() {
            Some(existing) => format!("{existing}{SUFFIX_SEPARATOR}{text}"),
            None => text,
        };
        let annotation = self.annotation();
        result
            .with_model_suffix(Some(suffix))
            .with_annotation(Some(annotation))
    }
}

fn more(text: &mut String, total: usize, shown: usize, noun: &str) {
    let rest = total.saturating_sub(shown);
    match rest {
        0 => {}
        1 => {
            let _ = write!(text, "\nand 1 more {noun}");
        }
        _ => {
            let _ = write!(text, "\nand {rest} more {noun}s");
        }
    }
}

fn syntax_errors(view: &FileView) -> Vec<SyntaxError> {
    query::diagnostics(view, PositionEncoding::Utf8)
        .items
        .into_iter()
        .map(|diagnostic| {
            let line = diagnostic.range.start.line as usize;
            let snippet = view
                .line_index
                .line_span(line)
                .and_then(|span| view.text.get(span.start..span.end))
                .unwrap_or_default()
                .trim()
                .to_owned();
            SyntaxError {
                path: view.path.to_string(),
                line: line + 1,
                message: diagnostic.message,
                snippet,
            }
        })
        .collect()
}

fn definitions(view: &FileView) -> BTreeMap<DefinitionKey<'_>, Vec<Definition<'_>>> {
    let mut grouped: BTreeMap<DefinitionKey<'_>, Vec<Definition<'_>>> = BTreeMap::new();
    for raw in &view.facts.definitions {
        let definition = Definition {
            owner: raw.owner.as_deref(),
            name: &raw.name,
            kind: SymbolKind::from(raw.kind),
            signature: raw.signature.as_deref(),
            line: view.line_index.line_of(raw.name_span.start) + 1,
        };
        grouped
            .entry((definition.owner, definition.name, definition.kind))
            .or_default()
            .push(definition);
    }
    grouped
}

/// Uses of `name` in the edited file as it is now, plus those elsewhere in the snapshot, whose
/// copy of the edited file may predate the edit.
fn references(snapshot: &Snapshot, after: &FileView, name: &str) -> usize {
    let edited = snapshot.file(&after.path).map(|(file, _)| file);
    let elsewhere = snapshot
        .references_named(name)
        .filter(|(_, reference)| Some(reference.file) != edited)
        .count();
    let here = after
        .facts
        .references
        .iter()
        .filter(|reference| reference.name == name)
        .count();
    elsewhere + here
}

pub(crate) fn shortened(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut shown: String = text.chars().take(max_chars).collect();
    shown.push(ELLIPSIS);
    shown
}

/// `cap` from now, or sooner when the call's own deadline is nearer.
pub(crate) fn capped(remaining: Option<Duration>, cap: Duration) -> Instant {
    Instant::now() + remaining.map_or(cap, |remaining| remaining.min(cap))
}

pub(crate) const fn kind_label(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::Section => "section",
        SymbolKind::Function => "function",
        SymbolKind::Constant => "constant",
        SymbolKind::Field => "field",
        SymbolKind::Module => "module",
        SymbolKind::Macro => "macro",
        SymbolKind::Class => "class",
        SymbolKind::Interface => "interface",
        SymbolKind::Method => "method",
    }
}
