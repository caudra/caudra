//! The sessions a project's or a worktree's row lists: every session the
//! projects listing groups under it, in any directory below its root and
//! however that directory was written, newest first, a page at a time.

use std::cmp::Reverse;
use std::sync::Arc;

use axum::Json;
use axum::extract::{self, RawQuery, State};
use caudra_storage::id::{CaudraId, SessionRef};
use caudra_storage::sessions::{SessionDatabase, SessionPreview};
use serde::Serialize;
use url::form_urlencoded;

use crate::projects::{ProjectError, ProjectSession, Projects, run};
use crate::routes::AppState;

pub(crate) const PROJECT_SESSIONS_PATH: &str = "/api/projects/{id}/sessions";
pub(crate) const WORKTREE_SESSIONS_PATH: &str = "/api/worktrees/{id}/sessions";
/// As many as a `session/list` page holds.
const PAGE_SIZE: usize = 100;
const UNTITLED: &str = "Untitled session";
const CURSOR_SEPARATOR: char = '.';
const CURSOR_FIELD: &str = "cursor";

/// A page of a row's sessions, and where the next one starts.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionPage {
    pub sessions: Vec<GroupedSession>,
    pub next_cursor: Option<String>,
}

/// A session as the sidebar lists it, named by its first prompt, and where
/// it was saved working.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct GroupedSession {
    pub id: String,
    pub cwd: String,
    pub title: String,
    pub name: String,
}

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
        let after = cursor(query.as_deref())
            .as_deref()
            .map(decode_cursor)
            .transpose()?;
        let (rows, next_cursor) = page(grouped(projects)?, after, PAGE_SIZE);
        let database = SessionDatabase::open_state(projects.storage())?;
        let sessions = rows.into_iter().map(|row| listed(&database, row)).collect();
        Ok(SessionPage {
            sessions,
            next_cursor,
        })
    })
    .await
    .map(Json)
}

/// Up to `size` of `sessions`, newest first, after the `(updated_at, id)`
/// key a previous page ended on, and the key this one ends on while more
/// follow.
fn page(
    mut sessions: Vec<ProjectSession>,
    after: Option<(u64, CaudraId)>,
    size: usize,
) -> (Vec<ProjectSession>, Option<String>) {
    sessions.sort_unstable_by_key(|session| Reverse(key(session)));
    let start = after.map_or(0, |after| {
        sessions.partition_point(|session| key(session) >= after)
    });
    let mut rest = sessions.split_off(start);
    let next_cursor = (rest.len() > size).then(|| encode_cursor(&rest[size - 1]));
    rest.truncate(size);
    (rest, next_cursor)
}

fn key(session: &ProjectSession) -> (u64, CaudraId) {
    (session.updated_at, session.id)
}

/// A history that cannot be read previews nothing rather than failing the
/// page, as `session/list` does.
fn listed(database: &SessionDatabase, row: ProjectSession) -> GroupedSession {
    let preview = database.session_preview(row.id).unwrap_or_else(|error| {
        tracing::warn!(session = %row.id, %error, "could not preview a listed session");
        SessionPreview::default()
    });
    let title = if row.title.trim().is_empty() {
        UNTITLED.to_owned()
    } else {
        row.title
    };
    GroupedSession {
        id: SessionRef::from(row.id).to_string(),
        cwd: row.cwd,
        name: preview.first_prompt.unwrap_or_else(|| title.clone()),
        title,
    }
}

/// The first `cursor` the query names.
fn cursor(query: Option<&str>) -> Option<String> {
    form_urlencoded::parse(query?.as_bytes())
        .find(|(name, _)| name == CURSOR_FIELD)
        .map(|(_, value)| value.into_owned())
}

fn encode_cursor(session: &ProjectSession) -> String {
    format!("{}{CURSOR_SEPARATOR}{}", session.updated_at, session.id)
}

fn decode_cursor(cursor: &str) -> Result<(u64, CaudraId), ProjectError> {
    cursor
        .split_once(CURSOR_SEPARATOR)
        .and_then(|(updated_at, id)| Some((updated_at.parse().ok()?, id.parse().ok()?)))
        .ok_or_else(|| ProjectError::BadCursor(cursor.to_owned()))
}

#[cfg(test)]
mod tests {
    use caudra_storage::id::CaudraId;
    use test_case::test_case;

    use super::{decode_cursor, page};
    use crate::projects::{ProjectError, ProjectSession};

    const CWD: &str = "/work/app";
    const SIZE: usize = 2;

    fn sessions(updated: &[u64]) -> Vec<ProjectSession> {
        updated
            .iter()
            .map(|&updated_at| ProjectSession {
                id: CaudraId::generate(),
                title: String::new(),
                cwd: CWD.to_owned(),
                updated_at,
            })
            .collect()
    }

    fn updated(rows: &[ProjectSession]) -> Vec<u64> {
        rows.iter().map(|row| row.updated_at).collect()
    }

    /// Paging on from each cursor visits every session once, newest first,
    /// sessions updated in the same second included, and no cursor leads to
    /// an empty page.
    #[test_case(&[3, 1, 2, 5, 4] ; "distinct_times")]
    #[test_case(&[7, 7, 7, 7, 7] ; "one_second")]
    #[test_case(&[1, 2] ; "one_full_page")]
    fn pages_visit_every_session_once_newest_first(times: &[u64]) {
        let all = sessions(times);
        let mut seen = Vec::new();
        let mut after = None;

        loop {
            let (rows, next) = page(all.clone(), after, SIZE);
            assert!(rows.len() <= SIZE);
            assert!(after.is_none() || !rows.is_empty());
            seen.extend(rows);
            let Some(next) = next else { break };
            after = Some(decode_cursor(&next).unwrap());
        }

        let mut newest_first = times.to_vec();
        newest_first.sort_unstable_by(|a, b| b.cmp(a));
        assert_eq!(updated(&seen), newest_first);
        let mut ids: Vec<CaudraId> = seen.iter().map(|row| row.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), times.len());
    }

    #[test_case("" ; "empty")]
    #[test_case("5" ; "no_separator")]
    #[test_case("x.y" ; "not_a_key")]
    fn a_cursor_this_listing_did_not_issue_is_refused(cursor: &str) {
        assert!(matches!(
            decode_cursor(cursor),
            Err(ProjectError::BadCursor(_))
        ));
    }
}
