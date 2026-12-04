use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use caudra_storage::projects::{project_document_dirs, project_root, project_scratch_name};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;

use super::{CHANGED, Fixture, ORIGINAL, hash};
use crate::browser::project_downloads;
use crate::node::SELF_PREFIX;
use crate::projects::{PROJECTS_PATH, project_id};
use crate::test_server::{Reply, TEST_CONFIG_DIRECTORY, TEST_SCRATCH_DIRECTORY, self_path};
use crate::workbench::caudra::DOWNLOADS_READ_ONLY;

const PLAN: &str = "quiet-plan.md";
const CONFIG_FILE: &str = "caudra.toml";
const KINDS: [&str; 5] = ["config", "plans", "memories", "scratch", "downloads"];
const DOWNLOAD: &str = "5c1d.txt";
#[cfg(unix)]
const OWNER_ONLY: u32 = 0o700;
const UNKNOWN_WORKTREE: &str = "unknown";

impl Fixture {
    fn caudra_url(id: &str, suffix: &str) -> String {
        format!("{SELF_PREFIX}/worktrees/{id}/{suffix}")
    }

    fn caudra_get(&self, id: &str, suffix: &str) -> Reply {
        self.server
            .send(Method::GET, &Self::caudra_url(id, suffix), |request| {
                request.bearer_auth(&self.token)
            })
    }

    fn caudra_post(&self, id: &str, suffix: &str, body: Value) -> Reply {
        self.server
            .send(Method::POST, &Self::caudra_url(id, suffix), |request| {
                request.bearer_auth(&self.token).json(&body)
            })
    }

    /// The worktree's root as the server listed it, which its project's
    /// directories are named after.
    fn listed_root(&self) -> PathBuf {
        let reply = self
            .server
            .send(Method::GET, &self_path(PROJECTS_PATH), |request| {
                request.bearer_auth(&self.token)
            });
        let projects: Value = serde_json::from_str(&reply.body).unwrap();
        PathBuf::from(projects[0]["worktrees"][0]["root"].as_str().unwrap())
    }

    fn config_dir(&self) -> PathBuf {
        self.server.state_dir.path().join(TEST_CONFIG_DIRECTORY)
    }

    fn mounts(&self) -> Vec<Value> {
        let mounts = self.json("caudra");
        mounts["mounts"].as_array().unwrap().clone()
    }

    fn mount_id(&self, kind: &str) -> String {
        format!("caudra.{kind}.{}", self.id)
    }
}

#[test]
fn caudra_lists_the_projects_own_directories_and_makes_them_owner_only() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.config_dir()).unwrap();
    let root = fixture.listed_root();
    let [plans, memories] = project_document_dirs(&fixture.server.state_dir, &root);
    let scratch = fixture
        .server
        .state_dir
        .path()
        .join(TEST_SCRATCH_DIRECTORY)
        .join(project_scratch_name(&project_root(&root)));
    let downloads = project_downloads(&fixture.server.state_dir, &project_id(&root).unwrap());

    let mounts = fixture.mounts();

    let expected = [
        ("config", "caudra.config".to_owned(), fixture.config_dir()),
        ("plans", fixture.mount_id("plans"), plans),
        ("memories", fixture.mount_id("memories"), memories),
        ("scratch", fixture.mount_id("scratch"), scratch),
        ("downloads", fixture.mount_id("downloads"), downloads),
    ];
    let listed: Vec<_> = mounts
        .iter()
        .map(|mount| {
            (
                mount["kind"].clone(),
                mount["id"].clone(),
                mount["root"].clone(),
            )
        })
        .collect();
    let wanted: Vec<_> = expected
        .iter()
        .map(|(kind, id, root)| (json!(kind), json!(id), json!(root.to_string_lossy())))
        .collect();
    assert_eq!(listed, wanted);
    #[cfg(unix)]
    for (_, _, directory) in &expected[1..] {
        let mode = fs::metadata(directory).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, OWNER_ONLY, "{}", directory.display());
    }
}

#[test]
fn caudra_leaves_out_a_config_directory_that_is_missing() {
    let fixture = Fixture::new();

    let kinds: Vec<_> = fixture
        .mounts()
        .iter()
        .map(|mount| mount["kind"].as_str().unwrap().to_owned())
        .collect();

    assert_eq!(kinds, KINDS[1..]);
}

