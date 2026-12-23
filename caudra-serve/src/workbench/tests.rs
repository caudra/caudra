use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read};
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use caudra_config::CodeIntelConfig;
use caudra_diff::diff_untimed;
use caudra_diff::wire::Structure;
use caudra_files::fs::confined::{self, EntryKind, MAX_FILE_BYTES};
use caudra_files::scm::graph::{GraphLayout, GraphRow, Lane, LaneColor, RowKind};
use caudra_files::scm::ops::{
    BRANCH_EXISTS, CURRENT_BRANCH, DEEPEN_EXCLUSIVE, DETACHED, FETCH_ALL_EXCLUSIVE,
    FULL_HEAD_REQUIRED, GitOutput, IN_PROGRESS, INVALID_BRANCH, INVALID_ID, INVALID_MERGE_NAME,
    INVALID_REFSPEC, INVALID_REMOTE, INVALID_TAG, INVALID_URL, MERGE_CONFLICTS, MESSAGE_REQUIRED,
    NO_REMOTE, NO_SUCH_STASH, NO_SUCH_TAG, NOT_SHALLOW, NOTHING_IN_PROGRESS, NOTHING_STAGED,
    NOTHING_TRACKED, OTHER_IN_PROGRESS, REMOTE_TAKEN, ROOT_COMMIT, STALE_HEAD, STASH_CHANGED,
    STASH_EXCLUSIVE, UNCOMMITTED_AFTER, UNCOMMITTED_BEFORE, UNMERGED, UNRESOLVED, Undone,
};
use caudra_files::scm::repo::{
    BaseState, BranchState, BranchStates, Commit, Divergence, GraphPage, HistoryCommit,
    HistoryPage, LineStats, Operation, Ref, RefKind, RefTarget, Refs, SEPARATE_REPOSITORY, Stash,
    Upstream,
};
use caudra_storage::id::SessionId;
use caudra_storage::origin_spool::{OriginSpool, SpoolEvent};
use caudra_storage::sessions::{Session, SessionDatabase, SessionLease};
use futures_util::{SinkExt, StreamExt};
use http::header::{
    ACCEPT_ENCODING, ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_ENCODING,
    CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, IF_NONE_MATCH, RANGE, REFERRER_POLICY,
};
use http::{HeaderName, HeaderValue, Method, Request, StatusCode};
use serde_json::value::to_raw_value;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::net::TcpStream;
use tokio::runtime::Builder;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::{Error as SocketError, Message, client::IntoClientRequest};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use url::form_urlencoded;

use super::caudra::{Kind, Mount, MountsReply};
use super::files::{DIRECTORY_CONTENTS, HashReply, TreeEntry, TreeReply, WEAK_PREFIX, hash};
use super::git::{
    BinarySide, BinarySides, CommitDetail, CommitFile, CommitOriginReply, DiffReply, GRAPH_RANGE,
    GraphReply, HIDDEN_REMOTES, MAX_GRAPH_PAGE, MAX_TEMPLATE_PATHS, NO_SIDE, NO_TEXT_DIFF,
    ORIGINS_RANGE, OriginsReply, PATHS_REQUIRED, REF_REQUIRED, RangeReply, RefsReply, RemoteRef,
    StashesReply, StatusEntry, StatusReply, TEMPLATE_PATHS,
};
#[cfg(unix)]
use super::replace::BUSY;
use super::replace::{MAX_PREVIEW_BYTES, MAX_PREVIEW_MATCHES};
use super::streams::{Output, PROTOCOL};
use super::{ErrorReply, MERGE_CONFLICTS_REASON, NOT_FOUND};
use crate::compression::COMPRESSIBLE_ROUTE;
use crate::media::{self, PLAYBACK_CACHE};
use crate::node::{SELF_FRAME_PREFIX, SELF_PREFIX};
use crate::projects::{PROJECTS_PATH, Projects};
use crate::removals::{Access, Removals};
use crate::routes::NO_REFERRER;
use crate::sessions::tests::Message as TranscriptMessage;
use crate::test_server::{RawReply, Reply, TestServer, gunzip, projects_of, self_path};
use crate::{Limits, SERVE_LIMITS};

mod board;
mod caudra;
mod compare;
mod conflict;
mod drawings;
#[cfg(debug_assertions)]
mod graphs;
mod hunk;
mod intel;
mod merge;
mod overview;
mod page;
#[cfg(debug_assertions)]
mod pdfs;
mod preview;
#[cfg(debug_assertions)]
mod sheets;
#[cfg(debug_assertions)]
mod typst;
mod upload;
mod write_bytes;

