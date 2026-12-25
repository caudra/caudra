use std::path::Path;

use agent_client_protocol_schema::v1::{
    Error as AcpError, ListSessionsRequest, ListSessionsResponse, Meta, SessionId, SessionInfo,
};
use caudra_agent::spaces;
use caudra_storage::StateDir;
use caudra_storage::id::{SessionId as CaudraSessionId, SessionRef, SpaceId};
use caudra_storage::sessions::{
    ListingKey, SessionDatabase, SessionListing, SessionPreview, private_sessions,
};
use caudra_storage::spaces::{SpaceTree, Spaces, told_space};
use jiff::Timestamp;
use serde_json::{Value, json};
use tracing::warn;

use crate::errors::{internal, invalid_params};
use crate::lifecycle::{META_SPACE, requested_space};
use crate::translate::META_NAMESPACE;

const PAGE_SIZE: usize = 100;
pub(crate) const RELATIVE_CWD: &str = "cwd must be an absolute path";
pub(crate) const INVALID_CURSOR: &str = "cursor was not issued by session/list";
const ARCHIVED_NOT_BOOLEAN: &str = "_meta.caudra.archived must be true or false";
pub(crate) const UNTITLED: &str = "Untitled session";
pub(crate) const META_FIRST_PROMPT: &str = "firstPrompt";
const META_LAST_PROMPT: &str = "lastPrompt";
const META_LAST_REPLY: &str = "lastReply";
/// Asks a listing for the archived sessions alone.
const META_ARCHIVED: &str = "archived";

/// The local sessions a client may load, a page at a time: the pinned ones
/// first in their order, then the rest newest first, the archived ones only
/// when `_meta.caudra.archived` asks for them alone, and only those of one
/// space and the spaces inside it when `_meta.caudra.space` names one. Only
/// sessions with an absolute cwd are listed, as the TUI's picker does.
pub(crate) fn list_sessions(
    storage: &StateDir,
    request: &ListSessionsRequest,
) -> Result<ListSessionsResponse, AcpError> {
    let cwd = match request.cwd.as_deref() {
        Some(cwd) if !cwd.is_absolute() => return Err(invalid_params(RELATIVE_CWD)),
        cwd => cwd.map(Path::to_string_lossy),
    };
    let archived = archived_only(request.meta.as_ref())?;
    let space = requested_space(request.meta.as_ref())?;
    let cursor = request
        .cursor
        .as_deref()
        .map(|cursor| {
            cursor
                .parse::<ListingKey>()
                .map_err(|_| invalid_params(INVALID_CURSOR))
        })
        .transpose()?;
    let database = SessionDatabase::open_state(storage).map_err(|error| internal(&error))?;
    let private = private_sessions(storage).map_err(|error| internal(&error))?;
    let persistent = storage
        .is_ephemeral()
        .then(|| spaces::open(storage))
        .transpose()
        .map_err(|error| internal(&error))?;
    let spaces = persistent.as_ref().unwrap_or(&database).spaces();
    let (tree, mut page) = with_tree(&spaces, |tree| {
        let within = space.map(|space| tree.within(space));
        let listed = |row: &SessionListing| {
            !private.contains(&row.id)
                && within
                    .as_ref()
                    .is_none_or(|within| row.space.is_some_and(|space| within.contains(&space)))
        };
        let mut after = cursor.clone();
        let mut page = Vec::new();
        loop {
            let rows = database
                .local_session_page(cwd.as_deref(), archived, after.as_ref(), PAGE_SIZE + 1)
                .map_err(|error| internal(&error))?;
            let last_page = rows.len() <= PAGE_SIZE;
            after = rows.last().map(SessionListing::key);
            page.extend(rows.into_iter().filter(&listed));
            if last_page || page.len() > PAGE_SIZE {
                return Ok(page);
            }
        }
    })?;
    let next_cursor = if page.len() > PAGE_SIZE {
        page.truncate(PAGE_SIZE);
        page.last().map(|row| row.key().to_string())
    } else {
        None
    };
    let sessions = page
        .into_iter()
        .filter(|row| Path::new(&row.cwd).is_absolute())
        .map(|row| session_info(&database, &tree, row))
        .collect();
    Ok(ListSessionsResponse::new(sessions).next_cursor(next_cursor))
}

