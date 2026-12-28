//! What the agents of a space reach of this machine's browsers.

use caudra_agent::projects;
use caudra_browser::hold::HandBack;
use caudra_browser::policy::{DOCUMENT, Paused, Verdict};
use caudra_config::limits::{Blocked, LevelOwner, LimitPart};
use caudra_config::spaces::SpaceContext;
use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::{DecidedBy, LOCAL_NODE, ProjectKind};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::limits::{ItemSet, Limits};
use caudra_storage::spaces::{ALL_SPACES, Access, GENERAL, ItemKind};
use test_case::test_case;

use super::*;
use crate::browser::asker::{Asker, READ_SHARE};
use crate::spaces::UNKNOWN_SPACE_KIND;

const SPACE: &str = "Release";
const PROJECT: &str = "app";
const ACTOR: &str = "test";
const SITE_HOST: &str = "127.0.0.1";
/// The same site under another name.
const OTHER_HOST: &str = "localhost";
const UNUSED_HOST: &str = "example.com";
const RUN: &str = "brn_sign-up";
const GOAL: &str = "Sign up for the newsletter";
const DOWNLOADS_A_FILE: &str = "Object.assign(document.createElement('a'), \
    { href: 'data:text/plain,notes', download: 'notes.txt' }).click()";

/// A server whose project belongs to a new space, and whose profile [`WORK_PROFILE`], which the
/// project uses, belongs to General.
struct Rig {
    fixture: Fixture,
    space: SpaceId,
    project: ProjectId,
}

impl Rig {
    fn over(fixture: Fixture) -> Self {
        let state = &fixture.server.state_dir;
        let database = SessionDatabase::open_state(state).unwrap();
        let space = database.spaces().made(SPACE);
        let registry = database.project_registry();
        let project = registry.create(PROJECT, ProjectKind::Folder, LOCAL_NODE, false);
        let project = project.unwrap().id;
        registry.place(project, space).unwrap();
        projects::bind(state, fixture.project.path(), project, DecidedBy::Operator).unwrap();
        fixture.create_profile(WORK_PROFILE);
        let assigned = fixture.assign_profile(&fixture.id, Some(WORK_PROFILE));
        assert_eq!(assigned.status, StatusCode::OK, "{}", assigned.body);
        Self {
            fixture,
            space,
            project,
        }
    }

    /// Gives `space` access to `item`, or takes it back.
    fn share(&self, kind: ItemKind, item: &str, space: SpaceId, access: Option<Access>) {
        let database = SessionDatabase::open_state(&self.fixture.server.state_dir).unwrap();
        let spaces = database.spaces();
        spaces.share(kind, item, space, access, ACTOR).unwrap();
    }

    fn share_profile(&self, access: Option<Access>) {
        self.share(ItemKind::BrowserProfile, WORK_PROFILE, self.space, access);
    }

    fn share_project(&self, access: Option<Access>) {
        let project = self.project.to_string();
        self.share(ItemKind::Project, &project, GENERAL, access);
    }

    /// Lets the space use General's profile, and names the space.
    fn lend_profile(&self) -> SpaceId {
        self.share_profile(Some(Access::Use));
        self.space
    }

    /// Lets General use the space's project, and names General.
    fn lend_project(&self) -> SpaceId {
        self.share_project(Some(Access::Use));
        GENERAL
    }

    /// Deletes the space, which gives what it had to General.
    fn delete_space(&self) {
        let database = SessionDatabase::open_state(&self.fixture.server.state_dir).unwrap();
        database
            .spaces()
            .delete(self.space, GENERAL, ACTOR)
            .unwrap();
    }

    /// Limits the space to every website but `host`, and says how it refuses that one.
    fn block(&self, host: &str) -> String {
        let limits = Limits {
            websites: Some(ItemSet::Except([host.to_owned()].into())),
            ..Limits::default()
        };
        let database = SessionDatabase::open_state(&self.fixture.server.state_dir).unwrap();
        let spaces = database.spaces();
        spaces.changed(self.space, |space| space.limits = limits);
        let blocked = Blocked {
            by: LevelOwner::Space {
                id: self.space,
                name: SPACE.to_owned(),
            },
            part: LimitPart::Website,
            item: host.to_owned(),
            reads: false,
        };
        blocked.to_string()
    }