#[test]
fn caudra_refuses_a_worktree_that_is_not_listed() {
    let fixture = Fixture::new();

    let reply = fixture.caudra_get(UNKNOWN_WORKTREE, "caudra");

    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
}

#[test]
fn files_in_a_caudra_directory_are_read_and_written_there() {
    let fixture = Fixture::new();
    fixture.mounts();
    let [plans, _] = project_document_dirs(&fixture.server.state_dir, &fixture.listed_root());
    fs::write(plans.join(PLAN), ORIGINAL).unwrap();
    let id = fixture.mount_id("plans");

    let tree = fixture.caudra_get(&id, "tree");
    let read = fixture.caudra_get(&id, &format!("read?path={PLAN}"));
    let written = fixture.caudra_post(
        &id,
        "write",
        json!({"path": PLAN, "contents": CHANGED, "expected_hash": hash(ORIGINAL.as_bytes())}),
    );

    assert_eq!(tree.status, StatusCode::OK, "{}", tree.body);
    let entries: Value = serde_json::from_str(&tree.body).unwrap();
    assert_eq!(entries["entries"][0]["path"], PLAN);
    assert!(
        entries["entries"][0]["modified_ms"].as_u64().is_some(),
        "{}",
        tree.body
    );
    assert_eq!(
        (read.status, read.body.as_str()),
        (StatusCode::OK, ORIGINAL)
    );
    assert_eq!(written.status, StatusCode::OK, "{}", written.body);
    assert_eq!(fs::read_to_string(plans.join(PLAN)).unwrap(), CHANGED);
}

#[test]
fn browser_downloads_are_read_there_and_never_written() {
    let fixture = Fixture::new();
    fixture.mounts();
    let downloads = project_downloads(
        &fixture.server.state_dir,
        &project_id(&fixture.listed_root()).unwrap(),
    );
    fs::write(downloads.join(DOWNLOAD), ORIGINAL).unwrap();
    let id = fixture.mount_id("downloads");

    let read = fixture.caudra_get(&id, &format!("read?path={DOWNLOAD}"));
    let written = fixture.caudra_post(
        &id,
        "write",
        json!({"path": DOWNLOAD, "contents": CHANGED, "expected_hash": hash(ORIGINAL.as_bytes())}),
    );

    assert_eq!(
        (read.status, read.body.as_str()),
        (StatusCode::OK, ORIGINAL)
    );
    assert_eq!(written.status, StatusCode::FORBIDDEN, "{}", written.body);
    assert!(
        written.body.contains(DOWNLOADS_READ_ONLY),
        "{}",
        written.body
    );
    assert_eq!(
        fs::read_to_string(downloads.join(DOWNLOAD)).unwrap(),
        ORIGINAL
    );
}

#[test_case("../hello.txt" ; "parent")]
#[test_case("/etc/passwd" ; "absolute")]
fn a_caudra_directory_keeps_paths_inside_it(path: &str) {
    let fixture = Fixture::new();
    fixture.mounts();

    let reply = fixture.caudra_get(&fixture.mount_id("plans"), &format!("read?path={path}"));

    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
}

#[test]
fn the_config_directory_opens_on_the_servers_own_node() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.config_dir()).unwrap();
    fs::write(fixture.config_dir().join(CONFIG_FILE), ORIGINAL).unwrap();

    let read = fixture.caudra_get("caudra.config", &format!("read?path={CONFIG_FILE}"));

    assert_eq!(
        (read.status, read.body.as_str()),
        (StatusCode::OK, ORIGINAL)
    );
}

#[test_case("caudra.bogus.{id}" ; "unknown_kind")]
#[test_case("caudra.plans.unknown" ; "unlisted_worktree")]
#[test_case("caudra.plans" ; "no_worktree")]
#[test_case("caudra.config.{id}" ; "config_with_a_worktree")]
fn an_unknown_caudra_directory_is_not_found(id: &str) {
    let fixture = Fixture::new();
    let id = id.replace("{id}", &fixture.id);

    let reply = fixture.caudra_get(&id, "tree");

    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
}