const FILE: &str = "hello.txt";
const CLONE: &str = "clone";
const CLONE_FILE: &str = "clone/inside.txt";
const ORIGINAL: &str = "hello workbench\n";
const CHANGED: &str = "edited workbench\n";
const HOOK_MESSAGE: &str = "hook rejected this commit";
const GIT_FAILED: &str = "fixture git command failed";
const SOCKET_DEADLINE: Duration = Duration::from_secs(10);
const NO_CONFIG: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };
#[cfg(unix)]
const EXECUTABLE: u32 = 0o755;
const FIXTURE_PATH: &str = "web/src/workbench/fixtures/golden.json";
/// When set, a fixture test writes its fixture rather than checking it.
const UPDATE_FIXTURES: &str = "UPDATE_WORKBENCH_FIXTURES";
const CLOSED_SOCKET: &str = "The workbench socket did not close";
const REFUSED_SOCKET: &str = "The workbench socket was not refused";
const LINK: &str = "linked.txt";
const NESTED_FILE: &str = "new-directory/nested.txt";
/// One more path than one frame of the git engine carries the blobs of.
const DISCARD_PATHS: usize = 5;
const NEW_FILE: &str = "new.txt";
const NESTED_NEW_FILE: &str = "fresh/deeper/new.txt";
const SOURCE_DIR: &str = "web";
const BUILT_DIR: &str = "dist";
const BINARY: &[u8] = b"binary\0contents";
const AFTER_NUL: &[u8] = b"binary\0contentz";
const AFTER_NUL_DIFFERS_AT: u64 = 14;
const IMAGE: &str = "image.png";
const IMAGE_NOTES: &str = "image.png.caudra.json";
const MOVED_IMAGE: &str = "shots/shot.png";
const MOVED_NOTES: &str = "shots/shot.png.caudra.json";
const NOTES: &str = "{\"notes\": []}";
const RENAMED_IMAGE: &str = "renamed.png";
const RENAMED_NOTES: &str = "renamed.png.caudra.json";
#[cfg(unix)]
const LINKED_NOTES: &str = "linked.json";
const RENAME_ROUTE: &str = "rename";
const COPY_ROUTE: &str = "copy";
const DELETE_ROUTE: &str = "delete";
const GITATTRIBUTES: &str = ".gitattributes";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
const OTHER_PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDX";
const GROWN_PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0";
const PNG_DIFFERS_AT: u64 = 15;
const PNG_TYPE: &str = "image/png";
const OCTET_STREAM: &str = "application/octet-stream";
const SANDBOX: &str = "sandbox; default-src 'none'";
const BYTE_RANGES: &str = "bytes";
const REPLACE_FIXTURE: &str = "web/src/workbench/fixtures/replace.json";
const REPLACE_TEXT: &str = "hello hello\r\nπ hello\n";
const REPLACE_AFTER: &str = "edited edited\r\nπ edited\n";
const REPLACE_BINARY: &str = "binary.bin";
const REPLACE_LARGE: &str = "large.txt";
const REPLACE_STALE: &str = "stale.txt";
const REPLACE_MISSING: &str = "missing.txt";
const CLIP: &str = "clip.mp4";
const OTHER_CLIP: &str = "other.mp4";
const CLIP_BYTES: &[u8] = b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom";
const VIDEO_TYPE: &str = "video/mp4";
const IGNORED_FILE: &str = "ignored.txt";
const PLAY_TICKET: &str = "play-ticket";
const SVG_FRAME_TICKET: &str = "svg-frame-ticket";
const DOWNLOAD_TICKET: &str = "download-ticket";
const ZIP_TYPE: &str = "application/zip";
const BUILT_FILE: &str = "dist/out.js";
const NESTED_DIR: &str = "new-directory";
const GITIGNORE: &str = ".gitignore";
const DIAGRAM: &str = "diagram.svg";
const MAIN: &str = "main";
const ORIGIN: &str = "origin";
const ORIGIN_MAIN: &str = "origin/main";
const FEATURE: &str = "feature";
const FROM_INITIAL: &str = "from-initial";
const FROM_TAG: &str = "from-tag";
const FROM_BRANCH: &str = "from-branch";
const OPTION: &str = "--orphan";
const INITIAL: &str = "initial";
const SECOND: &str = "second";
const AMENDED: &str = "reworded";
const TWO_LINES: &str = "edited workbench\nmore\n";
const THEIRS: &str = "theirs\n";
const TAG: &str = "v1.0";
const TAG_MESSAGE: &str = "first release";
const STASH_MESSAGE: &str = "halfway through";
const UNTRACKED: &str = "new.txt";
const RENAMED: &str = "renamed.txt";
const SHORT_ID: usize = 7;
const SHA_LENGTH: usize = 40;
const UNKNOWN_ID: &str = "f";
const HOSTED_REMOTE: &str = "git@example.com:team/repo.git";
const HOSTED_HOST: &str = "example.com";
const HOSTED_PATH: &str = "team/repo";
const HOSTED_COMMITS: &str = "https://example.com/team/repo/commit/";
const HOSTED_PORT_REMOTE: &str = "https://example.com:3443/team/repo.git";
const HOSTED_PORT_HOST: &str = "example.com:3443";
const MERGE_DID_NOT_CONFLICT: &str = "the fixture merge was meant to stop on a conflict";
const CACHE_STABLE: &str = "a repeated diff must send the same structure";
const UNDO_NOT_WARNED: &str = "undoing a pushed commit must say it was pushed";
const CHANGE_REQUEST: &str = "pull request #3";
const CHANGE_REQUEST_HEAD: &str = "refs/pull/3/head";
const CHANGE_REQUEST_BRANCH: &str = "pr/3-fix-retry";
const TEMPLATE_FILE: &str = "PULL_REQUEST_TEMPLATE.md";
const TEMPLATE_DIRECTORY: &str = ".github/PULL_REQUEST_TEMPLATE";
const PREFERRED_TEMPLATE: &str = "feature.md";
const OTHER_TEMPLATE: &str = "bug.md";
/// Reached only through the `insteadOf` a test sets up.
const PUBLISHED_URL: &str = "https://example.invalid/team/repo.git";
const OTHER_PUBLISHED_URL: &str = "https://example.invalid/team/other.git";
const ORIGIN_SESSION: [u8; 16] = [1; 16];
const ORIGIN_TITLE: &str = "Fix the retry loop";
const ORIGIN_CWD: &str = "/work/repo";
const MODEL: &str = "test/model";
const GIT_DIR: &str = ".git";
const GZIP: &str = "gzip";
const GZIP_REFUSED: &str = "gzip;q=0";
const LISTED: &str = "listed-with-a-name-long-enough-to-add-up";
/// Files whose quick-open list outgrows the kibibyte the node gzips from.
const MANY_LISTED: usize = 40;
/// Bytes of a file well past that kibibyte.
const LARGE_FILE_BYTES: usize = 4096;
const STYLED_SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"><style>rect{fill:red}</style><rect style=\"stroke:blue\" width=\"4\" height=\"4\"/></svg>";
const MERGE_OPERATION: &str = "merge";
const PICK_OPERATION: &str = "cherry_pick";

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Fixture {
    root: TempDir,
    server: TestServer,
    token: String,
    id: String,
    removals: Arc<Removals>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_code_intel(CodeIntelConfig::default())
    }

    fn with_code_intel(config: CodeIntelConfig) -> Self {
        Self::configured(move |projects| projects.with_code_intel(config))
    }

    /// A git project holding the fixture file, served by projects `adjust` sets up.
    fn configured(adjust: impl FnOnce(Projects) -> Projects + Send + 'static) -> Self {
        Self::configured_within(SERVE_LIMITS, adjust)
    }

    /// [`Fixture::configured`], on connections that last as `limits` says.
    fn configured_within(
        limits: Limits,
        adjust: impl FnOnce(Projects) -> Projects + Send + 'static,
    ) -> Self {
        let root = TempDir::new().unwrap();
        git(root.path(), &["init", "-b", MAIN]);
        for (key, value) in [
            ("user.name", "Workbench Test"),
            ("user.email", "test@example.invalid"),
            ("commit.gpgSign", "false"),
        ] {
            git(root.path(), &["config", key, value]);
        }
        git(
            root.path(),
            &[
                "config",
                "core.hooksPath",
                root.path().join(".git/hooks").to_str().unwrap(),
            ],
        );
        fs::write(root.path().join(FILE), ORIGINAL).unwrap();
        git(root.path(), &["add", FILE]);
        git(root.path(), &["commit", "-m", INITIAL]);
        Self::serving(root, limits, adjust)
    }

    /// A project outside git holding the fixture file, browsed by its id.
    fn outside_git() -> Self {
        let root = TempDir::new().unwrap();
        fs::write(root.path().join(FILE), ORIGINAL).unwrap();
        Self::serving(root, SERVE_LIMITS, |projects| projects)
    }

    fn serving(
        root: TempDir,
        limits: Limits,
        adjust: impl FnOnce(Projects) -> Projects + Send + 'static,
    ) -> Self {
        let (sender, receiver) = mpsc::channel();
        let server = TestServer::start_with_projects(limits, move |state| {
            let projects = adjust(projects_of(state));
            sender.send(projects.removals()).unwrap();
            projects
        });
        let removals = receiver.recv().unwrap();
        let token = server.device_token();
        let reply = server.send(Method::POST, &self_path(PROJECTS_PATH), |request| {
            request
                .bearer_auth(&token)
                .json(&json!({"path": root.path()}))
        });
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        let project: Value = serde_json::from_str(&reply.body).unwrap();
        let id = project["worktrees"][0]["id"]
            .as_str()
            .or(project["id"].as_str())
            .unwrap()
            .to_owned();
        Self {
            root,
            server,
            token,
            id,
            removals,
        }
    }

    fn url(&self, suffix: &str) -> String {
        format!("{SELF_PREFIX}/worktrees/{}/{suffix}", self.id)
    }

    fn frame_url(&self, suffix: &str) -> String {
        format!("{SELF_FRAME_PREFIX}/worktrees/{}/{suffix}", self.id)
    }

    fn get(&self, suffix: &str) -> Reply {
        self.server.send(Method::GET, &self.url(suffix), |request| {
            request.bearer_auth(&self.token)
        })
    }

    fn post(&self, suffix: &str, body: Value) -> Reply {
        self.server
            .send(Method::POST, &self.url(suffix), |request| {
                request.bearer_auth(&self.token).json(&body)
            })
    }

    fn json(&self, suffix: &str) -> Value {
        let reply = self.get(suffix);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn ok(&self, suffix: &str, body: Value) -> Value {
        let reply = self.post(suffix, body);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn refused(&self, suffix: &str, body: Value, status: StatusCode, message: &str) {
        let reply = self.post(suffix, body);
        assert_eq!(reply.status, status, "{}", reply.body);
        assert!(reply.body.contains(message), "{}", reply.body);
    }

    fn refused_read(&self, suffix: &str, message: &str) {
        let reply = self.get(suffix);
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
        assert!(reply.body.contains(message), "{}", reply.body);
    }

    fn head(&self) -> String {
        git(self.root.path(), &["rev-parse", "HEAD"])
            .trim()
            .to_owned()
    }

    fn read_file(&self) -> String {
        fs::read_to_string(self.root.path().join(FILE)).unwrap()
    }

    /// Commits `contents` as the fixture file and returns the new commit.
    fn commit_file(&self, contents: &str, message: &str) -> String {
        fs::write(self.root.path().join(FILE), contents).unwrap();
        git(self.root.path(), &["commit", "-qam", message]);
        self.head()
    }

    /// Adds an empty bare repository as `origin`, which the caller keeps.
    fn with_origin(&self) -> TempDir {
        let remote = TempDir::new().unwrap();
        git(remote.path(), &["init", "-q", "--bare", "-b", MAIN]);
        git(
            self.root.path(),
            &["remote", "add", ORIGIN, remote.path().to_str().unwrap()],
        );
        remote
    }

    fn upstream_is(&self, ahead: usize, behind: usize) {
        let upstream = &self.json("git/refs")["upstream"];
        assert_eq!(
            (upstream["ahead"].as_u64(), upstream["behind"].as_u64()),
            (Some(ahead as u64), Some(behind as u64)),
            "{upstream}"
        );
    }

    /// `suffix` as a page that accepts `accept` receives it, the body as
    /// the node encoded it.
    fn send_raw(&self, method: Method, suffix: &str, accept: Option<&str>) -> RawReply {
        self.server.send_raw(
            Some(self.server.origin()),
            method,
            &self.url(suffix),
            |request| {
                let request = request.bearer_auth(&self.token);
                match accept {
                    Some(accept) => request.header(ACCEPT_ENCODING, accept),
                    None => request,
                }
            },
        )
    }

    fn ticket(&self, stream: &str) -> String {
        let reply = self.post(&format!("{stream}/ticket"), json!({}));
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str::<Value>(&reply.body).unwrap()["ticket"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", NO_CONFIG)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{GIT_FAILED}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test_case("tree"; "tree")]
#[test_case("read?path=hello.txt"; "read")]
#[test_case("sheet?path=hello.txt"; "sheet")]
#[test_case("quick-open?q=hello"; "quick_open")]
#[test_case("git/status"; "status")]
#[test_case("git/graph"; "graph")]
#[test_case("git/origins?commits=abcd"; "origins")]
#[test_case("git/diff?path=hello.txt"; "diff")]
#[test_case("git/blob?path=hello.txt&side=old"; "blob")]
#[test_case("git/summary?path=flow.excalidraw"; "summary")]
#[test_case("git/refs"; "refs")]
#[test_case("git/stashes"; "stashes")]
#[test_case("git/commit?id=abcd"; "commit_detail")]
#[test_case("git/compare?base=main"; "compare")]
#[test_case("git/mergeability?base=abcd&head=abcd"; "mergeability")]
#[test_case("git/compare/conflict?base=abcd&head=abcd&path=hello.txt"; "compare_conflict")]
#[test_case("board"; "board")]
fn endpoints_require_a_credential(suffix: &str) {
    let fixture = Fixture::new();
    let reply = fixture
        .server
        .send(Method::GET, &fixture.url(suffix), |request| request);
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[test_case("git/merge"; "merge")]
#[test_case("git/abort"; "abort")]
fn git_commands_require_a_credential(suffix: &str) {
    let fixture = Fixture::new();
    let reply = fixture
        .server
        .send(Method::POST, &fixture.url(suffix), |request| {
            request.json(&json!({}))
        });
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[test_case("../secret"; "parent")]
#[test_case("/etc/passwd"; "absolute")]
#[test_case(".git/config"; "git")]
#[test_case("dir/../hello.txt"; "interior_parent")]
#[test_case("C:\\Windows\\system.ini"; "windows_absolute")]
fn files_refuse_unconfined_paths(path: &str) {
    let fixture = Fixture::new();
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("path", path)
        .finish();
    let reply = fixture.get(&format!("read?{query}"));
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    let from = form_urlencoded::Serializer::new(String::new())
        .append_pair("path", FILE)
        .append_pair("from", path)
        .finish();
    for blob in [
        format!("git/blob?{query}&side=new"),
        format!("git/blob?{from}&side=old"),
    ] {
        let reply = fixture.get(&blob);
        assert_eq!(
            reply.status,
            StatusCode::FORBIDDEN,
            "{blob}: {}",
            reply.body
        );
    }
    assert_eq!(
        fixture.post("create", json!({"path": path})).status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(fixture.post("write", json!({"path": path, "contents": CHANGED, "expected_hash": hash(ORIGINAL.as_bytes())})).status, StatusCode::FORBIDDEN);
    assert_eq!(
        fixture.post("delete", json!({"path": path})).status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fixture
            .post("rename", json!({"from": FILE, "to": path}))
            .status,
        StatusCode::FORBIDDEN
    );
    for action in ["stage", "unstage", "discard"] {
        assert_eq!(
            fixture
                .post(&format!("git/{action}"), json!({"paths": [path]}))
                .status,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(FILE)).unwrap(),
        ORIGINAL
    );
}

#[cfg(unix)]
#[test_case(false; "file_link")]
#[test_case(true; "directory_link")]
fn symlink_escape_is_refused(directory: bool) {
    let fixture = Fixture::new();
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join(FILE), ORIGINAL).unwrap();
    let target = if directory {
        outside.path().to_owned()
    } else {
        outside.path().join(FILE)
    };
    symlink(target, fixture.root.path().join("link")).unwrap();
    let path = if directory { "link/hello.txt" } else { "link" };
    assert_eq!(
        fixture.get(&format!("read?path={path}")).status,
        StatusCode::FORBIDDEN
    );
    for action in ["stage", "discard"] {
        assert_eq!(
            fixture
                .post(&format!("git/{action}"), json!({"paths": [path]}))
                .status,
            if directory {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::NO_CONTENT
            }
        );
    }
    assert_eq!(
        fs::read_to_string(outside.path().join(FILE)).unwrap(),
        ORIGINAL
    );
    let tree = fixture.json("tree");
    assert!(
        tree["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == "link"
                && entry["symlink"] == true
                && entry["kind"] == "unknown")
    );
}

#[cfg(unix)]
#[test_case(false; "file_link")]
#[test_case(true; "directory_link")]
fn in_root_links_read_and_write_targets_but_delete_only_the_link(directory: bool) {
    let fixture = Fixture::new();
    fs::create_dir(fixture.root.path().join("src")).unwrap();
    fs::write(fixture.root.path().join("src/file.txt"), ORIGINAL).unwrap();
    let target = if directory { "src" } else { "src/file.txt" };
    symlink(target, fixture.root.path().join("link")).unwrap();
    let path = if directory { "link/file.txt" } else { "link" };
    assert_eq!(fixture.get(&format!("read?path={path}")).body, ORIGINAL);
    assert_eq!(fixture.post("write", json!({"path": path, "contents": CHANGED, "expected_hash": hash(ORIGINAL.as_bytes())})).status, StatusCode::OK);
    assert_eq!(
        fs::read_to_string(fixture.root.path().join("src/file.txt")).unwrap(),
        CHANGED
    );
    let tree = fixture.json("tree");
    let entry = tree["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["path"] == "link")
        .unwrap();
    assert_eq!(entry["symlink"], true);
    assert_eq!(entry["kind"], if directory { "directory" } else { "file" });
    assert_eq!(
        fixture
            .post("rename", json!({"from": "link", "to": "renamed-link"}))
            .status,
        StatusCode::NO_CONTENT
    );
    assert!(
        fs::symlink_metadata(fixture.root.path().join("renamed-link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fixture
            .post("delete", json!({"path": "renamed-link"}))
            .status,
        StatusCode::NO_CONTENT
    );
    assert!(!fixture.root.path().join("renamed-link").exists());
    assert_eq!(
        fs::read_to_string(fixture.root.path().join("src/file.txt")).unwrap(),
        CHANGED
    );
}

#[test_case(false; "into_a_free_place")]
#[test_case(true; "beside_notes_already_there")]
fn a_renamed_file_takes_its_notes_along_unless_notes_are_in_the_way(occupied: bool) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    fs::create_dir(root.join(MOVED_IMAGE).parent().unwrap()).unwrap();
    fs::write(root.join(IMAGE), ORIGINAL).unwrap();
    fs::write(root.join(IMAGE_NOTES), NOTES).unwrap();
    if occupied {
        fs::write(root.join(MOVED_NOTES), CHANGED).unwrap();
    }

    let reply = fixture.post("rename", json!({"from": IMAGE, "to": MOVED_IMAGE}));

    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    assert_eq!(
        fs::read_to_string(root.join(MOVED_IMAGE)).unwrap(),
        ORIGINAL
    );
    assert_eq!(root.join(IMAGE_NOTES).exists(), occupied);
    assert_eq!(
        fs::read_to_string(root.join(MOVED_NOTES)).unwrap(),
        if occupied { CHANGED } else { NOTES }
    );
}

#[test_case(RENAME_ROUTE, true, true; "moved_with_notes_over_notes")]
#[test_case(RENAME_ROUTE, true, false; "moved_with_notes_over_a_file_without")]
#[test_case(RENAME_ROUTE, false, true; "moved_without_notes_over_notes")]
#[test_case(COPY_ROUTE, true, true; "copied_with_notes_over_notes")]
#[test_case(COPY_ROUTE, true, false; "copied_with_notes_over_a_file_without")]
#[test_case(COPY_ROUTE, false, true; "copied_without_notes_over_notes")]
fn a_replaced_file_goes_with_its_notes_and_only_when_asked(
    route: &str,
    noted: bool,
    replaced_noted: bool,
) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    fs::write(root.join(IMAGE), CHANGED).unwrap();
    fs::write(root.join(RENAMED_IMAGE), ORIGINAL).unwrap();
    if noted {
        fs::write(root.join(IMAGE_NOTES), NOTES).unwrap();
    }
    if replaced_noted {
        fs::write(root.join(RENAMED_NOTES), ORIGINAL).unwrap();
    }

    let refused = fixture.post(route, json!({"from": IMAGE, "to": RENAMED_IMAGE}));

    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(
        fs::read_to_string(root.join(RENAMED_IMAGE)).unwrap(),
        ORIGINAL
    );
    assert_eq!(root.join(RENAMED_NOTES).exists(), replaced_noted);

    let reply = fixture.post(
        route,
        json!({"from": IMAGE, "to": RENAMED_IMAGE, "replace": true}),
    );

    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    assert_eq!(
        fs::read_to_string(root.join(RENAMED_IMAGE)).unwrap(),
        CHANGED
    );
    assert_eq!(
        fs::read_to_string(root.join(RENAMED_NOTES)).ok().as_deref(),
        noted.then_some(NOTES)
    );
    let copied = route == COPY_ROUTE;
    assert_eq!(root.join(IMAGE).exists(), copied);
    assert_eq!(root.join(IMAGE_NOTES).exists(), copied && noted);
}

#[test_case(RENAME_ROUTE; "moved")]
#[test_case(COPY_ROUTE; "copied")]
fn a_folder_never_goes_into_itself(route: &str) {
    let fixture = Fixture::new();
    fs::create_dir(fixture.root.path().join("src")).unwrap();
    let reply = fixture.post(route, json!({"from": "src", "to": "src/src"}));
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
}

#[test_case(true; "with_notes")]
#[test_case(false; "without_notes")]
fn a_deleted_file_takes_its_notes_along(notes: bool) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    fs::write(root.join(IMAGE), ORIGINAL).unwrap();
    if notes {
        fs::write(root.join(IMAGE_NOTES), NOTES).unwrap();
    }

    let reply = fixture.post("delete", json!({"path": IMAGE}));

    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    assert!(!root.join(IMAGE).exists());
    assert!(!root.join(IMAGE_NOTES).exists());
}

/// What stands at [`IMAGE`] and where its notes would be, when the notes must stay put.
#[derive(Clone, Copy)]
enum NotNotes {
    /// A folder named like the notes on a file.
    NotesFolder,
    /// A link named like the notes on a file.
    #[cfg(unix)]
    NotesLink,
    /// A folder named like a file with notes.
    Folder,
}

impl NotNotes {
    fn lay_out(self, root: &Path) {
        match self {
            Self::Folder => fs::create_dir(root.join(IMAGE)).unwrap(),
            _ => fs::write(root.join(IMAGE), ORIGINAL).unwrap(),
        }
        match self {
            Self::NotesFolder => fs::create_dir(root.join(IMAGE_NOTES)).unwrap(),
            #[cfg(unix)]
            Self::NotesLink => {
                fs::write(root.join(LINKED_NOTES), NOTES).unwrap();
                symlink(LINKED_NOTES, root.join(IMAGE_NOTES)).unwrap();
            }
            Self::Folder => fs::write(root.join(IMAGE_NOTES), NOTES).unwrap(),
        }
    }
}

#[test_case(NotNotes::NotesFolder, RENAME_ROUTE; "renamed_beside_a_folder")]
#[test_case(NotNotes::NotesFolder, DELETE_ROUTE; "deleted_beside_a_folder")]
#[cfg_attr(unix, test_case(NotNotes::NotesLink, RENAME_ROUTE; "renamed_beside_a_link"))]
#[cfg_attr(unix, test_case(NotNotes::NotesLink, DELETE_ROUTE; "deleted_beside_a_link"))]
#[test_case(NotNotes::Folder, RENAME_ROUTE; "a_renamed_folder")]
#[test_case(NotNotes::Folder, DELETE_ROUTE; "a_deleted_folder")]
fn only_a_file_takes_notes_along_and_only_notes_in_a_file(laid_out: NotNotes, route: &str) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    laid_out.lay_out(root);
    let notes = fs::symlink_metadata(root.join(IMAGE_NOTES))
        .unwrap()
        .file_type();
    let body = match route {
        RENAME_ROUTE => json!({"from": IMAGE, "to": RENAMED_IMAGE}),
        _ => json!({"path": IMAGE}),
    };

    let reply = fixture.post(route, body);

    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    assert_eq!(
        fs::symlink_metadata(root.join(IMAGE_NOTES))
            .unwrap()
            .file_type(),
        notes
    );
    assert!(fs::symlink_metadata(root.join(RENAMED_NOTES)).is_err());
}

#[cfg(unix)]
#[test_case("missing.txt", StatusCode::NOT_FOUND; "dangling")]
#[test_case(".git/config", StatusCode::FORBIDDEN; "git_alias")]
fn unreadable_links_can_be_removed_without_reading_the_target(target: &str, expected: StatusCode) {
    let fixture = Fixture::new();
    symlink(target, fixture.root.path().join("link")).unwrap();
    assert_eq!(fixture.get("read?path=link").status, expected);
    assert_eq!(
        fixture.post("delete", json!({"path": "link"})).status,
        StatusCode::NO_CONTENT
    );
    assert!(fixture.root.path().join(".git/config").is_file());
}

#[test_case((); "file_lifecycle")]
fn files_support_hashes_ranges_and_conditional_saves(_: ()) {
    let fixture = Fixture::new();
    let read = fixture.get("read?path=hello.txt");
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.body, ORIGINAL);
    assert_eq!(read.headers["x-caudra-binary"], "false");
    let etag = read.headers["etag"].clone();
    let cached = fixture.server.send(
        Method::GET,
        &fixture.url("read?path=hello.txt"),
        |request| {
            request
                .bearer_auth(&fixture.token)
                .header("if-none-match", etag)
        },
    );
    assert_eq!(cached.status, StatusCode::NOT_MODIFIED);
    let range = fixture.server.send(
        Method::GET,
        &fixture.url("read?path=hello.txt"),
        |request| {
            request
                .bearer_auth(&fixture.token)
                .header("range", "bytes=0-4")
        },
    );
    assert_eq!(range.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(range.body, "hello");
    let stale = fixture.post(
        "write",
        json!({"path": FILE, "contents": CHANGED, "expected_hash": "stale"}),
    );
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let saved = fixture.post(
        "write",
        json!({"path": FILE, "contents": CHANGED, "expected_hash": hash(ORIGINAL.as_bytes())}),
    );
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(fixture.get("read?path=hello.txt").body, CHANGED);
    assert_eq!(
        fixture
            .post("create", json!({"path": "src", "directory": true}))
            .status,
        StatusCode::CREATED
    );
    assert_eq!(
        fixture.post("create", json!({"path": "src/new.rs"})).status,
        StatusCode::CREATED
    );
    assert_eq!(
        fixture.json("tree?path=src")["entries"][0]["path"],
        "src/new.rs"
    );
    assert_eq!(
        fixture
            .post(
                "rename",
                json!({"from": "src/new.rs", "to": "src/moved.rs"})
            )
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(fixture.json("quick-open?q=moved")[0], "src/moved.rs");
    assert_eq!(
        fixture
            .post("create", json!({"path": "src/kept.rs"}))
            .status,
        StatusCode::CREATED
    );
    assert_eq!(
        fixture
            .post("delete", json!({"path": "src/moved.rs"}))
            .status,
        StatusCode::NO_CONTENT
    );
    assert!(fixture.root.path().join("src/kept.rs").exists());
    assert_eq!(
        fixture.post("delete", json!({"path": "src"})).status,
        StatusCode::NO_CONTENT
    );
    assert!(!fixture.root.path().join("src").exists());
}

#[test_case(json!({"path": NEW_FILE, "contents": CHANGED}), Some(CHANGED); "contents")]
#[test_case(json!({"path": NESTED_NEW_FILE, "contents": CHANGED, "parents": true}), Some(CHANGED); "contents_and_parents")]
#[test_case(json!({"path": NESTED_NEW_FILE, "parents": true}), None; "empty_with_parents")]
fn create_writes_a_new_file(body: Value, contents: Option<&str>) {
    let fixture = Fixture::new();
    let path = fixture.root.path().join(body["path"].as_str().unwrap());
    let reply = fixture.post("create", body);
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    match contents {
        Some(contents) => assert_eq!(
            serde_json::from_str::<Value>(&reply.body).unwrap(),
            json!(HashReply {
                hash: hash(contents.as_bytes())
            })
        ),
        None => assert!(reply.body.is_empty(), "{}", reply.body),
    }
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        contents.unwrap_or_default()
    );
}

#[test_case(json!({"path": FILE, "contents": CHANGED}), StatusCode::CONFLICT, None; "existing_file")]
#[test_case(json!({"path": FILE, "contents": CHANGED, "parents": true}), StatusCode::CONFLICT, None; "existing_file_with_parents")]
#[test_case(json!({"path": NEW_FILE, "contents": "a\0b"}), StatusCode::UNSUPPORTED_MEDIA_TYPE, Some(confined::Error::Binary.to_string()); "nul_byte")]
#[test_case(json!({"path": NEW_FILE, "contents": "x".repeat(MAX_FILE_BYTES as usize + 1)}), StatusCode::PAYLOAD_TOO_LARGE, Some(confined::Error::TooLarge.to_string()); "too_large")]
#[test_case(json!({"path": NEW_FILE, "directory": true, "contents": ""}), StatusCode::BAD_REQUEST, Some(DIRECTORY_CONTENTS.to_owned()); "directory_with_contents")]
#[test_case(json!({"path": NESTED_NEW_FILE, "contents": CHANGED}), StatusCode::NOT_FOUND, None; "missing_parent")]
#[test_case(json!({"path": "../new.txt", "contents": CHANGED, "parents": true}), StatusCode::FORBIDDEN, None; "parent")]
#[test_case(json!({"path": "/tmp/new.txt", "contents": CHANGED}), StatusCode::FORBIDDEN, None; "absolute")]
fn create_with_contents_refusals_change_nothing(
    body: Value,
    status: StatusCode,
    message: Option<String>,
) {
    let fixture = Fixture::new();
    let before = entry_names(fixture.root.path());
    let reply = fixture.post("create", body);
    assert_eq!(reply.status, status, "{}", reply.body);
    if let Some(message) = message {
        let reply: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(reply["error"], message);
    }
    assert_eq!(entry_names(fixture.root.path()), before);
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(FILE)).unwrap(),
        ORIGINAL
    );
}

fn entry_names(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test_case((); "binary_caps")]
fn binary_and_size_limits(_: ()) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join("binary.bin"), [0, 1, 2]).unwrap();
    let read = fixture.get("read?path=binary.bin");
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.headers["x-caudra-binary"], "true");
    assert_eq!(read.headers["content-type"], "application/octet-stream");
    let file = fs::File::create(fixture.root.path().join("large")).unwrap();
    file.set_len(caudra_files::fs::confined::MAX_FILE_BYTES + 1)
        .unwrap();
    for read in ["read?path=large", "git/blob?path=large&side=new"] {
        assert_eq!(fixture.get(read).status, StatusCode::PAYLOAD_TOO_LARGE);
    }
}