    /// What `session` of `space` gets for `request` in the project.
    fn asked_by(&self, session: &str, space: SpaceId, request: Value) -> AgentReply {
        self.fixture.agent(&AgentCall {
            session: Some(session.to_owned()),
            space: CallerSpace {
                space,
                websites: Vec::new(),
            },
            ..self.fixture.call(agent_request(request))
        })
    }

    fn asked_from(&self, space: SpaceId, request: Value) -> AgentReply {
        self.asked_by(SESSION, space, request)
    }

    fn asked(&self, request: Value) -> AgentReply {
        self.asked_from(self.space, request)
    }

    fn answered(&self, request: Value) -> Value {
        match self.asked(request) {
            AgentReply::Ok(answer) => answer,
            refused => panic!("{refused:?}"),
        }
    }

    /// The space's agent behind a call from the project.
    fn asker(&self) -> Asker {
        let state = &self.fixture.server.state_dir;
        let space = SpaceContext::enter(state, None, self.space).unwrap();
        Asker::at(state, self.fixture.project.path(), None, space).unwrap()
    }

    fn status(&self) -> Value {
        self.answered(json!({ "action": "status" }))
    }
}

/// Asks for profile [`WORK_PROFILE`] in `space`.
fn create_in(fixture: &Fixture, space: SpaceId) -> Reply {
    let profile = json!({ "name": WORK_PROFILE, "space": space });
    fixture.device(Method::POST, &self_path(PROFILES_PATH), Some(profile))
}

#[test]
fn a_new_profile_belongs_to_the_space_it_names() {
    let fixture = Fixture::without_browser();
    let database = SessionDatabase::open_state(&fixture.server.state_dir).unwrap();
    let space = database.spaces().made(SPACE);

    let created = create_in(&fixture, space);

    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let tree = database.spaces().tree().unwrap();
    assert_eq!(tree.home(ItemKind::BrowserProfile, WORK_PROFILE), space);
}

#[test_case(SpaceId::generate() ; "nobody_knows")]
#[test_case(ALL_SPACES ; "that_only_holds_limits")]
fn no_profile_is_made_in_a_space(space: SpaceId) {
    let fixture = Fixture::without_browser();

    let refused = create_in(&fixture, space);

    assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);
    assert_eq!(body(&refused)["reason"], UNKNOWN_SPACE_KIND);
    assert!(fixture.profiles().is_empty());
}

#[test]
fn hidden_profile_equals_missing() {
    let rig = Rig::over(Fixture::refusing_to_start());
    let open_in = |name| rig.asked(json!({ "action": "open", "url": PAGE, "profile": name }));
    let own = profile::auto_name(&rig.fixture.id);

    let status = rig.status();
    assert_eq!(status["profile"], own);
    assert_eq!(status["profiles"], json!([]));
    for name in [WORK_PROFILE, QA_PROFILE] {
        assert_eq!(open_in(name), AgentReply::Error(NO_SUCH_PROFILE.to_owned()));
    }

    rig.share_profile(Some(Access::Use));

    let status = rig.status();
    assert_eq!(status["profile"], WORK_PROFILE);
    assert_eq!(status["profiles"], json!([WORK_PROFILE]));
    assert_eq!(
        open_in(WORK_PROFILE),
        AgentReply::Error(ROOT_REFUSAL.to_owned())
    );
}

#[test]
fn a_hidden_project_equals_none() {
    let rig = Rig::over(Fixture::refusing_to_start());
    let status = || rig.asked_from(GENERAL, json!({ "action": "status" }));

    assert_eq!(status(), AgentReply::Error(NOT_A_PROJECT.to_owned()));

    let project = rig.project.to_string();
    rig.share(ItemKind::Project, &project, GENERAL, Some(Access::Read));

    assert!(matches!(status(), AgentReply::Ok(_)));
}

