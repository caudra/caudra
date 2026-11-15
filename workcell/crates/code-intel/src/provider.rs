//! The provider contract, the built-in graph provider, and the router that picks among providers.
//!
//! A provider answers [`Request`]s for the languages it claims. The graph provider claims every
//! language the syntax graph covers; an external language server would claim its own languages at
//! a higher priority, and the [`Router`] falls back to the graph whenever it fails or runs late.

use std::{collections::HashSet, sync::Arc, time::Duration};

use futures_util::future::{BoxFuture, Either, FutureExt, select};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use workcell_source_languages::{ALL, Language};

use crate::{
    model::{
        CallDirection, CallHierarchy, CompletionList, DiagnosticReport, DocumentSymbol, Highlight,
        Hover, Location, OverlayOwner, ProviderId, QueryContext, Symbol,
    },
    position::Position,
    query,
    snapshot::{FileView, language_of},
    view::{Reach, View},
};

/// What one query asks.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Query {
    Diagnostics {
        path: String,
    },
    DocumentSymbols {
        path: String,
    },
    WorkspaceSymbols {
        query: String,
        limit: usize,
    },
    Definition {
        path: String,
        position: Position,
    },
    References {
        path: String,
        position: Position,
        include_declaration: bool,
    },
    Hover {
        path: String,
        position: Position,
    },
    Completion {
        path: String,
        position: Position,
        limit: usize,
    },
    Highlights {
        path: String,
        position: Position,
    },
    CallHierarchy {
        path: String,
        position: Position,
        direction: CallDirection,
    },
}

impl Query {
    /// The file the query is about; `None` for a tree-wide query.
    #[must_use]
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::WorkspaceSymbols { .. } => None,
            Self::Diagnostics { path }
            | Self::DocumentSymbols { path }
            | Self::Definition { path, .. }
            | Self::References { path, .. }
            | Self::Hover { path, .. }
            | Self::Completion { path, .. }
            | Self::Highlights { path, .. }
            | Self::CallHierarchy { path, .. } => Some(path),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    #[serde(default)]
    pub context: QueryContext,
    pub query: Query,
}

/// One answer, the same variant as its [`Query`].
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", content = "result", rename_all = "camelCase")]
pub enum Response {
    Diagnostics(DiagnosticReport),
    DocumentSymbols(Vec<DocumentSymbol>),
    WorkspaceSymbols(Vec<Symbol>),
    Definition(Vec<Symbol>),
    References(Vec<Location>),
    Hover(Option<Hover>),
    Completion(CompletionList),
    Highlights(Vec<Highlight>),
    CallHierarchy(Option<CallHierarchy>),
}

/// The queries a provider answers for one language.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub diagnostics: bool,
    pub document_symbols: bool,
    pub workspace_symbols: bool,
    pub definition: bool,
    pub references: bool,
    pub hover: bool,
    pub completion: bool,
    pub highlights: bool,
    pub call_hierarchy: bool,
}

impl Capabilities {
    pub const ALL: Self = Self {
        diagnostics: true,
        document_symbols: true,
        workspace_symbols: true,
        definition: true,
        references: true,
        hover: true,
        completion: true,
        highlights: true,
        call_hierarchy: true,
    };

    #[must_use]
    pub const fn supports(self, query: &Query) -> bool {
        match query {
            Query::Diagnostics { .. } => self.diagnostics,
            Query::DocumentSymbols { .. } => self.document_symbols,
            Query::WorkspaceSymbols { .. } => self.workspace_symbols,
            Query::Definition { .. } => self.definition,
            Query::References { .. } => self.references,
            Query::Hover { .. } => self.hover,
            Query::Completion { .. } => self.completion,
            Query::Highlights { .. } => self.highlights,
            Query::CallHierarchy { .. } => self.call_hierarchy,
        }
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self {
            diagnostics: self.diagnostics || other.diagnostics,
            document_symbols: self.document_symbols || other.document_symbols,
            workspace_symbols: self.workspace_symbols || other.workspace_symbols,
            definition: self.definition || other.definition,
            references: self.references || other.references,
            hover: self.hover || other.hover,
            completion: self.completion || other.completion,
            highlights: self.highlights || other.highlights,
            call_hierarchy: self.call_hierarchy || other.call_hierarchy,
        }
    }
}