#[test_case((); "flagged")]
fn ignored_files_are_listed_flagged_and_served(_: ()) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    fs::write(
        root.join(GITIGNORE),
        format!("{IGNORED_FILE}\n{BUILT_DIR}/\n"),
    )
    .unwrap();
    fs::write(root.join(IGNORED_FILE), ORIGINAL).unwrap();
    fs::create_dir(root.join(BUILT_DIR)).unwrap();
    fs::write(root.join(BUILT_FILE), ORIGINAL).unwrap();
    let flags = |listing: Value| -> Vec<(String, bool)> {
        listing["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                (
                    entry["path"].as_str().unwrap().to_owned(),
                    entry["ignored"].as_bool().unwrap(),
                )
            })
            .collect()
    };

    assert_eq!(
        flags(fixture.json("tree")),
        [
            (BUILT_DIR.to_owned(), true),
            (GITIGNORE.to_owned(), false),
            (FILE.to_owned(), false),
            (IGNORED_FILE.to_owned(), true),
        ]
    );
    assert_eq!(
        flags(fixture.json(&format!("tree?path={BUILT_DIR}"))),
        [(BUILT_FILE.to_owned(), true)]
    );
    for path in [IGNORED_FILE, BUILT_FILE] {
        assert_eq!(fixture.get(&format!("read?path={path}")).body, ORIGINAL);
        fixture.ok(
            "write",
            json!({"path": path, "contents": CHANGED, "expected_hash": hash(ORIGINAL.as_bytes())}),
        );
        assert_eq!(fs::read_to_string(root.join(path)).unwrap(), CHANGED);
        assert_eq!(
            fixture.post("delete", json!({"path": path})).status,
            StatusCode::NO_CONTENT
        );
        assert!(!root.join(path).exists());
    }
    let missing = fixture.get(&format!("read?path={IGNORED_FILE}"));
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert!(missing.body.contains(NOT_FOUND), "{}", missing.body);
}

#[test_case("git/stage" ; "staged")]
#[test_case("git/discard" ; "discarded")]
fn a_nested_repository_is_listed_once_and_refused_when(mutation: &str) {
    let fixture = Fixture::new();
    git(fixture.root.path(), &["init", "-q", CLONE]);
    fs::write(fixture.root.path().join(CLONE_FILE), ORIGINAL).unwrap();

    assert_eq!(
        fixture.json("git/status")["untracked"],
        json!([{"path": CLONE, "status": "U", "repository": true}])
    );
    fixture.refused(
        mutation,
        json!({"paths": [CLONE]}),
        StatusCode::UNPROCESSABLE_ENTITY,
        SEPARATE_REPOSITORY,
    );
    assert!(fixture.root.path().join(CLONE_FILE).exists());
    assert_eq!(fixture.json("git/status")["staged"], json!([]));
}

#[test_case((); "git_lifecycle")]
fn git_status_mutations_diff_graph_and_refs(_: ()) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(FILE), CHANGED).unwrap();
    fs::write(fixture.root.path().join("new.txt"), ORIGINAL).unwrap();
    let status = fixture.json("git/status");
    assert_eq!(status["unstaged"][0]["status"], "M");
    assert_eq!(status["untracked"][0]["status"], "U");
    assert_eq!(
        fixture
            .post("git/stage", json!({"paths": [FILE, "new.txt"]}))
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(fixture.json("git/status")["staged"][0]["path"], FILE);
    let diff = fixture.json("git/diff?path=hello.txt&target=staged");
    assert_eq!(diff["old"], ORIGINAL);
    assert_eq!(diff["new"], CHANGED);
    assert_eq!(
        fixture
            .post("git/unstage", json!({"paths": [FILE, "new.txt"]}))
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(fixture.json("git/status")["staged"], json!([]));
    assert_eq!(fixture.json("git/diff?path=hello.txt")["new"], CHANGED);
    assert_eq!(
        fixture
            .post("git/discard", json!({"paths": [FILE, "new.txt"]}))
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(FILE)).unwrap(),
        ORIGINAL
    );
    assert!(!fixture.root.path().join("new.txt").exists());
    assert_eq!(fixture.json("git/refs")["branches"][0]["name"], MAIN);
    assert_eq!(
        fixture.json("git/graph?limit=1")["commits"][0]["summary"],
        INITIAL
    );
    assert_eq!(
        fixture.json("git/diff?path=hello.txt&target=commit&revision=HEAD")["new"],
        ORIGINAL
    );
    assert_eq!(
        fixture.json("git/diff?path=hello.txt&target=range&base=HEAD")["old"],
        ORIGINAL
    );
}

fn structure_of(old: &str, new: &str) -> Value {
    let diff = diff_untimed(Some(Path::new(FILE)), old, new);
    serde_json::to_value(Structure::new(&diff, old, new)).unwrap()
}

/// HEAD~1 holds ORIGINAL, HEAD holds CHANGED, the index TWO_LINES, and the
/// working tree ORIGINAL again, so every target diffs a different pair.
#[test_case("target=working", TWO_LINES, ORIGINAL; "working")]
#[test_case("target=staged", CHANGED, TWO_LINES; "staged")]
#[test_case("target=commit&revision=HEAD", ORIGINAL, CHANGED; "commit")]
#[test_case("target=range&base=HEAD~1&revision=HEAD", ORIGINAL, CHANGED; "range")]
fn every_diff_target_carries_its_structure(target: &str, old: &str, new: &str) {
    let fixture = Fixture::new();
    fixture.commit_file(CHANGED, SECOND);
    fs::write(fixture.root.path().join(FILE), TWO_LINES).unwrap();
    git(fixture.root.path(), &["add", FILE]);
    fs::write(fixture.root.path().join(FILE), ORIGINAL).unwrap();
    let diff = fixture.json(&format!("git/diff?path={FILE}&{target}"));
    assert_eq!(
        (diff["old"].as_str(), diff["new"].as_str()),
        (Some(old), Some(new))
    );
    assert_eq!(diff["structure"], structure_of(old, new));
}

#[test_case((); "binary")]
fn a_binary_diff_has_no_structure(_: ()) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(FILE), CHANGED).unwrap();
    assert!(
        fixture
            .json(&format!("git/diff?path={FILE}"))
            .get("sides")
            .is_none()
    );
    fs::write(fixture.root.path().join(FILE), BINARY).unwrap();
    let diff = fixture.json(&format!("git/diff?path={FILE}"));
    assert_eq!(diff["binary"], true);
    assert_eq!(diff["structure"], Value::Null);
    assert_eq!(diff["sides"]["new"]["kind"], OCTET_STREAM);
}

/// `.gitattributes` holding `attributes` decide whether the UTF-8 change to
/// [`FILE`] diffs as text or as bytes.
#[test_case("*.txt binary", true; "binary_attribute")]
#[test_case("*.txt -diff", true; "diff_unset")]
#[test_case("*.md binary", false; "other_path_unaffected")]
fn gitattributes_mark_a_text_file_binary(attributes: &str, binary: bool) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(GITATTRIBUTES), attributes).unwrap();
    fs::write(fixture.root.path().join(FILE), CHANGED).unwrap();

    let diff = fixture.json(&format!("git/diff?path={FILE}"));

    assert_eq!(diff["binary"], binary);
    assert_eq!(diff["sides"].is_object(), binary);
    assert_eq!(diff["structure"].is_null(), binary);
}

fn commit_image(fixture: &Fixture, bytes: &[u8], message: &str) {
    fs::write(fixture.root.path().join(IMAGE), bytes).unwrap();
    git(fixture.root.path(), &["add", IMAGE]);
    git(fixture.root.path(), &["commit", "-qm", message]);
}

/// The index holds `committed` as the image, the working tree `working`.
#[test_case(None, Some(PNG), PNG_TYPE, None; "added")]
#[test_case(Some(PNG), None, PNG_TYPE, None; "deleted")]
#[test_case(Some(PNG), Some(OTHER_PNG), PNG_TYPE, Some(PNG_DIFFERS_AT); "modified")]
#[test_case(Some(PNG), Some(PNG), PNG_TYPE, None; "unchanged")]
#[test_case(Some(PNG), Some(GROWN_PNG), PNG_TYPE, Some(PNG.len() as u64); "grown")]
#[test_case(Some(BINARY), Some(AFTER_NUL), OCTET_STREAM, Some(AFTER_NUL_DIFFERS_AT); "differs_after_nul")]
fn a_binary_diff_describes_both_sides(
    committed: Option<&[u8]>,
    working: Option<&[u8]>,
    kind: &str,
    first_difference: Option<u64>,
) {
    let fixture = Fixture::new();
    let path = fixture.root.path().join(IMAGE);
    if let Some(bytes) = committed {
        commit_image(&fixture, bytes, SECOND);
    }
    match working {
        Some(bytes) => fs::write(&path, bytes).unwrap(),
        None => fs::remove_file(&path).unwrap(),
    }
    let side = |bytes: Option<&[u8]>| {
        bytes.map_or(
            Value::Null,
            |bytes| json!({"size": bytes.len(), "kind": kind, "hash": hash(bytes)}),
        )
    };

    let diff = fixture.json(&format!("git/diff?path={IMAGE}"));

    assert_eq!(diff["binary"], true);
    assert_eq!(
        diff["sides"],
        json!({"old": side(committed), "new": side(working), "first_difference": first_difference})
    );
}

/// HEAD~1 holds PNG as the image, HEAD OTHER_PNG, the index GROWN_PNG, and
/// the working tree BINARY, so every target and side reads different bytes.
#[test_case("target=working&side=old", GROWN_PNG; "working_old")]
#[test_case("target=working&side=new", BINARY; "working_new")]
#[test_case("target=staged&side=old", OTHER_PNG; "staged_old")]
#[test_case("target=staged&side=new", GROWN_PNG; "staged_new")]
#[test_case("target=commit&revision=HEAD&side=old", PNG; "commit_old")]
#[test_case("target=commit&revision=HEAD&side=new", OTHER_PNG; "commit_new")]
#[test_case("target=range&base=HEAD~1&revision=HEAD&side=old", PNG; "range_old")]
#[test_case("target=range&base=HEAD~1&side=new", OTHER_PNG; "range_new_at_head")]
fn a_blob_is_one_side_of_each_diff_target(query: &str, expected: &[u8]) {
    let fixture = Fixture::new();
    commit_image(&fixture, PNG, INITIAL);
    commit_image(&fixture, OTHER_PNG, SECOND);
    let path = fixture.root.path().join(IMAGE);
    fs::write(&path, GROWN_PNG).unwrap();
    git(fixture.root.path(), &["add", IMAGE]);
    fs::write(&path, BINARY).unwrap();

    let reply = fixture.get(&format!("git/blob?path={IMAGE}&{query}"));

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body, String::from_utf8_lossy(expected));
    assert_eq!(reply.headers[ETAG], format!("\"{}\"", hash(expected)));
    assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], SANDBOX);
}

#[test_case(PNG, PNG_TYPE; "png")]
#[test_case(CLIP_BYTES, VIDEO_TYPE; "video")]
#[test_case(BINARY, OCTET_STREAM; "unknown")]
#[test_case(STYLED_SVG.as_bytes(), OCTET_STREAM; "svg")]
fn a_blob_keeps_only_a_type_the_browser_previews(bytes: &[u8], content_type: &str) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(IMAGE), bytes).unwrap();

    let reply = fixture.get(&format!("git/blob?path={IMAGE}&side=new"));

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.headers[CONTENT_TYPE], content_type);
}

#[test_case((); "blob_caching")]
fn a_blob_serves_ranges_and_conditional_requests(_: ()) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(FILE), CHANGED).unwrap();
    let url = fixture.url(&format!("git/blob?path={FILE}&side=old"));
    let send = |header: HeaderName, value: &str| {
        fixture.server.send(Method::GET, &url, |request| {
            request.bearer_auth(&fixture.token).header(header, value)
        })
    };

    let range = send(RANGE, "bytes=0-4");
    assert_eq!(range.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(range.body, &ORIGINAL[..5]);
    assert_eq!(range.headers[ACCEPT_RANGES], BYTE_RANGES);
    let etag = range.headers[ETAG].to_str().unwrap().to_owned();
    assert_eq!(etag, format!("\"{}\"", hash(ORIGINAL.as_bytes())));
    let cached = send(IF_NONE_MATCH, &etag);
    assert_eq!(cached.status, StatusCode::NOT_MODIFIED);
    assert!(cached.body.is_empty(), "{}", cached.body);
}

#[test_case(UNTRACKED, "old"; "added")]
#[test_case(FILE, "new"; "deleted")]
fn a_blob_of_a_side_without_the_file_is_not_found(path: &str, side: &str) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(UNTRACKED), ORIGINAL).unwrap();
    fs::remove_file(fixture.root.path().join(FILE)).unwrap();

    let reply = fixture.get(&format!("git/blob?path={path}&side={side}"));

    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    assert!(reply.body.contains(NO_SIDE), "{}", reply.body);
}

#[test_case(true, StatusCode::OK; "from_the_old_path")]
#[test_case(false, StatusCode::NOT_FOUND; "at_the_new_path")]
fn a_renamed_blob_reads_its_old_side_where_it_was(from: bool, status: StatusCode) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    fs::rename(root.join(FILE), root.join(RENAMED)).unwrap();
    let from = if from {
        format!("&from={FILE}")
    } else {
        String::new()
    };

    let reply = fixture.get(&format!("git/blob?path={RENAMED}{from}&side=old"));

    assert_eq!(reply.status, status, "{}", reply.body);
    if status == StatusCode::OK {
        assert_eq!(reply.body, ORIGINAL);
    }
}

#[test_case((); "etag")]
fn a_diff_is_not_sent_again_while_its_sides_are_unchanged(_: ()) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(FILE), CHANGED).unwrap();
    let suffix = format!("git/diff?path={FILE}");
    let conditional = |etag: &HeaderValue| {
        fixture
            .server
            .send(Method::GET, &fixture.url(&suffix), |request| {
                request
                    .bearer_auth(&fixture.token)
                    .header(IF_NONE_MATCH, etag)
            })
    };
    let first = fixture.get(&suffix);
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    let etag = first.headers[ETAG].clone();
    let repeated = conditional(&etag);
    assert_eq!(
        repeated.status,
        StatusCode::NOT_MODIFIED,
        "{}",
        repeated.body
    );
    assert_eq!(repeated.headers[ETAG], etag);
    assert!(repeated.body.is_empty(), "{}", repeated.body);
    assert_eq!(fixture.get(&suffix).body, first.body, "{CACHE_STABLE}");
    fs::write(fixture.root.path().join(FILE), TWO_LINES).unwrap();
    let changed = conditional(&etag);
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_ne!(changed.headers[ETAG], etag);
    let diff: Value = serde_json::from_str(&changed.body).unwrap();
    assert_eq!(diff["structure"], structure_of(ORIGINAL, TWO_LINES));
}

