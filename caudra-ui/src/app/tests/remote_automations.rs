//! A remote tab reads its host's automations, hears what their runtime announces, and asks and
//! holds the runtime as the host's own tab does.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use caudra_acp::{ConnectionPolicy, RemotePolicy};
use caudra_agent::AgentConfig;
use caudra_agent::automation::testing::AutomationFixture;
use caudra_agent::session::control::{
    ControlReply, SessionCommand, Transition, WorkspaceRebindTarget,
};
use caudra_automation::request::ProfileArming;
use caudra_automation::snapshot::{AutomationState, PauseSource};
use caudra_config::{Feature, FeatureFlags, PermissionsConfig};
use caudra_storage::sessions::PermissionMode;
use jiff::Timestamp;
use tempfile::TempDir;
use test_case::test_case;

use super::remote_tab::{Linked, within};
use super::{App, rendered_wide, test_app};
use crate::agent::AgentHandles;
use crate::app::AUTOMATION_NOTICE_PREFIX;
use crate::app::automation::{ARMED_PREFIX, UNAVAILABLE_MSG};
use crate::components::command::grammar::Source;
use crate::components::command::words::ARM_ARG;
use crate::components::status_bar::AutomationChip;

const COURIER: &str = "courier";
const NOTIFIER: &str = "notifier";
const NOTICE: &str = "checked the build";
const ARMED_TRIGGER: &str = r#"triggers: [{ kind: "armed" }]"#;
const SCREEN_WIDTH: u16 = 160;
const LOCAL_ELAPSED_MS: i64 = 99;
const REMOTE_ELAPSED_MS: i64 = 100;
/// Where the inspector's frame opens and closes on the screen, leaving the tab's own rows out.
const INSPECTOR_TOP: &str = "╭ Automations";
const INSPECTOR_BOTTOM: &str = "╯";
const EVENT_WAIT: Duration = Duration::from_secs(30);
/// What a link held to a cap below `auto` refuses an arming with.
const CAPPED: &str = "max_permission_mode";
const MIRROR_DIVERGED: &str = "a remote tab must hold the mirror its host's runtime published";
const SHOWN_DIVERGED: &str = "a remote tab must show its host's automations as the host's tab does";
const HEARD_DIVERGED: &str =
    "a remote tab must hear what its host's runtime announced as the host's tab does";
const UNHEARD: &str = "the session's runtime announced the failed firing";
const ARMING_DIVERGED: &str = "a remote tab must arm its host's script as the host's tab does";
const NEVER_BOOTED: &str = "the host's runtime booted";
const CAP_IGNORED: &str = "a link held below auto must refuse to arm a script";
const SIGNAL_DIVERGED: &str =
    "a remote tab must pause and resume its host's automations as its tab does";
const DUE_DIVERGED: &str = "a remote tab must hold a delivery while it could not take one in";
/// A project script of the directory the session starts in, which a move leaves behind.
const LEFT_BEHIND: &str = "left-behind";
const PROJECT_SCRIPTS: &str = ".caudra/automations";
const NOT_MOVED: &str = "the host's session moved";
const NOT_RESTARTED: &str = "a move restarts the host's automation runtime where it moved";
const RESTART_UNSHOWN: &str =
    "a remote tab must show the runtime a move restarted, as the host's tab does at the boundary";

/// Which tab acts.
#[derive(Clone, Copy, Debug)]
enum Side {
    Host,
    Remote,
}

fn config() -> AgentConfig {
    AgentConfig {
        features: FeatureFlags::NONE
            .with(Feature::Automations)
            .with(Feature::Workflows),
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    }
}

