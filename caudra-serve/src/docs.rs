//! The manual this build shipped with, for the web UI's Docs panel: its
//! contents, a page as the TUI renders it with its headings, and a search over
//! every section. The binary owns the library and parses it on first use, so
//! each route reads it off the runtime's threads. The manual is the server's
//! own, whichever node a page shows, so the routes sit beside `/api/info`.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use caudra_docs::{Correction, Heading, Hit, Library, Page};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::task::JoinError;

use crate::VERSION;
use crate::link::spawn_blocking;
use crate::routes::AppState;
use crate::sessions::{Segment, segments};

pub(crate) const DOCS_PATH: &str = "/api/docs";
pub(crate) const DOCS_PAGE_PATH: &str = "/api/docs/pages/{*slug}";
pub(crate) const DOCS_SEARCH_PATH: &str = "/api/docs/search";
/// As many results as the TUI's search lists.
const MAX_HITS: usize = 100;
const MAX_QUERY_BYTES: usize = 512;
const PAGE_TITLE_LEVEL: u8 = 1;
const DOCS_UNREADABLE: &str = "the docs could not be read\n";

#[derive(Debug, Error)]
enum DocsRefusal {
    #[error("there is no docs page {0}\n")]
    UnknownPage(String),
    #[error("q must be at most {MAX_QUERY_BYTES} bytes\n")]
    QueryTooLong,
    #[error("docs task: {0}")]
    Task(#[from] JoinError),
}

impl IntoResponse for DocsRefusal {
    fn into_response(self) -> Response {
        match self {
            Self::UnknownPage(_) => (StatusCode::NOT_FOUND, self.to_string()).into_response(),
            Self::QueryTooLong => (StatusCode::BAD_REQUEST, self.to_string()).into_response(),
            Self::Task(_) => {
                tracing::error!(error = %self, "docs route failed");
                (StatusCode::INTERNAL_SERVER_ERROR, DOCS_UNREADABLE).into_response()
            }
        }
    }
}

#[derive(Serialize)]
struct Contents {
    version: &'static str,
    groups: Vec<Group>,
}

#[derive(Serialize)]
struct Group {
    label: &'static str,
    pages: Vec<Listed>,
}

#[derive(Serialize)]
struct Listed {
    slug: &'static str,
    /// The page this one is a subpage of.
    parent: Option<&'static str>,
    title: &'static str,
    description: &'static str,
}

#[derive(Serialize)]
struct ShownPage {
    slug: &'static str,
    title: &'static str,
    description: &'static str,
    group: &'static str,
    /// Links into the docs are caudra.ai URLs, which the page recognises.
    markdown: &'static str,
    headings: &'static [Heading],
}

#[derive(Serialize)]
struct Found {
    matched: usize,
    corrections: Vec<Correction>,
    hits: Vec<FoundSection>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FoundSection {
    page: &'static str,
    page_title: &'static str,
    /// `None` for the text under the page's title.
    anchor: Option<&'static str>,
    title: String,
    snippet: Vec<Segment>,
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
    limit: Option<usize>,
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(DOCS_PATH, get(contents))
        .route(DOCS_PAGE_PATH, get(page))
        .route(DOCS_SEARCH_PATH, get(search))
}

/// `GET /api/docs`: every page under its navigation group.
async fn contents(State(state): State<Arc<AppState>>) -> Result<Json<Contents>, DocsRefusal> {
    let library = spawn_blocking(state.docs).await?;
    Ok(Json(Contents {
        version: VERSION,
        groups: library
            .groups()
            .map(|(label, pages)| Group {
                label,
                pages: pages.iter().map(listed).collect(),
            })
            .collect(),
    }))
}

/// `GET /api/docs/pages/{slug}`: one page as Markdown, with its headings and
/// the line each starts on. A subpage's slug holds a `/`, plain or encoded.
async fn page(
    State(state): State<Arc<AppState>>,
    Path(slug): Path<String>,
) -> Result<Json<ShownPage>, DocsRefusal> {
    let library = spawn_blocking(state.docs).await?;
    let page = library
        .pages()
        .iter()
        .find(|page| page.slug == slug)
        .ok_or(DocsRefusal::UnknownPage(slug))?;
    Ok(Json(ShownPage {
        slug: page.slug,
        title: &page.title,
        description: &page.description,
        group: &page.group,
        markdown: &page.display,
        headings: &page.headings,
    }))
}

/// `GET /api/docs/search?q=&limit=`: the sections holding every word of `q`,
/// best first, with the words marked in each snippet.
async fn search(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<Found>, DocsRefusal> {
    if query.q.len() > MAX_QUERY_BYTES {
        return Err(DocsRefusal::QueryTooLong);
    }
    let docs = state.docs;
    let limit = query.limit.unwrap_or(MAX_HITS).min(MAX_HITS);
    let found = spawn_blocking(move || {
        let terms = query.q.trim();
        if terms.is_empty() {
            return Found {
                matched: 0,
                corrections: Vec::new(),
                hits: Vec::new(),
            };
        }
        let library = docs();
        let search = library.search(terms, limit);
        Found {
            matched: search.matched,
            corrections: search.corrections,
            hits: search
                .hits
                .iter()
                .map(|hit| found_section(library, hit))
                .collect(),
        }
    })
    .await?;
    Ok(Json(found))
}

fn listed(page: &'static Page) -> Listed {
    Listed {
        slug: page.slug,
        parent: page.parent(),
        title: &page.title,
        description: &page.description,
    }
}

fn found_section(library: &'static Library, hit: &Hit) -> FoundSection {
    let page = &library.pages()[hit.page];
    let heading = &page.headings[hit.heading];
    FoundSection {
        page: page.slug,
        page_title: &page.title,
        anchor: (heading.level != PAGE_TITLE_LEVEL).then_some(heading.anchor.as_str()),
        title: hit.title.clone(),
        snippet: segments(&hit.snippet, &hit.highlights),
    }
}

#[cfg(test)]
mod tests {
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{DOCS_PATH, DOCS_SEARCH_PATH, DocsRefusal, MAX_QUERY_BYTES};
    use crate::test_server::{
        DOCS_GUIDE_SLUG, DOCS_SECTION, DOCS_SECTION_ANCHOR, DOCS_SUBPAGE_SLUG, DOCS_TERM, Reply,
        TestServer,
    };

    type Listed<'a> = (&'a str, Option<&'a str>);

    const TYPED_TERM: &str = "timout";
    const UNKNOWN_SLUG: &str = "missing";
    const SITE_LINK: &str = "](https://caudra.ai/docs/index/)";

    fn get(server: &TestServer, path: &str) -> Reply {
        let token = server.device_token();
        server.send(Method::GET, path, |request| request.bearer_auth(token))
    }

    fn get_ok(server: &TestServer, path: &str) -> Value {
        let reply = get(server, path);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn page_path(slug: &str) -> String {
        format!("{DOCS_PATH}/pages/{slug}")
    }

    fn search_path(query: &str) -> String {
        format!("{DOCS_SEARCH_PATH}?q={query}")
    }

    #[test]
    fn contents_lists_every_page_under_its_group() {
        let server = TestServer::start();

        let contents = get_ok(&server, DOCS_PATH);

        let groups: Vec<(&str, Vec<Listed>)> = contents["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|group| {
                let pages = group["pages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|page| (page["slug"].as_str().unwrap(), page["parent"].as_str()))
                    .collect();
                (group["label"].as_str().unwrap(), pages)
            })
            .collect();
        assert_eq!(
            groups,
            [
                ("Overview", vec![("index", None)]),
                (
                    "Start",
                    vec![
                        (DOCS_GUIDE_SLUG, None),
                        (DOCS_SUBPAGE_SLUG, Some(DOCS_GUIDE_SLUG))
                    ]
                )
            ]
        );
        assert_eq!(contents["version"], crate::VERSION);
    }

    #[test]
    fn a_page_carries_its_markdown_and_where_each_heading_starts() {
        let server = TestServer::start();

        let page = get_ok(&server, &page_path(DOCS_GUIDE_SLUG));

        let markdown = page["markdown"].as_str().unwrap();
        let section = page["headings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|heading| heading["anchor"] == DOCS_SECTION_ANCHOR)
            .unwrap();
        let line = usize::try_from(section["line"].as_u64().unwrap()).unwrap();
        assert_eq!(section["level"], 2);
        assert_eq!(
            markdown.lines().nth(line),
            Some(format!("## {DOCS_SECTION}").as_str())
        );
        assert!(markdown.contains(SITE_LINK), "{markdown}");
    }

    #[test_case(DOCS_SUBPAGE_SLUG ; "plain")]
    #[test_case("guide%2Fmore" ; "encoded as the web sends it")]
    fn a_subpage_is_served_by_its_nested_slug(slug: &str) {
        let server = TestServer::start();

        let page = get_ok(&server, &page_path(slug));

        assert_eq!(page["slug"], DOCS_SUBPAGE_SLUG);
    }

    #[test]
    fn an_unknown_page_is_not_found() {
        let server = TestServer::start();

        let reply = get(&server, &page_path(UNKNOWN_SLUG));

        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert!(reply.body.contains(UNKNOWN_SLUG), "{}", reply.body);
    }

    #[test_case(DOCS_TERM, json!([]) ; "exact")]
    #[test_case(TYPED_TERM, json!([{"typed": TYPED_TERM, "used": DOCS_TERM}]) ; "corrected")]
    fn a_search_finds_the_section_and_marks_the_words(query: &str, corrections: Value) {
        let server = TestServer::start();

        let found = get_ok(&server, &search_path(query));

        let hit = &found["hits"][0];
        assert_eq!(found["corrections"], corrections);
        assert_eq!(hit["page"], DOCS_GUIDE_SLUG);
        assert_eq!(hit["anchor"], DOCS_SECTION_ANCHOR);
        assert_eq!(hit["title"], DOCS_SECTION);
        let marked: Vec<&Value> = hit["snippet"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|segment| segment["matched"] == true)
            .map(|segment| &segment["text"])
            .collect();
        assert!(!marked.is_empty() && marked.iter().all(|text| *text == DOCS_TERM));
    }

    #[test_case("" ; "empty")]
    #[test_case("%20%20" ; "blank")]
    fn a_blank_search_finds_nothing(query: &str) {
        let server = TestServer::start();

        let found = get_ok(&server, &search_path(query));

        assert_eq!(found, json!({"matched": 0, "corrections": [], "hits": []}));
    }

    #[test]
    fn an_overlong_search_is_refused() {
        let server = TestServer::start();

        let reply = get(&server, &search_path(&"a".repeat(MAX_QUERY_BYTES + 1)));

        assert_eq!(reply.status, StatusCode::BAD_REQUEST);
        assert_eq!(reply.body, DocsRefusal::QueryTooLong.to_string());
    }
}
