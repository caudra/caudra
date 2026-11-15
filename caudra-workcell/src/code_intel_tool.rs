//! `code_intel`: syntax diagnostics and name-based navigation from the code-intel hub, offered to
//! local sessions that turn on `[code_intel] tool`.
//!
//! The answers come from tree-sitter syntax and name matching. Each row carries the exactness the
//! engine gave it, and the text says what the whole answer rests on.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use caudra_agent::tools::{
    BoxFuture, DescriptionContext, ExecFuture, HeaderFuture, HeaderResult, ParseError,
    PermissionIntent, Tool, ToolContext, ToolError, ToolExecResult, ToolFailure, ToolInvocation,
};
use caudra_agent::{SourceCodeGraphRow, tally};
use caudra_code_intel::{Answer, Freshness, IndexState, IntelError, RootHandle, Scope, hub};
use caudra_config::CODE_INTEL_TOOL_NAME;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use workcell::source_code_graph::{ModelText, Shrinkable, fit};
use workcell_code_intel::{
    Coverage, Diagnostic, Exactness, FileView, Location, Position, PositionEncoding, ProviderError,
    Query, QueryContext, Request, Response, Symbol, query,
};

use crate::edit_feedback::kind_label;
use crate::{shown_of, source_code_graph_result, subtree_search_intent};

pub(crate) const CODE_INTEL_CONTRACT: &str = "code_intel.v1";
const DESCRIPTION: &str = "Syntax diagnostics and name-based navigation over this project's source files, from a tree-sitter index that follows the files as they change.

- `diagnostics`: syntax errors (a missing or unexpected token) in `path`, or in every indexed file without it. Type errors, lints and failing builds are out of reach: run the build or the tests for those.
- `definition`, `hover`, `references`: the name at `path`, `line` and `column`, both 1-based with the column counting characters, or every definition spelled `symbol`, optionally only under `path`. `hover` gives signatures and doc comments. `references` lists uses, and the definition too with `includeDeclaration`.
- `symbols`: definitions whose names match `query`, exact matches first, optionally only under `path`.

Each row says how far to trust it. `exact`: read from the syntax, or bound through an import or a qualifier. `approximate`: chosen by scope (same file, same directory, the only candidate) or one of several. `name-only`: matched by spelling alone, so it may be another symbol of that name. Nothing here knows types: calls through a typed receiver, dynamic dispatch and macros are matched by name or missed, so a reference list is a lower bound to check, not a complete set.

Use `source_code_context` to find code from a prose description, `source_code_refs` for callers and callees several hops away and the tests that reach a symbol, and `file_index` for a file's outline.";
const OPERATION_FIELD: &str = "operation";
const PATH_FIELD: &str = "path";
const LINE_FIELD: &str = "line";
const COLUMN_FIELD: &str = "column";
const SYMBOL_FIELD: &str = "symbol";
const QUERY_FIELD: &str = "query";
const INCLUDE_DECLARATION_FIELD: &str = "includeDeclaration";
const LIMIT_FIELD: &str = "limit";
const INPUT_POINTERS: &[&str] = &["/path"];
const DIAGNOSTICS: &str = "diagnostics";
const DEFINITION: &str = "definition";
const HOVER: &str = "hover";
const REFERENCES: &str = "references";
const SYMBOLS: &str = "symbols";
const PRESENTATION_KIND: &str = "search";
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;
/// Name lookups scan this many matches before the path filter and the limit apply.
const MAX_SCAN: usize = 2_000;
/// How long a query waits for the index to take in changes, or for a first crawl.
const QUERY_WAIT: Duration = Duration::from_secs(10);
const MAX_DETAIL_CHARS: usize = 160;
const ELLIPSIS: char = '…';
const DETAIL_SEPARATOR: &str = " | ";
const DOC_SEPARATOR: &str = " — ";
const SYNTAX_ERROR_KIND: &str = "syntax error";
const REFERENCE_KIND: &str = "reference";
const SYNTAX_ERROR_NOUN: (&str, &str) = ("syntax error", "syntax errors");
const DEFINITION_NOUN: (&str, &str) = ("definition", "definitions");
const SYMBOL_NOUN: (&str, &str) = ("symbol", "symbols");
const REFERENCE_NOUN: (&str, &str) = ("reference", "references");
const WHOLE_PROJECT: &str = "the project";
const BASIS: &str = "tree-sitter syntax and name matching, not types";
const FOOTER_SEPARATOR: &str = "; ";
const STILL_INDEXING: &str = "still indexing, so files may be missing";
const STALE: &str = "may predate the latest changes";
const NOT_READY: &str = "The index is still being built; try again shortly.";
const NO_DEFINITION: &str = "No definition has that name; `symbols` finds partial matches.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Operation {
    Diagnostics,
    Definition,
    Hover,
    References,
    Symbols,
}