/// A fixture whose user scripts the host's runtime loads: one that queues a `next` message as
/// it is armed, and one that notifies, then fails.
fn scripts() -> AutomationFixture {
    let fixture = AutomationFixture::default();
    let user_scripts = fixture.user_scripts();
    fixture.script(
        &user_scripts,
        COURIER,
        ARMED_TRIGGER,
        r#"await message("check CI");"#,
    );
    fixture.script(
        &user_scripts,
        NOTIFIER,
        ARMED_TRIGGER,
        &format!(r#"await notify("{NOTICE}"); throw new Error("boom");"#),
    );
    fixture
}

/// Opens `app`'s session on a host whose tab runs `fixture`'s scripts, `armed` among them, with
/// a remote tab joined to it over a link held to `cap`, once both read the booted runtime.
fn linked(
    app: &mut App,
    fixture: &AutomationFixture,
    armed: &[&str],
    cap: Option<PermissionMode>,
) -> Linked {
    app.features = FeatureFlags::all();
    Arc::make_mut(&mut app.state.session)
        .save(&app.storage)
        .unwrap();
    let user_config_dir = fixture.deps(app.state.session.id, &[]).user_config_dir;
    let armings = armed
        .iter()
        .map(|name| ProfileArming {
            name: (*name).to_owned(),
            args: None,
        })
        .collect();
    let policy = cap.map(|cap| {
        Arc::new(move || RemotePolicy {
            connection: ConnectionPolicy {
                allow_new_sessions: false,
                roots: Vec::new(),
                max_permission_mode: cap.clone(),
            },
            paused: false,
            enabled: true,
        }) as caudra_acp::PolicySource
    });
    let linked = Linked::open_under(
        app,
        &config(),
        |tab| {
            tab.automations.armings = armings;
            tab.automations.user_config_dir = user_config_dir;
            tab.permissions.set_session_mode(Some(PermissionMode::Ask));
        },
        |_| {},
        policy,
    );
    let local = linked.local.automations().expect(NEVER_BOOTED);
    smol::block_on(local.handle().booted());
    assert!(
        within(|| linked.remote_app.has_automations()),
        "{NEVER_BOOTED}"
    );
    linked
}

/// What `app` shows of its session's automations: the chip, what the palette offers for a
/// script, then the inspector opened on `focus` once it landed what it asked, at `now`.
fn automations_shown(app: &mut App, focus: &str, now: i64) -> String {
    let _ = app.poll_automations();
    let chip = app.status_bar.automations().clone();
    let offered = app.command_source_values(Source::Automations);
    app.open_automation_inspector(Some(focus));
    let _ = [app.await_automation_reply(), app.await_automation_reply()];
    app.automation_inspector.fixed_now = Some(now);
    let screen = rendered_wide(app, SCREEN_WIDTH);
    let inspector = screen
        .find(INSPECTOR_TOP)
        .zip(screen.rfind(INSPECTOR_BOTTOM))
        .map_or(screen.as_str(), |(top, bottom)| &screen[top..bottom]);
    format!("{chip:?}\n{offered:?}\n{inspector}")
}

/// Whether `remote` holds the mirror its host's tab reads.
fn mirrored(remote: &App, host: &App) -> bool {
    remote.automation_state().is_some() && remote.automation_state() == host.automation_state()
}

#[test]
fn a_remote_tab_shows_its_hosts_automations_as_the_hosts_tab_does() {
    let mut app = test_app();
    let fixture = scripts();
    let mut linked = linked(&mut app, &fixture, &[COURIER], None);
    let queued = within(|| {
        app.automation_state()
            .is_some_and(|state| state.outbox.len() == 1)
    });
    let converged = within(|| mirrored(&linked.remote_app, &app));
    let outbox = linked
        .remote_app
        .automation_state()
        .map(|state| state.outbox.len());

    let state = app.automation_state().unwrap();
    let firing = &state.recent[0];
    let at = firing.finished_at.unwrap_or(firing.queued_at);
    app.automation_inspector.fixed_now = Some(at + LOCAL_ELAPSED_MS);
    linked.remote_app.automation_inspector.fixed_now = Some(at + REMOTE_ELAPSED_MS);
    let now = at + REMOTE_ELAPSED_MS;
    let locally = automations_shown(&mut app, COURIER, now);
    let remotely = automations_shown(&mut linked.remote_app, COURIER, now);
    linked.close();

    assert!(queued && converged, "{MIRROR_DIVERGED}");
    assert_eq!(outbox, Some(1), "{MIRROR_DIVERGED}");
    assert_eq!(remotely, locally, "{SHOWN_DIVERGED}");
}

/// The flashes `app` showed for what its session's runtime announced through `handles`, until
/// the chip counted a failure, and the chip then.
fn heard(app: &mut App, handles: &AgentHandles) -> (Vec<String>, AutomationChip) {
    let events = handles.automation_events().expect(UNHEARD).clone();
    let mut flashes: Vec<String> = Vec::new();
    while app.status_bar.automations().unseen_failures == 0 {
        let event = events.recv_timeout(EVENT_WAIT).expect(UNHEARD);
        let _ = app.handle_automation_event(event);
        if let Some(flash) = app.status_bar.flash_text()
            && flashes.last().is_none_or(|last| last != flash)
        {
            flashes.push(flash.to_owned());
        }
    }
    (flashes, app.status_bar.automations().clone())
}

/// The chip `app` shows once `handles` took a later boundary of its session.
fn chip_after_boundary(app: &mut App, handles: &AgentHandles) -> AutomationChip {
    handles.apply_to_app(app);
    let _ = app.poll_automations();
    app.status_bar.automations().clone()
}

#[test_case(Side::Host ; "armed_on_the_hosts_tab")]
#[test_case(Side::Remote ; "armed_on_a_remote_tab")]
fn a_remote_tab_hears_what_its_hosts_runtime_announces_as_the_hosts_tab_does(arming: Side) {
    let mut app = test_app();
    let fixture = scripts();
    let mut linked = linked(&mut app, &fixture, &[], None);
    let arm = format!("{ARM_ARG} {NOTIFIER}");
    match arming {
        Side::Host => app.execute_automations(&arm),
        Side::Remote => linked.remote_app.execute_automations(&arm),
    };

    let locally = heard(&mut app, &linked.local);
    let remotely = heard(&mut linked.remote_app, &linked.remote);
    let arming_app = match arming {
        Side::Host => &mut app,
        Side::Remote => &mut linked.remote_app,
    };
    arming_app.await_automation_reply();
    let armed = arming_app.status_bar.flash_text().map(str::to_owned);
    let chips = (
        chip_after_boundary(&mut app, &linked.local),
        chip_after_boundary(&mut linked.remote_app, &linked.remote),
    );
    linked.close();

    assert_eq!(
        armed,
        Some(format!("{ARMED_PREFIX}{NOTIFIER}")),
        "{ARMING_DIVERGED}"
    );
    assert_eq!(
        locally.0.first(),
        Some(&format!("{AUTOMATION_NOTICE_PREFIX} {NOTIFIER}: {NOTICE}")),
        "{UNHEARD}"
    );
    assert_eq!(remotely, locally, "{HEARD_DIVERGED}");
    assert_eq!(chips.1, chips.0, "{HEARD_DIVERGED}");
    assert_eq!(chips.0.unseen_failures, 1, "{HEARD_DIVERGED}");
}

/// A link held below `auto` refuses an arming, which the remote tab reports, and the host's
/// runtime leaves the script unarmed.
#[test]
fn a_remote_tab_reports_an_arming_its_link_is_capped_below() {
    let mut app = test_app();
    let fixture = scripts();
    let mut linked = linked(&mut app, &fixture, &[], Some(PermissionMode::Ask));

    linked
        .remote_app
        .execute_automations(&format!("{ARM_ARG} {NOTIFIER}"));
    linked.remote_app.await_automation_reply();
    let refusal = linked.remote_app.status_bar.flash_text().map(str::to_owned);
    let armed = app
        .automation_state()
        .and_then(|state| state.find(NOTIFIER).map(|script| script.armed));
    linked.close();

    assert!(
        refusal.is_some_and(|refusal| refusal.contains(NOTIFIER) && refusal.contains(CAPPED)),
        "{CAP_IGNORED}"
    );
    assert_eq!(armed, Some(None), "{CAP_IGNORED}");
}

/// Who paused the host's automations once `side` paused them, and whether they still were once
/// a person then sent input there.
fn pausing(side: Side, app: &mut App, remote: &mut App) -> (Option<PauseSource>, bool) {
    let paused_by = |app: &App| {
        app.automation_state()
            .and_then(|state: Arc<AutomationState>| state.session.controls.pause.clone())
            .map(|pause| pause.source)
    };
    let acting = match side {
        Side::Host => &mut *app,
        Side::Remote => &mut *remote,
    };
    acting.pause_automations();
    let paused = within(|| paused_by(app).is_some());
    let source = paused.then(|| paused_by(app)).flatten();
    let acting = match side {
        Side::Host => &mut *app,
        Side::Remote => &mut *remote,
    };
    acting.human_input();
    (source, within(|| paused_by(app).is_none()))
}

#[test]
fn a_remote_tab_pauses_and_resumes_its_hosts_automations_as_the_hosts_tab_does() {
    let mut app = test_app();
    let fixture = scripts();
    let mut linked = linked(&mut app, &fixture, &[], None);

    let locally = pausing(Side::Host, &mut app, &mut linked.remote_app);
    let remotely = pausing(Side::Remote, &mut app, &mut linked.remote_app);
    linked.close();

    assert_eq!(
        locally,
        (Some(PauseSource::User), true),
        "{SIGNAL_DIVERGED}"
    );
    assert_eq!(remotely, locally, "{SIGNAL_DIVERGED}");
}

/// A remote tab lets its host's deliveries go only while it could take a turn in itself: the
/// host's own client says whether the session settled.
#[test]
fn a_remote_tab_holds_its_hosts_deliveries_while_a_modal_is_up() {
    let mut app = test_app();
    let fixture = scripts();
    let mut linked = linked(&mut app, &fixture, &[], None);

    let idle = linked.remote_app.automation_delivery_due();
    linked.remote_app.open_automation_inspector(None);
    let inspecting = linked.remote_app.automation_delivery_due();
    linked.close();

    assert_eq!((idle, inspecting), (true, false), "{DUE_DIVERGED}");
}

/// A remote tab finds no automations on a host that runs none, as the host's tab does.
#[test]
fn a_remote_tab_finds_no_automations_where_its_host_runs_none() {
    let mut app = test_app();
    let mut linked = Linked::open_with(
        &mut app,
        &AgentConfig {
            generate_titles: false,
            summarize_memory: false,
            ..AgentConfig::default()
        },
        |_| {},
        |_| {},
    );
    for app in [&mut app, &mut linked.remote_app] {
        app.features = FeatureFlags::all();
    }

    let shown = [&mut app, &mut linked.remote_app].map(|app| {
        app.execute_automations("");
        (
            app.has_automations(),
            app.status_bar.flash_text().map(str::to_owned),
        )
    });
    linked.close();

    assert_eq!(shown[1], shown[0], "{SHOWN_DIVERGED}");
    assert_eq!(
        shown[0],
        (false, Some(UNAVAILABLE_MSG.to_owned())),
        "{SHOWN_DIVERGED}"
    );
}

/// Moves the session `app` runs to `cwd`, as a person's `cd` there does.
fn move_to(app: &App, cwd: &Path) {
    let (reply, replied) = ControlReply::channel();
    app.session_runtime
        .as_ref()
        .unwrap()
        .request(
            SessionCommand::Transition {
                transition: Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
                    cwd: cwd.to_path_buf(),
                    permissions: PermissionsConfig::default(),
                })),
                reply,
            }
            .into(),
        )
        .unwrap();
    replied.recv().unwrap().expect(NOT_MOVED);
}

