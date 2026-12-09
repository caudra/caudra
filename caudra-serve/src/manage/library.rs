//! `manage/library`: the node's own skills, system prompt profiles and custom
//! commands, which the hub's web UI edits, beside the copies the hub assigned
//! the node and the names of those Caudra ships. `GET manage/library` lists
//! them, `GET manage/library/{kind}/{name}` reads one entry's files, and `PUT`
//! and `DELETE` there create, replace, rename and delete one of the node's
//! own. A create sends `If-None-Match: *`, every other write the revision it
//! read in `If-Match`. Writes reach only the user's own directories, never
//! the hub's copies, and every process on the node takes them up at once.

pub(crate) mod mirror;
pub(crate) mod store;

#[cfg(test)]
use std::path::Path as FilePath;
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Extension, Json, Router};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::library::{BuiltinNames, LibraryRoots, notify_library_changed};
use caudra_storage::hub_managed::{HUB_SCOPE, hub_managed_dir, hub_name, strip_hub_prefix};
use caudra_storage::{StateDir, paths};
use http::header::IF_NONE_MATCH;
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::task;

use self::store::{
    Entry, EntryFile, HubIds, Kind, LibraryError, MAX_SKILL_BYTES, Precondition, SaveRequest,
};
use super::env::with_keys;
use super::settings::{INVALID_BODY_KIND, NO_CONFIG_DIRECTORY_KIND, WRITE_FAILED_KIND};
use super::{ManageGuard, ManageRefusal};
use crate::Access;
use crate::node::NodeState;
use crate::precondition::{STALE_KIND, if_match, refused, with_etag};

pub(crate) const LIBRARY_PATH: &str = "/manage/library";
pub(crate) const ENTRY_PATH: &str = "/manage/library/{kind}/{name}";
/// The operations [`super::Capabilities`] lists for these routes.
pub(super) const READ_OPERATION: &str = "library.read";
pub(super) const WRITE_OPERATION: &str = "library.write";
/// A skill at its limit, in base64, with room for the JSON around it.
const WRITE_BODY_LIMIT: usize = 2 * MAX_SKILL_BYTES as usize;
const OWN_SCOPE: &str = "user";
const ANY_REVISION: &str = "*";
const REVISION_REQUIRED: &str = "Send If-None-Match: * to create an entry, or the revision it was read at in If-Match to change it";
const STALE: &str = "The entry changed since it was read. Read it again and make the change again";
const INVALID_PRECONDITION: &str = "If-None-Match takes only *";
const INVALID_BODY: &str = "Send {\"files\": [{\"path\": ..., \"content\": ..., \"binary\": false, \"executable\": false}], \"rename\": ...}, a binary file's content in base64";
const RENAME_ON_CREATE: &str = "A new entry takes the name in its path, so it renames nothing";
const UNKNOWN_KIND: &str = "The library holds skills, profiles and commands";
const UNKNOWN_KIND_KIND: &str = "unknown_kind";
const HUB_ENTRY: &str = "The hub keeps its entries. Change it in the hub library";
const HUB_ENTRY_KIND: &str = "hub_entry";
const INVALID_NAME_KIND: &str = "invalid_name";
const INVALID_PATH_KIND: &str = "invalid_path";
const INVALID_ENTRY_KIND: &str = "invalid_entry";
const INVALID_PROFILE_KIND: &str = "invalid_profile";
const TOO_LARGE_KIND: &str = "too_large";
const EXISTS_KIND: &str = "exists";
const NOT_FOUND_KIND: &str = "not_found";
const SYMLINK_KIND: &str = "symlink";
const PANICKED: &str = "a library request did not finish";
#[cfg(test)]
const TEST_CONFIG_DIR: &str = "config";
#[cfg(test)]
const TEST_HOME_DIR: &str = "home";

#[derive(Serialize)]
struct LibraryReply {
    skills: Listing,
    profiles: Listing,
    commands: Listing,
    directories: Directories,
}

/// The entries of one kind: the node's own, the hub's copies by the name
/// they load under, and the names of those Caudra ships.
#[derive(Serialize)]
struct Listing {
    own: Vec<EntryReply>,
    hub: Vec<EntryReply>,
    builtin: Vec<String>,
}

#[derive(Serialize)]
struct Directories {
    skills: DirectoryReply,
    profiles: DirectoryReply,
    commands: DirectoryReply,
}

/// Where the node keeps its own entries of a kind: the directory its
/// sessions read, else the Caudra one the first create makes.
#[derive(Serialize)]
struct DirectoryReply {
    path: Option<String>,
    exists: bool,
    /// The directory is a compatibility one such as `~/.claude/skills`,
    /// which creating the Caudra one would shut out.
    compatibility: bool,
}

#[derive(Serialize)]
struct EntryReply {
    scope: &'static str,
    name: String,
    /// The hub library's id of a hub entry, once the hub named it.
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    description: Option<String>,
    revision: String,
    files: Vec<FileReply>,
    /// Why the node's sessions skip or refuse the entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    symlink: bool,
}

#[derive(Serialize)]
pub(crate) struct FileReply {
    path: String,
    size: u64,
    executable: bool,
    binary: bool,
    /// Text as it is, binary content in base64: only in a read of the entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
}