/// The gzipped and the plain diff are two encodings of one reply, so they
/// share a weak tag, and either revalidates as unchanged.
#[test_case(Some(GZIP) ; "gzipped")]
#[test_case(None ; "plain")]
fn a_diff_shares_its_weak_tag_across_encodings(revalidated_as: Option<&str>) {
    let fixture = Fixture::new();
    fs::write(
        fixture.root.path().join(FILE),
        CHANGED.repeat(LARGE_FILE_BYTES / CHANGED.len()),
    )
    .unwrap();
    let suffix = format!("git/diff?path={FILE}");

    let gzipped = fixture.send_raw(Method::GET, &suffix, Some(GZIP));
    let plain = fixture.send_raw(Method::GET, &suffix, None);

    assert_eq!(gzipped.status, StatusCode::OK);
    assert_eq!(gzipped.headers[CONTENT_ENCODING], GZIP);
    assert!(!plain.headers.contains_key(CONTENT_ENCODING));
    assert_eq!(gunzip(&gzipped.body), plain.body);
    let etag = plain.headers[ETAG].clone();
    assert!(etag.to_str().unwrap().starts_with(WEAK_PREFIX), "{etag:?}");
    assert_eq!(gzipped.headers[ETAG], etag);
    let revalidated = fixture.server.send_raw(
        Some(fixture.server.origin()),
        Method::GET,
        &fixture.url(&suffix),
        |request| {
            let request = request
                .bearer_auth(&fixture.token)
                .header(IF_NONE_MATCH, &etag);
            match revalidated_as {
                Some(accept) => request.header(ACCEPT_ENCODING, accept),
                None => request,
            }
        },
    );
    assert_eq!(revalidated.status, StatusCode::NOT_MODIFIED);
    assert_eq!(revalidated.headers[ETAG], etag);
    assert!(revalidated.body.is_empty());
}

#[test_case(json!({"path": FILE, "text": TWO_LINES}), CHANGED; "working")]
#[test_case(json!({"path": FILE, "target": "commit", "revision": "HEAD", "text": TWO_LINES}), ORIGINAL; "commit")]
fn a_preview_diffs_a_draft_against_the_old_side(body: Value, old: &str) {
    let fixture = Fixture::new();
    fixture.commit_file(CHANGED, SECOND);
    assert_eq!(
        fixture.ok("git/diff/preview", body),
        structure_of(old, TWO_LINES)
    );
}

#[test_case(json!({"path": FILE, "text": "a\0b"}), StatusCode::UNSUPPORTED_MEDIA_TYPE, NO_TEXT_DIFF; "binary draft")]
#[test_case(json!({"path": NESTED_FILE, "text": ORIGINAL}), StatusCode::UNSUPPORTED_MEDIA_TYPE, NO_TEXT_DIFF; "binary base")]
#[test_case(json!({"path": FILE, "text": "x".repeat(MAX_FILE_BYTES as usize + 1)}), StatusCode::PAYLOAD_TOO_LARGE, ""; "too large")]
#[test_case(json!({"path": "", "text": ORIGINAL}), StatusCode::BAD_REQUEST, PATHS_REQUIRED; "no path")]
fn a_preview_refuses_what_it_cannot_diff(body: Value, status: StatusCode, message: &str) {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.root.path().join(NESTED_FILE).parent().unwrap()).unwrap();
    fs::write(fixture.root.path().join(NESTED_FILE), BINARY).unwrap();
    git(fixture.root.path(), &["add", NESTED_FILE]);
    fixture.refused("git/diff/preview", body, status, message);
}

#[test_case(false; "moved_on_disk")]
#[test_case(true; "staged_then_committed")]
fn a_rename_carries_its_old_path_through_status_diffs_and_commits(staged: bool) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    fs::rename(root.join(FILE), root.join(RENAMED)).unwrap();
    let (section, target) = match staged {
        true => ("staged", "staged"),
        false => ("unstaged", "working"),
    };
    if staged {
        fixture.post("git/stage", json!({"paths": [FILE, RENAMED]}));
    }

    let status = fixture.json("git/status");
    assert_eq!(
        status[section],
        json!([{"path": RENAMED, "from": FILE, "status": "R"}])
    );
    assert_eq!(status["untracked"], json!([]));
    let diff = fixture.json(&format!(
        "git/diff?path={RENAMED}&from={FILE}&target={target}"
    ));
    assert_eq!(diff["from"], FILE);
    assert_eq!(diff["old"], ORIGINAL);
    assert_eq!(diff["new"], ORIGINAL);
    if !staged {
        return;
    }

    fixture.ok("git/commit", json!({"message": SECOND}));
    let detail = fixture.json(&format!("git/commit?id={}", fixture.head()));
    assert_eq!(
        detail["files"],
        json!([{"path": RENAMED, "from": FILE, "status": "R", "stats": {"additions": 0, "deletions": 0}}])
    );
    let diff = fixture.json(&format!(
        "git/diff?path={RENAMED}&from={FILE}&target=commit&revision=HEAD"
    ));
    assert_eq!(diff["old"], ORIGINAL);
    assert_eq!(diff["new"], ORIGINAL);
}

#[test_case((); "renamed_and_edited")]
fn a_range_lists_what_changed_since_its_base_and_diffs_each_file_across_it(_: ()) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let base = fixture.head();
    fs::rename(root.join(FILE), root.join(RENAMED)).unwrap();
    fixture.post("git/stage", json!({"paths": [FILE, RENAMED]}));
    fixture.ok("git/commit", json!({"message": SECOND}));
    let head = fixture.head();

    let range = fixture.json(&format!("git/range?base={base}&head={head}"));

    assert_eq!(
        range,
        json!({"files": [{"path": RENAMED, "from": FILE, "status": "R", "stats": {"additions": 0, "deletions": 0}}], "truncated": false, "total": 1})
    );
    let diff = fixture.json(&format!(
        "git/diff?path={RENAMED}&from={FILE}&target=range&base={base}&revision={head}"
    ));
    assert_eq!(diff["old"], ORIGINAL);
    assert_eq!(diff["new"], ORIGINAL);
    fixture.refused_read(&format!("git/range?base=HEAD&head={head}"), INVALID_ID);
}

#[cfg(unix)]
#[test_case(false; "regular_file")]
#[test_case(true; "executable_file")]
fn discard_restores_binary_contents_and_file_modes(executable: bool) {
    let fixture = Fixture::new();
    let path = fixture.root.path().join(NESTED_FILE);
    fs::create_dir(path.parent().unwrap()).unwrap();
    fs::write(&path, BINARY).unwrap();
    if executable {
        fs::set_permissions(&path, fs::Permissions::from_mode(EXECUTABLE)).unwrap();
    }
    assert_eq!(
        fixture
            .post("git/stage", json!({"paths": [NESTED_FILE]}))
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        fixture.json(&format!("git/diff?path={NESTED_FILE}&target=staged"))["binary"],
        true
    );
    fs::remove_file(&path).unwrap();
    fs::remove_dir(path.parent().unwrap()).unwrap();
    let reply = fixture.post("git/discard", json!({"paths": [NESTED_FILE]}));
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    assert_eq!(fs::read(&path).unwrap(), BINARY);
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o111 != 0,
        executable
    );
    assert_eq!(fixture.json("git/status")["unstaged"], json!([]));
}

#[test]
fn a_discard_refused_partway_through_its_reads_restores_no_file() {
    let fixture = Fixture::new();
    let paths: Vec<String> = (0..DISCARD_PATHS)
        .map(|index| format!("{index}.txt"))
        .collect();
    for path in &paths {
        fs::write(fixture.root.path().join(path), path).unwrap();
    }
    let reply = fixture.post("git/stage", json!({ "paths": paths }));
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    let last = git(
        fixture.root.path(),
        &["rev-parse", &format!(":{}", paths[DISCARD_PATHS - 1])],
    );
    let (folder, file) = last.trim().split_at(2);
    fs::remove_file(
        fixture
            .root
            .path()
            .join(".git/objects")
            .join(folder)
            .join(file),
    )
    .unwrap();
    for path in &paths {
        fs::write(fixture.root.path().join(path), CHANGED).unwrap();
    }

    let reply = fixture.post("git/discard", json!({ "paths": paths }));

    assert_ne!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    for path in &paths {
        assert_eq!(
            fs::read_to_string(fixture.root.path().join(path)).unwrap(),
            CHANGED,
            "{path}"
        );
    }
}

#[cfg(unix)]
#[test_case(FILE; "internal_target")]
#[test_case("missing"; "dangling_target")]
#[test_case("../outside"; "escaping_target")]
fn git_stages_and_discards_the_link_not_its_target(target: &str) {
    let fixture = Fixture::new();
    let link = fixture.root.path().join(LINK);
    symlink(target, &link).unwrap();
    let reply = fixture.post("git/stage", json!({"paths": [LINK]}));
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    assert_eq!(
        fixture.json(&format!("git/diff?path={LINK}&target=staged"))["new"],
        target
    );
    fs::remove_file(&link).unwrap();
    fs::write(&link, CHANGED).unwrap();
    let reply = fixture.post("git/discard", json!({"paths": [LINK]}));
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
    assert_eq!(fs::read_link(link).unwrap(), Path::new(target));
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(FILE)).unwrap(),
        ORIGINAL
    );
    assert_eq!(fixture.json("git/status")["unstaged"], json!([]));
}

#[cfg(unix)]
#[test_case(false; "hook_succeeds")]
#[test_case(true; "hook_fails")]
fn commit_runs_hooks_and_returns_their_errors(fail: bool) {
    let fixture = Fixture::new();
    let hook = fixture.root.path().join(".git/hooks/pre-commit");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\nprintf ran > hook-ran\nprintf '%s' '{HOOK_MESSAGE}' >&2\nexit {}\n",
            i32::from(fail)
        ),
    )
    .unwrap();
    fs::set_permissions(hook, fs::Permissions::from_mode(EXECUTABLE)).unwrap();
    fs::write(fixture.root.path().join(FILE), CHANGED).unwrap();
    fixture.post("git/stage", json!({"paths": [FILE]}));
    let commit = fixture.post("git/commit", json!({"message": "web edit"}));
    assert_eq!(
        commit.status,
        if fail {
            StatusCode::UNPROCESSABLE_ENTITY
        } else {
            StatusCode::OK
        },
        "{}",
        commit.body
    );
    assert!(fixture.root.path().join("hook-ran").is_file());
    if fail {
        assert!(commit.body.contains(HOOK_MESSAGE));
    } else {
        assert_eq!(fixture.json("git/graph?limit=1")["next"], 1);
        assert_eq!(
            fixture.json("git/graph?offset=1&limit=1")["commits"][0]["summary"],
            INITIAL
        );
    }
}