/// The tree and what `read` makes of it. It reads again when the tree changed
/// meanwhile, since the rows may then name a space that only the newer one has.
fn with_tree<T>(
    spaces: &Spaces<'_>,
    read: impl Fn(&SpaceTree) -> Result<T, AcpError>,
) -> Result<(SpaceTree, T), AcpError> {
    loop {
        let tree = spaces.tree().map_err(|error| internal(&error))?;
        let value = read(&tree)?;
        if spaces.revision().map_err(|error| internal(&error))? == tree.revision() {
            return Ok((tree, value));
        }
    }
}

/// A session as listed. A history that cannot be read previews nothing
/// rather than failing the page.
fn session_info(database: &SessionDatabase, tree: &SpaceTree, row: SessionListing) -> SessionInfo {
    let preview = previewed(database, row.id);
    let updated_at = rfc3339(row.updated_at);
    let pin_order = row.arrangement.pin_order;
    let mut meta = Meta::from_iter([(
        META_NAMESPACE.to_owned(),
        json!({
            "model": row.model,
            META_FIRST_PROMPT: preview.first_prompt,
            META_LAST_PROMPT: preview.last_prompt,
            META_LAST_REPLY: preview.last_reply,
            "pinned": pin_order.is_some(),
            "pinOrder": pin_order,
            "archivedAt": row.arrangement.archived_at.and_then(rfc3339),
        }),
    )]);
    name_space(&mut meta, tree, row.space);
    SessionInfo::new(
        SessionId::from(SessionRef::from(row.id).to_string()),
        row.cwd,
    )
    .title(listed_title(&row.title))
    .updated_at(updated_at)
    .meta(meta)
}

/// Names the space of a listed session in its `meta` as clients are told it, while anyone uses
/// spaces.
pub(crate) fn name_space(meta: &mut Meta, tree: &SpaceTree, space: Option<SpaceId>) {
    if let Some(space) = told_space(space).filter(|_| tree.is_used()) {
        meta.entry(META_NAMESPACE).or_insert_with(|| json!({}))[META_SPACE] = json!(space);
    }
}

/// The title a listing shows for a session named `title`.
pub(crate) fn listed_title(title: &str) -> String {
    match title.trim() {
        "" => UNTITLED.to_owned(),
        _ => title.to_owned(),
    }
}

fn previewed(database: &SessionDatabase, id: CaudraSessionId) -> SessionPreview {
    database.session_preview(id).unwrap_or_else(|error| {
        warn!(session = %id, %error, "session/list could not preview a session");
        SessionPreview::default()
    })
}

/// `listed` with each session's first and last prompt and last reply as storage holds them. Storage that
/// cannot be read at once, without waiting on a lock or a writer, previews nothing rather than
/// failing the listing.
pub(crate) fn with_prompts(
    storage: &StateDir,
    mut listed: ListSessionsResponse,
) -> ListSessionsResponse {
    let database = match SessionDatabase::open_read_only_nonblocking(storage) {
        Ok(database) => database,
        Err(error) => {
            warn!(%error, "session/list could not preview the served sessions");
            return listed;
        }
    };
    for session in &mut listed.sessions {
        let Ok(id) = session.session_id.0.parse::<SessionRef>() else {
            continue;
        };
        let preview = previewed(&database, id.id());
        let caudra = session
            .meta
            .get_or_insert_default()
            .entry(META_NAMESPACE)
            .or_insert_with(|| json!({}));
        caudra[META_FIRST_PROMPT] = json!(preview.first_prompt);
        caudra[META_LAST_PROMPT] = json!(preview.last_prompt);
        caudra[META_LAST_REPLY] = json!(preview.last_reply);
    }
    listed
}

/// A stored Unix-seconds timestamp as ACP spells one.
pub(crate) fn rfc3339(seconds: u64) -> Option<String> {
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| Timestamp::from_second(seconds).ok())
        .map(|timestamp| timestamp.to_string())
}