#[derive(Serialize)]
struct Written {
    name: String,
    revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveBody {
    pub files: Vec<SentFile>,
    #[serde(default)]
    pub rename: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SentFile {
    pub path: String,
    pub content: String,
    #[serde(default)]
    pub binary: bool,
    #[serde(default)]
    pub executable: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// Why a request changed or showed nothing.
enum Refusal {
    Library(LibraryError),
    Managing(ManageRefusal),
}

impl From<LibraryError> for Refusal {
    fn from(error: LibraryError) -> Self {
        Self::Library(error)
    }
}

impl From<ManageRefusal> for Refusal {
    fn from(refusal: ManageRefusal) -> Self {
        Self::Managing(refusal)
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        match self {
            Self::Managing(refusal) => refusal.into_response(),
            Self::Library(error) => library_refused(&error),
        }
    }
}

/// What a library write or read answers for `error`.
pub(crate) fn library_refused(error: &LibraryError) -> Response {
    let (status, kind) = library_error_kind(error);
    refused(status, &error.to_string(), kind)
}

/// The status and kind a library write or read answers `error` with.
pub(crate) fn library_error_kind(error: &LibraryError) -> (StatusCode, &'static str) {
    match error {
        LibraryError::InvalidName => (StatusCode::UNPROCESSABLE_ENTITY, INVALID_NAME_KIND),
        LibraryError::InvalidPath => (StatusCode::UNPROCESSABLE_ENTITY, INVALID_PATH_KIND),
        LibraryError::OneFile
        | LibraryError::InvalidSkill
        | LibraryError::EmptyCommand
        | LibraryError::NotText
        | LibraryError::NameMismatch => (StatusCode::UNPROCESSABLE_ENTITY, INVALID_ENTRY_KIND),
        LibraryError::InvalidProfile(_) => (StatusCode::UNPROCESSABLE_ENTITY, INVALID_PROFILE_KIND),
        LibraryError::TooManyFiles | LibraryError::TooLarge(_) => {
            (StatusCode::PAYLOAD_TOO_LARGE, TOO_LARGE_KIND)
        }
        LibraryError::Exists => (StatusCode::CONFLICT, EXISTS_KIND),
        LibraryError::Symlink | LibraryError::LinkedDirectory => {
            (StatusCode::CONFLICT, SYMLINK_KIND)
        }
        LibraryError::NotFound => (StatusCode::NOT_FOUND, NOT_FOUND_KIND),
        LibraryError::Stale => (StatusCode::PRECONDITION_FAILED, STALE_KIND),
        LibraryError::NoDirectory => (StatusCode::SERVICE_UNAVAILABLE, NO_CONFIG_DIRECTORY_KIND),
        LibraryError::NoState => (StatusCode::SERVICE_UNAVAILABLE, WRITE_FAILED_KIND),
        LibraryError::Io(source) => {
            tracing::error!(error = %source, "the library was not changed");
            (StatusCode::INTERNAL_SERVER_ERROR, WRITE_FAILED_KIND)
        }
        LibraryError::Storage(source) => {
            tracing::error!(error = %source, "the library was not changed");
            (StatusCode::INTERNAL_SERVER_ERROR, WRITE_FAILED_KIND)
        }
    }
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new().route(LIBRARY_PATH, get(list)).route(
        ENTRY_PATH,
        get(read)
            .merge(put(save).layer(DefaultBodyLimit::max(WRITE_BODY_LIMIT)))
            .delete(delete),
    )
}

/// Where `caudra serve` and `caudra node` keep the library of the user they
/// run as, with the hub's copies under `state_dir`.
pub(crate) fn own_roots(state_dir: &StateDir) -> LibraryRoots {
    LibraryRoots {
        config: paths::config_dir().ok(),
        home: paths::home(),
        hub: Some(hub_managed_dir(state_dir.persistent_path())),
    }
}

#[cfg(not(test))]
pub(crate) fn roots(_: &Access, state_dir: &StateDir) -> LibraryRoots {
    own_roots(state_dir)
}

/// The roots `access` names, else directories under the test's state, never
/// the user's own.
#[cfg(test)]
pub(crate) fn roots(access: &Access, state_dir: &StateDir) -> LibraryRoots {
    access
        .library
        .clone()
        .unwrap_or_else(|| test_library_roots(state_dir.persistent_path()))
}

/// A config directory, a home and a hub-managed root under `root`.
#[cfg(test)]
pub(crate) fn test_library_roots(root: &FilePath) -> LibraryRoots {
    LibraryRoots {
        config: Some(root.join(TEST_CONFIG_DIR)),
        home: Some(root.join(TEST_HOME_DIR)),
        hub: Some(hub_managed_dir(root)),
    }
}

/// Whether the audit may name `key`: an entry name a write may use.
pub(super) fn is_audited_name(key: &str) -> bool {
    store::is_entry_name(key)
}

/// Runs `answer` off the runtime's workers: it reads and writes files.
async fn blocking(answer: impl FnOnce() -> Result<Response, Refusal> + Send + 'static) -> Response {
    match task::spawn_blocking(answer).await {
        Ok(Ok(response)) => response,
        Ok(Err(refusal)) => refusal.into_response(),
        Err(error) => {
            tracing::error!(%error, "{PANICKED}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn unknown_kind() -> Response {
    refused(StatusCode::NOT_FOUND, UNKNOWN_KIND, UNKNOWN_KIND_KIND)
}

fn hub_entry() -> Response {
    refused(StatusCode::CONFLICT, HUB_ENTRY, HUB_ENTRY_KIND)
}

async fn list(State(state): State<Arc<NodeState>>) -> Response {
    let roots = state.library.clone();
    blocking(move || {
        let builtin = BuiltinNames::offered();
        let ids = HubIds::read(&roots);
        let listing = |kind, builtin| kind_listing(&roots, kind, builtin, &ids);
        Ok(Json(LibraryReply {
            skills: listing(Kind::Skill, builtin.skills),
            profiles: listing(Kind::Profile, builtin.profiles),
            commands: listing(Kind::Command, builtin.commands),
            directories: Directories {
                skills: directory(Kind::Skill, &roots),
                profiles: directory(Kind::Profile, &roots),
                commands: directory(Kind::Command, &roots),
            },
        })
        .into_response())
    })
    .await
}

fn kind_listing(roots: &LibraryRoots, kind: Kind, builtin: Vec<String>, ids: &HubIds) -> Listing {
    let entries = |dir: Option<PathBuf>| dir.map(|dir| store::list(kind, &dir)).unwrap_or_default();
    Listing {
        own: entries(store::own_dir(kind, roots))
            .iter()
            .map(|entry| entry_reply(kind, entry, None, false))
            .collect(),
        hub: entries(store::hub_dir(kind, roots))
            .iter()
            .map(|entry| entry_reply(kind, entry, Some(ids), false))
            .collect(),
        builtin,
    }
}

fn directory(kind: Kind, roots: &LibraryRoots) -> DirectoryReply {
    let selection = store::selection(kind, roots);
    DirectoryReply {
        path: selection
            .path
            .map(|path| path.to_string_lossy().into_owned()),
        exists: selection.exists,
        compatibility: selection.compatibility,
    }
}

/// `entry` as an answer lists it, `ids` naming it a hub entry, with each
/// file's content when `content`.
fn entry_reply(kind: Kind, entry: &Entry, ids: Option<&HubIds>, content: bool) -> EntryReply {
    let (description, problem) = entry.summary();
    let (scope, name, id) = match ids {
        Some(ids) => (HUB_SCOPE, hub_name(&entry.name), ids.get(kind, &entry.name)),
        None => (OWN_SCOPE, entry.name.clone(), None),
    };
    EntryReply {
        scope,
        name,
        id,
        description,
        revision: entry.revision(),
        files: entry
            .files
            .iter()
            .map(|file| file_reply(file, content))
            .collect(),
        problem,
        symlink: entry.symlink,
    }
}

pub(crate) fn file_reply(file: &EntryFile, content: bool) -> FileReply {
    let binary = file.is_binary();
    FileReply {
        path: file.path.clone(),
        size: file.bytes.len() as u64,
        executable: file.executable,
        binary,
        content: content.then(|| match binary {
            true => STANDARD.encode(&file.bytes),
            false => String::from_utf8_lossy(&file.bytes).into_owned(),
        }),
    }
}

async fn read(
    State(state): State<Arc<NodeState>>,
    Path((kind, name)): Path<(String, String)>,
) -> Response {
    let Some(kind) = Kind::from_segment(&kind) else {
        return unknown_kind();
    };
    let roots = state.library.clone();
    blocking(move || {
        let (dir, bare, ids) = match strip_hub_prefix(&name) {
            Some(bare) => (
                store::hub_dir(kind, &roots),
                bare,
                Some(HubIds::read(&roots)),
            ),
            None => (store::own_dir(kind, &roots), name.as_str(), None),
        };
        if !store::is_entry_name(bare) {
            return Err(LibraryError::InvalidName.into());
        }
        let entry = dir
            .map(|dir| store::read(kind, &dir, bare))
            .transpose()
            .map_err(LibraryError::from)?
            .flatten()
            .ok_or(LibraryError::NotFound)?;
        if entry.symlink {
            return Err(LibraryError::Symlink.into());
        }
        if entry.oversized {
            return Err(LibraryError::TooLarge(kind).into());
        }
        let reply = entry_reply(kind, &entry, ids.as_ref(), true);
        Ok(with_etag(&reply.revision.clone(), Json(reply)))
    })
    .await
}

/// What a write's headers ask it to find: no entry, or the one it read.
pub(crate) fn precondition(headers: &HeaderMap) -> Result<Precondition, Box<Response>> {
    if let Some(value) = headers.get(IF_NONE_MATCH) {
        return match value.as_bytes() == ANY_REVISION.as_bytes() {
            true => Ok(Precondition::Absent),
            false => Err(Box::new(refused(
                StatusCode::BAD_REQUEST,
                INVALID_PRECONDITION,
                INVALID_BODY_KIND,
            ))),
        };
    }
    if_match(headers)
        .map(|revision| Precondition::Revision(revision.to_owned()))
        .map_err(|unmet| Box::new(unmet.refusal(REVISION_REQUIRED, STALE)))
}

pub(crate) fn decoded(files: Vec<SentFile>) -> Option<Vec<EntryFile>> {
    files
        .into_iter()
        .map(|file| {
            let bytes = match file.binary {
                true => STANDARD.decode(file.content).ok()?,
                false => file.content.into_bytes(),
            };
            Some(EntryFile {
                path: file.path,
                executable: file.executable,
                bytes,
            })
        })
        .collect()
}

async fn save(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path((kind, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(kind) = Kind::from_segment(&kind) else {
        return unknown_kind();
    };
    let precondition = match precondition(&headers) {
        Ok(precondition) => precondition,
        Err(refusal) => return *refusal,
    };
    let invalid_body = |message| refused(StatusCode::BAD_REQUEST, message, INVALID_BODY_KIND);
    let Ok(SaveBody { files, rename }) = serde_json::from_slice(&body) else {
        return invalid_body(INVALID_BODY);
    };
    if rename.is_some() && precondition == Precondition::Absent {
        return invalid_body(RENAME_ON_CREATE);
    }
    if [Some(&name), rename.as_ref()]
        .into_iter()
        .flatten()
        .any(|named| strip_hub_prefix(named).is_some())
    {
        return hub_entry();
    }
    let Some(files) = decoded(files) else {
        return invalid_body(INVALID_BODY);
    };
    let audited: Vec<String> = [Some(&name), rename.as_ref()]
        .into_iter()
        .flatten()
        .filter(|named| is_audited_name(named))
        .cloned()
        .collect();
    let created = precondition == Precondition::Absent;
    let roots = state.library.clone();
    let response = blocking(move || {
        let request = SaveRequest {
            kind,
            name,
            rename,
            files,
            precondition,
        };
        let saved = guard.commit(|| store::save(&roots, request))??;
        notify_library_changed();
        let status = match created {
            true => StatusCode::CREATED,
            false => StatusCode::OK,
        };
        Ok(with_etag(
            &saved.revision.clone(),
            (
                status,
                Json(Written {
                    name: saved.name,
                    revision: saved.revision,
                }),
            ),
        ))
    })
    .await;
    with_keys(response, audited.iter().map(String::as_str))
}

async fn delete(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    Path((kind, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let Some(kind) = Kind::from_segment(&kind) else {
        return unknown_kind();
    };
    if strip_hub_prefix(&name).is_some() {
        return hub_entry();
    }
    let expected = match if_match(&headers) {
        Ok(expected) => expected.to_owned(),
        Err(unmet) => return unmet.refusal(REVISION_REQUIRED, STALE),
    };
    let audited = is_audited_name(&name).then(|| name.clone());
    let roots = state.library.clone();
    let response = blocking(move || {
        guard.commit(|| store::delete(&roots, kind, &name, &expected))??;
        notify_library_changed();
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await;
    with_keys(response, audited.as_deref())
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::PathBuf;

    #[cfg(unix)]
    use base64::Engine;
    #[cfg(unix)]
    use base64::engine::general_purpose::STANDARD;
    use caudra_agent::library::listen;
    use caudra_agent::prompt::profile::MAX_PROFILE_BYTES;
    use caudra_agent::skill_pack::install_all;
    use caudra_agent::tools::native::skill::SKILL_FILE as SKILL_FILE_NAME;
    use caudra_config::SkillPacks;
    use caudra_storage::hub_managed::{
        COMMANDS_DIR, HUB_SCOPE, MANIFEST_FILE, SKILLS_DIR, hub_managed_dir, hub_name,
    };
    use http::header::{ETAG, IF_MATCH, IF_NONE_MATCH};
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;

    #[cfg(unix)]
    use super::SYMLINK_KIND;
    use super::mirror::{Manifest, ManifestEntry};
    use super::store::{Kind, MAX_COMMAND_BYTES, MAX_SKILL_BYTES, MAX_SKILL_FILES};
    use super::{
        ANY_REVISION, EXISTS_KIND, HUB_ENTRY_KIND, INVALID_ENTRY_KIND, INVALID_NAME_KIND,
        INVALID_PATH_KIND, INVALID_PROFILE_KIND, LIBRARY_PATH, OWN_SCOPE, TEST_CONFIG_DIR,
        TEST_HOME_DIR, TOO_LARGE_KIND,
    };
    use crate::precondition::{REVISION_REQUIRED_KIND, STALE_KIND};
    use crate::test_server::{Reply, TestServer, self_path};

    const SKILL_NAME: &str = "review";
    const SKILL_TEXT: &str =
        "---\ndescription: Review the diff\n---\nRead the diff, then review it.\n";
    const OTHER_SKILL_TEXT: &str = "---\ndescription: Review harder\n---\nRead it twice.\n";
    const PROFILE_TEXT: &str = "---\ndescription: Terse\n---\nAnswer in one line.\n";
    const BROKEN_PROFILE: &str = "---\nlayout: sideways\n---\nAnswer in one line.\n";
    const COMMAND_TEXT: &str = "---\ndescription: Ship it\n---\nShip $ARGUMENTS\n";
    #[cfg(unix)]
    const SCRIPT_PATH: &str = "scripts/run.sh";
    const SCRIPT_TEXT: &str = "#!/bin/sh\necho run\n";
    #[cfg(unix)]
    const IMAGE_PATH: &str = "assets/logo.png";
    #[cfg(unix)]
    const IMAGE: &[u8] = &[0x89, b'P', b'N', b'G', 0, 1, 2, 0xff];
    const HUB_ID: &str = "lib_0123";
    const HUB_NODE: &str = "node_hub";
    const HUB_REVISION: &str = "hub-revision";
    const RENAMED: &str = "audit";
    const STALE_REVISION: &str = "stale";
    const CLAUDE_SKILLS: &str = ".claude/skills";
    const PSTACK_SKILL: &str = "pstack";
    const PSTACK_PROFILE: &str = "pstack-poteto-agent";
    const PSTACK_COMMAND: &str = "/pstack:poteto-mode";
    const NOT_HEARD: &str = "a library write never told the listeners";
    const SKILLS: &str = "skills";
    const PROFILES: &str = "profiles";
    const COMMANDS: &str = "commands";
    const KIND_FIELD: &str = "kind";
    const REVISION_FIELD: &str = "revision";
    /// A profile or command takes its file's path from its name.
    const PLACEHOLDER_PATH: &str = "ignored.md";

    /// What a write sends about the entry it changes.
    enum Condition {
        Nothing,
        Create,
        At(String),
    }

    /// The hub's own node, whose library lives under its state directory.
    struct Node {
        server: TestServer,
        token: String,
    }

    impl Node {
        fn start() -> Self {
            let server = TestServer::start();
            let token = server.device_token();
            Self { server, token }
        }

        fn root(&self) -> PathBuf {
            self.server.state_dir.persistent_path().to_path_buf()
        }

        fn config(&self) -> PathBuf {
            self.root().join(TEST_CONFIG_DIR)
        }

        fn home(&self) -> PathBuf {
            self.root().join(TEST_HOME_DIR)
        }

        fn hub(&self) -> PathBuf {
            hub_managed_dir(&self.root())
        }

        fn send(
            &self,
            method: Method,
            path: &str,
            condition: Condition,
            body: Option<Value>,
        ) -> Reply {
            self.server.send(method, &self_path(path), |request| {
                let request = request.bearer_auth(&self.token);
                let request = match condition {
                    Condition::Nothing => request,
                    Condition::Create => request.header(IF_NONE_MATCH, ANY_REVISION),
                    Condition::At(revision) => request.header(IF_MATCH, format!("\"{revision}\"")),
                };
                match body {
                    Some(body) => request.json(&body),
                    None => request,
                }
            })
        }

        fn list(&self) -> Value {
            let reply = self.send(Method::GET, LIBRARY_PATH, Condition::Nothing, None);
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            serde_json::from_str(&reply.body).unwrap()
        }

        fn read(&self, kind: &str, name: &str) -> Reply {
            self.send(
                Method::GET,
                &entry_path(kind, name),
                Condition::Nothing,
                None,
            )
        }

        fn save(&self, kind: &str, name: &str, condition: Condition, files: Value) -> Reply {
            self.save_body(kind, name, condition, json!({ "files": files }))
        }

        fn save_body(&self, kind: &str, name: &str, condition: Condition, body: Value) -> Reply {
            self.send(Method::PUT, &entry_path(kind, name), condition, Some(body))
        }

        fn create(&self, kind: &str, name: &str, text: &str) -> String {
            let reply = self.save(kind, name, Condition::Create, text_file(kind, text));
            assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
            revision(&reply)
        }

        fn delete(&self, kind: &str, name: &str, condition: Condition) -> Reply {
            self.send(Method::DELETE, &entry_path(kind, name), condition, None)
        }
    }

    fn entry_path(kind: &str, name: &str) -> String {
        format!("{LIBRARY_PATH}/{kind}/{name}")
    }

    /// The one file a write of `kind` sends, `SKILL.md` for a skill.
    fn text_file(kind: &str, text: &str) -> Value {
        let path = match kind {
            SKILLS => SKILL_FILE_NAME,
            _ => PLACEHOLDER_PATH,
        };
        json!([{ "path": path, "content": text }])
    }

    fn body(reply: &Reply) -> Value {
        serde_json::from_str(&reply.body).unwrap()
    }

    fn kind(reply: &Reply) -> Value {
        body(reply)[KIND_FIELD].clone()
    }

    fn revision(reply: &Reply) -> String {
        body(reply)[REVISION_FIELD].as_str().unwrap().to_owned()
    }

    fn names(listed: &Value) -> Vec<String> {
        listed
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap().to_owned())
            .collect()
    }

    fn write(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn a_list_names_the_nodes_own_the_hubs_and_the_builtin_entries() {
        install_all(&SkillPacks {
            pstack: true,
            ..SkillPacks::default()
        });
        let node = Node::start();
        write(
            node.config()
                .join(SKILLS)
                .join(SKILL_NAME)
                .join(SKILL_FILE_NAME),
            SKILL_TEXT,
        );
        write(
            node.hub()
                .join(SKILLS_DIR)
                .join(SKILL_NAME)
                .join(SKILL_FILE_NAME),
            SKILL_TEXT,
        );
        write(
            node.hub()
                .join(COMMANDS_DIR)
                .join(format!("{SKILL_NAME}.md")),
            COMMAND_TEXT,
        );
        write(
            node.hub().join(MANIFEST_FILE),
            &serde_json::to_string(&Manifest::new(
                HUB_NODE.to_owned(),
                vec![ManifestEntry {
                    id: HUB_ID.to_owned(),
                    kind: Kind::Skill,
                    name: SKILL_NAME.to_owned(),
                    revision: HUB_REVISION.to_owned(),
                    files: Vec::new(),
                }],
            ))
            .unwrap(),
        );

        let listed = node.list();

        let own = &listed[SKILLS]["own"][0];
        assert_eq!(own["scope"], OWN_SCOPE, "{listed}");
        assert_eq!(own["name"], SKILL_NAME);
        assert_eq!(own["description"], "Review the diff");
        assert_eq!(
            own["files"],
            json!([{ "path": SKILL_FILE_NAME, "size": SKILL_TEXT.len(), "executable": false, "binary": false }])
        );
        let hub = &listed[SKILLS]["hub"][0];
        assert_eq!(hub["scope"], HUB_SCOPE, "{listed}");
        assert_eq!(hub["name"], hub_name(SKILL_NAME));
        assert_eq!(hub["id"], HUB_ID);
        assert_eq!(hub["revision"], own["revision"]);
        assert_eq!(names(&listed[COMMANDS]["hub"]), [hub_name(SKILL_NAME)]);
        assert!(listed[COMMANDS]["hub"][0].get("id").is_none(), "{listed}");
        for (kind, builtin) in [
            (SKILLS, PSTACK_SKILL),
            (PROFILES, PSTACK_PROFILE),
            (COMMANDS, PSTACK_COMMAND),
        ] {
            assert!(
                listed[kind]["builtin"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|name| name == builtin),
                "{kind}: {listed}"
            );
        }
        assert_eq!(
            listed["directories"][SKILLS],
            json!({ "path": node.config().join(SKILLS), "exists": true, "compatibility": false })
        );
        assert_eq!(listed["directories"][PROFILES]["exists"], false);
    }

    #[test_case(SKILLS, SKILL_TEXT, "skills/review/SKILL.md" ; "skill")]
    #[test_case(PROFILES, PROFILE_TEXT, "system-prompts/review.md" ; "profile")]
    #[test_case(COMMANDS, COMMAND_TEXT, "commands/review.md" ; "command")]
    fn an_entry_is_created_replaced_and_deleted_at_its_revision(
        kind: &str,
        text: &str,
        on_disk: &str,
    ) {
        let node = Node::start();
        let file = || node.config().join(on_disk);

        let created = node.save(kind, SKILL_NAME, Condition::Create, text_file(kind, text));
        let again = node.save(kind, SKILL_NAME, Condition::Create, text_file(kind, text));

        assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
        let first = revision(&created);
        assert_eq!(created.headers[ETAG], format!("\"{first}\""));
        assert_eq!(fs::read_to_string(file()).unwrap(), text);
        assert_eq!(
            (again.status, kind_of_reply(&again)),
            (StatusCode::CONFLICT, EXISTS_KIND.to_owned())
        );
        let read = node.read(kind, SKILL_NAME);
        assert_eq!(read.status, StatusCode::OK, "{}", read.body);
        assert_eq!(read.headers[ETAG], format!("\"{first}\""));
        assert_eq!(body(&read)["files"][0]["content"], text);

        let changed = text
            .replace("one line", "two lines")
            .replace("Read", "Skim")
            .replace("Ship", "Send");
        let stale = node.save(
            kind,
            SKILL_NAME,
            Condition::At(STALE_REVISION.to_owned()),
            text_file(kind, &changed),
        );
        let replaced = node.save(
            kind,
            SKILL_NAME,
            Condition::At(first.clone()),
            text_file(kind, &changed),
        );

        assert_eq!(
            (stale.status, kind_of_reply(&stale)),
            (StatusCode::PRECONDITION_FAILED, STALE_KIND.to_owned())
        );
        assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.body);
        let second = revision(&replaced);
        assert_ne!(second, first);
        assert_eq!(fs::read_to_string(file()).unwrap(), changed);

        let stale_delete = node.delete(kind, SKILL_NAME, Condition::At(first));
        let deleted = node.delete(kind, SKILL_NAME, Condition::At(second));

        assert_eq!(
            stale_delete.status,
            StatusCode::PRECONDITION_FAILED,
            "{}",
            stale_delete.body
        );
        assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
        assert!(!file().exists());
        assert_eq!(node.read(kind, SKILL_NAME).status, StatusCode::NOT_FOUND);
    }

    fn kind_of_reply(reply: &Reply) -> String {
        kind(reply).as_str().unwrap_or_default().to_owned()
    }

    #[test_case(Method::PUT ; "replace")]
    #[test_case(Method::DELETE ; "delete")]
    fn a_change_without_a_revision_is_refused(method: Method) {
        let node = Node::start();
        node.create(SKILLS, SKILL_NAME, SKILL_TEXT);

        let reply = node.send(
            method,
            &entry_path(SKILLS, SKILL_NAME),
            Condition::Nothing,
            Some(json!({ "files": text_file(SKILLS, OTHER_SKILL_TEXT) })),
        );

        assert_eq!(
            reply.status,
            StatusCode::PRECONDITION_REQUIRED,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), REVISION_REQUIRED_KIND);
    }

    #[test]
    fn a_write_tells_every_listener_at_once() {
        let node = Node::start();
        let (heard, changes) = flume::unbounded();
        let _listener = listen(move |_| {
            let _ = heard.send(());
        });

        node.create(COMMANDS, SKILL_NAME, COMMAND_TEXT);

        changes.try_recv().expect(NOT_HEARD);
    }

    #[cfg(unix)]
    #[test]
    fn a_skill_keeps_its_executable_bit_and_binary_files() {
        let node = Node::start();
        let files = json!([
            { "path": SKILL_FILE_NAME, "content": SKILL_TEXT },
            { "path": SCRIPT_PATH, "content": SCRIPT_TEXT, "executable": true },
            { "path": IMAGE_PATH, "content": STANDARD.encode(IMAGE), "binary": true },
        ]);

        let created = node.save(SKILLS, SKILL_NAME, Condition::Create, files);

        assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
        let skill = node.config().join(SKILLS).join(SKILL_NAME);
        let mode = fs::metadata(skill.join(SCRIPT_PATH))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o100, 0, "{mode:o}");
        assert_eq!(fs::read(skill.join(IMAGE_PATH)).unwrap(), IMAGE);
        let read = body(&node.read(SKILLS, SKILL_NAME));
        assert_eq!(read[REVISION_FIELD].as_str().unwrap(), revision(&created));
        assert_eq!(
            read["files"],
            json!([
                { "path": SKILL_FILE_NAME, "size": SKILL_TEXT.len(), "executable": false, "binary": false, "content": SKILL_TEXT },
                { "path": IMAGE_PATH, "size": IMAGE.len(), "executable": false, "binary": true, "content": STANDARD.encode(IMAGE) },
                { "path": SCRIPT_PATH, "size": SCRIPT_TEXT.len(), "executable": true, "binary": false, "content": SCRIPT_TEXT },
            ])
        );
    }

    #[test_case("../escape" ; "parent")]
    #[test_case("/tmp/escape" ; "absolute")]
    #[test_case("scripts//run.sh" ; "empty_segment")]
    #[test_case("scripts/../../escape" ; "climbs_out")]
    fn a_path_outside_the_skill_writes_nothing(path: &str) {
        let node = Node::start();
        let files = json!([
            { "path": SKILL_FILE_NAME, "content": SKILL_TEXT },
            { "path": path, "content": SCRIPT_TEXT },
        ]);

        let reply = node.save(SKILLS, SKILL_NAME, Condition::Create, files);

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), INVALID_PATH_KIND);
        assert!(!node.config().join(SKILLS).exists());
    }

    #[test_case(SKILLS, "../escape" ; "skill_parent")]
    #[test_case(SKILLS, ".hidden" ; "skill_hidden")]
    #[test_case(PROFILES, "builtin" ; "reserved_profile")]
    #[test_case(PROFILES, "has.dot" ; "profile_with_a_dot")]
    #[test_case(COMMANDS, "a:b" ; "command_with_a_colon")]
    fn an_unsafe_name_is_refused(kind_segment: &str, name: &str) {
        let node = Node::start();

        let reply = node.save(
            kind_segment,
            &name.replace('/', "%2F"),
            Condition::Create,
            text_file(kind_segment, SKILL_TEXT),
        );

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), INVALID_NAME_KIND);
    }

    #[test]
    fn a_hub_entry_is_never_written() {
        let node = Node::start();

        let reply = node.save(
            SKILLS,
            &hub_name(SKILL_NAME),
            Condition::Create,
            text_file(SKILLS, SKILL_TEXT),
        );

        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
        assert_eq!(kind(&reply), HUB_ENTRY_KIND);
        assert!(!node.hub().exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_skill_is_listed_but_never_read_or_changed() {
        let node = Node::start();
        let elsewhere = node.root().join(RENAMED);
        write(elsewhere.join(SKILL_FILE_NAME), SKILL_TEXT);
        let skills = node.config().join(SKILLS);
        fs::create_dir_all(&skills).unwrap();
        symlink(&elsewhere, skills.join(SKILL_NAME)).unwrap();

        let listed = node.list();
        let entry = &listed[SKILLS]["own"][0];
        let revision = entry[REVISION_FIELD].as_str().unwrap().to_owned();
        let read = node.read(SKILLS, SKILL_NAME);
        let replaced = node.save(
            SKILLS,
            SKILL_NAME,
            Condition::At(revision.clone()),
            text_file(SKILLS, OTHER_SKILL_TEXT),
        );
        let deleted = node.delete(SKILLS, SKILL_NAME, Condition::At(revision));

        assert_eq!(entry["symlink"], true, "{listed}");
        for reply in [&read, &replaced, &deleted] {
            assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
            assert_eq!(kind(reply), SYMLINK_KIND);
        }
        assert_eq!(
            fs::read_to_string(elsewhere.join(SKILL_FILE_NAME)).unwrap(),
            SKILL_TEXT
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_inside_a_skill_is_never_followed() {
        let node = Node::start();
        let secret = node.root().join(RENAMED);
        write(secret.clone(), SCRIPT_TEXT);
        let skill = node.config().join(SKILLS).join(SKILL_NAME);
        write(skill.join(SKILL_FILE_NAME), SKILL_TEXT);
        symlink(&secret, skill.join(SCRIPT_PATH.replace('/', "-"))).unwrap();

        let read = node.read(SKILLS, SKILL_NAME);

        assert_eq!(read.status, StatusCode::CONFLICT, "{}", read.body);
        assert!(!read.body.contains(SCRIPT_TEXT.trim()), "{}", read.body);
    }

    #[test]
    fn too_many_files_are_refused() {
        let node = Node::start();
        let mut files = vec![json!({ "path": SKILL_FILE_NAME, "content": SKILL_TEXT })];
        files.extend(
            (0..MAX_SKILL_FILES)
                .map(|index| json!({ "path": format!("f{index}"), "content": "x" })),
        );

        let reply = node.save(SKILLS, SKILL_NAME, Condition::Create, Value::Array(files));

        assert_eq!(
            reply.status,
            StatusCode::PAYLOAD_TOO_LARGE,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), TOO_LARGE_KIND);
    }

    #[test_case(SKILLS, MAX_SKILL_BYTES ; "skill")]
    #[test_case(PROFILES, MAX_PROFILE_BYTES as u64 ; "profile")]
    #[test_case(COMMANDS, MAX_COMMAND_BYTES ; "command")]
    fn an_entry_past_its_limit_is_refused(kind_segment: &str, limit: u64) {
        let node = Node::start();
        let text = format!("{SKILL_TEXT}{}", "x".repeat(limit as usize));

        let reply = node.save(
            kind_segment,
            SKILL_NAME,
            Condition::Create,
            text_file(kind_segment, &text),
        );

        assert_eq!(
            reply.status,
            StatusCode::PAYLOAD_TOO_LARGE,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), TOO_LARGE_KIND);
    }

    #[test]
    fn a_profile_that_would_not_load_is_never_saved() {
        let node = Node::start();

        let reply = node.save(
            PROFILES,
            SKILL_NAME,
            Condition::Create,
            text_file(PROFILES, BROKEN_PROFILE),
        );

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), INVALID_PROFILE_KIND);
        assert!(
            body(&reply)["error"].as_str().unwrap().contains("layout"),
            "{}",
            reply.body
        );
        assert!(!node.config().join("system-prompts").exists());
    }

    #[test_case(SKILLS, "---\ndescription: only a header\n---\n" ; "skill_without_a_body")]
    #[test_case(COMMANDS, "---\ndescription: only a header\n---\n" ; "command_without_a_body")]
    fn an_entry_its_loader_would_skip_is_refused(kind_segment: &str, text: &str) {
        let node = Node::start();

        let reply = node.save(
            kind_segment,
            SKILL_NAME,
            Condition::Create,
            text_file(kind_segment, text),
        );

        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        assert_eq!(kind(&reply), INVALID_ENTRY_KIND);
    }

    #[test]
    fn a_skill_goes_to_the_compatibility_directory_the_sessions_read() {
        let node = Node::start();
        let claude = node.home().join(CLAUDE_SKILLS);
        fs::create_dir_all(&claude).unwrap();

        node.create(SKILLS, SKILL_NAME, SKILL_TEXT);

        assert_eq!(
            fs::read_to_string(claude.join(SKILL_NAME).join(SKILL_FILE_NAME)).unwrap(),
            SKILL_TEXT
        );
        assert!(!node.config().join(SKILLS).exists());
        assert_eq!(
            node.list()["directories"][SKILLS],
            json!({ "path": claude, "exists": true, "compatibility": true })
        );
    }

    #[test]
    fn a_first_skill_creates_the_caudra_directory_when_none_exists() {
        let node = Node::start();
        let before = node.list()["directories"][SKILLS].clone();

        node.create(SKILLS, SKILL_NAME, SKILL_TEXT);

        assert_eq!(
            before,
            json!({ "path": node.config().join(SKILLS), "exists": false, "compatibility": false })
        );
        assert!(
            node.config()
                .join(SKILLS)
                .join(SKILL_NAME)
                .join(SKILL_FILE_NAME)
                .is_file()
        );
    }

    #[test_case(SKILLS, SKILL_TEXT ; "skill")]
    #[test_case(PROFILES, PROFILE_TEXT ; "profile")]
    fn a_replace_renames_only_to_a_free_name(kind_segment: &str, text: &str) {
        let node = Node::start();
        let first = node.create(kind_segment, SKILL_NAME, text);
        let other = node.create(kind_segment, RENAMED, text);

        let taken = node.save_body(
            kind_segment,
            SKILL_NAME,
            Condition::At(first.clone()),
            json!({ "files": text_file(kind_segment, text), "rename": RENAMED }),
        );
        node.delete(kind_segment, RENAMED, Condition::At(other));
        let renamed = node.save_body(
            kind_segment,
            SKILL_NAME,
            Condition::At(first),
            json!({ "files": text_file(kind_segment, text), "rename": RENAMED }),
        );

        assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);
        assert_eq!(kind(&taken), EXISTS_KIND);
        assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
        assert_eq!(body(&renamed)["name"], RENAMED);
        assert_eq!(names(&node.list()[kind_segment]["own"]), [RENAMED]);
    }
}