/// An open document changed, for providers that keep their own copy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DocumentChange {
    Opened {
        owner: OverlayOwner,
        path: String,
        text: Arc<str>,
        revision: u64,
    },
    Changed {
        owner: OverlayOwner,
        path: String,
        text: Arc<str>,
        revision: u64,
    },
    Closed {
        owner: OverlayOwner,
        path: String,
    },
}

#[derive(Clone, Debug, Error, Eq, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ProviderError {
    #[error("no provider answers this query for this file")]
    Unsupported,
    #[error("the provider did not answer in time")]
    Timeout,
    #[error("`{path}` is not indexed")]
    NotIndexed { path: String },
    #[error("the index is not built yet")]
    NotReady,
    #[error("{message}")]
    Failed { message: String },
}

pub trait Provider: Send + Sync {
    fn id(&self) -> ProviderId;
    fn capabilities(&self, language: Language) -> Capabilities;
    fn document_changed(&self, change: &DocumentChange);
    fn query(&self, request: Request) -> BoxFuture<'static, Result<Response, ProviderError>>;
}

/// Where the graph provider gets the view a query reads. The hub decides whether to wait for a
/// rebuild of the disk snapshot or answer from the last one it published.
pub trait ViewSource: Send + Sync {
    fn view(&self, context: &QueryContext) -> BoxFuture<'static, Option<Arc<View>>>;
}

/// The built-in provider: every query answered from a [`View`].
pub struct GraphProvider {
    source: Arc<dyn ViewSource>,
}

impl GraphProvider {
    #[must_use]
    pub fn new(source: Arc<dyn ViewSource>) -> Self {
        Self { source }
    }
}

impl Provider for GraphProvider {
    fn id(&self) -> ProviderId {
        ProviderId::GRAPH
    }

    fn capabilities(&self, _language: Language) -> Capabilities {
        Capabilities::ALL
    }

    fn document_changed(&self, _change: &DocumentChange) {}

    fn query(&self, request: Request) -> BoxFuture<'static, Result<Response, ProviderError>> {
        let view = self.source.view(&request.context);
        async move {
            let view = view.await.ok_or(ProviderError::NotReady)?;
            answer(&view, &request)
        }
        .boxed()
    }
}

/// Answers a request from one view, synchronously. A query about one file reads only that file; a
/// query that resolves a name reads a snapshot focused on the files that name involves.
pub fn answer(view: &View, request: &Request) -> Result<Response, ProviderError> {
    let encoding = request.context.encoding;
    let not_indexed = |path: &str| ProviderError::NotIndexed {
        path: path.to_owned(),
    };
    let focus = |path: &str, position: Position, reach: Reach| {
        let offset = view
            .file(path)
            .ok_or_else(|| not_indexed(path))?
            .line_index
            .offset(position, encoding);
        view.focus(path, offset, reach)
            .ok_or_else(|| not_indexed(path))
    };
    Ok(match &request.query {
        Query::WorkspaceSymbols { query, limit } => {
            Response::WorkspaceSymbols(query::workspace_symbols(view, query, *limit, encoding))
        }
        Query::Definition { path, position } => {
            let snapshot = focus(path, *position, Reach::Definitions)?;
            Response::Definition(query::definition(&snapshot, path, *position, encoding))
        }
        Query::References {
            path,
            position,
            include_declaration,
        } => {
            let snapshot = focus(path, *position, Reach::Uses)?;
            Response::References(query::references(
                &snapshot,
                path,
                *position,
                *include_declaration,
                encoding,
            ))
        }
        Query::Hover { path, position } => {
            let snapshot = focus(path, *position, Reach::Definitions)?;
            Response::Hover(query::hover(&snapshot, path, *position, encoding))
        }
        Query::CallHierarchy {
            path,
            position,
            direction,
        } => {
            let snapshot = focus(path, *position, Reach::Calls)?;
            Response::CallHierarchy(query::call_hierarchy(
                &snapshot, path, *position, *direction, encoding,
            ))
        }
        Query::Diagnostics { path }
        | Query::DocumentSymbols { path }
        | Query::Completion { path, .. }
        | Query::Highlights { path, .. } => {
            let file = view.file(path).ok_or_else(|| not_indexed(path))?;
            answer_file(file, Some(view), request).ok_or(ProviderError::Unsupported)?
        }
    })
}

