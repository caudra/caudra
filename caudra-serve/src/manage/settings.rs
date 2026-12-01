//! `manage/settings`: the keys of the global `caudra.toml` that `/settings`
//! in the node's TUI changes. `GET manage/settings/schema` describes them,
//! `GET manage/settings` says what each holds and what is in force, and
//! `PATCH manage/settings` changes several at once, against the revision the
//! client read: a stale `If-Match` is refused with 412. A secret leaves the
//! node only as the reference that reads it, or as set. No answer or log
//! repeats a value a client sent, and none expands a reference.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use caudra_config::atomic_file::{AtomicFileError, Locking};
use caudra_config::config_file::project_config_path;
use caudra_config::global_file::GlobalFileError;
use caudra_config::migration::MigrationError;
use caudra_config::settings::{
    self, Applies, CommandLine, FromEnv, SectionSchema, SettingEdit, SettingKey, SettingsError,
    Stored, ValueError, editable_fields, tables,
};
use caudra_config::settings_file::{GlobalSettingsFile, ProjectSettings};
use caudra_storage::private_file::FileRevision;
use http::header::{ETAG, IF_MATCH};
use http::{HeaderMap, HeaderValue, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::task;

use super::{LOCK_UNAVAILABLE_KIND, ManageGuard};
use crate::Access;
use crate::node::NodeState;
use crate::projects::Projects;

pub(crate) const SCHEMA_PATH: &str = "/manage/settings/schema";
pub(crate) const SETTINGS_PATH: &str = "/manage/settings";
/// The operations [`super::Capabilities`] lists for these routes.
pub(super) const READ_OPERATION: &str = "settings.read";
pub(super) const WRITE_OPERATION: &str = "settings.write";
/// Raised whenever the meaning of the schema's shape changes.
pub(crate) const SCHEMA_VERSION: u32 = 1;
/// Names the keys a write named, each a key the node knows, so the hub's
/// audit names them without reading the body that carries their values.
pub(crate) const KEYS_HEADER: &str = "caudra-setting-keys";
const KEYS_SEPARATOR: &str = ",";
/// The revision of a global file that does not exist yet.
const MISSING_REVISION: &str = "none";
const WEAK_PREFIX: &str = "W/";
const QUOTE: char = '"';
const NO_CONFIG_DIRECTORY: &str =
    "This node cannot resolve its configuration directory, so it has no global caudra.toml";
const NO_CONFIG_DIRECTORY_KIND: &str = "no_config_directory";
const UNKNOWN_PROJECT: &str = "This node lists no project at that path";
const UNKNOWN_PROJECT_KIND: &str = "unknown_project";
const PROJECT_UNREADABLE: &str = "The project's .caudra/caudra.toml does not load";
const PROJECT_UNREADABLE_KIND: &str = "project_unreadable";
const OUTSIDE_ROOTS: &str =
    "The project's .caudra/caudra.toml leads outside the folders this node shares";
const OUTSIDE_ROOTS_KIND: &str = "outside_roots";
const UNPARSEABLE_KIND: &str = "config_unparseable";
const UNPARSEABLE: &str = "The global caudra.toml does not load, so it cannot be edited here";
const PENDING_KIND: &str = "migration_pending";
const REVISION_REQUIRED: &str = "Send the revision the settings were read at in If-Match";
pub(super) const REVISION_REQUIRED_KIND: &str = "revision_required";
const STALE: &str =
    "The settings changed since they were read. Read them again and make the change again";
pub(super) const STALE_KIND: &str = "stale_revision";
const INVALID_BODY: &str = "Send {\"edits\": [...]} with at least one set or unset";
pub(super) const INVALID_BODY_KIND: &str = "invalid_body";
const INVALID: &str = "Some changes do not fit their keys, so none was saved";
pub(super) const INVALID_KIND: &str = "invalid";
const REFUSED_KIND: &str = "refused";
const UNKNOWN_KEY: &str = "This is not a setting that can be changed here.";
const UNKNOWN_KEY_KIND: &str = "unknown_key";
const WRITE_FAILED: &str = "The node could not write its global caudra.toml";
const LOCK_UNAVAILABLE: &str = "This node could not lock its global caudra.toml against other editors, so nothing was saved. Change it on the node instead";
pub(super) const WRITE_FAILED_KIND: &str = "write_failed";
const NOT_SAVED: &str = "settings not saved";

/// Where a key's value in force comes from, as far as the answering
/// process can tell: its own command line or environment, the project
/// asked about, the global file, or the key's default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Source {
    Default,
    Global,
    Project,
    Env,
    Cli,
}

#[derive(Serialize)]
struct SchemaReply {
    version: u32,
    sections: Vec<SectionSchema>,
}

#[derive(Serialize)]
struct SettingsReply {
    revision: String,
    /// The project whose file `source` and `effective` count, as asked.
    project: Option<String>,
    settings: BTreeMap<String, Envelope>,
}

/// One key: what the global file holds, what is in force and where that
/// comes from, and when a change applies.
#[derive(Debug, Serialize)]
struct Envelope {
    stored: Option<Stored>,
    effective: Option<Stored>,
    source: Source,
    /// Always `null` until policies can lock a key.
    locked_by: Option<String>,
    revision: String,
    applies: Applies,
    /// The key's variable is set in the answering process to text the
    /// process ignores.
    env_invalid: bool,
    /// What the project asked about sets, read only.
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<Stored>,
}

#[derive(Deserialize)]
struct ProjectQuery {
    project: Option<String>,
}

#[derive(Deserialize)]
struct Patch {
    edits: Vec<SettingEdit>,
}

#[derive(Serialize)]
struct Written {
    revision: String,
    changed: Vec<Changed>,
}