#[test_case((); "local_remote")]
fn push_and_pull_use_git(_: ()) {
    let fixture = Fixture::new();
    let remote = TempDir::new().unwrap();
    git(remote.path(), &["init", "--bare", "-b", MAIN]);
    git(
        fixture.root.path(),
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    git(
        fixture.root.path(),
        &["config", "branch.main.remote", "origin"],
    );
    git(
        fixture.root.path(),
        &["config", "branch.main.merge", "refs/heads/main"],
    );
    for action in ["push", "pull"] {
        let reply = fixture.post(&format!("git/{action}"), json!({}));
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    }
}

fn summaries(page: &Value) -> Vec<&str> {
    page["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|commit| commit["summary"].as_str().unwrap())
        .collect()
}

#[test_case((); "graph_sources_and_pages")]
fn graph_follows_its_source_and_pages(_: ()) {
    let fixture = Fixture::new();
    git(fixture.root.path(), &["switch", "-qc", FEATURE]);
    fixture.commit_file(CHANGED, SECOND);
    git(fixture.root.path(), &["switch", "-q", MAIN]);

    assert_eq!(summaries(&fixture.json("git/graph?source=auto")), [INITIAL]);
    assert_eq!(
        summaries(&fixture.json("git/graph?source=local")),
        [SECOND, INITIAL]
    );
    assert_eq!(
        summaries(&fixture.json("git/graph?source=tracked")),
        [SECOND, INITIAL]
    );
    assert_eq!(
        summaries(&fixture.json("git/graph?source=all&hide_remotes=%5B%22origin%22%5D")),
        [SECOND, INITIAL]
    );
    assert_eq!(
        summaries(&fixture.json("git/graph?source=all")),
        [SECOND, INITIAL]
    );
    assert_eq!(
        summaries(&fixture.json(&format!("git/graph?source=ref&ref={FEATURE}"))),
        [SECOND, INITIAL]
    );
    let first = fixture.json("git/graph?source=all&limit=1");
    assert_eq!(summaries(&first), [SECOND]);
    assert_eq!(first["next"], 1);
    assert_eq!(first["head"], fixture.head());
    let last = fixture.json("git/graph?source=all&offset=1&limit=1");
    assert_eq!(summaries(&last), [INITIAL]);
    assert_eq!(last["next"], Value::Null);

    assert_eq!(
        fixture.get("git/graph?source=ref&ref=missing").status,
        StatusCode::NOT_FOUND
    );
    fixture.refused_read("git/graph?source=ref", REF_REQUIRED);
    fixture.refused_read("git/graph?source=all&hide_remotes=origin", HIDDEN_REMOTES);
    fixture.refused_read("git/graph?limit=0", GRAPH_RANGE);
    fixture.refused_read("git/graph?limit=201", GRAPH_RANGE);
}

fn spool_made(fixture: &Fixture, commit: &str) -> Session<TranscriptMessage, Value, Value> {
    let session = Session::new(MODEL, ORIGIN_CWD);
    SessionDatabase::open_state(&fixture.server.state_dir)
        .unwrap()
        .save(&session, None)
        .unwrap();
    OriginSpool::new(&fixture.server.state_dir)
        .write(&[SpoolEvent::Made {
            session: session.id,
            repository: fixture.root.path().join(GIT_DIR),
            commit: commit.to_owned(),
        }])
        .unwrap();
    session
}

#[test_case((); "commit_origin")]
fn graph_and_commit_detail_name_the_session_a_spooled_commit_came_from(_: ()) {
    let fixture = Fixture::new();
    let initial = fixture.head();
    let made = fixture.commit_file(TWO_LINES, SECOND);
    let session = spool_made(&fixture, &made);
    let expected = json!({"session": session.id, "title": session.title, "cwd": ORIGIN_CWD});

    assert_eq!(
        fixture.json("git/graph")["origins"],
        json!({ made.as_str(): expected })
    );
    assert_eq!(
        fixture.json(&format!("git/commit?id={made}"))["origin"],
        expected
    );
    assert_eq!(
        fixture.json(&format!("git/commit?id={initial}"))["origin"],
        Value::Null
    );
}

#[test_case((); "commit_origins_route")]
fn origins_name_the_sessions_shown_that_made_the_listed_commits(_: ()) {
    let fixture = Fixture::new();
    let initial = fixture.head();
    let made = fixture.commit_file(TWO_LINES, SECOND);
    let shown = spool_made(&fixture, &made);
    let hidden_commit = fixture.commit_file(ORIGINAL, AMENDED);
    let hidden = spool_made(&fixture, &hidden_commit);
    let _private =
        SessionLease::acquire_private(&fixture.server.state_dir, hidden.id, true).unwrap();

    assert_eq!(
        fixture.json(&format!(
            "git/origins?commits={initial},{made},{hidden_commit}"
        ))["origins"],
        json!({ made.as_str(): {"session": shown.id, "title": shown.title, "cwd": ORIGIN_CWD} })
    );
    let past_a_page = vec![initial.as_str(); MAX_GRAPH_PAGE + 1].join(",");
    for query in ["", "commits=", &format!("commits={past_a_page}")] {
        fixture.refused_read(&format!("git/origins?{query}"), ORIGINS_RANGE);
    }
    fixture.refused_read(&format!("git/origins?commits={made},zzzz"), INVALID_ID);
}

#[test_case((); "commit_detail")]
fn commit_detail_lists_files_refs_and_line_counts(_: ()) {
    let fixture = Fixture::new();
    let id = fixture.commit_file(TWO_LINES, SECOND);
    git(fixture.root.path(), &["tag", TAG]);

    let detail = fixture.json(&format!("git/commit?id={}", &id[..SHORT_ID]));

    assert_eq!(detail["id"], id);
    assert_eq!(detail["summary"], SECOND);
    assert_eq!(detail["parents"].as_array().unwrap().len(), 1);
    assert_eq!(
        detail["refs"],
        json!([{"kind": "head", "name": MAIN}, {"kind": "tag", "name": TAG}])
    );
    assert_eq!(
        detail["files"],
        json!([{"path": FILE, "status": "M", "stats": {"additions": 2, "deletions": 1}}])
    );
    assert_eq!(detail["truncated"], false);
    assert_eq!(detail["web_url"], Value::Null);
    git(
        fixture.root.path(),
        &["remote", "add", ORIGIN, HOSTED_REMOTE],
    );
    let detail = fixture.json(&format!("git/commit?id={id}"));
    assert_eq!(detail["web_url"], format!("{HOSTED_COMMITS}{id}"));
    assert_eq!(
        fixture.json("git/status")["remote"],
        json!({"host": HOSTED_HOST, "path": HOSTED_PATH})
    );
    git(
        fixture.root.path(),
        &["remote", "set-url", ORIGIN, HOSTED_PORT_REMOTE],
    );
    assert_eq!(
        fixture.json("git/status")["remote"],
        json!({"host": HOSTED_PORT_HOST, "path": HOSTED_PATH})
    );
    git(
        fixture.root.path(),
        &["remote", "set-url", ORIGIN, HOSTED_REMOTE],
    );
    fixture.refused_read("git/commit?id=zzzz", INVALID_ID);
    assert_eq!(
        fixture
            .get(&format!("git/commit?id={}", UNKNOWN_ID.repeat(SHA_LENGTH)))
            .status,
        StatusCode::NOT_FOUND
    );
}

#[test_case((); "commit_amend_undo")]
fn commits_amend_and_undo(_: ()) {
    let fixture = Fixture::new();
    fixture.refused(
        "git/commit",
        json!({"message": SECOND}),
        StatusCode::CONFLICT,
        NOTHING_STAGED,
    );
    fixture.refused(
        "git/commit",
        json!({"message": " \n"}),
        StatusCode::BAD_REQUEST,
        MESSAGE_REQUIRED,
    );
    fixture.refused(
        "git/undo-commit",
        json!({}),
        StatusCode::CONFLICT,
        ROOT_COMMIT,
    );

    fs::write(fixture.root.path().join(FILE), CHANGED).unwrap();
    fixture.post("git/stage", json!({"paths": [FILE]}));
    fixture.ok("git/commit", json!({"message": SECOND}));
    fs::write(fixture.root.path().join(FILE), TWO_LINES).unwrap();
    fixture.post("git/stage", json!({"paths": [FILE]}));
    fixture.ok("git/commit", json!({"message": "", "amend": true}));
    assert_eq!(summaries(&fixture.json("git/graph")), [SECOND, INITIAL]);
    assert_eq!(
        git(fixture.root.path(), &["show", &format!("HEAD:{FILE}")]),
        TWO_LINES
    );
    fixture.ok("git/commit", json!({"message": AMENDED, "amend": true}));
    assert_eq!(summaries(&fixture.json("git/graph")), [AMENDED, INITIAL]);

    let undone = fixture.ok("git/undo-commit", json!({}));

    assert_eq!(undone["commit"]["summary"], AMENDED);
    assert_eq!(undone["pushed"], false);
    assert_eq!(summaries(&fixture.json("git/graph")), [INITIAL]);
    assert_eq!(fixture.json("git/status")["staged"][0]["path"], FILE);
}

#[test_case((); "tracked_amend_force")]
fn commit_tracked_amends_and_force_pushes(_: ()) {
    let fixture = Fixture::new();
    let _remote = fixture.with_origin();
    fixture.ok("git/push", json!({"set_upstream": true}));
    fs::write(fixture.root.path().join(UNTRACKED), ORIGINAL).unwrap();
    fixture.refused(
        "git/commit",
        json!({"message": SECOND, "all": true}),
        StatusCode::CONFLICT,
        NOTHING_TRACKED,
    );

    fs::write(fixture.root.path().join(FILE), CHANGED).unwrap();
    fixture.ok("git/commit", json!({"message": SECOND, "all": true}));
    fixture.ok("git/push", json!({}));
    fs::write(fixture.root.path().join(FILE), TWO_LINES).unwrap();
    fixture.ok(
        "git/commit",
        json!({"message": AMENDED, "amend": true, "all": true}),
    );

    assert_eq!(
        summaries(&fixture.json(&format!("git/graph?source=ref&ref={MAIN}"))),
        [AMENDED, INITIAL]
    );
    assert_eq!(
        git(fixture.root.path(), &["show", &format!("HEAD:{FILE}")]),
        TWO_LINES
    );
    assert_eq!(
        fixture.json("git/status")["untracked"][0]["path"],
        UNTRACKED
    );
    fixture.upstream_is(1, 1);
    assert_eq!(
        fixture.post("git/push", json!({})).status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    fixture.ok("git/push", json!({"force": true}));
    fixture.upstream_is(0, 0);
}

#[test_case((); "merge_conflict")]
fn conflicts_are_listed_apart_and_block_commits(_: ()) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    git(root, &["switch", "-qc", FEATURE]);
    fixture.commit_file(THEIRS, SECOND);
    git(root, &["switch", "-q", MAIN]);
    fixture.commit_file(CHANGED, AMENDED);
    let merged = Command::new("git")
        .current_dir(root)
        .args(["merge", "-q", FEATURE])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", NO_CONFIG)
        .output()
        .unwrap();
    assert!(!merged.status.success(), "{MERGE_DID_NOT_CONFLICT}");

    let status = fixture.json("git/status");

    assert_eq!(status["conflicts"], json!([{"path": FILE, "status": "!"}]));
    assert_eq!(status["staged"], json!([]));
    assert_eq!(status["unstaged"], json!([]));
    fixture.refused(
        "git/commit",
        json!({"message": SECOND}),
        StatusCode::CONFLICT,
        UNRESOLVED,
    );
    fs::write(root.join(FILE), THEIRS).unwrap();
    fixture.post("git/stage", json!({"paths": [FILE]}));
    assert_eq!(fixture.json("git/status")["conflicts"], json!([]));
    fixture.ok("git/commit", json!({"message": SECOND}));
    assert_eq!(
        fixture.json("git/graph?limit=1")["commits"][0]["parents"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test_case((); "local_origin")]
fn refs_tell_the_upstream_and_sync_moves_it(_: ()) {
    let fixture = Fixture::new();
    fixture.refused(
        "git/push",
        json!({"set_upstream": true}),
        StatusCode::CONFLICT,
        NO_REMOTE,
    );
    let remote = fixture.with_origin();
    fixture.ok("git/push", json!({"set_upstream": true}));
    let refs = fixture.json("git/refs");
    assert_eq!(refs["current"], MAIN);
    assert_eq!(refs["remote_names"], json!([ORIGIN]));
    assert_eq!(refs["remotes"][0]["name"], ORIGIN_MAIN);
    assert_eq!(refs["upstream"]["name"], ORIGIN_MAIN);

    let other = TempDir::new().unwrap();
    git(
        other.path(),
        &["clone", "-q", remote.path().to_str().unwrap(), "."],
    );
    git(
        other.path(),
        &[
            "-c",
            "user.name=Other",
            "-c",
            "user.email=other@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            THEIRS,
        ],
    );
    git(
        other.path(),
        &["push", "-q", "origin", "HEAD:main", "HEAD:remote-only"],
    );
    fixture.commit_file(CHANGED, SECOND);
    fixture.ok("git/fetch", json!({"remote": ORIGIN}));
    fixture.upstream_is(1, 1);
    fixture.ok("git/pull", json!({"rebase": true}));
    fixture.upstream_is(1, 0);
    fixture.ok("git/push", json!({}));
    fixture.upstream_is(0, 0);
    assert_eq!(
        fixture.ok("git/undo-commit", json!({}))["pushed"],
        true,
        "{UNDO_NOT_WARNED}"
    );

    fixture.ok("git/switch", json!({"branch": "origin/remote-only"}));
    assert_eq!(fixture.json("git/refs")["current"], "remote-only");
    fixture.ok(
        "git/switch",
        json!({"branch": ORIGIN_MAIN, "fast_forward": true}),
    );
    assert_eq!(fixture.json("git/refs")["current"], MAIN);
    fixture.ok("git/fetch", json!({"all": true}));
    fixture.refused(
        "git/fetch",
        json!({"all": true, "remote": ORIGIN}),
        StatusCode::BAD_REQUEST,
        FETCH_ALL_EXCLUSIVE,
    );
    fixture.ok(
        "git/remote-branch/delete",
        json!({"name": "origin/remote-only"}),
    );
    assert!(
        !fixture.json("git/refs")["remotes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|remote| remote["name"] == "origin/remote-only")
    );
    assert_eq!(
        fixture
            .post("git/fetch", json!({"remote": "nowhere"}))
            .status,
        StatusCode::NOT_FOUND
    );
}

#[test_case((); "shallow_clone")]
fn a_shallow_clone_fetches_its_history_a_few_commits_or_all_at_once(_: ()) {
    let fixture = Fixture::new();
    for summary in [SECOND, THEIRS, FEATURE] {
        fixture.commit_file(summary, summary);
    }
    let origin = fixture.with_origin();
    git(fixture.root.path(), &["push", "-q", ORIGIN, MAIN]);
    for entry in fs::read_dir(fixture.root.path()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            fs::remove_dir_all(path).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
    }
    let url = format!("file://{}", origin.path().display());
    git(
        fixture.root.path(),
        &["clone", "-q", "--depth", "1", &url, "."],
    );
    let edge = |graph: &Value| {
        let commits = graph["commits"].as_array().unwrap();
        let boundaries: Vec<bool> = commits
            .iter()
            .map(|commit| commit["boundary"].as_bool().unwrap())
            .collect();
        (graph["shallow"].as_bool().unwrap(), boundaries)
    };

    let head = fixture.head();
    let commit_boundary = || {
        fixture.json(&format!("git/commit?id={head}"))["boundary"]
            .as_bool()
            .unwrap()
    };

    assert_eq!(edge(&fixture.json("git/graph")), (true, vec![true]));
    assert!(commit_boundary());
    fixture.ok("git/fetch", json!({"deepen": 2}));
    assert!(!commit_boundary());
    assert_eq!(
        edge(&fixture.json("git/graph")),
        (true, vec![false, false, true])
    );
    fixture.refused(
        "git/fetch",
        json!({"deepen": 1, "unshallow": true}),
        StatusCode::BAD_REQUEST,
        DEEPEN_EXCLUSIVE,
    );
    fixture.ok("git/fetch", json!({"unshallow": true}));
    assert_eq!(edge(&fixture.json("git/graph")), (false, vec![false; 4]));
    fixture.refused(
        "git/fetch",
        json!({"unshallow": true}),
        StatusCode::CONFLICT,
        NOT_SHALLOW,
    );
}

#[test_case((); "branch_tag_pick")]
fn branches_tags_detached_heads_and_picks(_: ()) {
    let fixture = Fixture::new();
    let initial = fixture.head();
    fixture.ok("git/branch", json!({"name": FEATURE}));
    assert_eq!(fixture.json("git/refs")["current"], FEATURE);
    let picked = fixture.commit_file(CHANGED, SECOND);
    fixture.ok("git/switch", json!({"branch": MAIN}));
    assert_eq!(fixture.read_file(), ORIGINAL);

    fixture.ok("git/cherry-pick", json!({"id": picked}));
    assert_eq!(summaries(&fixture.json("git/graph")), [SECOND, INITIAL]);
    assert_eq!(fixture.read_file(), CHANGED);

    fixture.ok(
        "git/tag",
        json!({"name": TAG, "id": initial, "message": TAG_MESSAGE}),
    );
    assert_eq!(
        fixture.json("git/refs")["tags"],
        json!([{"name": TAG, "target": initial}])
    );
    fixture.refused(
        "git/branch",
        json!({"name": FEATURE}),
        StatusCode::CONFLICT,
        BRANCH_EXISTS,
    );
    fixture.ok("git/branch", json!({"name": FROM_INITIAL, "from": initial}));
    assert_eq!(fixture.head(), initial);
    fixture.ok("git/branch", json!({"name": FROM_TAG, "from": TAG}));
    assert_eq!(fixture.head(), initial);
    fixture.ok("git/switch", json!({"branch": MAIN}));
    fixture.ok("git/branch", json!({"name": FROM_BRANCH, "from": FEATURE}));
    assert_eq!(fixture.head(), picked);
    fixture.refused(
        "git/branch",
        json!({"name": AMENDED, "from": OPTION}),
        StatusCode::NOT_FOUND,
        OPTION,
    );

    fixture.ok("git/checkout-detached", json!({"id": &picked[..SHORT_ID]}));
    assert_eq!(fixture.json("git/refs")["current"], Value::Null);
    assert_eq!(fixture.head(), picked);
    fixture.refused("git/push", json!({}), StatusCode::CONFLICT, DETACHED);
    assert_eq!(
        fixture
            .post("git/switch", json!({"branch": "missing"}))
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fixture
            .post(
                "git/cherry-pick",
                json!({"id": UNKNOWN_ID.repeat(SHA_LENGTH)})
            )
            .status,
        StatusCode::NOT_FOUND
    );
}

#[test_case((); "merge_and_abort")]
fn merges_fast_forward_stop_on_conflicts_and_abort(_: ()) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let initial = fixture.head();
    git(root, &["switch", "-qc", FEATURE]);
    let feature = fixture.commit_file(CHANGED, SECOND);
    git(root, &["switch", "-q", MAIN]);
    let merging = |expected_head: &str, strategy: &str| json!({"revision": feature, "name": FEATURE, "expected_branch": MAIN, "expected_head": expected_head, "strategy": strategy});

    fixture.refused(
        "git/merge",
        merging(&initial[..SHORT_ID], "fast_forward_only"),
        StatusCode::BAD_REQUEST,
        FULL_HEAD_REQUIRED,
    );
    fixture.refused(
        "git/merge",
        json!({"revision": feature, "expected_branch": FEATURE, "expected_head": initial}),
        StatusCode::CONFLICT,
        STALE_HEAD,
    );
    fixture.ok("git/merge", merging(&initial, "fast_forward_only"));
    assert_eq!(fixture.head(), feature);
    git(root, &["reset", "-q", "--hard", &initial]);
    let main = fixture.commit_file(THEIRS, AMENDED);
    fixture.refused(
        "git/merge",
        merging(&initial, "merge"),
        StatusCode::CONFLICT,
        STALE_HEAD,
    );

    let reply = fixture.post("git/merge", merging(&main, "no_fast_forward"));
    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
    assert_eq!(
        serde_json::from_str::<Value>(&reply.body).unwrap(),
        json!({"error": MERGE_CONFLICTS, "reason": MERGE_CONFLICTS_REASON})
    );
    let status = fixture.json("git/status");
    assert_eq!(status["operation"], "merge");
    assert_eq!(status["conflicts"][0]["path"], FILE);
    fixture.refused(
        "git/merge",
        merging(&main, "merge"),
        StatusCode::CONFLICT,
        IN_PROGRESS,
    );

    fixture.refused(
        "git/abort",
        json!({"expected": "rebase"}),
        StatusCode::CONFLICT,
        OTHER_IN_PROGRESS,
    );
    assert_eq!(fixture.json("git/status")["operation"], "merge");
    fixture.ok("git/abort", json!({"expected": "merge"}));
    assert_eq!(fixture.json("git/status")["operation"], Value::Null);
    assert_eq!(fixture.head(), main);
    assert_eq!(fixture.read_file(), THEIRS);
    fixture.refused(
        "git/abort",
        json!({"expected": "merge"}),
        StatusCode::CONFLICT,
        NOTHING_IN_PROGRESS,
    );
}

#[test_case((); "conflicting_pick")]
fn an_abort_names_the_operation_status_reports(_: ()) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    git(root, &["switch", "-qc", FEATURE]);
    let picked = fixture.commit_file(CHANGED, SECOND);
    git(root, &["switch", "-q", MAIN]);
    let main = fixture.commit_file(THEIRS, AMENDED);

    let pick = fixture.post("git/cherry-pick", json!({"id": picked}));

    assert_eq!(
        pick.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        pick.body
    );
    assert_eq!(fixture.json("git/status")["operation"], PICK_OPERATION);
    fixture.refused(
        "git/abort",
        json!({"expected": MERGE_OPERATION}),
        StatusCode::CONFLICT,
        OTHER_IN_PROGRESS,
    );
    fixture.ok("git/abort", json!({"expected": PICK_OPERATION}));
    assert_eq!(fixture.json("git/status")["operation"], Value::Null);
    assert_eq!(fixture.head(), main);
    assert_eq!(fixture.read_file(), THEIRS);
}

#[test_case((); "delete_refs")]
fn branches_and_tags_delete_unless_checked_out_or_unmerged(_: ()) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    git(root, &["branch", FROM_INITIAL]);
    git(root, &["switch", "-qc", FEATURE]);
    fixture.commit_file(CHANGED, SECOND);
    git(root, &["switch", "-q", MAIN]);
    git(root, &["tag", TAG]);

    fixture.refused(
        "git/branch/delete",
        json!({"name": MAIN}),
        StatusCode::CONFLICT,
        CURRENT_BRANCH,
    );
    fixture.refused(
        "git/branch/delete",
        json!({"name": FEATURE}),
        StatusCode::CONFLICT,
        UNMERGED,
    );
    fixture.ok("git/branch/delete", json!({"name": FROM_INITIAL}));
    fixture.ok("git/branch/delete", json!({"name": FEATURE, "force": true}));
    fixture.ok("git/tag/delete", json!({"name": TAG}));
    fixture.refused(
        "git/tag/delete",
        json!({"name": TAG}),
        StatusCode::NOT_FOUND,
        NO_SUCH_TAG,
    );

    let refs = fixture.json("git/refs");
    assert_eq!(refs["branches"].as_array().unwrap().len(), 1);
    assert_eq!(refs["branches"][0]["name"], MAIN);
    assert_eq!(refs["tags"], json!([]));
}

#[test_case((); "stash_lifecycle")]
fn stash_pushes_lists_applies_pops_and_drops(_: ()) {
    let fixture = Fixture::new();
    let untracked = fixture.root.path().join(UNTRACKED);
    fs::write(fixture.root.path().join(FILE), CHANGED).unwrap();
    fs::write(&untracked, ORIGINAL).unwrap();
    fixture.ok(
        "git/stash",
        json!({"message": STASH_MESSAGE, "include_untracked": true}),
    );
    assert_eq!(fixture.read_file(), ORIGINAL);
    assert!(!untracked.exists());
    let listed = fixture.json("git/stashes")["stashes"].clone();
    assert_eq!(listed[0]["index"], 0);
    assert_eq!(listed[0]["message"], STASH_MESSAGE);
    assert_eq!(listed[0]["branch"], MAIN);
    let id = listed[0]["id"].as_str().unwrap().to_owned();

    fixture.refused(
        "git/stash/apply",
        json!({"index": 1}),
        StatusCode::NOT_FOUND,
        NO_SUCH_STASH,
    );
    fixture.refused(
        "git/stash/pop",
        json!({"index": 0, "id": UNKNOWN_ID.repeat(SHA_LENGTH)}),
        StatusCode::CONFLICT,
        STASH_CHANGED,
    );
    fixture.ok("git/stash/apply", json!({"index": 0, "id": id}));
    assert_eq!(fixture.read_file(), CHANGED);
    assert_eq!(fixture.json("git/stashes")["stashes"][0]["id"], id);
    git(fixture.root.path(), &["reset", "-q", "--hard"]);
    fs::remove_file(&untracked).unwrap();
    fixture.ok("git/stash/pop", json!({"index": 0, "id": id}));
    assert_eq!(fixture.read_file(), CHANGED);
    assert!(untracked.exists());
    assert_eq!(fixture.json("git/stashes")["stashes"], json!([]));

    fixture.post("git/stage", json!({"paths": [FILE]}));
    fixture.ok("git/stash", json!({"staged_only": true}));
    let status = fixture.json("git/status");
    assert_eq!(status["staged"], json!([]));
    assert_eq!(status["untracked"][0]["path"], UNTRACKED);
    fixture.ok("git/stash/drop", json!({"index": 0}));
    assert_eq!(fixture.json("git/stashes")["stashes"], json!([]));
    assert_eq!(fixture.read_file(), ORIGINAL);
}

#[test_case("git/branch", json!({"name": "-D"}), INVALID_BRANCH; "branch_option")]
#[test_case("git/branch", json!({"name": "a..b"}), INVALID_BRANCH; "branch_range")]
#[test_case("git/tag", json!({"name": "-f", "id": "abcd"}), INVALID_TAG; "tag_option")]
#[test_case("git/tag", json!({"name": "v1", "id": "HEAD"}), INVALID_ID; "tag_symbolic_id")]
#[test_case("git/checkout-detached", json!({"id": "abc"}), INVALID_ID; "short_id")]
#[test_case("git/cherry-pick", json!({"id": "-n"}), INVALID_ID; "id_option")]
#[test_case("git/merge", json!({"revision": "-n", "expected_branch": "main", "expected_head": "abcd"}), INVALID_ID; "merge_option")]
#[test_case("git/merge", json!({"revision": "abcd", "expected_branch": "main", "expected_head": "abcd", "name": "a\nb"}), INVALID_MERGE_NAME; "merge_name_control")]
#[test_case("git/stash", json!({"staged_only": true, "include_untracked": true}), STASH_EXCLUSIVE; "stash_exclusive")]
#[test_case("git/fetch", json!({"refspec": "+refs/pull/1/head:refs/heads/main"}), INVALID_REFSPEC; "forced_refspec")]
#[test_case("git/fetch", json!({"refspec": "refs/pull/1/head:refs/tags/v1"}), INVALID_REFSPEC; "refspec_into_a_tag")]
#[test_case("git/fetch", json!({"refspec": "refs/heads/main:refs/heads/main"}), INVALID_REFSPEC; "branch_over_a_branch")]
#[test_case("git/publish", json!({"https_url": PUBLISHED_URL, "remote": "-f"}), INVALID_REMOTE; "option_like_remote")]
#[test_case("git/publish", json!({"https_url": "http://example.invalid/team/repo.git", "remote": ORIGIN}), INVALID_URL; "plain_http_address")]
#[test_case("git/publish", json!({"https_url": PUBLISHED_URL, "ssh_url": "--upload-pack=touch", "remote": ORIGIN}), INVALID_URL; "option_like_ssh_address")]
fn invalid_requests_are_refused_before_git_runs(suffix: &str, body: Value, message: &str) {
    let fixture = Fixture::new();
    fixture.refused(suffix, body, StatusCode::BAD_REQUEST, message);
}

#[test_case((); "change_request_checkout")]
fn a_change_request_fetches_into_a_branch_and_switches_only_onto_a_clean_tree(_: ()) {
    let fixture = Fixture::new();
    let remote = fixture.with_origin();
    git(fixture.root.path(), &["push", "-q", ORIGIN, MAIN]);
    git(remote.path(), &["update-ref", CHANGE_REQUEST_HEAD, MAIN]);
    let fetched = format!("{CHANGE_REQUEST_HEAD}:refs/heads/{CHANGE_REQUEST_BRANCH}");
    fixture.ok("git/fetch", json!({"remote": ORIGIN, "refspec": fetched}));
    let switch = json!({"branch": CHANGE_REQUEST_BRANCH, "refuse_dirty": CHANGE_REQUEST});

    fs::write(fixture.root.path().join(FILE), CHANGED).unwrap();
    fixture.refused(
        "git/switch",
        switch.clone(),
        StatusCode::CONFLICT,
        &format!("{UNCOMMITTED_BEFORE} {CHANGE_REQUEST} {UNCOMMITTED_AFTER}"),
    );
    assert_eq!(fixture.json("git/refs")["current"], MAIN);

    git(fixture.root.path(), &["checkout", "-q", "--", FILE]);
    fs::write(fixture.root.path().join(UNTRACKED), ORIGINAL).unwrap();
    fixture.ok("git/switch", switch);
    assert_eq!(fixture.json("git/refs")["current"], CHANGE_REQUEST_BRANCH);
}

fn templates_query(base: &str, files: &str, directories: &str) -> String {
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("base", base)
        .append_pair("files", files)
        .append_pair("directories", directories)
        .append_pair("preferred", PREFERRED_TEMPLATE)
        .finish();
    format!("change-request-templates?{query}")
}

#[test_case((); "templates")]
fn templates_come_from_the_base_branch_the_preferred_one_first(_: ()) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    fs::create_dir_all(root.join(TEMPLATE_DIRECTORY)).unwrap();
    for (path, body) in [
        (TEMPLATE_FILE.to_owned(), SECOND),
        (format!("{TEMPLATE_DIRECTORY}/{OTHER_TEMPLATE}"), THEIRS),
        (
            format!("{TEMPLATE_DIRECTORY}/{PREFERRED_TEMPLATE}"),
            ORIGINAL,
        ),
    ] {
        fs::write(root.join(&path), body).unwrap();
    }
    git(root, &["switch", "-qc", FEATURE]);
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", SECOND]);
    git(root, &["switch", "-q", MAIN]);
    let files = json!([TEMPLATE_FILE]).to_string();
    let directories = json!([TEMPLATE_DIRECTORY]).to_string();

    let found = fixture.json(&templates_query(FEATURE, &files, &directories));
    let none = fixture.json(&templates_query(MAIN, &files, &directories));

    assert_eq!(
        found["items"],
        json!([
            {"name": TEMPLATE_FILE, "path": TEMPLATE_FILE, "body": SECOND},
            {
                "name": PREFERRED_TEMPLATE,
                "path": format!("{TEMPLATE_DIRECTORY}/{PREFERRED_TEMPLATE}"),
                "body": ORIGINAL,
            },
            {
                "name": OTHER_TEMPLATE,
                "path": format!("{TEMPLATE_DIRECTORY}/{OTHER_TEMPLATE}"),
                "body": THEIRS,
            },
        ])
    );
    assert_eq!(none["items"], json!([]));
    let too_many = json!(vec![TEMPLATE_FILE; MAX_TEMPLATE_PATHS + 1]).to_string();
    for files in [String::from("not json"), too_many] {
        fixture.refused_read(&templates_query(MAIN, &files, &directories), TEMPLATE_PATHS);
    }
}

#[test_case((); "publish")]
fn publishing_adds_the_remote_pushes_and_refuses_a_remote_taken(_: ()) {
    let fixture = Fixture::new();
    let remote = TempDir::new().unwrap();
    git(remote.path(), &["init", "-q", "--bare", "-b", MAIN]);
    git(
        fixture.root.path(),
        &[
            "config",
            &format!("url.file://{}.insteadOf", remote.path().display()),
            PUBLISHED_URL,
        ],
    );
    let request = |url: &str| json!({"https_url": url, "remote": ORIGIN});

    let published = fixture.ok("git/publish", request(PUBLISHED_URL));

    assert_eq!(published["remote"], ORIGIN);
    assert_eq!(published["pushed"], true, "{published}");
    assert_eq!(
        git(remote.path(), &["rev-parse", MAIN]).trim(),
        fixture.head()
    );
    assert_eq!(fixture.json("git/refs")["upstream"]["name"], ORIGIN_MAIN);
    assert_eq!(
        fixture.ok("git/publish", request(PUBLISHED_URL))["remote"],
        ORIGIN
    );
    fixture.refused(
        "git/publish",
        request(OTHER_PUBLISHED_URL),
        StatusCode::CONFLICT,
        REMOTE_TAKEN,
    );
}

#[test_case("tree"; "read")]
#[test_case("git/status"; "git")]
fn active_removals_refuse_new_requests(endpoint: &str) {
    let fixture = Fixture::new();
    let _claim = fixture.removals.claim(fixture.root.path()).unwrap();
    assert_eq!(fixture.get(endpoint).status, StatusCode::CONFLICT);
    assert_eq!(fixture.post("write", json!({"path": FILE, "contents": CHANGED, "expected_hash": hash(ORIGINAL.as_bytes())})).status, StatusCode::CONFLICT);
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(FILE)).unwrap(),
        ORIGINAL
    );
    assert_eq!(
        fixture.post("watch/ticket", json!({})).status,
        StatusCode::CONFLICT
    );
}