/// Whether `_meta.caudra.archived` asks for the archived sessions alone.
pub(crate) fn archived_only(meta: Option<&Meta>) -> Result<bool, AcpError> {
    match meta
        .and_then(|meta| meta.get(META_NAMESPACE))
        .and_then(|caudra| caudra.get(META_ARCHIVED))
    {
        None => Ok(false),
        Some(Value::Bool(archived)) => Ok(*archived),
        Some(_) => Err(invalid_params(ARCHIVED_NOT_BOOLEAN)),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::OnceCell;
    use std::path::PathBuf;
    use std::thread;

    use caudra_agent::StoredSession;
    use caudra_providers::{Message, expand_message};
    use serde_json::Value;
    use tempfile::TempDir;
    use test_case::test_case;

    use caudra_storage::id::SessionId as CaudraSessionId;
    use caudra_storage::sessions::{Pin, SessionArrangement, SessionLease, hold_lease_catalog};
    use caudra_storage::spaces::limits::Limits;
    use caudra_storage::spaces::{ALL_SPACES, GENERAL, NewSpace};

    use super::*;
    use crate::lifecycle::SPACE_NOT_AN_ID;
    use crate::test_support::{
        ACTOR, CLIENT_SPACE, FIXTURE_SESSION_ID, FRAME_TIMEOUT, OFFLINE_SPEC, web_fixture,
    };

    const PROJECT: &str = "/project";
    const ELSEWHERE: &str = "/elsewhere";
    const TITLE: &str = "rename foo to bar";
    const UPDATED_AT: u64 = 1_700_000_000;
    const UPDATED_AT_RFC3339: &str = "2023-11-14T22:13:20Z";
    const FIRST_PROMPT: &str = "find the flaky test";
    const LAST_PROMPT: &str = "now fix it";
    const PINNED: &str = "pinned";
    const PLAIN: &str = "plain";
    const ARCHIVED: &str = "archived";
    const PIN_PLACE: i64 = 2;
    const CURSOR_SEPARATOR: char = '.';
    const FIXTURE_SPACE: &str = "spc_01kd0000000000000000000001";
    const IN_GENERAL: &str = "ses_01kd0000000000000000000004";
    const IN_SPACE: &str = "ses_01kd0000000000000000000005";
    const UNDECIDED: &str = "ses_01kd0000000000000000000006";
    /// A listed session as clients read it before there were spaces.
    const WITHOUT_SPACES: &str = r#"{"sessions":[{"sessionId":"ses_0vkjvr2phecyyz4a0pmkzqbyq8","cwd":"/project","title":"rename foo to bar","updatedAt":"2023-11-14T22:13:20Z","_meta":{"caudra":{"model":"openai/gpt-5","firstPrompt":null,"lastPrompt":null,"lastReply":null,"pinned":false,"pinOrder":null,"archivedAt":null}}}]}"#;

    fn save(storage: &StateDir, cwd: &str, updated_at: u64, title: &str) -> SessionId {
        save_with(storage, cwd, updated_at, title, &[])
    }

    fn save_with(
        storage: &StateDir,
        cwd: &str,
        updated_at: u64,
        title: &str,
        prompts: &[&str],
    ) -> SessionId {
        let mut session = StoredSession::new(OFFLINE_SPEC, cwd);
        session.set_title(title.to_owned());
        let mut parent = None;
        for prompt in prompts {
            for item in expand_message(&Message::user((*prompt).to_owned()), parent) {
                parent = Some(item.id);
                session.push_message(item);
            }
        }
        session.updated_at = updated_at;
        SessionDatabase::open(storage)
            .unwrap()
            .save(&session, None)
            .unwrap();
        SessionId::from(SessionRef::from(session.id).to_string())
    }

    /// An unpinned cursor naming a fresh id at `updated_at`.
    fn cursor_at(updated_at: u64) -> String {
        ListingKey {
            pin_order: None,
            updated_at,
            id: CaudraSessionId::generate(),
        }
        .to_string()
    }

    fn listed(storage: &StateDir, request: ListSessionsRequest) -> ListSessionsResponse {
        list_sessions(storage, &request).unwrap()
    }

    fn create_space(database: &SessionDatabase) -> SpaceId {
        let new = NewSpace {
            name: CLIENT_SPACE.to_owned(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        };
        database.spaces().create(new, ACTOR).unwrap().id
    }

    fn arrange(storage: &StateDir, session: &SessionId, pin: Option<i64>, archived: bool) {
        let database = SessionDatabase::open(storage).unwrap();
        let id = session.0.parse::<SessionRef>().unwrap().id();
        if let Some(order) = pin {
            database.set_pin(id, Pin::At(order)).unwrap();
        }
        database.set_archived(id, archived).unwrap();
    }

    fn asking(field: &str, value: Value) -> ListSessionsRequest {
        ListSessionsRequest::new().meta(Meta::from_iter([(
            META_NAMESPACE.to_owned(),
            json!({ field: value }),
        )]))
    }

    fn asking_archived(archived: Value) -> ListSessionsRequest {
        asking(META_ARCHIVED, archived)
    }

    /// A pinned session with nothing said in it, archived since.
    fn row(id: &str, space: Option<SpaceId>) -> SessionListing {
        SessionListing {
            id: id.parse::<SessionRef>().unwrap().id(),
            title: TITLE.to_owned(),
            cwd: PROJECT.to_owned(),
            model: OFFLINE_SPEC.to_owned(),
            updated_at: UPDATED_AT,
            arrangement: SessionArrangement {
                pin_order: Some(PIN_PLACE),
                archived_at: Some(UPDATED_AT),
            },
            space,
        }
    }

    /// The pinned session lists ahead of a newer one, and the archived one
    /// only on its own.
    #[test_case(ListSessionsRequest::new(), &[PINNED, PLAIN] ; "unarchived_by_default")]
    #[test_case(asking_archived(json!(false)), &[PINNED, PLAIN] ; "unarchived_when_asked")]
    #[test_case(asking_archived(json!(true)), &[ARCHIVED] ; "archived_alone")]
    fn pinned_sessions_lead_and_archived_ones_list_apart(
        request: ListSessionsRequest,
        expected: &[&str],
    ) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let pinned = save(&storage, PROJECT, UPDATED_AT, PINNED);
        save(&storage, PROJECT, UPDATED_AT + 1, PLAIN);
        let archived = save(&storage, PROJECT, UPDATED_AT + 2, ARCHIVED);
        arrange(&storage, &pinned, Some(PIN_PLACE), false);
        arrange(&storage, &archived, None, true);

        let titles: Vec<_> = listed(&storage, request)
            .sessions
            .into_iter()
            .map(|info| info.title.unwrap())
            .collect();

        assert_eq!(titles, expected);
    }

    #[test]
    fn a_listed_session_reports_where_it_was_placed() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let pinned = save(&storage, PROJECT, UPDATED_AT, PINNED);
        save(&storage, PROJECT, UPDATED_AT + 1, PLAIN);
        arrange(&storage, &pinned, Some(PIN_PLACE), true);
        let placement = |response: ListSessionsResponse| {
            let wire = serde_json::to_value(&response.sessions[0]).unwrap();
            let caudra = &wire["_meta"][META_NAMESPACE];
            (
                caudra["pinned"].clone(),
                caudra["pinOrder"].clone(),
                caudra["archivedAt"].is_string(),
            )
        };

        assert_eq!(
            placement(listed(&storage, ListSessionsRequest::new())),
            (json!(false), Value::Null, false)
        );
        assert_eq!(
            placement(listed(&storage, asking_archived(json!(true)))),
            (json!(true), json!(PIN_PLACE), true)
        );
    }

    /// What the web client parses: an archived listing it asks for, and a
    /// page of sessions with where each sits.
    #[test]
    fn session_list_speaks_what_the_web_client_reads() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let request = asking_archived(json!(true))
            .cwd(PathBuf::from(PROJECT))
            .cursor(cursor_at(UPDATED_AT));
        let row = row(FIXTURE_SESSION_ID, None);
        let next_cursor = row.key().to_string();
        let database = SessionDatabase::open_state(&storage).unwrap();
        let row = session_info(&database, &SpaceTree::default(), row);
        let page = ListSessionsResponse::new(vec![row]).next_cursor(Some(next_cursor.clone()));

        web_fixture(
            "session-list-request",
            &json!({ "cwd": PROJECT, "_meta": request.meta }),
        );
        web_fixture("session-list", &json!(page));

        assert!(list_sessions(&storage, &request).is_ok());
        assert!(next_cursor.parse::<ListingKey>().is_ok());
    }

    /// What the web client parses once spaces are used: a listing of one space
    /// it asks for, and a session of each kind.
    #[test]
    fn a_list_names_spaces_as_the_web_client_reads_them() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let database = SessionDatabase::open_state(&storage).unwrap();
        create_space(&database);
        let tree = database.spaces().tree().unwrap();
        let space = FIXTURE_SPACE.parse().unwrap();
        let request = asking(META_SPACE, json!(FIXTURE_SPACE));
        let sessions = [
            (IN_GENERAL, Some(GENERAL)),
            (IN_SPACE, Some(space)),
            (UNDECIDED, None),
        ]
        .map(|(id, space)| session_info(&database, &tree, row(id, space)));

        web_fixture(
            "session-list-space-request",
            &json!({ "_meta": request.meta }),
        );
        web_fixture(
            "session-list-space",
            &json!(ListSessionsResponse::new(sessions.into())),
        );

        assert!(list_sessions(&storage, &request).is_ok());
    }

    #[test]
    fn rows_are_read_again_when_a_space_is_made_meanwhile() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let [reader, writer] = [(); 2].map(|()| SessionDatabase::open_state(&storage).unwrap());
        let made = OnceCell::new();

        let (tree, known) = with_tree(&reader.spaces(), |tree| {
            let space = made.get_or_init(|| create_space(&writer));
            Ok(tree.get(*space).is_some())
        })
        .unwrap();

        assert!(known);
        assert!(tree.get(*made.get().unwrap()).is_some());
    }

    #[test_case(Some(GENERAL); "in_general")]
    #[test_case(None; "undecided")]
    fn a_session_is_listed_as_before_while_nobody_uses_spaces(space: Option<SpaceId>) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let mut session = StoredSession::new(OFFLINE_SPEC, PROJECT);
        session.id = FIXTURE_SESSION_ID.parse::<SessionRef>().unwrap().id();
        session.set_title(TITLE.to_owned());
        session.set_space(space);
        session.updated_at = UPDATED_AT;
        let mut database = SessionDatabase::open(&storage).unwrap();
        database.save(&session, None).unwrap();

        let listed = listed(&storage, ListSessionsRequest::new());

        assert_eq!(serde_json::to_string(&listed).unwrap(), WITHOUT_SPACES);
    }

    #[test]
    fn sessions_list_newest_first_in_the_requested_cwd() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let older = save(&storage, PROJECT, UPDATED_AT, TITLE);
        let newer = save(&storage, PROJECT, UPDATED_AT + 1, TITLE);
        let elsewhere = save(&storage, ELSEWHERE, UPDATED_AT + 2, TITLE);

        let filtered = listed(
            &storage,
            ListSessionsRequest::new().cwd(PathBuf::from(PROJECT)),
        );
        let ids: Vec<_> = filtered
            .sessions
            .iter()
            .map(|info| &info.session_id)
            .collect();
        assert_eq!(ids, [&newer, &older]);
        assert_eq!(filtered.next_cursor, None);

        let everything = listed(&storage, ListSessionsRequest::new());
        assert_eq!(everything.sessions[0].session_id, elsewhere);
        assert_eq!(everything.sessions.len(), 3);
    }

    #[test]
    fn a_listed_session_reports_its_title_time_and_model() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        save_with(
            &storage,
            PROJECT,
            UPDATED_AT,
            " ",
            &[FIRST_PROMPT, LAST_PROMPT],
        );

        let response = listed(&storage, ListSessionsRequest::new());
        let wire = serde_json::to_value(&response.sessions[0]).unwrap();

        assert_eq!(wire["cwd"], PROJECT);
        assert_eq!(wire["title"], UNTITLED);
        assert_eq!(wire["updatedAt"], UPDATED_AT_RFC3339);
        let caudra = &wire["_meta"][META_NAMESPACE];
        assert_eq!(caudra["model"], OFFLINE_SPEC);
        assert_eq!(caudra["firstPrompt"], FIRST_PROMPT);
        assert_eq!(caudra["lastPrompt"], LAST_PROMPT);
    }

    #[test]
    fn a_session_without_prompts_previews_null() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        save(&storage, PROJECT, UPDATED_AT, TITLE);

        let response = listed(&storage, ListSessionsRequest::new());
        let wire = serde_json::to_value(&response.sessions[0]).unwrap();

        assert_eq!(wire["_meta"][META_NAMESPACE]["firstPrompt"], Value::Null);
        assert_eq!(wire["_meta"][META_NAMESPACE]["lastPrompt"], Value::Null);
        assert_eq!(wire["_meta"][META_NAMESPACE][META_LAST_REPLY], Value::Null);
    }

    #[test]
    fn pages_continue_from_the_cursor_without_repeats() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let mut saved: Vec<_> = (0..=PAGE_SIZE as u64)
            .map(|offset| save(&storage, PROJECT, UPDATED_AT + offset, TITLE))
            .collect();
        saved.reverse();

        let first = listed(&storage, ListSessionsRequest::new());
        let second = listed(
            &storage,
            ListSessionsRequest::new().cursor(first.next_cursor.clone()),
        );

        assert_eq!(first.sessions.len(), PAGE_SIZE);
        assert!(first.next_cursor.is_some());
        assert_eq!(second.next_cursor, None);
        let paged: Vec<_> = first
            .sessions
            .iter()
            .chain(&second.sessions)
            .map(|info| info.session_id.clone())
            .collect();
        assert_eq!(paged, saved);
    }

    #[test_case(false; "unarchived")]
    #[test_case(true; "archived")]
    fn private_leases_are_excluded_before_paging_and_restore_when_released(archived: bool) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let mut public = Vec::new();
        let mut private = Vec::new();
        for offset in 0..=PAGE_SIZE as u64 {
            let id = save(&storage, PROJECT, UPDATED_AT + offset, TITLE);
            arrange(&storage, &id, None, archived);
            public.push(id);
            let hidden = save(&storage, PROJECT, UPDATED_AT + offset, TITLE);
            arrange(&storage, &hidden, Some(PIN_PLACE), archived);
            private.push(
                SessionLease::acquire_private(
                    &storage,
                    hidden.0.parse::<SessionRef>().unwrap().id(),
                    true,
                )
                .unwrap(),
            );
        }
        public.reverse();
        let request = asking_archived(json!(archived));
        let first = listed(&storage, request.clone());
        assert_eq!(first.sessions.len(), PAGE_SIZE);
        let second = listed(&storage, request.clone().cursor(first.next_cursor));
        assert!(second.next_cursor.is_none());
        let ids: Vec<_> = first
            .sessions
            .into_iter()
            .chain(second.sessions)
            .map(|session| session.session_id)
            .collect();
        assert_eq!(ids, public);
        let restored = SessionId::from(SessionRef::from(private[0].id()).to_string());
        private[0].set_private(false).unwrap();
        assert!(
            listed(&storage, request.clone())
                .sessions
                .iter()
                .any(|row| row.session_id == restored)
        );
        drop(private);
        assert!(
            listed(&storage, request)
                .sessions
                .iter()
                .all(|row| !public.contains(&row.session_id))
        );
    }

    #[test]
    fn a_private_catalog_lock_refuses_listing_without_hanging_or_revealing_sessions() {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        let hidden = save(&storage, PROJECT, UPDATED_AT, TITLE);
        let _lease = SessionLease::acquire_private(
            &storage,
            hidden.0.parse::<SessionRef>().unwrap().id(),
            true,
        )
        .unwrap();
        let catalog = hold_lease_catalog(&storage).unwrap();
        let error = thread::scope(|scope| {
            let (sender, receiver) = flume::bounded(1);
            let storage = &storage;
            scope.spawn(move || {
                sender
                    .send(list_sessions(storage, &ListSessionsRequest::new()))
                    .unwrap();
            });
            let result = receiver.recv_timeout(FRAME_TIMEOUT);
            drop(catalog);
            result.unwrap().unwrap_err()
        });
        assert_eq!(error.code, AcpError::internal_error().code);
        let wire = serde_json::to_string(&error).unwrap();
        assert!(!wire.contains(TITLE));
        assert!(!wire.contains(hidden.0.as_ref()));
    }

    #[test_case(ListSessionsRequest::new().cwd(PathBuf::from("relative/project")), RELATIVE_CWD ; "relative_cwd")]
    #[test_case(ListSessionsRequest::new().cursor("not-a-cursor".to_owned()), INVALID_CURSOR ; "foreign_cursor")]
    #[test_case(ListSessionsRequest::new().cursor(cursor_at(i64::MAX.unsigned_abs() + 1)), INVALID_CURSOR ; "cursor_past_the_stored_times")]
    #[test_case(ListSessionsRequest::new().cursor(format!("{CURSOR_SEPARATOR}-1{CURSOR_SEPARATOR}{}", CaudraSessionId::generate())), INVALID_CURSOR ; "cursor_before_the_epoch")]
    #[test_case(ListSessionsRequest::new().cursor(format!("{UPDATED_AT}{CURSOR_SEPARATOR}{}", CaudraSessionId::generate())), INVALID_CURSOR ; "cursor_without_a_pin_place")]
    #[test_case(ListSessionsRequest::new().cursor(format!("first{}", cursor_at(UPDATED_AT))), INVALID_CURSOR ; "cursor_with_a_malformed_pin_place")]
    #[test_case(asking_archived(json!("yes")), ARCHIVED_NOT_BOOLEAN ; "archived_not_a_boolean")]
    #[test_case(asking_archived(Value::Null), ARCHIVED_NOT_BOOLEAN ; "archived_null")]
    #[test_case(asking(META_SPACE, json!(CLIENT_SPACE)), SPACE_NOT_AN_ID ; "space_not_an_id")]
    fn a_malformed_request_is_invalid_params(request: ListSessionsRequest, detail: &str) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());

        let error = list_sessions(&storage, &request).unwrap_err();

        assert_eq!(error.code, AcpError::invalid_params().code);
        assert_eq!(error.data, Some(Value::from(detail)));
    }
}