/// Answers a query about one file from that file alone, with `workspace` adding completion's
/// names from elsewhere, or `None` for a query that resolves names across files.
#[must_use]
pub fn answer_file(
    file: &FileView,
    workspace: Option<&View>,
    request: &Request,
) -> Option<Response> {
    let encoding = request.context.encoding;
    Some(match &request.query {
        Query::Diagnostics { .. } => Response::Diagnostics(query::diagnostics(file, encoding)),
        Query::DocumentSymbols { .. } => {
            Response::DocumentSymbols(query::document_symbols(file, encoding))
        }
        Query::Completion {
            position, limit, ..
        } => Response::Completion(query::completion(
            file, workspace, *position, encoding, *limit,
        )),
        Query::Highlights { position, .. } => {
            Response::Highlights(query::highlights(file, *position, encoding))
        }
        Query::WorkspaceSymbols { .. }
        | Query::Definition { .. }
        | Query::References { .. }
        | Query::Hover { .. }
        | Query::CallHierarchy { .. } => return None,
    })
}

/// Sleeps for a duration on whatever runtime the caller uses.
pub type Timer = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;

/// One root's providers, highest priority first.
///
/// A query goes to the first provider whose capabilities cover it for the file's language, then to
/// the next whenever one fails or outlives the timeout. Diagnostics go to every capable provider
/// and are merged by source: a source the higher-priority provider reported is not taken from a
/// lower one.
pub struct Router {
    providers: Vec<(i32, Arc<dyn Provider>)>,
    timeout: Duration,
    timer: Timer,
}

impl Router {
    #[must_use]
    pub fn new(timeout: Duration, timer: Timer) -> Self {
        Self {
            providers: Vec::new(),
            timeout,
            timer,
        }
    }

    /// Adds a provider. Among equal priorities the earlier one wins.
    pub fn add(&mut self, priority: i32, provider: Arc<dyn Provider>) {
        let position = self
            .providers
            .partition_point(|(existing, _)| *existing >= priority);
        self.providers.insert(position, (priority, provider));
    }

    /// What some provider answers for `language`.
    #[must_use]
    pub fn capabilities(&self, language: Language) -> Capabilities {
        self.providers
            .iter()
            .fold(Capabilities::default(), |merged, (_, provider)| {
                merged.union(provider.capabilities(language))
            })
    }

    pub fn document_changed(&self, change: &DocumentChange) {
        for (_, provider) in &self.providers {
            provider.document_changed(change);
        }
    }

    pub async fn query(&self, request: Request) -> Result<Response, ProviderError> {
        let language = request.query.path().and_then(language_of);
        let capable = self.providers.iter().filter(|(_, provider)| {
            let supports = |language| provider.capabilities(language).supports(&request.query);
            match language {
                Some(language) => supports(language),
                None => ALL.iter().any(|language| supports(*language)),
            }
        });
        if matches!(request.query, Query::Diagnostics { .. }) {
            return self.merge_diagnostics(capable, &request).await;
        }
        let mut failure = ProviderError::Unsupported;
        for (_, provider) in capable {
            match self.ask(provider.as_ref(), request.clone()).await {
                Ok(response) => return Ok(response),
                Err(error) => failure = error,
            }
        }
        Err(failure)
    }