impl Operation {
    const fn name(self) -> &'static str {
        match self {
            Self::Diagnostics => DIAGNOSTICS,
            Self::Definition => DEFINITION,
            Self::Hover => HOVER,
            Self::References => REFERENCES,
            Self::Symbols => SYMBOLS,
        }
    }

    const fn noun(self) -> (&'static str, &'static str) {
        match self {
            Self::Diagnostics => SYNTAX_ERROR_NOUN,
            Self::Definition => DEFINITION_NOUN,
            Self::Hover | Self::Symbols => SYMBOL_NOUN,
            Self::References => REFERENCE_NOUN,
        }
    }

    /// The optional fields this operation reads besides `path` and `limit`.
    const fn accepts(self) -> &'static [&'static str] {
        match self {
            Self::Diagnostics => &[],
            Self::Definition | Self::Hover => &[LINE_FIELD, COLUMN_FIELD, SYMBOL_FIELD],
            Self::References => &[
                LINE_FIELD,
                COLUMN_FIELD,
                SYMBOL_FIELD,
                INCLUDE_DECLARATION_FIELD,
            ],
            Self::Symbols => &[QUERY_FIELD],
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    operation: Operation,
    path: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
    symbol: Option<String>,
    query: Option<String>,
    include_declaration: Option<bool>,
    limit: Option<usize>,
}

/// What a call names: a place in a file, or a spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    At {
        path: String,
        line: u32,
        column: u32,
    },
    Named {
        symbol: String,
        under: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Call {
    Diagnostics {
        path: Option<String>,
    },
    Definition(Target),
    Hover(Target),
    References {
        target: Target,
        include_declaration: bool,
    },
    Symbols {
        query: String,
        under: Option<String>,
    },
}

impl Input {
    fn validate(self) -> Result<(Operation, Call, usize), String> {
        let operation = self.operation;
        let given = [
            (LINE_FIELD, self.line.is_some()),
            (COLUMN_FIELD, self.column.is_some()),
            (SYMBOL_FIELD, self.symbol.is_some()),
            (QUERY_FIELD, self.query.is_some()),
            (
                INCLUDE_DECLARATION_FIELD,
                self.include_declaration.is_some(),
            ),
        ];
        if let Some((field, _)) = given
            .iter()
            .find(|(field, present)| *present && !operation.accepts().contains(field))
        {
            return Err(format!(
                "`{field}` does not apply to `{}`; it reads {}",
                operation.name(),
                fields_read(operation)
            ));
        }
        let limit = self.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(format!("`{LIMIT_FIELD}` must be from 1 to {MAX_LIMIT}"));
        }
        let path = self.path.filter(|path| !path.trim().is_empty());
        let call = match operation {
            Operation::Diagnostics => Call::Diagnostics { path },
            Operation::Symbols => Call::Symbols {
                query: self
                    .query
                    .filter(|query| !query.trim().is_empty())
                    .ok_or_else(|| {
                        format!("`{SYMBOLS}` needs a `{QUERY_FIELD}`: a name or part of one")
                    })?,
                under: path,
            },
            Operation::Definition | Operation::Hover | Operation::References => {
                let target = target(path, self.line, self.column, self.symbol, operation)?;
                match operation {
                    Operation::Definition => Call::Definition(target),
                    Operation::Hover => Call::Hover(target),
                    _ => Call::References {
                        target,
                        include_declaration: self.include_declaration.unwrap_or(false),
                    },
                }
            }
        };
        Ok((operation, call, limit))
    }
}