#[test_case(ItemKind::Project ; "a_projects")]
#[test_case(ItemKind::BrowserProfile ; "a_profiles")]
fn read_share_cannot_mutate(shared: ItemKind) {
    let rig = Rig::over(Fixture::refusing_to_start());
    let (item, reader) = match shared {
        ItemKind::Project => (rig.project.to_string(), GENERAL),
        _ => (WORK_PROFILE.to_owned(), rig.space),
    };
    rig.share(shared, &item, reader, Some(Access::Read));
    let refused =
        |request| rig.asked_from(reader, request) == AgentReply::Error(READ_SHARE.to_owned());

    for request in [
        json!({ "action": "open", "url": PAGE }),
        json!({ "action": "navigate", "url": PAGE }),
        json!({ "action": "evaluate", "expression": BUSY_SCRIPT }),
        json!({ "action": "handoff", "reason": APPROVAL_REASON }),
    ] {
        assert!(refused(request.clone()), "{request}");
    }
    for request in [
        json!({ "action": "status" }),
        json!({ "action": "observe" }),
        json!({ "action": "console" }),
    ] {
        assert!(!refused(request.clone()), "{request}");
    }
}

#[test]
fn unshare_revokes_all_browser_lookups() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    let rig = Rig::over(fixture);
    rig.share_profile(Some(Access::Use));
    let open = || rig.asked(json!({ "action": "open", "url": PAGE }));
    let AgentReply::Ok(opened) = open() else {
        panic!("the agent could not open a page in the shared profile");
    };
    let tab = opened["tab"].as_str().unwrap();
    let evaluated = json!({ "action": "evaluate", "tab": tab, "expression": DOWNLOADS_A_FILE });
    rig.answered(evaluated);
    let mut download = Value::Null;
    eventually_true(|| {
        download = rig.status()["downloads"][0].clone();
        download["state"] == json!(DownloadState::Completed)
    });
    let written = rig.answered(json!({ "action": "har", "tab": tab }));
    let capture = written["capture"].as_str().unwrap();
    taken_by_the_user(&rig.fixture, tab);
    let AgentReply::Held(held) = open() else {
        panic!("the user's hold did not keep the agent from another tab");
    };

    rig.share_profile(None);

    let left = rig.status();
    for list in ["tabs", "captures", "downloads", "profiles"] {
        assert_eq!(left[list], json!([]), "{list}");
    }
    assert_eq!(
        (&left["running"], &left["active"]),
        (&json!(false), &Value::Null)
    );
    let guid = &download["guid"];
    for (request, missing) in [
        (
            json!({ "action": "observe", "tab": tab }),
            BrowserError::NoTab(tab.to_owned()).to_string(),
        ),
        (
            json!({ "action": "capture_status", "capture": capture }),
            format!("{NO_CAPTURE}: {capture}"),
        ),
        (
            json!({ "action": "download", "guid": guid }),
            format!("{NO_DOWNLOAD}: {}", guid.as_str().unwrap()),
        ),
    ] {
        assert_eq!(rig.asked(request), AgentReply::Error(missing));
    }
    let awaited = json!({ "action": "await_hand_back", "tab": tab, "hold": held.hold });
    assert_eq!(rig.answered(awaited), json!(HandBack::closed(tab)));
    assert!(matches!(open(), AgentReply::Ok(_)));
}

/// Two sessions can call their runs the same, so another session's end leaves the run.
#[test_case(Rig::lend_profile, |rig| rig.share_profile(None) ; "in_a_profile_no_longer_shared")]
#[test_case(Rig::lend_profile, |rig| rig.share_profile(Some(Access::Read)) ; "in_a_profile_it_may_only_read")]
#[test_case(Rig::lend_project, |rig| rig.share_project(None) ; "in_a_project_no_longer_shared")]
#[test_case(Rig::lend_profile, Rig::delete_space ; "in_a_space_that_is_gone")]
fn a_session_ends_its_run_where_it_may_no_longer_act(lend: fn(&Rig) -> SpaceId, lose: fn(&Rig)) {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    let rig = Rig::over(fixture);
    let borrower = lend(&rig);
    let open = json!({ "action": "open", "url": PAGE });
    let AgentReply::Ok(opened) = rig.asked_by(SESSION, borrower, open) else {
        panic!("the agent could not open a page while it was shared");
    };
    let tab = json!({ "tab": opened["tab"] });
    let drive = |session, event: Value| {
        let drive = json!({ "action": "drive", "tab": tab["tab"], "event": event });
        rig.asked_by(session, borrower, drive)
    };
    let driving = || {
        let path = rig.fixture.path("status");
        let status = body(&rig.fixture.device(Method::GET, &path, None));
        status["tabs"][0]["driving"]["run"].clone()
    };
    let started = drive(
        SESSION,
        json!({ "kind": "start", "run": RUN, "goal": GOAL }),
    );
    assert_eq!(started, AgentReply::Ok(tab.clone()));

    lose(&rig);

    let end = json!({ "kind": "end", "run": RUN });
    drive(OTHER_SESSION, end.clone());
    assert_eq!(driving(), RUN);
    assert_eq!(drive(SESSION, end), AgentReply::Ok(tab.clone()));
    assert_eq!(driving(), Value::Null);
}