#[derive(Serialize)]
struct Changed {
    key: String,
    applies: Applies,
}

/// Why one edit of a write does not fit, by its place in the list and, for
/// a key the node knows, the key. Never the value.
#[derive(Debug, Serialize)]
struct Problem {
    index: usize,
    key: Option<String>,
    kind: &'static str,
    message: String,
}

#[derive(Serialize)]
struct Refusal {
    error: String,
    kind: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    errors: Vec<Problem>,
}

enum WriteError {
    Stale,
    Invalid(Vec<Problem>),
    Settings(SettingsError),
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(SCHEMA_PATH, get(schema))
        .route(SETTINGS_PATH, get(read).patch(write))
}

#[cfg(test)]
pub(crate) fn config_path(access: &Access) -> Option<PathBuf> {
    access
        .config_path
        .clone()
        .or_else(caudra_config::global_config_path)
}

#[cfg(not(test))]
pub(crate) fn config_path(_: &Access) -> Option<PathBuf> {
    caudra_config::global_config_path()
}

async fn schema() -> Json<SchemaReply> {
    Json(SchemaReply {
        version: SCHEMA_VERSION,
        sections: settings::schema(),
    })
}

async fn read(
    State(state): State<Arc<NodeState>>,
    Query(ProjectQuery { project }): Query<ProjectQuery>,
) -> Response {
    let Some(path) = state.config_path.clone() else {
        return refused(
            StatusCode::SERVICE_UNAVAILABLE,
            NO_CONFIG_DIRECTORY.to_owned(),
            NO_CONFIG_DIRECTORY_KIND,
        );
    };
    let projects = Arc::clone(&state.projects);
    let answered = task::spawn_blocking(move || -> Result<Response, Box<Response>> {
        let project_settings = match &project {
            Some(root) => Some(project_file(&projects, root)?),
            None => None,
        };
        let file = GlobalSettingsFile::load(&path).map_err(|error| Box::new(unloaded(&error)))?;
        let revision = etag(file.revision());
        let overrides = Overrides {
            env: Box::new(|name| std::env::var(name).ok()),
            command_line: CommandLine::of_process(),
        };
        let settings = envelopes(&file, project_settings.as_ref(), &revision, &overrides);
        Ok((
            [(ETAG, quoted(&revision))],
            Json(SettingsReply {
                revision,
                project,
                settings,
            }),
        )
            .into_response())
    })
    .await;
    match answered {
        Ok(Ok(response)) => response,
        Ok(Err(response)) => *response,
        Err(error) => {
            tracing::error!(%error, "the settings read did not finish");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// The file of the project at `root`, once the node lists a project or
/// checkout there.
fn project_file(projects: &Projects, root: &str) -> Result<ProjectSettings, Box<Response>> {
    let root = Path::new(root);
    let listed = projects
        .list()
        .map_err(|error| {
            tracing::warn!(%error, "projects unreadable for a settings read");
            Box::new(refused(
                StatusCode::NOT_FOUND,
                UNKNOWN_PROJECT.to_owned(),
                UNKNOWN_PROJECT_KIND,
            ))
        })?
        .iter()
        .any(|project| {
            project.root == root
                || project
                    .worktrees
                    .iter()
                    .flatten()
                    .any(|worktree| worktree.root == root)
        });
    if !listed {
        return Err(Box::new(refused(
            StatusCode::NOT_FOUND,
            UNKNOWN_PROJECT.to_owned(),
            UNKNOWN_PROJECT_KIND,
        )));
    }
    let path = project_config_path(root);
    if let Err(error) = fs::symlink_metadata(&path)
        && error.kind() == ErrorKind::NotFound
    {
        return Ok(ProjectSettings::default());
    }
    let path = match projects.roots() {
        Some(roots) => roots.resolve(&path).ok_or_else(|| {
            Box::new(refused(
                StatusCode::FORBIDDEN,
                OUTSIDE_ROOTS.to_owned(),
                OUTSIDE_ROOTS_KIND,
            ))
        })?,
        None => path,
    };
    ProjectSettings::load(&path).map_err(|_| {
        Box::new(refused(
            StatusCode::CONFLICT,
            PROJECT_UNREADABLE.to_owned(),
            PROJECT_UNREADABLE_KIND,
        ))
    })
}

/// Reads one environment variable of the answering process.
type EnvReader<'a> = Box<dyn Fn(&str) -> Option<String> + 'a>;

/// What the answering process sets keys to for its run.
struct Overrides<'a> {
    env: EnvReader<'a>,
    command_line: &'a CommandLine,
}

/// Every key a settings page changes, as `file`, `project` and the
/// process's `overrides` leave it.
fn envelopes(
    file: &GlobalSettingsFile,
    project: Option<&ProjectSettings>,
    revision: &str,
    overrides: &Overrides<'_>,
) -> BTreeMap<String, Envelope> {
    tables()
        .flat_map(|table| {
            editable_fields(table.fields).map(|field| SettingKey {
                table: table.path,
                field,
            })
        })
        .map(|key| {
            (
                key.path(),
                envelope(key, file, project, revision, overrides),
            )
        })
        .collect()
}

/// The command line wins, then a variable that overrides the files, the
/// project, the global file, a variable that stands in for an unset key, and
/// last the default. A variable the process ignores counts for none.
fn envelope(
    key: SettingKey,
    file: &GlobalSettingsFile,
    project: Option<&ProjectSettings>,
    revision: &str,
    overrides: &Overrides<'_>,
) -> Envelope {
    let stored = key.stored(file);
    let in_project = project.and_then(|project| key.in_project(project));
    let from_env = key
        .field
        .env
        .and_then(|name| (overrides.env)(name))
        .and_then(|text| key.from_env(&text));
    let env_invalid = from_env == Some(FromEnv::Invalid);
    let from_env = match from_env {
        Some(FromEnv::Value(value)) => Some(value),
        Some(FromEnv::Invalid) | None => None,
    };
    let (source, effective) = overrides
        .command_line
        .value(key)
        .map(|value| (Source::Cli, value))
        .or_else(|| {
            from_env
                .clone()
                .filter(|_| key.env_overrides())
                .map(|value| (Source::Env, value))
        })
        .or_else(|| in_project.clone().map(|value| (Source::Project, value)))
        .or_else(|| stored.clone().map(|value| (Source::Global, value)))
        .or_else(|| from_env.map(|value| (Source::Env, value)))
        .map_or_else(
            || (Source::Default, key.default_value()),
            |(source, value)| (source, Some(value)),
        );
    Envelope {
        stored,
        effective,
        source,
        locked_by: None,
        revision: revision.to_owned(),
        applies: key.timing().applies(),
        env_invalid,
        project: in_project,
    }
}

async fn write(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(expected) = if_match(&headers) else {
        return refused(
            StatusCode::PRECONDITION_REQUIRED,
            REVISION_REQUIRED.to_owned(),
            REVISION_REQUIRED_KIND,
        );
    };
    let edits = match serde_json::from_slice::<Patch>(&body) {
        Ok(Patch { edits }) if !edits.is_empty() => edits,
        _ => {
            return refused(
                StatusCode::BAD_REQUEST,
                INVALID_BODY.to_owned(),
                INVALID_BODY_KIND,
            );
        }
    };
    let Some(path) = state.config_path.clone() else {
        return refused(
            StatusCode::SERVICE_UNAVAILABLE,
            NO_CONFIG_DIRECTORY.to_owned(),
            NO_CONFIG_DIRECTORY_KIND,
        );
    };
    let named = named_keys(&edits);
    let committed =
        task::spawn_blocking(move || guard.commit(|| commit(&path, &expected, edits))).await;
    let mut response = match committed {
        Ok(Ok(Ok(written))) => {
            let revision = quoted(&written.revision);
            ([(ETAG, revision)], Json(written)).into_response()
        }
        Ok(Ok(Err(error))) => error.into_response(),
        Ok(Err(refusal)) => refusal.into_response(),
        Err(error) => {
            tracing::error!(%error, "a settings write did not finish");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    };
    if let Ok(keys) = HeaderValue::from_str(&named) {
        response.headers_mut().insert(KEYS_HEADER, keys);
    }
    response
}

/// Writes `edits` while the global file at `path` is still at `expected`,
/// every one or none.
fn commit(path: &Path, expected: &str, edits: Vec<SettingEdit>) -> Result<Written, WriteError> {
    let file = GlobalSettingsFile::load(path)
        .map_err(|error| WriteError::Settings(SettingsError::File(error)))?;
    if etag(file.revision()) != expected {
        return Err(WriteError::Stale);
    }
    let problems = problems(&edits);
    if !problems.is_empty() {
        return Err(WriteError::Invalid(problems));
    }
    let changed = edits
        .iter()
        .filter_map(|edit| SettingKey::find(edit.key()))
        .map(|key| Changed {
            key: key.path(),
            applies: key.timing().applies(),
        })
        .collect();
    let written = settings::apply(&file, edits, Locking::Required).map_err(WriteError::Settings)?;
    Ok(Written {
        revision: etag(written.revision()),
        changed,
    })
}

/// Why each edit that does not fit its key does not.
fn problems(edits: &[SettingEdit]) -> Vec<Problem> {
    edits
        .iter()
        .enumerate()
        .filter_map(|(index, edit)| {
            let Some(key) = SettingKey::find(edit.key()) else {
                return Some(Problem {
                    index,
                    key: None,
                    kind: UNKNOWN_KEY_KIND,
                    message: UNKNOWN_KEY.to_owned(),
                });
            };
            let SettingEdit::Set { value, .. } = edit else {
                return None;
            };
            let error = key.kind()?.check(key.field, value.clone()).err()?;
            Some(Problem {
                index,
                key: Some(key.path()),
                kind: value_error_kind(&error),
                message: error.to_string(),
            })
        })
        .collect()
}

const fn value_error_kind(error: &ValueError) -> &'static str {
    match error {
        ValueError::NotANumber => "not_a_number",
        ValueError::NotADecimal => "not_a_decimal",
        ValueError::BelowMin(_) => "below_min",
        ValueError::AboveMax(_) => "above_max",
        ValueError::WrongKind(_) => "wrong_kind",
        ValueError::NotAChoice => "not_a_choice",
        ValueError::DuplicateItem => "duplicate_item",
    }
}

/// The keys `edits` name that the node knows, for [`KEYS_HEADER`].
fn named_keys(edits: &[SettingEdit]) -> String {
    edits
        .iter()
        .filter_map(|edit| SettingKey::find(edit.key()))
        .map(SettingKey::path)
        .collect::<Vec<_>>()
        .join(KEYS_SEPARATOR)
}

impl IntoResponse for WriteError {
    fn into_response(self) -> Response {
        match self {
            Self::Stale => refused(
                StatusCode::PRECONDITION_FAILED,
                STALE.to_owned(),
                STALE_KIND,
            ),
            Self::Invalid(errors) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(Refusal {
                    error: INVALID.to_owned(),
                    kind: INVALID_KIND,
                    errors,
                }),
            )
                .into_response(),
            Self::Settings(error) => settings_refusal(error),
        }
    }
}

fn settings_refusal(error: SettingsError) -> Response {
    match error {
        SettingsError::UnknownKey { .. } | SettingsError::Invalid { .. } => refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            INVALID.to_owned(),
            INVALID_KIND,
        ),
        SettingsError::Refused => refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            SettingsError::Refused.to_string(),
            REFUSED_KIND,
        ),
        SettingsError::File(GlobalFileError::File(AtomicFileError::Conflict { .. })) => {
            WriteError::Stale.into_response()
        }
        SettingsError::File(error) => unloaded(&error),
    }
}