fn fields_read(operation: Operation) -> String {
    [PATH_FIELD]
        .iter()
        .chain(operation.accepts())
        .chain([&LIMIT_FIELD])
        .map(|field| format!("`{field}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn target(
    path: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
    symbol: Option<String>,
    operation: Operation,
) -> Result<Target, String> {
    let symbol = symbol.filter(|symbol| !symbol.trim().is_empty());
    match (symbol, line, column) {
        (Some(_), Some(_), _) | (Some(_), _, Some(_)) => Err(format!(
            "give `{SYMBOL_FIELD}` or `{LINE_FIELD}` and `{COLUMN_FIELD}`, not both"
        )),
        (Some(symbol), None, None) => Ok(Target::Named {
            symbol: symbol.trim().to_owned(),
            under: path,
        }),
        (None, Some(line), Some(column)) if line > 0 && column > 0 => {
            let path = path.ok_or_else(|| {
                format!("`{LINE_FIELD}` and `{COLUMN_FIELD}` need the file's `{PATH_FIELD}`")
            })?;
            Ok(Target::At { path, line, column })
        }
        (None, Some(_), Some(_)) => Err(format!("`{LINE_FIELD}` and `{COLUMN_FIELD}` are 1-based")),
        (None, Some(_), None) => Err(format!(
            "`{COLUMN_FIELD}` is needed with `{LINE_FIELD}`: the 1-based character where the name sits on that line"
        )),
        (None, None, _) => Err(format!(
            "`{}` needs `{PATH_FIELD}`, `{LINE_FIELD}` and `{COLUMN_FIELD}` of a name, or a `{SYMBOL_FIELD}`",
            operation.name()
        )),
    }
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            OPERATION_FIELD: {
                "type": "string",
                "enum": [DIAGNOSTICS, DEFINITION, HOVER, REFERENCES, SYMBOLS],
                "description": "What to ask"
            },
            PATH_FIELD: {
                "type": "string",
                "description": "A file, relative to the project or absolute. With `symbols` or a `symbol` lookup, a file or directory that narrows the results"
            },
            LINE_FIELD: {
                "type": "integer",
                "minimum": 1,
                "description": "1-based line of the name in `path`"
            },
            COLUMN_FIELD: {
                "type": "integer",
                "minimum": 1,
                "description": "1-based character column of any character of the name"
            },
            SYMBOL_FIELD: {
                "type": "string",
                "description": "A name to look up instead of a position, spelled exactly"
            },
            QUERY_FIELD: {
                "type": "string",
                "description": "A name or part of one, for `symbols`"
            },
            INCLUDE_DECLARATION_FIELD: {
                "type": "boolean",
                "description": "`references` also lists the definition. Default false"
            },
            LIMIT_FIELD: {
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_LIMIT,
                "description": format!("Most rows to return. Default {DEFAULT_LIMIT}")
            }
        },
        "required": [OPERATION_FIELD],
        "additionalProperties": false
    })
}

pub(crate) struct CodeIntelTool;

impl Tool for CodeIntelTool {
    fn name(&self) -> &str {
        CODE_INTEL_TOOL_NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(DESCRIPTION)
    }

    fn schema(&self) -> Value {
        schema()
    }

    fn tool_kind(&self) -> Option<&str> {
        Some(PRESENTATION_KIND)
    }

    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        let input: Input = serde_json::from_value(input.clone()).map_err(|error| {
            ParseError::custom(format!(
                "Invalid arguments for tool {CODE_INTEL_TOOL_NAME}: {error}"
            ))
        })?;
        let (operation, call, limit) = input.validate().map_err(|error| {
            ParseError::custom(format!(
                "Invalid arguments for tool {CODE_INTEL_TOOL_NAME}: {error}"
            ))
        })?;
        Ok(Box::new(CodeIntelCall {
            operation,
            call,
            limit,
        }))
    }
}

struct CodeIntelCall {
    operation: Operation,
    call: Call,
    limit: usize,
}

impl ToolInvocation for CodeIntelCall {
    fn start_header(&self, _root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(format!(
            "{} {}",
            self.operation.name(),
            self.call.subject()
        )))
    }

    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        let project = ctx.permissions.project_cwd();
        Box::pin(std::future::ready(Ok(Some(subtree_search_intent(
            &project,
            &project,
            INPUT_POINTERS,
        )))))
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            match self.run(ctx).await {
                Ok(output) => {
                    let output = fit(output);
                    let text = output.model_text().into_owned();
                    let mut lines = text.lines();
                    let headline = lines.next().unwrap_or_default().to_owned();
                    let footer = lines.next_back().unwrap_or_default().to_owned();
                    let (one, many) = self.operation.noun();
                    let annotation = shown_of(output.rows.len(), output.total, one, many);
                    source_code_graph_result(
                        &output,
                        headline,
                        output.rows.iter().map(Row::card).collect(),
                        footer,
                        annotation,
                        ctx.token_scale(),
                    )
                }
                Err(error) => ToolExecResult::failed(error.failure, error.message),
            }
        })
    }
}