    async fn merge_diagnostics(
        &self,
        providers: impl Iterator<Item = &(i32, Arc<dyn Provider>)>,
        request: &Request,
    ) -> Result<Response, ProviderError> {
        let mut merged: Option<DiagnosticReport> = None;
        let mut failure = ProviderError::Unsupported;
        let mut claimed: HashSet<String> = HashSet::new();
        for (_, provider) in providers {
            let report = match self.ask(provider.as_ref(), request.clone()).await {
                Ok(Response::Diagnostics(report)) => report,
                Ok(_) => continue,
                Err(error) => {
                    failure = error;
                    continue;
                }
            };
            let merged = merged.get_or_insert_with(|| DiagnosticReport {
                path: report.path.clone(),
                ..DiagnosticReport::default()
            });
            let sources: HashSet<String> = report
                .items
                .iter()
                .map(|diagnostic| diagnostic.source.clone())
                .collect();
            merged.items.extend(
                report
                    .items
                    .into_iter()
                    .filter(|diagnostic| !claimed.contains(&diagnostic.source)),
            );
            merged.truncated |= report.truncated;
            claimed.extend(sources);
        }
        merged.map(Response::Diagnostics).ok_or(failure)
    }

    async fn ask(
        &self,
        provider: &dyn Provider,
        request: Request,
    ) -> Result<Response, ProviderError> {
        match select(provider.query(request), (self.timer)(self.timeout)).await {
            Either::Left((result, _)) => result,
            Either::Right(_) => Err(ProviderError::Timeout),
        }
    }
}

#[cfg(test)]
mod tests {
    use futures_lite::future::{block_on, pending, ready};
    use test_case::test_case;
    use workcell_source_code_graph::IngestLimits;

    use super::*;
    use crate::{
        index::Index,
        model::{Diagnostic, Exactness, Severity},
        position::Range,
    };

    const PATH: &str = "src/lib.rs";
    const SOURCE: &str = "fn main() {\n    let x = 1\n}\n";
    const LINT_SOURCE: &str = "lint";
    const SYNTAX_SOURCE: &str = "syntax";
    const FAKE: ProviderId = ProviderId(std::borrow::Cow::Borrowed("fake"));
    const FAKE_MESSAGE: &str = "from the fake";
    const PATIENCE: Duration = Duration::from_secs(1);

    #[derive(Clone, Copy)]
    enum Behaviour {
        Fails,
        Hangs,
        Diagnoses,
    }

    struct Fake(Behaviour);

    impl Provider for Fake {
        fn id(&self) -> ProviderId {
            FAKE
        }

        fn capabilities(&self, _language: Language) -> Capabilities {
            Capabilities::ALL
        }

        fn document_changed(&self, _change: &DocumentChange) {}