#[test]
fn a_profile_unshared_during_a_call_is_hidden_from_it() {
    let rig = Rig::over(Fixture::without_browser());
    rig.share_profile(Some(Access::Use));
    let asker = rig.asker();
    let status = agent_request(json!({ "action": "status" }));
    let seen = || (asker.sees(WORK_PROFILE), asker.check(WORK_PROFILE, &status));
    assert_eq!(seen(), (true, Ok(())));

    rig.share_profile(None);

    assert_eq!(seen(), (false, Err(NO_SUCH_PROFILE)));
}

/// Another session's capture in a browser two spaces share names no session.
#[test]
fn a_shared_browser_names_no_session_of_another_space() {
    let Some(fixture) = Fixture::with_real_browser() else {
        return;
    };
    let rig = Rig::over(fixture);
    let project = rig.project.to_string();
    rig.share_profile(Some(Access::Use));
    rig.share(ItemKind::Project, &project, GENERAL, Some(Access::Read));
    let opened = rig.answered(json!({ "action": "open", "url": PAGE }));
    let written = rig.answered(json!({ "action": "har", "tab": opened["tab"] }));
    let capture = &written["capture"];
    let sessions = |space, session: &str| {
        let ask = |request| match rig.asked_by(session, space, request) {
            AgentReply::Ok(answer) => answer,
            refused => panic!("{refused:?}"),
        };
        let status = ask(json!({ "action": "status" }));
        let one = ask(json!({ "action": "capture_status", "capture": capture }));
        [
            status["captures"][0]["session"].clone(),
            one["session"].clone(),
        ]
    };

    assert_eq!(sessions(rig.space, SESSION), [SESSION, SESSION]);
    assert_eq!(sessions(GENERAL, OTHER_SESSION), [Value::Null, Value::Null]);
}

#[test]
fn a_tabs_policy_follows_the_websites_the_space_allows() {
    let rig = Rig::over(Fixture::without_browser());
    let policy = || rig.asker().caller().policy;
    let url = format!("https://{OTHER_HOST}/");
    let request = Paused {
        url: &url,
        method: "GET",
        resource: DOCUMENT,
        page: &url,
        navigation: true,
    };

    assert!(policy().is_none());
    rig.block(UNUSED_HOST);
    let policy = policy().unwrap();
    assert_eq!(policy.decide(&request), Verdict::Allow);

    let refusal = rig.block(OTHER_HOST);

    assert_eq!(policy.decide(&request), Verdict::Block(refusal.into()));
}

/// A space that limits websites may not use the headless shell.
#[test]
fn website_limits_hold_what_the_tabs_of_a_space_load() {
    let Some(Flavor::Full) = found_browser().map(|found| found.flavor) else {
        return;
    };
    let rig = Rig::over(Fixture::with_real_browser().unwrap());
    let site = serve_site();
    let other = site.replace(SITE_HOST, OTHER_HOST);
    rig.block(UNUSED_HOST);
    let opened = rig.answered(json!({ "action": "open", "url": site }));
    let loads = || {
        [&site, &other].map(|url| {
            let expression =
                format!("fetch('{url}', {{ mode: 'no-cors' }}).then(() => true, () => false)");
            let evaluate =
                json!({ "action": "evaluate", "tab": opened["tab"], "expression": expression });
            rig.answered(evaluate)["value"].clone()
        })
    };
    assert_eq!(loads(), [true, true]);

    rig.block(OTHER_HOST);

    assert_eq!(loads(), [true, false]);
    let refusal = rig.block(SITE_HOST);
    let observed = rig.asked(json!({ "action": "observe" }));
    assert_eq!(observed, AgentReply::Error(refusal.clone()));
    let navigated = rig.asked(json!({ "action": "navigate", "url": site }));
    assert!(
        matches!(&navigated, AgentReply::Error(error) if error.ends_with(&refusal)),
        "{navigated:?}"
    );
}