impl Call {
    fn subject(&self) -> String {
        match self {
            Self::Diagnostics { path } => path.clone().unwrap_or_else(|| WHOLE_PROJECT.to_owned()),
            Self::Definition(target) | Self::Hover(target) | Self::References { target, .. } => {
                target.subject()
            }
            Self::Symbols { query, under } => named(query, under.as_deref()),
        }
    }
}

impl Target {
    fn subject(&self) -> String {
        match self {
            Self::At { path, line, column } => format!("{path}:{line}:{column}"),
            Self::Named { symbol, under } => named(symbol, under.as_deref()),
        }
    }
}

fn named(name: &str, under: Option<&str>) -> String {
    match under {
        Some(under) => format!("`{name}` under {under}"),
        None => format!("`{name}`"),
    }
}

/// One answer row, positions 1-based with columns in characters.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    path: String,
    line: u32,
    col: u32,
    #[serde(skip)]
    end_line: u32,
    kind: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    exactness: Exactness,
}

impl Row {
    fn card(&self) -> SourceCodeGraphRow {
        SourceCodeGraphRow {
            name: self.name.clone(),
            kind: self.kind.clone(),
            path: self.path.clone(),
            line_start: self.line as usize,
            line_end: self.end_line as usize,
            name_only: self.exactness == Exactness::NameOnly,
            ..SourceCodeGraphRow::default()
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CodeIntelOutput {
    operation: &'static str,
    subject: String,
    rows: Vec<Row>,
    total: usize,
    truncated: bool,
    stale: bool,
    indexing: bool,
    coverage: Coverage,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

impl Shrinkable for CodeIntelOutput {
    fn rows(&self) -> usize {
        self.rows.len()
    }

    fn retain_prefix(&mut self, retained: usize) {
        self.rows.truncate(retained);
        self.truncated = self.total > self.rows.len();
    }
}

impl ModelText for CodeIntelOutput {
    fn model_text(&self) -> Cow<'_, str> {
        let (one, many) = noun_of(self.operation);
        let mut text = format!(
            "{} {}: {}",
            self.operation,
            self.subject,
            shown_of(self.rows.len(), self.total, one, many)
        );
        for row in &self.rows {
            let _ = write!(
                text,
                "\n{}:{}:{} {} {}",
                row.path, row.line, row.col, row.kind, row.name
            );
            if let Some(detail) = &row.detail {
                let _ = write!(text, "{DETAIL_SEPARATOR}{detail}");
            }
            let _ = write!(text, " [{}]", exactness_label(row.exactness));
        }
        if let Some(note) = &self.note {
            let _ = write!(text, "\n{note}");
        }
        let mut footer = vec![
            BASIS.to_owned(),
            tally(self.coverage.indexed, "file indexed", "files indexed"),
        ];
        if self.coverage.skipped > 0 {
            footer.push(format!("{} skipped", self.coverage.skipped));
        }
        if self.coverage.truncated > 0 {
            footer.push(format!(
                "{} left out by `code_intel.max_files`",
                self.coverage.truncated
            ));
        }
        if self.indexing {
            footer.push(STILL_INDEXING.to_owned());
        }
        if self.stale {
            footer.push(STALE.to_owned());
        }
        let _ = write!(text, "\n[{}]", footer.join(FOOTER_SEPARATOR));
        Cow::Owned(text)
    }
}

fn noun_of(operation: &str) -> (&'static str, &'static str) {
    match operation {
        DIAGNOSTICS => SYNTAX_ERROR_NOUN,
        DEFINITION => DEFINITION_NOUN,
        REFERENCES => REFERENCE_NOUN,
        _ => SYMBOL_NOUN,
    }
}

const fn exactness_label(exactness: Exactness) -> &'static str {
    match exactness {
        Exactness::Exact => "exact",
        Exactness::Approximate => "approximate",
        Exactness::NameOnly => "name-only",
    }
}

fn intel_error(error: IntelError) -> ToolError {
    let failure = match error {
        IntelError::Timeout => ToolFailure::Timeout,
        IntelError::Path { .. } => ToolFailure::InvalidInput,
        _ => ToolFailure::Other,
    };
    ToolError::new(failure, error.to_string())
}

fn invalid(message: String) -> ToolError {
    ToolError::new(ToolFailure::InvalidInput, message)
}

/// What one call gathered before it becomes rows.
enum Gathered {
    Diagnostics(Vec<(String, Diagnostic)>),
    Symbols(Vec<Symbol>),
    Hover(Vec<Row>),
    References(Vec<Location>),
    NotReady,
}

impl CodeIntelCall {
    async fn run(&self, ctx: &ToolContext) -> Result<CodeIntelOutput, ToolError> {
        let project = ctx.permissions.project_cwd();
        let root = hub()
            .root(&project, ctx.config.code_intel.max_files)
            .map_err(intel_error)?;
        let remaining = ctx
            .deadline
            .remaining()
            .map_err(|message| ToolError::new(ToolFailure::Timeout, message))?;
        let deadline =
            Instant::now() + remaining.map_or(QUERY_WAIT, |remaining| remaining.min(QUERY_WAIT));
        let mut session = Session {
            root: &root,
            deadline,
            stale: false,
        };
        let mut note = None;
        let gathered = session.gather(&self.call, &mut note).await?;
        let status = root.status();
        if status.state == IndexState::Failed {
            return Err(ToolError::new(
                ToolFailure::Other,
                status.failure.unwrap_or_default(),
            ));
        }
        let mut rows = session.rows(gathered, &mut note).await;
        let total = rows.len();
        rows.truncate(self.limit);
        Ok(CodeIntelOutput {
            operation: self.operation.name(),
            subject: self.call.subject(),
            truncated: total > rows.len(),
            rows,
            total,
            stale: session.stale,
            indexing: status.state == IndexState::Indexing,
            coverage: status.coverage,
            note,
        })
    }
}

struct Session<'a> {
    root: &'a RootHandle,
    deadline: Instant,
    stale: bool,
}

impl Session<'_> {
    fn key(&self, path: &str) -> Result<String, ToolError> {
        self.root
            .key(Path::new(path))
            .ok_or_else(|| invalid(format!("`{path}` is outside the project")))
    }