        fn query(&self, _request: Request) -> BoxFuture<'static, Result<Response, ProviderError>> {
            let diagnostic = |source: &str| Diagnostic {
                range: Range::default(),
                severity: Severity::Warning,
                message: FAKE_MESSAGE.to_owned(),
                source: source.to_owned(),
                code: source.to_owned(),
                exactness: Exactness::Exact,
                provider: FAKE,
            };
            match self.0 {
                Behaviour::Fails => ready(Err(ProviderError::Failed {
                    message: FAKE_MESSAGE.to_owned(),
                }))
                .boxed(),
                Behaviour::Hangs => pending().boxed(),
                Behaviour::Diagnoses => ready(Ok(Response::Diagnostics(DiagnosticReport {
                    path: PATH.to_owned(),
                    items: vec![diagnostic(SYNTAX_SOURCE), diagnostic(LINT_SOURCE)],
                    truncated: false,
                })))
                .boxed(),
            }
        }
    }

    struct Fixed(Arc<View>);

    impl ViewSource for Fixed {
        fn view(&self, _context: &QueryContext) -> BoxFuture<'static, Option<Arc<View>>> {
            ready(Some(Arc::clone(&self.0))).boxed()
        }
    }

    fn graph() -> Arc<dyn Provider> {
        let mut index = Index::new(IngestLimits::default());
        index.upsert_file(PATH, SOURCE);
        Arc::new(GraphProvider::new(Arc::new(Fixed(Arc::new(
            index.view(None),
        )))))
    }

    /// A timer that fires at once, so a provider that is not already done times out.
    fn instant_timer() -> Timer {
        Arc::new(|_| ready(()).boxed())
    }

    fn never_timer() -> Timer {
        Arc::new(|_| pending().boxed())
    }

    fn request(query: Query) -> Request {
        Request {
            context: QueryContext::default(),
            query,
        }
    }

    fn symbols_request() -> Request {
        request(Query::DocumentSymbols {
            path: PATH.to_owned(),
        })
    }

    #[test_case(Behaviour::Fails, never_timer() ; "on_error")]
    #[test_case(Behaviour::Hangs, instant_timer() ; "on_timeout")]
    fn router_falls_back_to_the_graph(behaviour: Behaviour, timer: Timer) {
        let mut router = Router::new(PATIENCE, timer);
        router.add(0, graph());
        router.add(100, Arc::new(Fake(behaviour)));
        let Ok(Response::DocumentSymbols(symbols)) = block_on(router.query(symbols_request()))
        else {
            panic!("expected document symbols");
        };
        assert_eq!(symbols[0].name, "main");
        assert_eq!(symbols[0].provider, ProviderId::GRAPH);
    }

    #[test]
    fn router_reports_the_last_failure() {
        let mut router = Router::new(PATIENCE, never_timer());
        router.add(100, Arc::new(Fake(Behaviour::Fails)));
        assert_eq!(
            block_on(router.query(symbols_request())),
            Err(ProviderError::Failed {
                message: FAKE_MESSAGE.to_owned()
            })
        );
        let empty = Router::new(PATIENCE, never_timer());
        assert_eq!(
            block_on(empty.query(symbols_request())),
            Err(ProviderError::Unsupported)
        );
    }

    #[test]
    fn diagnostics_merge_by_source_preferring_priority() {
        let mut router = Router::new(PATIENCE, never_timer());
        router.add(0, graph());
        router.add(100, Arc::new(Fake(Behaviour::Diagnoses)));
        let Ok(Response::Diagnostics(report)) =
            block_on(router.query(request(Query::Diagnostics {
                path: PATH.to_owned(),
            })))
        else {
            panic!("expected diagnostics");
        };
        let sources: Vec<(&str, &ProviderId)> = report
            .items
            .iter()
            .map(|diagnostic| (diagnostic.source.as_str(), &diagnostic.provider))
            .collect();
        assert_eq!(sources, [(SYNTAX_SOURCE, &FAKE), (LINT_SOURCE, &FAKE)]);

        let mut graph_only = Router::new(PATIENCE, never_timer());
        graph_only.add(0, graph());
        graph_only.add(100, Arc::new(Fake(Behaviour::Fails)));
        let Ok(Response::Diagnostics(report)) =
            block_on(graph_only.query(request(Query::Diagnostics {
                path: PATH.to_owned(),
            })))
        else {
            panic!("expected diagnostics");
        };
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.items[0].provider, ProviderId::GRAPH);
    }

    #[test]
    fn unindexed_path_is_reported() {
        let provider = graph();
        let missing = "src/missing.rs";
        assert_eq!(
            block_on(provider.query(request(Query::Hover {
                path: missing.to_owned(),
                position: Position::default(),
            }))),
            Err(ProviderError::NotIndexed {
                path: missing.to_owned()
            })
        );
    }

    #[test]
    fn requests_use_camel_case_on_the_wire() {
        let json = r#"{"context":{"owner":"tab-1","encoding":"utf16"},"query":{"kind":"references","path":"src/lib.rs","position":{"line":1,"character":4},"includeDeclaration":true}}"#;
        let parsed: Request = serde_json::from_str(json).unwrap();
        assert_eq!(
            parsed.query,
            Query::References {
                path: PATH.to_owned(),
                position: Position::new(1, 4),
                include_declaration: true,
            }
        );
        assert_eq!(serde_json::to_string(&parsed).unwrap(), json);

        let response = Response::Hover(None);
        assert_eq!(
            serde_json::to_string(&response).unwrap(),
            r#"{"kind":"hover","result":null}"#
        );
    }
}