/// Why the global file was not read or written. A message that could
/// quote the file is never repeated.
fn unloaded(error: &GlobalFileError) -> Response {
    match error {
        GlobalFileError::Unparseable { .. } => {
            refused(StatusCode::CONFLICT, error.to_string(), UNPARSEABLE_KIND)
        }
        GlobalFileError::Format(MigrationError::Pending { .. }) => {
            refused(StatusCode::CONFLICT, error.to_string(), PENDING_KIND)
        }
        GlobalFileError::Format(_) | GlobalFileError::Invalid { .. } => {
            tracing::warn!("{NOT_SAVED}: the global caudra.toml does not load");
            refused(
                StatusCode::CONFLICT,
                UNPARSEABLE.to_owned(),
                UNPARSEABLE_KIND,
            )
        }
        GlobalFileError::File(error @ AtomicFileError::LockUnavailable { .. }) => {
            tracing::warn!(%error, "{NOT_SAVED}");
            refused(
                StatusCode::SERVICE_UNAVAILABLE,
                LOCK_UNAVAILABLE.to_owned(),
                LOCK_UNAVAILABLE_KIND,
            )
        }
        GlobalFileError::File(error) => {
            tracing::error!(%error, "{NOT_SAVED}");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                WRITE_FAILED.to_owned(),
                WRITE_FAILED_KIND,
            )
        }
    }
}