    async fn view(&self, key: &str) -> Result<FileView, ToolError> {
        self.root
            .refresh([key], self.deadline)
            .await
            .map_err(intel_error)?;
        self.root
            .file_view(key, None, self.deadline)
            .await
            .map_err(intel_error)?
            .ok_or_else(|| {
                invalid(format!(
                    "`{key}` is not indexed: it is missing, too large, or in a language without a grammar"
                ))
            })
    }

    async fn ask(&mut self, query: Query) -> Result<Option<Response>, ToolError> {
        let Answer {
            response, stale, ..
        } = self
            .root
            .query(
                Request {
                    context: QueryContext {
                        owner: None,
                        encoding: PositionEncoding::Utf8,
                    },
                    query,
                },
                Freshness::Wait,
                self.deadline,
            )
            .await
            .map_err(intel_error)?;
        self.stale |= stale;
        match response {
            Ok(response) => Ok(Some(response)),
            Err(ProviderError::NotReady) => Ok(None),
            Err(error @ ProviderError::NotIndexed { .. }) => Err(invalid(error.to_string())),
            Err(error) => Err(ToolError::new(ToolFailure::Other, error.to_string())),
        }
    }

    /// The position `target` names, as the engine counts it.
    async fn position(
        &self,
        path: &str,
        line: u32,
        column: u32,
    ) -> Result<(String, Position), ToolError> {
        let key = self.key(path)?;
        let view = self.view(&key).await?;
        let line_index = line - 1;
        let span = view
            .line_index
            .line_span(line_index as usize)
            .ok_or_else(|| {
                invalid(format!(
                    "`{path}` has {} lines; line {line} is past its end",
                    view.line_index.line_count()
                ))
            })?;
        let text = view.text.get(span.start..span.end).unwrap_or_default();
        let byte = text
            .char_indices()
            .nth(column as usize - 1)
            .map_or(text.len(), |(byte, _)| byte);
        Ok((
            key,
            Position::new(line_index, u32::try_from(byte).unwrap_or(u32::MAX)),
        ))
    }