/// A move restarts the host's automation runtime where the session moved, and the runtime
/// announces nothing as it boots there with no script: a remote tab still shows its mirror, as
/// the host's tab does once it took the boundary.
#[test]
fn a_remote_tab_shows_the_runtime_a_move_restarted_as_the_hosts_tab_does() {
    let mut app = test_app();
    let fixture = AutomationFixture::default();
    let scripts = Path::new(&app.state.session.cwd).join(PROJECT_SCRIPTS);
    fixture.script(&scripts, LEFT_BEHIND, ARMED_TRIGGER, "");
    let mut linked = linked(&mut app, &fixture, &[], None);
    let first = linked.local.automations().expect(NEVER_BOOTED);
    let listed = |app: &App| {
        app.automation_state()
            .is_some_and(|state| state.find(LEFT_BEHIND).is_some())
    };
    let joined_listing = within(|| listed(&linked.remote_app));
    let moved_to = TempDir::new().unwrap();

    move_to(&app, moved_to.path());
    let restarted = within(|| {
        linked.local.automations().is_some_and(|automations| {
            !Arc::ptr_eq(&automations, &first) && automations.handle().is_booted()
        })
    });
    linked.local.apply_to_app(&mut app);
    let followed = within(|| mirrored(&linked.remote_app, &app));
    let now = Timestamp::now().as_millisecond();
    let locally = automations_shown(&mut app, LEFT_BEHIND, now);
    let remotely = automations_shown(&mut linked.remote_app, LEFT_BEHIND, now);
    let left = listed(&linked.remote_app);
    linked.close();

    assert!(joined_listing, "{MIRROR_DIVERGED}");
    assert!(restarted, "{NOT_RESTARTED}");
    assert!(followed && !left, "{RESTART_UNSHOWN}");
    assert_eq!(remotely, locally, "{RESTART_UNSHOWN}");
}