#[test_case((); "shared_reads_exclusive_writes")]
fn requests_share_reads_but_exclude_writes_and_removals(_: ()) {
    let fixture = Fixture::new();
    let runtime = Builder::new_current_thread().enable_time().build().unwrap();
    let first = runtime
        .block_on(
            fixture
                .removals
                .use_worktree(fixture.root.path(), Access::Read),
        )
        .unwrap();
    let second = runtime
        .block_on(
            fixture
                .removals
                .use_worktree(fixture.root.path(), Access::Read),
        )
        .unwrap();
    for endpoint in [
        "tree",
        "git/status",
        "read?path=hello.txt",
        "quick-open?q=hello",
    ] {
        assert_eq!(fixture.get(endpoint).status, StatusCode::OK);
    }
    assert!(!fixture.removals.is_removing(fixture.root.path()));
    assert!(fixture.removals.claim(fixture.root.path()).is_none());
    drop(first);
    assert!(fixture.removals.claim(fixture.root.path()).is_none());
    drop(second);
    let writer = runtime
        .block_on(
            fixture
                .removals
                .use_worktree(fixture.root.path(), Access::Write),
        )
        .unwrap();
    assert!(fixture.removals.claim(fixture.root.path()).is_none());
    drop(writer);
    assert!(fixture.removals.claim(fixture.root.path()).is_some());
}

#[test_case((); "save_waits_for_inflight_read")]
fn save_waits_for_a_slow_read(_: ()) {
    let fixture = Fixture::new();
    let runtime = Builder::new_current_thread().enable_time().build().unwrap();
    let reader = runtime
        .block_on(
            fixture
                .removals
                .use_worktree(fixture.root.path(), Access::Read),
        )
        .unwrap();
    thread::scope(|scope| {
        let save = scope.spawn(|| fixture.post("write", json!({"path": FILE, "contents": CHANGED, "expected_hash": hash(ORIGINAL.as_bytes())})));
        runtime
            .block_on(async {
                timeout(
                    SOCKET_DEADLINE,
                    fixture.removals.wait_for_writer(fixture.root.path()),
                )
                .await
            })
            .unwrap();
        assert_eq!(
            fs::read_to_string(fixture.root.path().join(FILE)).unwrap(),
            ORIGINAL
        );
        drop(reader);
        let reply = save.join().unwrap();
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    });
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(FILE)).unwrap(),
        CHANGED
    );
}

/// A save over a file another save or program holds locked answers 503, which the web saver
/// retries, not 412, which it takes as a conflict.
#[cfg(unix)]
#[test_case(false ; "as_text")]
#[test_case(true ; "as_bytes")]
fn a_save_over_a_file_another_program_holds_is_one_to_retry(bytes: bool) {
    let fixture = Fixture::new();
    let path = fixture.root.path().join(FILE);
    let held = fs::File::open(&path).unwrap();
    held.lock().unwrap();
    let expected_hash = hash(ORIGINAL.as_bytes());

    let reply = match bytes {
        true => fixture.server.send(
            Method::PUT,
            &fixture.url(&format!(
                "write-bytes?path={FILE}&expected_hash={expected_hash}"
            )),
            |request| request.bearer_auth(&fixture.token).body(CHANGED),
        ),
        false => fixture.post(
            "write",
            json!({"path": FILE, "contents": CHANGED, "expected_hash": expected_hash}),
        ),
    };

    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.body
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), ORIGINAL);
}

/// A replacement in a file another save or program holds locked leaves the file as it was and
/// says it is busy and to try again, rather than that it changed.
#[cfg(unix)]
#[test]
fn a_replacement_in_a_file_another_program_holds_says_to_try_again() {
    let fixture = Fixture::new();
    let path = fixture.root.path().join(FILE);
    fs::write(&path, REPLACE_TEXT).unwrap();
    let held = fs::File::open(&path).unwrap();
    held.lock().unwrap();

    let reply = fixture.post(
        "replace/apply",
        json!({"query": "hello", "replacement": "edited", "files": [{"path": FILE, "expected_hash": hash(REPLACE_TEXT.as_bytes())}]}),
    );

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(
        serde_json::from_str::<Value>(&reply.body).unwrap()["files"],
        json!([{ "path": FILE, "status": "failed", "error": BUSY }])
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), REPLACE_TEXT);
}

#[test_case(false; "literal_replacement")]
#[test_case(true; "regex_capture_replacement")]
fn replacement_previews_and_applies_all_matches_in_selected_files(regex: bool) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(FILE), REPLACE_TEXT).unwrap();
    let query = if regex { "h(ello)" } else { "hello" };
    let replacement = if regex { "edit${1}" } else { "edited" };
    let after = if regex {
        "editello editello\r\nπ editello\n"
    } else {
        REPLACE_AFTER
    };
    let request = json!({"query": query, "replacement": replacement, "regex": regex});
    let reply = fixture.post("replace/preview", request.clone());
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let preview: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(preview["truncated"], false);
    assert_eq!(preview["files"][0]["path"], FILE);
    assert_eq!(preview["files"][0]["hash"], hash(REPLACE_TEXT.as_bytes()));
    assert_eq!(preview["files"][0]["matches"].as_array().unwrap().len(), 3);
    assert_eq!(
        preview["files"][0]["matches"][2],
        json!({"line": 2, "column": 3, "before": "hello", "after": if regex { "editello" } else { "edited" }})
    );
    let mut request = request;
    request["files"] = json!([{ "path": FILE, "expected_hash": preview["files"][0]["hash"] }]);
    let applied = fixture.post("replace/apply", request.clone());
    assert_eq!(applied.status, StatusCode::OK, "{}", applied.body);
    let applied: Value = serde_json::from_str(&applied.body).unwrap();
    assert_eq!(
        applied["files"],
        json!([{ "path": FILE, "status": "replaced", "count": 3, "hash": hash(after.as_bytes()) }])
    );
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(FILE)).unwrap(),
        after
    );
    let retried = fixture.post("replace/apply", request);
    assert_eq!(retried.status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&retried.body).unwrap()["files"][0]["status"],
        "stale"
    );
}

#[test_case((); "mixed_results_and_golden_contract")]
fn replacement_reports_stale_binary_large_and_vanished_files(_: ()) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(REPLACE_BINARY), BINARY).unwrap();
    fs::write(fixture.root.path().join(REPLACE_STALE), CHANGED).unwrap();
    fs::File::create(fixture.root.path().join(REPLACE_LARGE))
        .unwrap()
        .set_len(caudra_files::search::engine::MAX_FILE_SIZE + 1)
        .unwrap();
    let preview = fixture.post(
        "replace/preview",
        json!({"query": "hello", "replacement": "edited"}),
    );
    assert_eq!(preview.status, StatusCode::OK, "{}", preview.body);
    let preview: Value = serde_json::from_str(&preview.body).unwrap();
    assert_eq!(preview["files"].as_array().unwrap().len(), 1);
    let files: Vec<_> = [
        FILE,
        REPLACE_STALE,
        REPLACE_BINARY,
        REPLACE_LARGE,
        REPLACE_MISSING,
    ]
    .into_iter()
    .map(|path| json!({"path": path, "expected_hash": hash(ORIGINAL.as_bytes())}))
    .collect();
    let reply = fixture.post(
        "replace/apply",
        json!({"query": "hello", "replacement": "edited", "files": files}),
    );
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let apply: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(
        apply["files"],
        json!([
            {"path": FILE, "status": "replaced", "hash": hash(CHANGED.as_bytes()), "count": 1},
            {"path": REPLACE_STALE, "status": "stale"},
            {"path": REPLACE_BINARY, "status": "skipped", "reason": "binary"},
            {"path": REPLACE_LARGE, "status": "skipped", "reason": "too_large"},
            {"path": REPLACE_MISSING, "status": "skipped", "reason": "vanished"},
        ])
    );
    assert_eq!(
        fs::read(fixture.root.path().join(REPLACE_BINARY)).unwrap(),
        BINARY
    );
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(REPLACE_STALE)).unwrap(),
        CHANGED
    );
    let value = json!({"preview": preview, "apply": apply});
    let rendered = format!("{}\n", serde_json::to_string_pretty(&value).unwrap());
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(REPLACE_FIXTURE);
    if std::env::var_os(UPDATE_FIXTURES).is_some() {
        fs::write(&path, &rendered).unwrap();
    }
    assert_eq!(fs::read_to_string(path).unwrap(), rendered);
}