    /// Definitions spelled exactly `symbol`, under `under` when given.
    async fn named(
        &mut self,
        symbol: &str,
        under: Option<&str>,
    ) -> Result<Option<Vec<Symbol>>, ToolError> {
        let under = under.map(|under| self.key(under)).transpose()?;
        let Some(Response::WorkspaceSymbols(symbols)) = self
            .ask(Query::WorkspaceSymbols {
                query: symbol.to_owned(),
                limit: MAX_SCAN,
            })
            .await?
        else {
            return Ok(None);
        };
        Ok(Some(
            symbols
                .into_iter()
                .filter(|found| found.name == symbol && within(&found.path, under.as_deref()))
                .map(|found| Symbol {
                    exactness: Exactness::NameOnly,
                    ..found
                })
                .collect(),
        ))
    }

    async fn gather(
        &mut self,
        call: &Call,
        note: &mut Option<String>,
    ) -> Result<Gathered, ToolError> {
        let gathered = match call {
            Call::Diagnostics { path: Some(path) } => {
                let key = self.key(path)?;
                let view = self.view(&key).await?;
                let report = query::diagnostics(&view, PositionEncoding::Utf8);
                Gathered::Diagnostics(
                    report
                        .items
                        .into_iter()
                        .map(|item| (key.clone(), item))
                        .collect(),
                )
            }
            Call::Diagnostics { path: None } => {
                let (_, stale) = self
                    .root
                    .snapshot(None, Freshness::Wait, self.deadline)
                    .await
                    .map_err(intel_error)?;
                self.stale |= stale;
                let state = self
                    .root
                    .diagnostics_state(None, PositionEncoding::Utf8, self.deadline)
                    .await
                    .map_err(intel_error)?;
                let mut items: Vec<(String, Diagnostic)> = state
                    .reports
                    .into_iter()
                    .filter(|report| report.scope == Scope::Disk)
                    .flat_map(|report| {
                        let path = report.report.path;
                        report
                            .report
                            .items
                            .into_iter()
                            .map(move |item| (path.clone(), item))
                    })
                    .collect();
                items.sort_by(|(left, a), (right, b)| {
                    (left, a.range.start).cmp(&(right, b.range.start))
                });
                Gathered::Diagnostics(items)
            }
            Call::Symbols { query, under } => {
                let under = under.as_deref().map(|under| self.key(under)).transpose()?;
                match self
                    .ask(Query::WorkspaceSymbols {
                        query: query.clone(),
                        limit: MAX_SCAN,
                    })
                    .await?
                {
                    Some(Response::WorkspaceSymbols(symbols)) => Gathered::Symbols(
                        symbols
                            .into_iter()
                            .filter(|symbol| within(&symbol.path, under.as_deref()))
                            .collect(),
                    ),
                    _ => Gathered::NotReady,
                }
            }
            Call::Definition(Target::At { path, line, column }) => {
                let (path, position) = self.position(path, *line, *column).await?;
                match self.ask(Query::Definition { path, position }).await? {
                    Some(Response::Definition(symbols)) => Gathered::Symbols(symbols),
                    _ => Gathered::NotReady,
                }
            }
            Call::Definition(Target::Named { symbol, under }) => {
                match self.named(symbol, under.as_deref()).await? {
                    Some(symbols) => {
                        if symbols.is_empty() {
                            *note = Some(NO_DEFINITION.to_owned());
                        }
                        Gathered::Symbols(symbols)
                    }
                    None => Gathered::NotReady,
                }
            }
            Call::Hover(Target::At { path, line, column }) => {
                let (path, position) = self.position(path, *line, *column).await?;
                self.hover(path, position).await?
            }
            Call::Hover(Target::Named { symbol, under }) => {
                let Some(symbols) = self.named(symbol, under.as_deref()).await? else {
                    return Ok(Gathered::NotReady);
                };
                if symbols.is_empty() {
                    *note = Some(NO_DEFINITION.to_owned());
                }
                let mut rows = Vec::new();
                for symbol in symbols.into_iter().take(DEFAULT_LIMIT) {
                    if let Gathered::Hover(found) = self
                        .hover(symbol.path, symbol.selection_range.start)
                        .await?
                    {
                        rows.extend(found);
                    }
                }
                Gathered::Hover(rows)
            }
            Call::References {
                target,
                include_declaration,
            } => {
                let at = match target {
                    Target::At { path, line, column } => {
                        self.position(path, *line, *column).await?
                    }
                    Target::Named { symbol, under } => {
                        let Some(symbols) = self.named(symbol, under.as_deref()).await? else {
                            return Ok(Gathered::NotReady);
                        };
                        let Some(first) = symbols.first() else {
                            *note = Some(NO_DEFINITION.to_owned());
                            return Ok(Gathered::References(Vec::new()));
                        };
                        if symbols.len() > 1 {
                            *note = Some(format!(
                                "{} definitions are named `{symbol}`; these are the references of the one at {}:{}. Pass `path`, `line` and `column` to pick another.",
                                symbols.len(),
                                first.path,
                                first.selection_range.start.line + 1
                            ));
                        }
                        (first.path.clone(), first.selection_range.start)
                    }
                };
                match self
                    .ask(Query::References {
                        path: at.0,
                        position: at.1,
                        include_declaration: *include_declaration,
                    })
                    .await?
                {
                    Some(Response::References(locations)) => Gathered::References(locations),
                    _ => Gathered::NotReady,
                }
            }
        };
        Ok(gathered)
    }