pub(super) fn refused(status: StatusCode, error: String, kind: &'static str) -> Response {
    (
        status,
        Json(Refusal {
            error,
            kind,
            errors: Vec::new(),
        }),
    )
        .into_response()
}

/// The revision a client names the global file at, as its ETag carries it.
fn etag(revision: &FileRevision) -> String {
    match revision {
        FileRevision::Missing => MISSING_REVISION.to_owned(),
        FileRevision::Present(digest) => digest.iter().fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        }),
    }
}

pub(super) fn quoted(revision: &str) -> HeaderValue {
    HeaderValue::from_str(&format!("{QUOTE}{revision}{QUOTE}"))
        .unwrap_or_else(|_| HeaderValue::from_static(MISSING_REVISION))
}

/// The revision `If-Match` names, quoted or not.
pub(super) fn if_match(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(IF_MATCH)?.to_str().ok()?.trim();
    let value = value.strip_prefix(WEAK_PREFIX).unwrap_or(value);
    Some(value.trim_matches(QUOTE).to_owned()).filter(|revision| !revision.is_empty())
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::Mutex;

    use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
    use caudra_config::settings::SettingValue;
    use caudra_config::{ConfigField, ConfigValue, PROJECT_DIR};
    use http::Method;
    use reqwest::RequestBuilder;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;
    use tracing::Level;
    use tracing_subscriber::fmt::MakeWriter;
    use url::form_urlencoded;

    use super::*;
    use crate::SERVE_LIMITS;
    use crate::projects::PROJECTS_PATH;
    use crate::roots::Roots;
    use crate::test_server::{Reply, TestServer, projects_of, self_path};

    const UPDATE_CHECK: &str = "ui.update_check";
    const UPDATE_CHECK_VARIABLE: &str = "CAUDRA_ENABLE_UPDATE_CHECK";
    const THEME: &str = "ui.theme";
    const PROJECT_THEME: &str = "light";
    const PROJECT_FILE: &str = "project.toml";
    const SECRET_TABLE: &str = "websearch.exa";
    const MAX_EAGER_LOAD: &str = "storage.max_eager_load_mb";
    const USER_AGENT: &str = "web.user_agent";
    const CANARY: &str = "sk-canary-0d5e";
    const SETTINGS_FIELD: &str = "settings";
    const REVISION_FIELD: &str = "revision";
    const KIND_FIELD: &str = "kind";
    const MANAGED_A_NODE: &str = "a request managed a node";
    const WEBSEARCH_MODE: &str = "websearch.mode";
    const EXA_KEY: &str = "websearch.exa.api_key";
    /// A reference to a variable every test process has, as a reference
    /// must name one that is set.
    const EXA_REFERENCE: &str = "{env:HOME}";
    /// Writable and searchable but not readable, so the directory cannot be
    /// opened to lock it.
    #[cfg(unix)]
    const UNLOCKABLE_DIRECTORY: u32 = 0o300;
    #[cfg(unix)]
    const OWNER_DIRECTORY: u32 = 0o700;
    const SNAPSHOTS_ENABLED: &str = "storage.snapshots.enabled";
    #[derive(Debug, Clone, Copy)]
    enum LinkAt {
        Directory,
        File,
        Inside,
    }
    static NO_FLAGS: CommandLine = CommandLine {
        no_rtk: false,
        no_snapshots: false,
    };
    static SECRET: ConfigField = ConfigField {
        name: "api_key",
        ty: "string",
        default: ConfigValue::Str(CANARY),
        env: Some(UPDATE_CHECK_VARIABLE),
        secret: true,
        ..ConfigField::GLOBAL
    };

    /// The overrides of a process whose every variable holds `variable`.
    fn overrides<'a>(variable: Option<&'a str>, command_line: &'a CommandLine) -> Overrides<'a> {
        Overrides {
            env: Box::new(move |_| variable.map(str::to_owned)),
            command_line,
        }
    }

    /// A server whose settings edit a global file holding `contents`.
    fn serving(contents: Option<&str>) -> (TestServer, TempDir, PathBuf, String) {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        if let Some(contents) = contents {
            fs::write(&path, contents).unwrap();
        }
        let server = TestServer::start_with_access(Access {
            config_path: Some(path.clone()),
            ..Access::default()
        });
        let token = server.device_token();
        (server, directory, path, token)
    }

    fn current(contents: &str) -> String {
        format!("version = {CONFIG_VERSION}\n{contents}")
    }

    fn get(server: &TestServer, token: &str, path: &str) -> (StatusCode, HeaderMap, Value) {
        let reply = server.send(Method::GET, &self_path(path), |request| {
            request.bearer_auth(token)
        });
        let body = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
        (reply.status, reply.headers, body)
    }

    fn patch(
        server: &TestServer,
        token: &str,
        revision: Option<&str>,
        edits: Value,
    ) -> (StatusCode, HeaderMap, String) {
        let reply = server.send(Method::PATCH, &self_path(SETTINGS_PATH), |request| {
            let request: RequestBuilder =
                request.bearer_auth(token).json(&json!({ "edits": edits }));
            match revision {
                Some(revision) => request.header(IF_MATCH, format!("\"{revision}\"")),
                None => request,
            }
        });
        (reply.status, reply.headers, reply.body)
    }

    fn revision(server: &TestServer, token: &str) -> String {
        let (_, _, body) = get(server, token, SETTINGS_PATH);
        body[REVISION_FIELD].as_str().unwrap().to_owned()
    }

    fn kind(body: &str) -> Value {
        serde_json::from_str::<Value>(body).unwrap()[KIND_FIELD].clone()
    }

    #[test]
    fn the_schema_names_its_version_and_sections() {
        let (server, _directory, _path, token) = serving(None);

        let (status, _, body) = get(&server, &token, SCHEMA_PATH);

        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["version"], SCHEMA_VERSION);
        assert_eq!(
            body["sections"].as_array().unwrap().len(),
            settings::schema().len()
        );
    }

    #[test]
    fn a_read_gives_each_key_its_envelope_and_the_revision_as_etag() {
        let (server, _directory, _path, token) =
            serving(Some(&current("[ui]\nupdate_check = false\n")));

        let (status, headers, body) = get(&server, &token, SETTINGS_PATH);

        assert_eq!(status, StatusCode::OK, "{body}");
        let revision = body[REVISION_FIELD].as_str().unwrap();
        assert_eq!(headers[ETAG], format!("\"{revision}\""));
        assert_eq!(
            body[SETTINGS_FIELD][UPDATE_CHECK],
            json!({
                "stored": { "state": "value", "value": false },
                "effective": { "state": "value", "value": false },
                "source": "global",
                "locked_by": null,
                "revision": revision,
                "applies": "new_session",
                "env_invalid": false,
            })
        );
        assert_eq!(body[SETTINGS_FIELD][THEME]["source"], "default");
        assert_eq!(body[SETTINGS_FIELD][THEME]["stored"], Value::Null);
    }

    #[test]
    fn a_write_saves_every_edit_and_answers_the_next_revision() {
        let (server, _directory, path, token) = serving(None);
        let before = revision(&server, &token);

        let (status, headers, body) = patch(
            &server,
            &token,
            Some(&before),
            json!([
                { "op": "set", "key": UPDATE_CHECK, "value": false },
                { "op": "set", "key": MAX_EAGER_LOAD, "value": 64 },
            ]),
        );

        assert_eq!(status, StatusCode::OK, "{body}");
        let written: Value = serde_json::from_str(&body).unwrap();
        let after = written[REVISION_FIELD].as_str().unwrap();
        assert_ne!(after, before);
        assert_eq!(headers[ETAG], format!("\"{after}\""));
        assert!(headers.get(KEYS_HEADER).is_none());
        assert_eq!(
            written["changed"][0],
            json!({ "key": UPDATE_CHECK, "applies": "new_session" })
        );
        assert_eq!(revision(&server, &token), after);
        let (status, _, body) = patch(
            &server,
            &token,
            Some(after),
            json!([{ "op": "unset", "key": MAX_EAGER_LOAD }]),
        );
        assert_eq!(status, StatusCode::OK, "{body}");
        let text = fs::read_to_string(path).unwrap();
        assert!(text.contains("update_check = false"), "{text}");
        assert!(!text.contains("max_eager_load_mb"), "{text}");
    }

    /// The terminal's `/settings` saves between the page's read and its
    /// write, so the write is refused and the terminal's change stays.
    #[test]
    fn a_write_after_another_editor_saved_is_stale() {
        let (server, _directory, path, token) = serving(Some(&current("")));
        let read = revision(&server, &token);
        settings::apply(
            &GlobalSettingsFile::load(&path).unwrap(),
            vec![SettingEdit::Set {
                key: UPDATE_CHECK.to_owned(),
                value: SettingValue::Bool(true),
            }],
            Locking::BestEffort,
        )
        .unwrap();
        let saved = fs::read_to_string(&path).unwrap();

        let (status, _, body) = patch(
            &server,
            &token,
            Some(&read),
            json!([{ "op": "set", "key": UPDATE_CHECK, "value": false }]),
        );

        assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{body}");
        assert_eq!(kind(&body), STALE_KIND);
        assert_eq!(fs::read_to_string(&path).unwrap(), saved);
    }

    #[test]
    fn a_write_without_a_revision_is_refused() {
        let (server, _directory, _path, token) = serving(None);

        let (status, _, body) = patch(
            &server,
            &token,
            None,
            json!([{ "op": "set", "key": UPDATE_CHECK, "value": false }]),
        );

        assert_eq!(status, StatusCode::PRECONDITION_REQUIRED, "{body}");
        assert_eq!(kind(&body), REVISION_REQUIRED_KIND);
    }

    #[test]
    fn a_file_waiting_for_its_upgrade_takes_no_write() {
        let behind = format!("version = {}\n", CONFIG_VERSION - 1);
        let (server, _directory, path, token) = serving(Some(&behind));
        let read = revision(&server, &token);

        let (status, _, body) = patch(
            &server,
            &token,
            Some(&read),
            json!([{ "op": "set", "key": UPDATE_CHECK, "value": false }]),
        );

        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(kind(&body), PENDING_KIND);
        assert_eq!(fs::read_to_string(path).unwrap(), behind);
    }

    #[test_case(json!([{ "op": "set", "key": MAX_EAGER_LOAD, "value": CANARY }]), StatusCode::UNPROCESSABLE_ENTITY, INVALID_KIND ; "text_for_a_number")]
    #[test_case(json!([{ "op": "set", "key": CANARY, "value": CANARY }]), StatusCode::UNPROCESSABLE_ENTITY, INVALID_KIND ; "an_unknown_key")]
    #[test_case(json!([{ "op": "set", "key": USER_AGENT, "value": format!("{CANARY}\r\nX: 1") }]), StatusCode::UNPROCESSABLE_ENTITY, REFUSED_KIND ; "a_value_the_config_refuses")]
    #[test_case(json!([{ "op": CANARY, "key": UPDATE_CHECK }]), StatusCode::BAD_REQUEST, INVALID_BODY_KIND ; "an_unknown_op")]
    fn a_refused_write_never_repeats_a_value(edits: Value, status: StatusCode, expected: &str) {
        let (server, _directory, _path, token) = serving(None);
        let read = revision(&server, &token);

        let (refused, _, body) = patch(&server, &token, Some(&read), edits);

        assert_eq!(refused, status, "{body}");
        assert_eq!(kind(&body), expected);
        assert!(!body.contains(CANARY), "{body}");
    }

    #[test]
    fn each_edit_that_does_not_fit_is_named_by_its_place() {
        let (server, _directory, _path, token) = serving(None);
        let read = revision(&server, &token);

        let (_, _, body) = patch(
            &server,
            &token,
            Some(&read),
            json!([
                { "op": "set", "key": UPDATE_CHECK, "value": false },
                { "op": "set", "key": MAX_EAGER_LOAD, "value": CANARY },
                { "op": "unset", "key": CANARY },
            ]),
        );

        let errors = serde_json::from_str::<Value>(&body).unwrap()["errors"].clone();
        assert_eq!(
            errors,
            json!([
                { "index": 1, "key": MAX_EAGER_LOAD, "kind": "wrong_kind", "message": "This key takes a whole number." },
                { "index": 2, "key": null, "kind": UNKNOWN_KEY_KIND, "message": UNKNOWN_KEY },
            ])
        );
    }

    /// A credential in every key of the file that can hold one, and in a
    /// write's refused values, shows in no answer and no audit line.
    #[test]
    fn no_answer_or_audit_shows_a_credential() {
        static LOGS: Mutex<Vec<u8>> = Mutex::new(Vec::new());
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_max_level(Level::TRACE)
                .with_ansi(false)
                .with_writer(|| LOGS.make_writer())
                .finish(),
        )
        .unwrap();
        let (server, _directory, _path, token) = serving(Some(&current(&format!(
            "[telemetry]\nheaders = {{ Authorization = \"Bearer {CANARY}\" }}\n\n[websearch.exa]\napi_key = \"{CANARY}\"\n"
        ))));

        let (_, _, read) = get(&server, &token, SETTINGS_PATH);
        let (status, _, written) = patch(
            &server,
            &token,
            read[REVISION_FIELD].as_str(),
            json!([
                { "op": "set", "key": UPDATE_CHECK, "value": false },
                { "op": "set", "key": USER_AGENT, "value": format!("{CANARY}\r\nX: 1") },
            ]),
        );

        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{written}");
        let logs = String::from_utf8(LOGS.lock().unwrap().clone()).unwrap();
        let audited = logs
            .lines()
            .find(|line| line.contains(MANAGED_A_NODE) && line.contains(WRITE_OPERATION))
            .unwrap_or_default();
        assert!(
            audited.contains(&format!("keys=\"{UPDATE_CHECK},{USER_AGENT}\"")),
            "{logs}"
        );
        for shown in [read.to_string(), written, logs] {
            assert!(!shown.contains(CANARY), "{shown}");
        }
    }

    #[test]
    fn a_secret_shows_only_as_set() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join(CONFIG_FILE);
        fs::write(
            &path,
            current(&format!("[{SECRET_TABLE}]\napi_key = \"{CANARY}\"\n")),
        )
        .unwrap();
        let file = GlobalSettingsFile::load(&path).unwrap();
        let key = SettingKey {
            table: &["websearch", "exa"],
            field: &SECRET,
        };
        let from_file = envelope(
            key,
            &file,
            None,
            MISSING_REVISION,
            &overrides(None, &NO_FLAGS),
        );
        let from_env = envelope(
            key,
            &file,
            None,
            MISSING_REVISION,
            &overrides(Some(CANARY), &NO_FLAGS),
        );

        assert_eq!(from_file.effective, Some(Stored::Hidden));
        assert_eq!(from_env.effective, Some(Stored::Hidden));
        for shown in [&from_file, &from_env] {
            let text = serde_json::to_string(shown).unwrap();
            assert!(!text.contains(CANARY), "{text}");
        }
    }

    /// The environment wins over the project, the project over the global
    /// file, and the global file over the default.
    #[test_case(Some("0"), true, true, Source::Env ; "a_variable")]
    #[test_case(None, true, true, Source::Project ; "a_project")]
    #[test_case(Some(""), false, true, Source::Global ; "an_empty_variable")]
    #[test_case(None, false, false, Source::Default ; "nothing_set")]
    fn the_source_is_the_layer_that_wins(
        variable: Option<&str>,
        in_project: bool,
        in_global: bool,
        expected: Source,
    ) {
        let directory = TempDir::new().unwrap();
        let global_path = directory.path().join(CONFIG_FILE);
        let project_path = directory.path().join(PROJECT_FILE);
        for (path, set) in [(&global_path, in_global), (&project_path, in_project)] {
            let contents = if set {
                "[ui]\nupdate_check = false\n"
            } else {
                ""
            };
            fs::write(path, current(contents)).unwrap();
        }
        let file = GlobalSettingsFile::load(&global_path).unwrap();
        let project = ProjectSettings::load(&project_path).unwrap();
        let env = |name: &str| {
            variable
                .filter(|_| name == UPDATE_CHECK_VARIABLE)
                .map(str::to_owned)
        };
        let overrides = Overrides {
            env: Box::new(env),
            command_line: &NO_FLAGS,
        };

        let envelopes = envelopes(&file, Some(&project), MISSING_REVISION, &overrides);

        assert_eq!(envelopes[UPDATE_CHECK].source, expected);
    }

    /// The process's own reading of a variable decides it: text it takes
    /// for no value is no override, and a `[websearch]` variable stands in
    /// only for a key the global file leaves unset.
    #[test_case(UPDATE_CHECK, Some("yes"), "[ui]\nupdate_check = false\n", Source::Env, json!(true), false ; "a_switch_the_process_turns_on")]
    #[test_case(MAX_EAGER_LOAD, Some("large"), "[storage]\nmax_eager_load_mb = 128\n", Source::Global, json!(128), true ; "a_variable_the_process_ignores")]
    #[test_case(WEBSEARCH_MODE, Some("all"), "[websearch]\nmode = \"single\"\n", Source::Global, json!("single"), false ; "a_websearch_key_the_file_sets")]
    #[test_case(WEBSEARCH_MODE, Some("all"), "", Source::Env, json!("all"), false ; "a_websearch_key_the_file_leaves")]
    fn a_variable_counts_as_the_process_reads_it(
        path: &str,
        variable: Option<&str>,
        global: &str,
        source: Source,
        effective: Value,
        env_invalid: bool,
    ) {
        let directory = TempDir::new().unwrap();
        let global_path = directory.path().join(CONFIG_FILE);
        fs::write(&global_path, current(global)).unwrap();
        let file = GlobalSettingsFile::load(&global_path).unwrap();
        let key = SettingKey::find(path).unwrap();

        let envelope = envelope(
            key,
            &file,
            None,
            MISSING_REVISION,
            &overrides(variable, &NO_FLAGS),
        );

        assert_eq!(
            (envelope.source, envelope.env_invalid),
            (source, env_invalid)
        );
        assert_eq!(
            serde_json::to_value(envelope.effective).unwrap(),
            json!({ "state": "value", "value": effective })
        );
    }

    #[test]
    fn the_command_line_wins_over_every_other_layer() {
        let directory = TempDir::new().unwrap();
        let global_path = directory.path().join(CONFIG_FILE);
        fs::write(
            &global_path,
            current("[storage.snapshots]\nenabled = true\n"),
        )
        .unwrap();
        let file = GlobalSettingsFile::load(&global_path).unwrap();
        let no_snapshots = CommandLine {
            no_snapshots: true,
            ..CommandLine::default()
        };

        let envelope = envelope(
            SettingKey::find(SNAPSHOTS_ENABLED).unwrap(),
            &file,
            None,
            MISSING_REVISION,
            &overrides(None, &no_snapshots),
        );

        assert_eq!(envelope.source, Source::Cli);
        assert_eq!(
            envelope.effective,
            Some(Stored::Value {
                value: SettingValue::Bool(false)
            })
        );
        assert_eq!(
            envelope.stored,
            Some(Stored::Value {
                value: SettingValue::Bool(true)
            })
        );
    }

    /// Lists the project at `root` on `server`, and answers the root it lists.
    fn listed(server: &TestServer, token: &str, root: &Path) -> String {
        let added = server.send(Method::POST, &self_path(PROJECTS_PATH), |request| {
            request.bearer_auth(token).json(&json!({ "path": root }))
        });
        let listed: Value = serde_json::from_str(&added.body).unwrap();
        listed["root"].as_str().unwrap().to_owned()
    }

    fn read_in(server: &TestServer, token: &str, project: &str) -> Reply {
        let project: String = form_urlencoded::byte_serialize(project.as_bytes()).collect();
        let path = self_path(&format!("{SETTINGS_PATH}?project={project}"));
        server.send(Method::GET, &path, |request| request.bearer_auth(token))
    }

    /// Writes a project `caudra.toml` holding `contents` at `root`.
    fn project_at(root: &Path, contents: &str) {
        fs::create_dir_all(root.join(PROJECT_DIR)).unwrap();
        fs::write(root.join(PROJECT_DIR).join(CONFIG_FILE), current(contents)).unwrap();
    }

    #[test]
    fn a_read_counts_a_project_the_node_lists() {
        let (server, directory, _path, token) = serving(None);
        let root = directory.path().join(PROJECT_THEME);
        project_at(&root, &format!("[ui]\ntheme = \"{PROJECT_THEME}\"\n"));
        let listed_root = listed(&server, &token, &root);

        let reply = read_in(&server, &token, &listed_root);
        let unknown = read_in(&server, &token, directory.path().to_str().unwrap());

        let body: Value = serde_json::from_str(&reply.body).unwrap();
        let theme = &body[SETTINGS_FIELD][THEME];
        assert_eq!(theme["source"], "project", "{body}");
        assert_eq!(
            theme["project"],
            json!({ "state": "value", "value": PROJECT_THEME })
        );
        assert_eq!(theme["stored"], Value::Null);
        assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.body);
        assert_eq!(kind(&unknown.body), UNKNOWN_PROJECT_KIND);
    }

    /// A table where a key takes text, holding a credential, is refused as
    /// the loaders refuse it, from the global file and from a project.
    #[test_case(true ; "in_the_global_file")]
    #[test_case(false ; "in_a_project")]
    fn a_value_of_a_shape_its_key_does_not_take_never_shows(global: bool) {
        let nested = format!("[ui.theme]\ntoken = {{ value = \"{CANARY}\" }}\n");
        let (server, directory, _path, token) =
            serving(global.then(|| current(&nested)).as_deref());
        let root = directory.path().join(PROJECT_THEME);
        project_at(&root, if global { "" } else { &nested });
        let listed_root = listed(&server, &token, &root);

        let reply = read_in(&server, &token, &listed_root);

        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        let expected = if global {
            UNPARSEABLE_KIND
        } else {
            PROJECT_UNREADABLE_KIND
        };
        assert_eq!(kind(&reply.body), expected);
        assert!(!reply.body.contains(CANARY), "{}", reply.body);
    }

    /// A project the node lists under its roots whose `.caudra`, or whose
    /// file in it, links outside them is never read.
    #[cfg(unix)]
    #[test_case(LinkAt::Directory, false ; "a_directory_linked_outside")]
    #[test_case(LinkAt::File, false ; "a_file_linked_outside")]
    #[test_case(LinkAt::Inside, true ; "a_file_linked_inside")]
    fn a_project_file_is_read_only_within_the_roots(link: LinkAt, read: bool) {
        let shared = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let root = shared.path().join(PROJECT_THEME);
        fs::create_dir_all(&root).unwrap();
        project_at(outside.path(), &format!("[ui]\ntheme = \"{CANARY}\"\n"));
        let linked = outside.path().join(PROJECT_DIR);
        match link {
            LinkAt::Directory => symlink(&linked, root.join(PROJECT_DIR)).unwrap(),
            LinkAt::File | LinkAt::Inside => {
                fs::create_dir_all(root.join(PROJECT_DIR)).unwrap();
                let target = match link {
                    LinkAt::Inside => {
                        let inside = shared.path().join(PROJECT_FILE);
                        fs::copy(linked.join(CONFIG_FILE), &inside).unwrap();
                        inside
                    }
                    _ => linked.join(CONFIG_FILE),
                };
                symlink(target, root.join(PROJECT_DIR).join(CONFIG_FILE)).unwrap();
            }
        }
        let roots = shared.path().canonicalize().unwrap();
        let server = TestServer::start_with_projects(SERVE_LIMITS, move |state| {
            projects_of(state).within(Arc::new(Roots::new(&[roots]).unwrap()))
        });
        let token = server.device_token();
        let listed_root = listed(&server, &token, &root);

        let reply = read_in(&server, &token, &listed_root);

        if read {
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        } else {
            assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
            assert_eq!(kind(&reply.body), OUTSIDE_ROOTS_KIND);
            assert!(!reply.body.contains(CANARY), "{}", reply.body);
        }
    }

    /// A write from the hub never goes on unlocked, where the node's local
    /// editors would.
    #[cfg(unix)]
    #[test]
    fn a_write_without_the_file_lock_is_refused() {
        let before = current("");
        let (server, directory, path, token) = serving(Some(&before));
        let read = revision(&server, &token);
        fs::set_permissions(
            directory.path(),
            fs::Permissions::from_mode(UNLOCKABLE_DIRECTORY),
        )
        .unwrap();

        let (status, _, body) = patch(
            &server,
            &token,
            Some(&read),
            json!([{ "op": "set", "key": UPDATE_CHECK, "value": false }]),
        );

        fs::set_permissions(
            directory.path(),
            fs::Permissions::from_mode(OWNER_DIRECTORY),
        )
        .unwrap();
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(kind(&body), LOCK_UNAVAILABLE_KIND);
        assert_eq!(fs::read_to_string(path).unwrap(), before);
    }

    /// A web search key goes to the node as written and comes back only as
    /// set, or as the reference that reads it.
    #[test]
    fn a_websearch_credential_is_written_and_never_read_back() {
        let (server, _directory, path, token) = serving(None);
        let (_, _, schema) = get(&server, &token, SCHEMA_PATH);
        let listed = schema["sections"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|section| section["tables"].as_array().unwrap())
            .flat_map(|table| table["fields"].as_array().unwrap())
            .find(|field| field["key"] == EXA_KEY)
            .cloned();
        assert_eq!(
            listed.map(|field| field["secret"].clone()),
            Some(json!(true))
        );

        for (value, shown) in [
            (CANARY, json!({ "state": "hidden" })),
            (
                EXA_REFERENCE,
                json!({ "state": "reference", "reference": EXA_REFERENCE }),
            ),
        ] {
            let read = revision(&server, &token);
            let (status, _, body) = patch(
                &server,
                &token,
                Some(&read),
                json!([{ "op": "set", "key": EXA_KEY, "value": value }]),
            );
            assert_eq!(status, StatusCode::OK, "{body}");
            let (_, _, settings) = get(&server, &token, SETTINGS_PATH);
            assert_eq!(settings[SETTINGS_FIELD][EXA_KEY]["stored"], shown);
            assert_eq!(settings[SETTINGS_FIELD][EXA_KEY]["source"], "global");
            assert!(!settings.to_string().contains(CANARY), "{settings}");
            assert!(!body.contains(CANARY), "{body}");
            assert!(fs::read_to_string(&path).unwrap().contains(value));
        }
    }
}