#[test_case(MAX_PREVIEW_MATCHES, false; "exact_match_cap")]
#[test_case(MAX_PREVIEW_MATCHES + 1, true; "truncated_match_cap")]
fn replacement_preview_reports_its_cap(count: usize, truncated: bool) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(FILE), "hello ".repeat(count)).unwrap();
    let reply = fixture.post(
        "replace/preview",
        json!({"query": "hello", "replacement": "edited"}),
    );
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let reply: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(reply["limit"], MAX_PREVIEW_MATCHES);
    assert_eq!(
        reply["files"][0]["matches"].as_array().unwrap().len(),
        MAX_PREVIEW_MATCHES
    );
    assert_eq!(reply["truncated"], truncated);
}

#[test_case((); "preview_byte_cap")]
fn replacement_preview_bounds_large_matches(_: ()) {
    let fixture = Fixture::new();
    fs::write(
        fixture.root.path().join(FILE),
        "a".repeat(MAX_PREVIEW_BYTES + 1),
    )
    .unwrap();
    let reply = fixture.post(
        "replace/preview",
        json!({"query": "a+", "regex": true, "replacement": "b"}),
    );
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let reply: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(reply["byte_limit"], MAX_PREVIEW_BYTES);
    assert_eq!(reply["files"], json!([]));
    assert_eq!(reply["truncated"], true);
}

#[test_case("../outside"; "parent")]
#[test_case("/etc/passwd"; "absolute")]
#[test_case(".git/config"; "git_metadata")]
fn replacement_refuses_unconfined_paths_before_writing_any_file(path: &str) {
    let fixture = Fixture::new();
    let files: Vec<_> = [FILE, path]
        .into_iter()
        .map(|path| json!({"path": path, "expected_hash": hash(ORIGINAL.as_bytes())}))
        .collect();
    let reply = fixture.post(
        "replace/apply",
        json!({"query": "hello", "replacement": "edited", "files": files}),
    );
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(FILE)).unwrap(),
        ORIGINAL
    );
}

#[cfg(unix)]
#[test_case((); "escaping_symlink")]
fn replacement_never_follows_escaping_links(_: ()) {
    let fixture = Fixture::new();
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join(FILE), ORIGINAL).unwrap();
    symlink(outside.path().join(FILE), fixture.root.path().join(LINK)).unwrap();
    let preview = fixture.post(
        "replace/preview",
        json!({"query": "hello", "replacement": "edited"}),
    );
    assert_eq!(preview.status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&preview.body).unwrap()["files"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let applied = fixture.post("replace/apply", json!({"query": "hello", "replacement": "edited", "files": [{"path": LINK, "expected_hash": hash(ORIGINAL.as_bytes())}]}));
    assert_eq!(applied.status, StatusCode::FORBIDDEN);
    assert_eq!(
        fs::read_to_string(outside.path().join(FILE)).unwrap(),
        ORIGINAL
    );
}

#[test_case(false; "respect_ignored")]
#[test_case(true; "include_ignored")]
fn replacement_respects_search_filters(include_ignored: bool) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(".gitignore"), "ignored.txt\n").unwrap();
    for path in ["ignored.txt", "excluded.txt", "other.rs"] {
        fs::write(fixture.root.path().join(path), ORIGINAL).unwrap();
    }
    let mut request = json!({"query": "hello", "replacement": "edited", "include": "*.txt", "exclude": "excluded.*", "include_ignored": include_ignored});
    let preview = fixture.post("replace/preview", request.clone());
    assert_eq!(preview.status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&preview.body).unwrap()["files"]
            .as_array()
            .unwrap()
            .len(),
        if include_ignored { 2 } else { 1 }
    );
    request["files"] = json!([{"path": "ignored.txt", "expected_hash": hash(ORIGINAL.as_bytes())}, {"path": "excluded.txt", "expected_hash": hash(ORIGINAL.as_bytes())}]);
    let reply = fixture.post("replace/apply", request);
    assert_eq!(reply.status, StatusCode::OK);
    let reply: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(
        reply["files"][0]["status"],
        if include_ignored {
            "replaced"
        } else {
            "skipped"
        }
    );
    assert_eq!(reply["files"][1]["reason"], "excluded");
    assert_eq!(
        fs::read_to_string(fixture.root.path().join(FILE)).unwrap(),
        ORIGINAL
    );
}

fn socket_request(fixture: &Fixture, stream: &str, ticket: &str) -> Request<()> {
    let url = format!(
        "{}{}",
        fixture
            .server
            .origin()
            .replacen("http:", "ws:", 1)
            .trim_end_matches('/'),
        fixture.url(&format!("{stream}/connect"))
    );
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("origin", fixture.server.origin().parse().unwrap());
    request.headers_mut().insert(
        "sec-websocket-protocol",
        format!("{PROTOCOL}, caudra.ticket.{ticket}")
            .parse()
            .unwrap(),
    );
    request
}

async fn socket(fixture: &Fixture, stream: &str, ticket: &str) -> Socket {
    connect_async(socket_request(fixture, stream, ticket))
        .await
        .unwrap()
        .0
}

#[test_case("search", "watch"; "search_ticket_cannot_watch")]
#[test_case("watch", "search"; "watch_ticket_cannot_search")]
#[test_case("intel", "watch"; "intel_ticket_cannot_watch")]
#[test_case("watch", "intel"; "watch_ticket_cannot_intel")]
fn tickets_are_scoped_and_one_use(minted: &str, other: &str) {
    let fixture = Fixture::new();
    let ticket = fixture.ticket(minted);
    let second = fixture.ticket(minted);
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let Err(SocketError::Http(response)) =
            connect_async(socket_request(&fixture, other, &ticket)).await
        else {
            panic!("{REFUSED_SOCKET}")
        };
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let ticket = second;
        let mut connection = socket(&fixture, minted, &ticket).await;
        assert_eq!(frame(&mut connection).await["type"], "ready");
        let Err(SocketError::Http(response)) =
            connect_async(socket_request(&fixture, minted, &ticket)).await
        else {
            panic!("{REFUSED_SOCKET}")
        };
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        connection.close(None).await.unwrap();
    });
}

#[test_case("search", false; "search_revocation")]
#[test_case("watch", false; "watch_revocation")]
#[test_case("search", true; "search_shutdown")]
#[test_case("watch", true; "watch_shutdown")]
#[test_case("intel", false; "intel_revocation")]
#[test_case("intel", true; "intel_shutdown")]
fn sockets_close_on_revocation_and_shutdown(stream: &str, shutdown: bool) {
    let fixture = Fixture::new();
    let ticket = fixture.ticket(stream);
    let device = fixture.server.device_id(&fixture.token);
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let mut connection = runtime.block_on(async {
        let mut connection = socket(&fixture, stream, &ticket).await;
        assert_eq!(frame(&mut connection).await["type"], "ready");
        connection
    });
    if shutdown {
        fixture.server.server.stop().unwrap();
    } else {
        fixture.server.sign_out(&device);
    }
    runtime.block_on(async {
        timeout(SOCKET_DEADLINE, async {
            while let Some(Ok(message)) = connection.next().await {
                if let Message::Close(_) = message {
                    return;
                }
            }
        })
        .await
        .expect(CLOSED_SOCKET);
    });
}

#[test_case((); "cancel_and_reuse")]
fn search_acknowledges_cancellation_and_accepts_another_query(_: ()) {
    let fixture = Fixture::new();
    let ticket = fixture.ticket("search");
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let mut connection = socket(&fixture, "search", &ticket).await;
        assert_eq!(frame(&mut connection).await["type"], "ready");
        for input in [json!({"op": "search", "id": 1, "query": "workbench"}), json!({"op": "cancel", "id": 1})] {
            connection.send(Message::Text(input.to_string().into())).await.unwrap();
        }
        loop {
            let event = frame(&mut connection).await;
            if event["type"] == "done" && event["cancelled"] == true { break; }
        }
        connection.send(Message::Text(json!({"op": "search", "id": 2, "query": "^hello", "regex": true, "case_sensitive": true}).to_string().into())).await.unwrap();
        let hit = frame(&mut connection).await;
        assert_eq!(hit["id"], 2);
        assert_eq!(hit["path"], FILE);
        assert_eq!(frame(&mut connection).await["type"], "done");
        connection.close(None).await.unwrap();
    });
}

async fn frame(socket: &mut Socket) -> Value {
    timeout(SOCKET_DEADLINE, async {
        loop {
            match socket.next().await.unwrap().unwrap() {
                Message::Text(text) => return serde_json::from_str(&text).unwrap(),
                Message::Ping(bytes) => socket.send(Message::Pong(bytes)).await.unwrap(),
                _ => (),
            }
        }
    })
    .await
    .unwrap()
}

#[test_case((); "search_stream")]
fn search_streams_hits_and_completes(_: ()) {
    let fixture = Fixture::new();
    let ticket = fixture.ticket("search");
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let mut socket = socket(&fixture, "search", &ticket).await;
        assert_eq!(frame(&mut socket).await["type"], "ready");
        socket
            .send(Message::Text(
                json!({"op": "search", "id": 1, "query": "workbench", "include": "*.txt"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let hit = frame(&mut socket).await;
        assert_eq!(hit["type"], "hit");
        assert_eq!(hit["path"], FILE);
        assert_eq!(hit["line"], 1);
        assert_eq!(frame(&mut socket).await["type"], "done");
        socket
            .send(Message::Text(
                json!({"op": "search", "id": 2, "query": "workbench", "exclude": "*.txt"})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        assert_eq!(frame(&mut socket).await["type"], "done");
        socket.close(None).await.unwrap();
    });
}

#[test_case((); "watch_stream")]
fn watch_delivers_a_file_write_after_ready(_: ()) {
    let fixture = Fixture::new();
    let ticket = fixture.ticket("watch");
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let mut socket = socket(&fixture, "watch", &ticket).await;
        assert_eq!(frame(&mut socket).await["type"], "ready");
        let clean = frame(&mut socket).await;
        assert_eq!(clean["type"], "git", "{clean}");
        assert_eq!(clean["status"]["unstaged"], json!([]), "{clean}");
        let saved = thread::scope(|scope| scope.spawn(|| fixture.post("write", json!({"path": FILE, "contents": CHANGED, "expected_hash": hash(ORIGINAL.as_bytes())}))).join().unwrap());
        assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
        changes_until(&mut socket, FILE).await;
        let modified = json!([{"path": FILE, "status": "M"}]);
        loop {
            let event = frame(&mut socket).await;
            if event["type"] == "git" && event["status"]["unstaged"] == modified {
                break;
            }
        }
        socket.close(None).await.unwrap();
    });
}

#[test_case((); "outside_git")]
fn a_project_outside_git_browses_edits_and_watches_without_git(_: ()) {
    let fixture = Fixture::outside_git();
    assert_eq!(fixture.json("tree")["entries"][0]["path"], FILE);
    assert_eq!(fixture.get(&format!("read?path={FILE}")).body, ORIGINAL);
    let status = fixture.get("git/status");
    assert_eq!(
        status.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        status.body
    );
    let ticket = fixture.ticket("watch");
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let mut socket = socket(&fixture, "watch", &ticket).await;
        assert_eq!(frame(&mut socket).await["type"], "ready");
        let saved = thread::scope(|scope| scope.spawn(|| fixture.post("write", json!({"path": FILE, "contents": CHANGED, "expected_hash": hash(ORIGINAL.as_bytes())}))).join().unwrap());
        assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
        changes_until(&mut socket, FILE).await;
        socket.close(None).await.unwrap();
    });
    assert_eq!(fixture.read_file(), CHANGED);
}

/// The `changes` frames a watch sends until one lists `path`. A watch never
/// starts over, so it never says `ready` twice.
async fn changes_until(socket: &mut Socket, path: &str) -> Vec<Value> {
    let mut told = Vec::new();
    loop {
        let event = frame(socket).await;
        assert_ne!(event["type"], "ready", "{event}");
        if event["type"] == "git" {
            continue;
        }
        assert_eq!(event["type"], "changes", "{event}");
        let listed = event["paths"]
            .as_array()
            .is_some_and(|paths| paths.contains(&json!(path)));
        told.push(event);
        if listed {
            return told;
        }
    }
}

#[test_case((); "ignored_directory")]
fn watch_never_tells_of_writes_under_an_ignored_directory(_: ()) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    fs::write(root.join(".gitignore"), format!("{BUILT_DIR}\n")).unwrap();
    fs::create_dir_all(root.join(SOURCE_DIR).join(BUILT_DIR)).unwrap();
    let ticket = fixture.ticket("watch");
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let mut connection = socket(&fixture, "watch", &ticket).await;
        assert_eq!(frame(&mut connection).await["type"], "ready");
        let built = root.join(SOURCE_DIR).join(BUILT_DIR);
        fs::create_dir(built.join(SOURCE_DIR)).unwrap();
        fs::write(built.join(FILE), ORIGINAL).unwrap();
        fs::remove_dir_all(&built).unwrap();
        fs::create_dir(&built).unwrap();
        let sentinel = format!("{SOURCE_DIR}/{FILE}");
        fs::write(root.join(&sentinel), ORIGINAL).unwrap();
        let told = changes_until(&mut connection, &sentinel).await;
        let under = format!("{SOURCE_DIR}/{BUILT_DIR}/");
        let leaked = told
            .iter()
            .flat_map(|event| event["paths"].as_array().cloned().unwrap_or_default())
            .find(|path| path.as_str().is_some_and(|path| path.starts_with(&under)));
        assert_eq!(leaked, None);
        connection.close(None).await.unwrap();
    });
}

#[test_case((); "ignored_file")]
fn watch_tells_of_an_ignored_file_in_a_watched_folder(_: ()) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    fs::write(root.join(GITIGNORE), format!("{IGNORED_FILE}\n")).unwrap();
    let ticket = fixture.ticket("watch");
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let mut connection = socket(&fixture, "watch", &ticket).await;
        assert_eq!(frame(&mut connection).await["type"], "ready");
        fs::write(root.join(IGNORED_FILE), ORIGINAL).unwrap();
        changes_until(&mut connection, IGNORED_FILE).await;
        connection.close(None).await.unwrap();
    });
}

#[test_case((); "new_directory_and_removal")]
fn watch_reconnects_rescans_new_directories_and_closes_for_removal(_: ()) {
    let fixture = Fixture::new();
    let first = fixture.ticket("watch");
    let second = fixture.ticket("watch");
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let mut connection = socket(&fixture, "watch", &first).await;
        assert_eq!(frame(&mut connection).await["type"], "ready");
        connection.close(None).await.unwrap();
        let mut connection = socket(&fixture, "watch", &second).await;
        assert_eq!(frame(&mut connection).await["type"], "ready");
        let nested = fixture.root.path().join(NESTED_FILE);
        fs::create_dir(nested.parent().unwrap()).unwrap();
        fs::write(&nested, ORIGINAL).unwrap();
        changes_until(&mut connection, NESTED_FILE).await;
        fs::write(nested, CHANGED).unwrap();
        let told = changes_until(&mut connection, NESTED_FILE).await;
        assert_eq!(told.last().unwrap()["structural"], false);
        let _removal = fixture
            .removals
            .claim_once_unused(fixture.root.path())
            .await;
        timeout(SOCKET_DEADLINE, async {
            while let Some(Ok(message)) = connection.next().await {
                if let Message::Close(_) = message {
                    return;
                }
            }
        })
        .await
        .expect(CLOSED_SOCKET);
    });
}

fn ticket_url(fixture: &Fixture, minting: &str, body: Value) -> String {
    let reply = fixture.post(minting, body);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    serde_json::from_str::<Value>(&reply.body).unwrap()["url"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test_case(PLAY_TICKET; "play")]
#[test_case(SVG_FRAME_TICKET; "svg_frame")]
#[test_case(DOWNLOAD_TICKET; "download")]
fn ticket_endpoints_require_a_credential(minting: &str) {
    let fixture = Fixture::new();
    let reply = fixture
        .server
        .send(Method::POST, &fixture.url(minting), |request| {
            request.json(&json!({"path": FILE}))
        });
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[test_case((); "play_ticket_lifecycle")]
fn file_playback_serves_every_seek_until_sign_out(_: ()) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(CLIP), CLIP_BYTES).unwrap();
    let device = fixture.server.device_id(&fixture.token);
    let url = ticket_url(&fixture, PLAY_TICKET, json!({"path": CLIP}));
    assert!(url.starts_with(&fixture.frame_url(&format!("play?path={CLIP}&ticket="))));
    for (method, range, status, body) in [
        (Method::HEAD, None, StatusCode::OK, &[][..]),
        (
            Method::GET,
            Some("bytes=0-3"),
            StatusCode::PARTIAL_CONTENT,
            &CLIP_BYTES[..4],
        ),
        (
            Method::GET,
            Some("bytes=4-"),
            StatusCode::PARTIAL_CONTENT,
            &CLIP_BYTES[4..],
        ),
        (Method::GET, None, StatusCode::OK, CLIP_BYTES),
    ] {
        let reply =
            fixture
                .server
                .send_without_origin(method.clone(), &url, |request| match range {
                    Some(range) => request.header(RANGE, range),
                    None => request,
                });
        assert_eq!(reply.status, status, "{method} {range:?}");
        assert_eq!(reply.body.as_bytes(), body, "{method} {range:?}");
        assert_eq!(reply.headers[CONTENT_TYPE], VIDEO_TYPE);
        assert_eq!(reply.headers[CACHE_CONTROL], PLAYBACK_CACHE);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], media::CSP);
        assert_eq!(reply.headers[REFERRER_POLICY], NO_REFERRER);
    }
    fixture.server.sign_out(&device);
    assert_eq!(
        fixture
            .server
            .send_without_origin(Method::GET, &url, |request| request)
            .status,
        StatusCode::UNAUTHORIZED
    );
}