    async fn hover(&mut self, path: String, position: Position) -> Result<Gathered, ToolError> {
        let Some(Response::Hover(hover)) = self
            .ask(Query::Hover {
                path: path.clone(),
                position,
            })
            .await?
        else {
            return Ok(Gathered::NotReady);
        };
        let Some(hover) = hover else {
            return Ok(Gathered::Hover(Vec::new()));
        };
        let mut rows: Vec<Row> = hover
            .symbols
            .into_iter()
            .map(|symbol| {
                let documentation = symbol
                    .documentation
                    .as_deref()
                    .and_then(|doc| doc.lines().next())
                    .map(str::trim)
                    .filter(|line| !line.is_empty());
                let detail = match (symbol.signature, documentation) {
                    (Some(signature), Some(doc)) => {
                        Some(format!("{signature}{DOC_SEPARATOR}{doc}"))
                    }
                    (Some(signature), None) => Some(signature),
                    (None, doc) => doc.map(str::to_owned),
                };
                Row {
                    path: symbol.path,
                    line: symbol.range.start.line,
                    col: symbol.range.start.character,
                    end_line: symbol.range.end.line,
                    kind: kind_label(symbol.kind).to_owned(),
                    name: symbol.name,
                    detail,
                    exactness: symbol.exactness,
                }
            })
            .collect();
        rows.extend(hover.diagnostics.into_iter().map(|diagnostic| Row {
            path: path.clone(),
            line: diagnostic.range.start.line,
            col: diagnostic.range.start.character,
            end_line: diagnostic.range.end.line,
            kind: SYNTAX_ERROR_KIND.to_owned(),
            name: diagnostic.message,
            detail: None,
            exactness: diagnostic.exactness,
        }));
        Ok(Gathered::Hover(rows))
    }

    /// Rows with 1-based lines and character columns, read against each file's text.
    async fn rows(&self, gathered: Gathered, note: &mut Option<String>) -> Vec<Row> {
        let raw: Vec<Row> = match gathered {
            Gathered::NotReady => {
                *note = Some(NOT_READY.to_owned());
                Vec::new()
            }
            Gathered::Diagnostics(items) => items
                .into_iter()
                .map(|(path, diagnostic)| Row {
                    path,
                    line: diagnostic.range.start.line,
                    col: diagnostic.range.start.character,
                    end_line: diagnostic.range.end.line,
                    kind: SYNTAX_ERROR_KIND.to_owned(),
                    name: diagnostic.message,
                    detail: None,
                    exactness: diagnostic.exactness,
                })
                .collect(),
            Gathered::Symbols(symbols) => symbols
                .into_iter()
                .map(|symbol| Row {
                    path: symbol.path,
                    line: symbol.selection_range.start.line,
                    col: symbol.selection_range.start.character,
                    end_line: symbol.range.end.line,
                    kind: kind_label(symbol.kind).to_owned(),
                    name: match symbol.container {
                        Some(container) => format!("{container}.{}", symbol.name),
                        None => symbol.name,
                    },
                    detail: symbol.detail,
                    exactness: symbol.exactness,
                })
                .collect(),
            Gathered::Hover(rows) => rows,
            Gathered::References(locations) => locations
                .into_iter()
                .map(|location| Row {
                    path: location.path,
                    line: location.range.start.line,
                    col: location.range.start.character,
                    end_line: location.range.end.line,
                    kind: REFERENCE_KIND.to_owned(),
                    name: String::new(),
                    detail: None,
                    exactness: location.exactness,
                })
                .collect(),
        };
        let mut views: HashMap<String, Option<FileView>> = HashMap::new();
        for row in &raw {
            if !views.contains_key(&row.path) {
                let view = self
                    .root
                    .file_view(&row.path, None, self.deadline)
                    .await
                    .ok()
                    .flatten();
                views.insert(row.path.clone(), view);
            }
        }
        raw.into_iter()
            .map(|row| {
                let view = views.get(&row.path).and_then(Option::as_ref);
                located(row, view)
            })
            .collect()
    }
}

