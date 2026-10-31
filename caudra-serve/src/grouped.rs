//! The sessions a project's or a worktree's row lists: every session the
//! projects listing groups under it, in any directory below its root and
//! however that directory was written, the pinned ones first in their order,
//! then the rest newest first, a page at a time. Archived sessions are listed
//! only on their own.

use std::cmp::Reverse;
use std::sync::Arc;

use axum::Json;
use axum::extract::{self, RawQuery, State};
use caudra_storage::id::{CaudraId, SessionRef};
use caudra_storage::sessions::{SessionArrangement, SessionDatabase, SessionPreview};
use serde::Serialize;
use url::form_urlencoded;

use crate::projects::{ProjectError, ProjectSession, Projects, run};
use crate::routes::AppState;
use crate::sessions::{ARCHIVED_FIELD, Arrangement, archived_only};

pub(crate) const PROJECT_SESSIONS_PATH: &str = "/api/projects/{id}/sessions";
pub(crate) const WORKTREE_SESSIONS_PATH: &str = "/api/worktrees/{id}/sessions";
/// As many as a `session/list` page holds.
const PAGE_SIZE: usize = 100;
const UNTITLED: &str = "Untitled session";
const CURSOR_SEPARATOR: char = '.';
const CURSOR_PARTS: usize = 3;
const CURSOR_FIELD: &str = "cursor";

/// A page of a row's sessions, and where the next one starts.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionPage {
    pub sessions: Vec<GroupedSession>,
    pub next_cursor: Option<String>,
}

/// A session as the sidebar lists it, named by its first prompt, where it
/// was saved working, and where the user placed it.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct GroupedSession {
    pub id: String,
    pub cwd: String,
    pub title: String,
    pub name: String,
    #[serde(flatten)]
    pub arrangement: Arrangement,
}

/// A row with the arrangement it is sorted and filtered by.
#[derive(Clone)]
struct Arranged {
    session: ProjectSession,
    arrangement: SessionArrangement,
}

/// The pinned rows first, by their place, then the rest; newest first
/// among rows that tie.
type ListKey = (bool, i64, Reverse<u64>, Reverse<CaudraId>);