#[test_case((); "ignored_clip")]
fn file_play_tickets_open_only_their_own_file(_: ()) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(GITIGNORE), format!("{CLIP}\n")).unwrap();
    fs::write(fixture.root.path().join(CLIP), CLIP_BYTES).unwrap();
    fs::write(fixture.root.path().join(OTHER_CLIP), CLIP_BYTES).unwrap();
    let url = ticket_url(&fixture, PLAY_TICKET, json!({"path": CLIP}));
    let play = |url: &str| {
        fixture
            .server
            .send_without_origin(Method::GET, url, |request| request)
            .status
    };
    assert_eq!(play(&url), StatusCode::OK);
    assert_eq!(
        play(&url.replacen(CLIP, OTHER_CLIP, 1)),
        StatusCode::UNAUTHORIZED
    );
}

#[test_case((); "file_download")]
fn a_file_downloads_as_an_attachment_until_sign_out(_: ()) {
    let fixture = Fixture::new();
    let device = fixture.server.device_id(&fixture.token);
    let url = ticket_url(&fixture, DOWNLOAD_TICKET, json!({"path": FILE}));
    assert!(url.starts_with(&fixture.frame_url(&format!("download?path={FILE}&ticket="))));
    let reply = fixture
        .server
        .send_without_origin(Method::GET, &url, |request| request);
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body, ORIGINAL);
    assert_eq!(reply.headers[CONTENT_TYPE], OCTET_STREAM);
    assert_eq!(
        reply.headers[CONTENT_DISPOSITION],
        format!("attachment; filename=\"{FILE}\"; filename*=UTF-8''{FILE}").as_str()
    );
    assert_eq!(reply.headers[CACHE_CONTROL], PLAYBACK_CACHE);
    assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], SANDBOX);
    fixture.server.sign_out(&device);
    assert_eq!(
        fixture
            .server
            .send_without_origin(Method::GET, &url, |request| request)
            .status,
        StatusCode::UNAUTHORIZED
    );
}

/// The entries of the zip archive `body`, under its top folder, which is
/// `folder`.
fn archived(body: &[u8], folder: &str) -> Vec<String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(body)).unwrap();
    let mut names: Vec<String> = (0..archive.len())
        .map(|index| {
            archive
                .by_index(index)
                .unwrap()
                .name()
                .unwrap()
                .into_owned()
        })
        .map(|name| {
            name.strip_prefix(&format!("{folder}/"))
                .unwrap_or_else(|| panic!("{name} is outside {folder}"))
                .to_owned()
        })
        .collect();
    names.sort();
    names
}

#[test_case("", &["", GITIGNORE, FILE, LINK, "new-directory/", NESTED_FILE], NESTED_FILE, CHANGED; "the_worktree_without_ignored_files")]
#[test_case(NESTED_DIR, &["", "nested.txt"], "nested.txt", CHANGED; "a_folder_in_it")]
#[test_case(BUILT_DIR, &["", "out.js"], "out.js", ORIGINAL; "an_ignored_folder_whole")]
fn a_folder_downloads_as_a_zip_of_its_files_but_never_git(
    path: &str,
    expected: &[&str],
    inside: &str,
    contents: &str,
) {
    let fixture = Fixture::new();
    for (file, contents) in [
        (GITIGNORE, "dist/\n"),
        (BUILT_FILE, ORIGINAL),
        (NESTED_FILE, CHANGED),
    ] {
        let file = fixture.root.path().join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, contents).unwrap();
    }
    #[cfg(unix)]
    symlink(FILE, fixture.root.path().join(LINK)).unwrap();
    let url = ticket_url(&fixture, DOWNLOAD_TICKET, json!({"path": path}));
    let reply = fixture
        .server
        .send_raw(None, Method::GET, &url, |request| request);
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.headers[CONTENT_TYPE], ZIP_TYPE);
    let folder = match path {
        "" => fixture
            .root
            .path()
            .canonicalize()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        path => path.to_owned(),
    };
    assert!(
        reply.headers[CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with(&format!("attachment; filename=\"{folder}.zip\"")),
        "{:?}",
        reply.headers[CONTENT_DISPOSITION]
    );
    assert_eq!(archived(&reply.body, &folder), expected);
    let mut archive = zip::ZipArchive::new(Cursor::new(&reply.body)).unwrap();
    let mut archived_contents = String::new();
    archive
        .by_name(&format!("{folder}/{inside}"))
        .unwrap()
        .read_to_string(&mut archived_contents)
        .unwrap();
    assert_eq!(archived_contents, contents);
    if path.is_empty() {
        let mut link = archive.by_name(&format!("{folder}/{LINK}")).unwrap();
        assert!(link.is_symlink());
        let mut target = String::new();
        link.read_to_string(&mut target).unwrap();
        assert_eq!(target, FILE);
    }
}

#[test_case((); "scoped_download")]
fn download_tickets_open_only_their_own_path(_: ()) {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.root.path().join(NESTED_DIR)).unwrap();
    fs::write(fixture.root.path().join(NESTED_FILE), CHANGED).unwrap();
    assert_eq!(
        fixture
            .post(DOWNLOAD_TICKET, json!({"path": "../outside"}))
            .status,
        StatusCode::FORBIDDEN
    );
    let url = ticket_url(&fixture, DOWNLOAD_TICKET, json!({"path": NESTED_DIR}));
    let status = |url: &str| {
        fixture
            .server
            .send_without_origin(Method::GET, url, |request| request)
            .status
    };
    assert_eq!(status(&url), StatusCode::OK);
    assert_eq!(
        status(&url.replacen(NESTED_DIR, FILE, 1)),
        StatusCode::UNAUTHORIZED
    );
}

#[test_case(PLAY_TICKET, media::NOT_PLAYABLE; "text_never_plays")]
#[test_case(SVG_FRAME_TICKET, media::NOT_SVG; "text_is_no_svg")]
fn file_tickets_refuse_other_kinds(minting: &str, error: &str) {
    let fixture = Fixture::new();
    let reply = fixture.post(minting, json!({"path": FILE}));
    assert_eq!(reply.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(
        serde_json::from_str::<Value>(&reply.body).unwrap()["error"],
        error
    );
}

#[test_case((); "styled_diagram")]
fn file_svg_frame_opens_once_with_its_styles(_: ()) {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(DIAGRAM), STYLED_SVG).unwrap();
    let url = ticket_url(&fixture, SVG_FRAME_TICKET, json!({"path": DIAGRAM}));
    let reply = fixture
        .server
        .send_without_origin(Method::GET, &url, |request| request);
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.body, STYLED_SVG);
    assert_eq!(reply.headers[CONTENT_TYPE], media::SVG_KIND.0);
    assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], media::SVG_FRAME_CSP);
    assert_eq!(
        fixture
            .server
            .send_without_origin(Method::GET, &url, |request| request)
            .status,
        StatusCode::UNAUTHORIZED
    );
}

fn origin() -> CommitOriginReply {
    CommitOriginReply {
        session: SessionId::from_bytes(ORIGIN_SESSION),
        title: ORIGIN_TITLE.to_owned(),
        cwd: ORIGIN_CWD.to_owned(),
    }
}

#[test_case((); "golden_contract")]
fn write_and_check_web_contract_fixture(_: ()) {
    let commit = Commit {
        id: "a".repeat(40),
        summary: "initial".to_owned(),
        body: None,
        author: "Test".to_owned(),
        email: "test@example.invalid".to_owned(),
        committed: 1,
        parents: vec![],
    };
    let upstream = Upstream {
        name: ORIGIN_MAIN.to_owned(),
        tip: Some("b".repeat(40)),
        ahead: 1,
        behind: 0,
        merge_base: Some("b".repeat(40)),
    };
    let value = json!({
        "tree": TreeReply { entries: vec![TreeEntry { path: FILE.to_owned(), kind: EntryKind::File, symlink: false, bytes: ORIGINAL.len() as u64, modified_ms: Some(1), ignored: false }], truncated: false },
        "caudra": MountsReply { mounts: vec![Mount { kind: Kind::Plans, id: format!("caudra.plans.{UNKNOWN_ID}"), root: "/state/projects/repo/plans".to_owned() }] },
        "hash": HashReply { hash: hash(ORIGINAL.as_bytes()) },
        "quick": vec![FILE.to_owned()],
        "status": StatusReply { branch: Some(MAIN.to_owned()), remote: Some(RemoteRef { host: HOSTED_HOST.to_owned(), path: HOSTED_PATH.to_owned() }), conflicts: vec![StatusEntry { path: NESTED_FILE.to_owned(), from: None, status: "!".to_owned(), repository: false }], staged: vec![StatusEntry { path: FILE.to_owned(), from: None, status: "M".to_owned(), repository: false }, StatusEntry { path: RENAMED.to_owned(), from: Some(UNTRACKED.to_owned()), status: "R".to_owned(), repository: false }], unstaged: vec![], untracked: vec![], truncated: false, operation: Some(Operation::Merge) },
        "graph": GraphReply { page: GraphPage {
            history: HistoryPage { commits: vec![HistoryCommit { commit: commit.clone(), refs: vec![Ref { kind: RefKind::Head, name: MAIN.to_owned() }, Ref { kind: RefKind::Tag, name: TAG.to_owned() }], boundary: true, remote_only: true }], next: Some(1), head: Some(commit.id.clone()), shallow: true },
            layout: GraphLayout { rows: vec![
                GraphRow { id: None, kind: RowKind::Outgoing, column: 0, color: LaneColor::Current, input: vec![], output: vec![Lane { id: commit.id.clone(), color: LaneColor::Current, remote_only: false }] },
                GraphRow { id: Some(commit.id.clone()), kind: RowKind::Head, column: 0, color: LaneColor::Current, input: vec![Lane { id: commit.id.clone(), color: LaneColor::Current, remote_only: false }], output: vec![Lane { id: "b".repeat(40), color: LaneColor::Palette(1), remote_only: true }] },
            ], max_lanes: 1 },
            upstream: Some(upstream.clone()),
        }, origins: BTreeMap::from([(commit.id.clone(), origin())]) },
        "origins": OriginsReply { origins: BTreeMap::from([(commit.id.clone(), origin())]) },
        "refs": RefsReply { refs: Refs { branches: vec![RefTarget { name: MAIN.to_owned(), target: commit.id.clone() }], remotes: vec![RefTarget { name: ORIGIN_MAIN.to_owned(), target: "b".repeat(40) }], tags: vec![], current: Some(MAIN.to_owned()), truncated: false }, upstream: Some(upstream), remote_names: vec![ORIGIN.to_owned()], branch_states: BranchStates { default: Some(RefTarget { name: ORIGIN_MAIN.to_owned(), target: "b".repeat(40) }), branches: vec![
            BranchState { name: MAIN.to_owned(), kind: RefKind::Branch, upstream: Some(Divergence { name: ORIGIN_MAIN.to_owned(), ahead: 1, behind: 0 }), base: None },
            BranchState { name: FEATURE.to_owned(), kind: RefKind::Branch, upstream: None, base: Some(BaseState::Unmerged { ahead: 2 }) },
            BranchState { name: format!("{ORIGIN}/{FEATURE}"), kind: RefKind::Remote, upstream: None, base: Some(BaseState::Merged) },
        ], truncated: false }, fetched_at: Some(1) },
        "commit": CommitDetail { commit: commit.clone(), refs: vec![Ref { kind: RefKind::Head, name: MAIN.to_owned() }], files: vec![CommitFile { path: FILE.to_owned(), from: None, status: "A".to_owned(), stats: Some(LineStats { additions: 1, deletions: 0 }) }, CommitFile { path: "image.png".to_owned(), from: None, status: "M".to_owned(), stats: None }, CommitFile { path: RENAMED.to_owned(), from: Some(UNTRACKED.to_owned()), status: "R".to_owned(), stats: Some(LineStats { additions: 0, deletions: 0 }) }], truncated: false, total: 3, web_url: Some(format!("{HOSTED_COMMITS}{}", "a".repeat(40))), boundary: true, origin: Some(origin()) },
        "range": RangeReply { files: vec![CommitFile { path: RENAMED.to_owned(), from: Some(FILE.to_owned()), status: "R".to_owned(), stats: Some(LineStats { additions: 1, deletions: 1 }) }], truncated: true, total: 2 },
        "stashes": StashesReply { stashes: vec![Stash { index: 0, id: "c".repeat(40), message: STASH_MESSAGE.to_owned(), branch: None, committed: 1 }] },
        "diff": DiffReply { path: RENAMED.to_owned(), from: Some(FILE.to_owned()), old: ORIGINAL.to_owned(), new: CHANGED.to_owned(), binary: false, structure: Some(to_raw_value(&Structure::new(&diff_untimed(Some(Path::new(RENAMED)), ORIGINAL, CHANGED), ORIGINAL, CHANGED)).unwrap().into()), sides: None },
        "binaryDiff": DiffReply { path: IMAGE.to_owned(), from: None, old: String::new(), new: String::new(), binary: true, structure: None, sides: Some(BinarySides { old: Some(BinarySide { size: PNG.len() as u64, kind: PNG_TYPE, hash: hash(PNG) }), new: None, first_difference: None }) },
        "command": GitOutput { stdout: "committed".to_owned(), stderr: String::new(), truncated: false },
        "undo": Undone { output: GitOutput { stdout: String::new(), stderr: String::new(), truncated: false }, commit, pushed: true },
        "error": ErrorReply { error: HOOK_MESSAGE.to_owned(), reason: None },
        "mergeConflicts": ErrorReply { error: MERGE_CONFLICTS.to_owned(), reason: Some(MERGE_CONFLICTS_REASON) },
        "events": [
            Output::Ready,
            Output::Hit { id: 1, path: FILE.to_owned(), line: 1, text: ORIGINAL.to_owned(), start: 6, end: 15 },
            Output::Done { id: 1, truncated: false, cancelled: false },
            Output::Changes { sequence: 1, paths: vec![FILE.to_owned()], structural: false, git: true, resync: false },
            Output::Git { status: StatusReply { branch: Some(MAIN.to_owned()), remote: None, conflicts: vec![], staged: vec![], unstaged: vec![StatusEntry { path: FILE.to_owned(), from: None, status: "M".to_owned(), repository: false }], untracked: vec![], truncated: false, operation: None } },
            Output::Error { error: HOOK_MESSAGE.to_owned() },
        ]
    });
    let rendered = format!("{}\n", serde_json::to_string_pretty(&value).unwrap());
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_PATH);
    if std::env::var_os(UPDATE_FIXTURES).is_some() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &rendered).unwrap();
    }
    assert_eq!(fs::read_to_string(path).unwrap(), rendered);
}

#[test_case(MANY_LISTED, Some(GZIP), Some(GZIP) ; "large_with_gzip_accepted")]
#[test_case(1, Some(GZIP), None ; "small")]
#[test_case(MANY_LISTED, None, None ; "gzip_not_accepted")]
#[test_case(MANY_LISTED, Some(GZIP_REFUSED), None ; "gzip_refused")]
fn reads_are_gzipped_only_when_large_and_accepted(
    files: usize,
    accept: Option<&str>,
    sent_as: Option<&str>,
) {
    let fixture = Fixture::new();
    for index in 0..files {
        fs::write(
            fixture.root.path().join(format!("{LISTED}-{index:03}.txt")),
            ORIGINAL,
        )
        .unwrap();
    }
    let query = format!("quick-open?q={LISTED}");

    let reply = fixture.send_raw(Method::GET, &query, accept);

    assert_eq!(reply.status, StatusCode::OK);
    assert!(reply.headers.contains_key(COMPRESSIBLE_ROUTE));
    assert_eq!(
        reply
            .headers
            .get(CONTENT_ENCODING)
            .map(|value| value.to_str().unwrap()),
        sent_as
    );
    let body = match sent_as {
        Some(_) => gunzip(&reply.body),
        None => reply.body,
    };
    let listed: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), files);
    assert_eq!(listed, fixture.json(&query));
}

/// File bytes go as they are, ranges and all, and a ticket is a secret.
#[test_case(Method::GET, "read?path=hello.txt" ; "file")]
#[test_case(Method::GET, "git/blob?path=hello.txt&side=new" ; "blob")]
#[test_case(Method::POST, "watch/ticket" ; "stream_ticket")]
fn file_bytes_and_tickets_are_never_gzipped(method: Method, suffix: &str) {
    let fixture = Fixture::new();
    fixture.commit_file(&ORIGINAL.repeat(LARGE_FILE_BYTES / ORIGINAL.len()), SECOND);

    let reply = fixture.send_raw(method, suffix, Some(GZIP));

    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.headers.get(CONTENT_ENCODING), None);
    assert!(!reply.headers.contains_key(COMPRESSIBLE_ROUTE));
}