/// `row` with its position read against `view`: 1-based, the column in characters, and a
/// reference named by the text it covers, its line as the detail.
fn located(mut row: Row, view: Option<&FileView>) -> Row {
    let line_text = view.and_then(|view| {
        let span = view.line_index.line_span(row.line as usize)?;
        view.text.get(span.start..span.end)
    });
    let byte = row.col as usize;
    if let Some(text) = line_text {
        let before = text.get(..byte.min(text.len())).unwrap_or_default();
        row.col = u32::try_from(before.chars().count()).unwrap_or(u32::MAX);
        if row.kind == REFERENCE_KIND {
            row.name = text
                .get(byte..)
                .unwrap_or_default()
                .chars()
                .take_while(|character| character.is_alphanumeric() || *character == '_')
                .collect();
        }
        if row.detail.is_none() {
            row.detail = Some(text.trim().to_owned());
        }
    }
    row.detail = row.detail.map(|detail| shortened(&detail));
    row.line += 1;
    row.col += 1;
    row.end_line += 1;
    row
}

fn within(path: &str, under: Option<&str>) -> bool {
    under.is_none_or(|under| {
        path == under
            || path
                .strip_prefix(under)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn shortened(text: &str) -> String {
    if text.chars().count() <= MAX_DETAIL_CHARS {
        return text.to_owned();
    }
    let mut shown: String = text.chars().take(MAX_DETAIL_CHARS).collect();
    shown.push(ELLIPSIS);
    shown
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{CodeIntelTool, Tool};

    const NEEDS_QUERY: &str = "`symbols` needs a `query`";
    const NEEDS_COLUMN: &str = "`column` is needed with `line`";
    const NEEDS_TARGET: &str =
        "`definition` needs `path`, `line` and `column` of a name, or a `symbol`";
    const NOT_BOTH: &str = "not both";
    const DOES_NOT_APPLY: &str = "`symbol` does not apply to `diagnostics`";
    const NEEDS_PATH: &str = "need the file's `path`";
    const LIMIT_RANGE: &str = "`limit` must be from 1 to 200";
    const UNKNOWN_FIELD: &str = "unknown field `file`";

    #[test_case(json!({ "operation": "symbols" }), NEEDS_QUERY ; "symbols_without_query")]
    #[test_case(json!({ "operation": "definition", "path": "a.rs", "line": 1 }), NEEDS_COLUMN ; "line_without_column")]
    #[test_case(json!({ "operation": "definition" }), NEEDS_TARGET ; "no_target")]
    #[test_case(json!({ "operation": "hover", "symbol": "a", "line": 1, "column": 1 }), NOT_BOTH ; "symbol_and_position")]
    #[test_case(json!({ "operation": "diagnostics", "symbol": "a" }), DOES_NOT_APPLY ; "foreign_field")]
    #[test_case(json!({ "operation": "references", "line": 1, "column": 2 }), NEEDS_PATH ; "position_without_path")]
    #[test_case(json!({ "operation": "symbols", "query": "a", "limit": 0 }), LIMIT_RANGE ; "zero_limit")]
    #[test_case(json!({ "operation": "diagnostics", "file": "a.rs" }), UNKNOWN_FIELD ; "unknown_field")]
    fn invalid_input_says_what_is_wrong(input: Value, expected: &str) {
        let error = CodeIntelTool.parse(&input).err().expect("refused");
        assert!(error.to_string().contains(expected), "{error}");
    }

    #[test_case(json!({ "operation": "diagnostics" }) ; "whole_project_diagnostics")]
    #[test_case(json!({ "operation": "references", "symbol": "run", "includeDeclaration": true }) ; "named_references")]
    #[test_case(json!({ "operation": "hover", "path": "src/a.rs", "line": 3, "column": 9 }) ; "positioned_hover")]
    fn valid_input_parses(input: Value) {
        assert!(CodeIntelTool.parse(&input).is_ok());
    }
}