/// `GET /api/projects/{id}/sessions?cursor=`: the sessions of a project's
/// own row.
pub(crate) async fn of_project(
    State(state): State<Arc<AppState>>,
    extract::Path(id): extract::Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<SessionPage>, ProjectError> {
    paged(state, query, move |projects| projects.project_sessions(&id)).await
}

/// `GET /api/worktrees/{id}/sessions?cursor=`: the sessions of a linked
/// worktree's row.
pub(crate) async fn of_worktree(
    State(state): State<Arc<AppState>>,
    extract::Path(id): extract::Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<SessionPage>, ProjectError> {
    paged(state, query, move |projects| {
        projects.worktree_sessions(&id)
    })
    .await
}

async fn paged(
    state: Arc<AppState>,
    query: Option<String>,
    grouped: impl FnOnce(&Projects) -> Result<Vec<ProjectSession>, ProjectError> + Send + 'static,
) -> Result<Json<SessionPage>, ProjectError> {
    run(state, move |projects| {
        let (after, archived) = listing_query(query.as_deref())?;
        let database = SessionDatabase::open_state(projects.storage())?;
        let mut arrangements = database.arrangements()?;
        let rows = grouped(projects)?
            .into_iter()
            .map(|session| Arranged {
                arrangement: arrangements.remove(&session.id).unwrap_or_default(),
                session,
            })
            .filter(|row| row.arrangement.archived_at.is_some() == archived)
            .collect();
        let (rows, next_cursor) = page(rows, after, PAGE_SIZE);
        let sessions = rows.into_iter().map(|row| listed(&database, row)).collect();
        Ok(SessionPage {
            sessions,
            next_cursor,
        })
    })
    .await
    .map(Json)
}

/// Up to `size` of `rows` in listing order, after the key a previous page
/// ended on, and the key this one ends on while more follow.
fn page(
    mut rows: Vec<Arranged>,
    after: Option<ListKey>,
    size: usize,
) -> (Vec<Arranged>, Option<String>) {
    rows.sort_unstable_by_key(key);
    let start = after.map_or(0, |after| rows.partition_point(|row| key(row) <= after));
    let mut rest = rows.split_off(start);
    let next_cursor = (rest.len() > size).then(|| encode_cursor(&rest[size - 1]));
    rest.truncate(size);
    (rest, next_cursor)
}

fn key(row: &Arranged) -> ListKey {
    let pin_order = row.arrangement.pin_order;
    (
        pin_order.is_none(),
        pin_order.unwrap_or_default(),
        Reverse(row.session.updated_at),
        Reverse(row.session.id),
    )
}

/// A history that cannot be read previews nothing rather than failing the
/// page, as `session/list` does.
fn listed(database: &SessionDatabase, row: Arranged) -> GroupedSession {
    let Arranged {
        session,
        arrangement,
    } = row;
    let preview = database
        .session_preview(session.id)
        .unwrap_or_else(|error| {
            tracing::warn!(session = %session.id, %error, "could not preview a listed session");
            SessionPreview::default()
        });
    let title = if session.title.trim().is_empty() {
        UNTITLED.to_owned()
    } else {
        session.title
    };
    GroupedSession {
        id: SessionRef::from(session.id).to_string(),
        cwd: session.cwd,
        name: preview.first_prompt.unwrap_or_else(|| title.clone()),
        title,
        arrangement: arrangement.into(),
    }
}

/// The first `cursor` the query names, decoded, and whether it asks for the
/// archived sessions.
fn listing_query(query: Option<&str>) -> Result<(Option<ListKey>, bool), ProjectError> {
    let mut cursor = None;
    let mut archived = None;
    for (name, value) in form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        match name.as_ref() {
            CURSOR_FIELD if cursor.is_none() => cursor = Some(value.into_owned()),
            ARCHIVED_FIELD if archived.is_none() => archived = Some(value.into_owned()),
            _ => {}
        }
    }
    let archived = archived_only(archived.as_deref())
        .ok_or_else(|| ProjectError::BadArchived(archived.unwrap_or_default()))?;
    let after = cursor.as_deref().map(decode_cursor).transpose()?;
    Ok((after, archived))
}

/// `<pin order>.<updated_at>.<id>`, the pin order empty for an unpinned row.
fn encode_cursor(row: &Arranged) -> String {
    let pin_order = row
        .arrangement
        .pin_order
        .map(|order| order.to_string())
        .unwrap_or_default();
    format!(
        "{pin_order}{CURSOR_SEPARATOR}{}{CURSOR_SEPARATOR}{}",
        row.session.updated_at, row.session.id
    )
}

fn decode_cursor(cursor: &str) -> Result<ListKey, ProjectError> {
    let bad = || ProjectError::BadCursor(cursor.to_owned());
    let parts: Vec<&str> = cursor.splitn(CURSOR_PARTS, CURSOR_SEPARATOR).collect();
    let [pin_order, updated_at, id] = parts[..] else {
        return Err(bad());
    };
    let pin_order = (!pin_order.is_empty())
        .then(|| pin_order.parse::<i64>())
        .transpose()
        .map_err(|_| bad())?;
    let updated_at = updated_at.parse().map_err(|_| bad())?;
    let id = id.parse().map_err(|_| bad())?;
    Ok((
        pin_order.is_none(),
        pin_order.unwrap_or_default(),
        Reverse(updated_at),
        Reverse(id),
    ))
}

#[cfg(test)]
mod tests {
    use caudra_storage::id::CaudraId;
    use caudra_storage::sessions::SessionArrangement;
    use test_case::test_case;

    use super::{Arranged, decode_cursor, page};
    use crate::projects::{ProjectError, ProjectSession};

    const CWD: &str = "/work/app";
    const SIZE: usize = 2;

    /// One row per `(updated_at, pin order)`.
    fn rows(placed: &[(u64, Option<i64>)]) -> Vec<Arranged> {
        placed
            .iter()
            .map(|&(updated_at, pin_order)| Arranged {
                session: ProjectSession {
                    id: CaudraId::generate(),
                    title: String::new(),
                    cwd: CWD.to_owned(),
                    updated_at,
                },
                arrangement: SessionArrangement {
                    pin_order,
                    archived_at: None,
                },
            })
            .collect()
    }

    fn placed(rows: &[Arranged]) -> Vec<(u64, Option<i64>)> {
        rows.iter()
            .map(|row| (row.session.updated_at, row.arrangement.pin_order))
            .collect()
    }

    /// Paging on from each cursor visits every session once, the pinned
    /// ones first in their order and the rest newest first, sessions
    /// updated in the same second included, and no cursor leads to an
    /// empty page.
    #[test_case(&[(3, None), (1, None), (2, None), (5, None), (4, None)], &[(5, None), (4, None), (3, None), (2, None), (1, None)] ; "distinct_times")]
    #[test_case(&[(7, None), (7, None), (7, None), (7, None), (7, None)], &[(7, None); 5] ; "one_second")]
    #[test_case(&[(1, None), (2, None)], &[(2, None), (1, None)] ; "one_full_page")]
    #[test_case(&[(9, None), (1, Some(1)), (2, Some(0)), (5, None), (3, Some(1))], &[(2, Some(0)), (3, Some(1)), (1, Some(1)), (9, None), (5, None)] ; "pinned_first_in_order")]
    #[test_case(&[(4, Some(-1)), (4, Some(-1)), (4, Some(-1))], &[(4, Some(-1)); 3] ; "pins_sharing_a_place")]
    fn pages_visit_every_session_once_in_listing_order(
        given: &[(u64, Option<i64>)],
        expected: &[(u64, Option<i64>)],
    ) {
        let all = rows(given);
        let mut seen = Vec::new();
        let mut after = None;

        loop {
            let (page_rows, next) = page(all.clone(), after, SIZE);
            assert!(page_rows.len() <= SIZE);
            assert!(after.is_none() || !page_rows.is_empty());
            seen.extend(page_rows);
            let Some(next) = next else { break };
            after = Some(decode_cursor(&next).unwrap());
        }

        assert_eq!(placed(&seen), expected);
        let mut ids: Vec<CaudraId> = seen.iter().map(|row| row.session.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), given.len());
    }

    #[test_case("" ; "empty")]
    #[test_case("5" ; "no_separator")]
    #[test_case("x.y" ; "not_a_key")]
    #[test_case("x.5.y" ; "not_a_pin_order")]
    #[test_case(".5" ; "missing_id")]
    fn a_cursor_this_listing_did_not_issue_is_refused(cursor: &str) {
        assert!(matches!(
            decode_cursor(cursor),
            Err(ProjectError::BadCursor(_))
        ));
    }
}
