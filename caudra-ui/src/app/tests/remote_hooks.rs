//! A remote tab reads its host's hooks, hears what their runtime announces, and asks and holds
//! the runtime as the host's own tab does.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use caudra_acp::{ConnectionPolicy, RemotePolicy};
use caudra_agent::AgentConfig;
use caudra_agent::hooks::testing::HookFixture;
use caudra_agent::permissions::PermissionAnswer;
use caudra_agent::session::control::{
    ControlReply, SessionCommand, Transition, WorkspaceRebindTarget,
};
use caudra_config::{Feature, FeatureFlags, PermissionsConfig};
use caudra_hooks::snapshot::{Availability, HookState, PauseSource};
use caudra_hooks::spec::HookSpec;
use caudra_storage::hooks::MAX_FIRINGS_PER_LOAD;
use caudra_storage::sessions::{PermissionMode, SessionDatabase};
use jiff::Timestamp;
use tempfile::TempDir;
use test_case::test_case;

use super::remote_tab::{Linked, within};
use super::{App, Msg, rendered_wide, test_app};
use crate::agent::AgentHandles;
use crate::app::HOOK_NOTICE_PREFIX;
use crate::app::hooks::{ARMED_PREFIX, UNAVAILABLE_MSG};
use crate::components::Overlay;
use crate::components::command::grammar::Source;
use crate::components::permission_prompt::PermissionDecision;
use crate::components::status_bar::HooksChip;

const COURIER: &str = "courier";
const NOTIFIER: &str = "notifier";
const NOTICE: &str = "checked the build";
const ARMED_TRIGGER: &str = r#"triggers: [{ kind: "armed" }]"#;
const SCREEN_WIDTH: u16 = 160;
const ELAPSED_MS: i64 = 100;
/// Where the modal's frame opens and closes on the screen, leaving the tab's own rows out.
const MODAL_TOP: &str = "╭ Hooks";
const MODAL_BOTTOM: &str = "╯";
const EVENT_WAIT: Duration = Duration::from_secs(30);
/// What a link held to a cap below `auto` refuses an arming with.
const CAPPED: &str = "max_permission_mode";
const MIRROR_DIVERGED: &str = "a remote tab must hold the mirror its host's runtime published";
const SHOWN_DIVERGED: &str = "a remote tab must show its host's hooks as the host's tab does";
const HEARD_DIVERGED: &str =
    "a remote tab must hear what its host's runtime announced as the host's tab does";
const UNHEARD: &str = "the session's runtime announced the failed firing";
const ARMING_DIVERGED: &str = "a remote tab must arm a hook on its host as the host's tab does";
const NEVER_BOOTED: &str = "the host's runtime booted";
const CAP_IGNORED: &str = "a link held below auto must refuse to arm a hook";
const SIGNAL_DIVERGED: &str = "a remote tab must pause and resume its host's hooks as its tab does";
const DUE_DIVERGED: &str = "a remote tab must hold a delivery while it could not take one in";
/// A hook the session armed before it moved.
const KEPT: &str = "kept";
const NOT_MOVED: &str = "the host's session moved";
const NOT_RESTARTED: &str = "a move restarts the host's hooks runtime where it moved";
const NOT_STOPPED: &str = "leaving YOLO must stop a hook YOLO armed";
const NOT_ASKED: &str = "arming a hook that needs approval must show its permission prompt";
const FIRED_ONCE: &str =
    "one event must make one firing row however many tabs attach to the session";
const NOT_ARMED_ONCE_APPROVED: &str = "the hook must be armed only once its prompt is approved";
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
        features: FeatureFlags::NONE.with(Feature::Hooks),
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    }
}

/// A fixture holding two hooks: one that queues a `next` message as it is armed, and one that
/// notifies, then fails.
fn scripts() -> HookFixture {
    let fixture = HookFixture::default();
    fixture.script(COURIER, ARMED_TRIGGER, r#"await message("check CI");"#);
    notifier(&fixture);
    fixture
}

fn notifier(fixture: &HookFixture) -> HookSpec {
    fixture.script(
        NOTIFIER,
        ARMED_TRIGGER,
        &format!(r#"await notify("{NOTICE}"); throw new Error("boom");"#),
    )
}

/// Opens `app`'s session on a host whose tab armed `fixture`'s hooks named `armed`, with a
/// remote tab joined to it over a link held to `cap`, once both read the booted runtime. The host's
/// tab runs at `cap`, or else in yolo, which settles a client's arming without asking.
fn linked(
    app: &mut App,
    fixture: &HookFixture,
    armed: &[&str],
    cap: Option<PermissionMode>,
) -> Linked {
    app.features = FeatureFlags::all();
    Arc::make_mut(&mut app.state.session)
        .save(&app.storage)
        .unwrap();
    let mode = cap.clone().unwrap_or(PermissionMode::Yolo);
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
        |tab| tab.permissions.set_session_mode(Some(mode)),
        |_| {},
        policy,
    );
    let local = linked.local.hooks().expect(NEVER_BOOTED);
    smol::block_on(async {
        local.handle().booted().await;
        for name in armed {
            fixture.arm(local.handle(), name).await;
        }
    });
    assert!(within(|| linked.remote_app.has_hooks()), "{NEVER_BOOTED}");
    linked
}

/// What `app` shows of its session's hooks: the chip, what the palette offers for a hook, then
/// `/hooks` opened on `focus`, at `now`.
fn hooks_shown(app: &mut App, focus: &str, now: i64) -> String {
    let _ = app.poll_hooks();
    let chip = app.status_bar.hooks().clone();
    let offered = app.command_source_values(Source::Hooks);
    app.open_hooks_modal(Some(focus));
    app.hooks_modal.fixed_now = Some(now);
    let screen = rendered_wide(app, SCREEN_WIDTH);
    let modal = screen
        .find(MODAL_TOP)
        .zip(screen.rfind(MODAL_BOTTOM))
        .map_or(screen.as_str(), |(top, bottom)| &screen[top..bottom]);
    format!("{chip:?}\n{offered:?}\n{modal}")
}

/// Whether `remote` holds the mirror its host's tab reads.
fn mirrored(remote: &App, host: &App) -> bool {
    remote.hook_state().is_some() && remote.hook_state() == host.hook_state()
}

#[test]
fn a_remote_tab_shows_its_hosts_hooks_as_the_hosts_tab_does() {
    let mut app = test_app();
    let fixture = scripts();
    let mut linked = linked(&mut app, &fixture, &[COURIER], None);
    let queued = within(|| {
        app.hook_state()
            .is_some_and(|state| state.outbox.len() == 1)
    });
    let converged = within(|| mirrored(&linked.remote_app, &app));
    let outbox = linked
        .remote_app
        .hook_state()
        .map(|state| state.outbox.len());

    let state = app.hook_state().unwrap();
    let firing = &state.recent[0];
    let now = firing.finished_at.unwrap_or(firing.queued_at) + ELAPSED_MS;
    let locally = hooks_shown(&mut app, COURIER, now);
    let remotely = hooks_shown(&mut linked.remote_app, COURIER, now);
    linked.close();

    assert!(queued && converged, "{MIRROR_DIVERGED}");
    assert_eq!(outbox, Some(1), "{MIRROR_DIVERGED}");
    assert_eq!(remotely, locally, "{SHOWN_DIVERGED}");
}

/// The flashes `app` showed for what its session's runtime announced through `handles`, until
/// the chip counted a failure, and the chip then.
fn heard(app: &mut App, handles: &AgentHandles) -> (Vec<String>, HooksChip) {
    let events = handles.hook_events().expect(UNHEARD).clone();
    let mut flashes: Vec<String> = Vec::new();
    while app.status_bar.hooks().unseen_failures == 0 {
        let event = events.recv_timeout(EVENT_WAIT).expect(UNHEARD);
        let _ = app.handle_hook_event(event);
        if let Some(flash) = app.status_bar.flash_text()
            && flashes.last().is_none_or(|last| last != flash)
        {
            flashes.push(flash.to_owned());
        }
    }
    (flashes, app.status_bar.hooks().clone())
}

/// The chip `app` shows once `handles` took a later boundary of its session.
fn chip_after_boundary(app: &mut App, handles: &AgentHandles) -> HooksChip {
    handles.apply_to_app(app);
    let _ = app.poll_hooks();
    app.status_bar.hooks().clone()
}

#[test_case(Side::Host ; "armed_on_the_hosts_tab")]
#[test_case(Side::Remote ; "armed_on_a_remote_tab")]
fn a_remote_tab_hears_what_its_hosts_runtime_announces_as_the_hosts_tab_does(arming: Side) {
    let mut app = test_app();
    let fixture = scripts();
    let mut linked = linked(&mut app, &fixture, &[], None);
    let notifier = notifier(&fixture);
    match arming {
        Side::Host => app.arm_hook(NOTIFIER, notifier),
        Side::Remote => linked.remote_app.arm_hook(NOTIFIER, notifier),
    };

    let locally = heard(&mut app, &linked.local);
    let remotely = heard(&mut linked.remote_app, &linked.remote);
    let arming_app = match arming {
        Side::Host => &mut app,
        Side::Remote => &mut linked.remote_app,
    };
    arming_app.await_hook_reply();
    let armed = arming_app.status_bar.flash_text().map(str::to_owned);
    let chips = (
        chip_after_boundary(&mut app, &linked.local),
        chip_after_boundary(&mut linked.remote_app, &linked.remote),
    );
    linked.close();
    let firing_rows = SessionDatabase::open(&app.storage)
        .unwrap()
        .load_hook_firings(app.state.session.id, Some(NOTIFIER), MAX_FIRINGS_PER_LOAD)
        .unwrap();

    assert_eq!(
        armed,
        Some(format!("{ARMED_PREFIX}{NOTIFIER}")),
        "{ARMING_DIVERGED}"
    );
    assert_eq!(
        locally.0.first(),
        Some(&format!("{HOOK_NOTICE_PREFIX} {NOTIFIER}: {NOTICE}")),
        "{UNHEARD}"
    );
    assert_eq!(remotely, locally, "{HEARD_DIVERGED}");
    assert_eq!(chips.1, chips.0, "{HEARD_DIVERGED}");
    assert_eq!(chips.0.unseen_failures, 1, "{HEARD_DIVERGED}");
    assert_eq!(firing_rows.len(), 1, "{FIRED_ONCE}");
}

/// A link held below `auto` refuses an arming, which the remote tab reports, and the host's
/// runtime leaves the script unarmed.
#[test]
fn a_remote_tab_reports_an_arming_its_link_is_capped_below() {
    let mut app = test_app();
    let fixture = scripts();
    let mut linked = linked(&mut app, &fixture, &[], Some(PermissionMode::Ask));

    let notifier = notifier(&fixture);
    linked.remote_app.arm_hook(NOTIFIER, notifier);
    linked.remote_app.await_hook_reply();
    let refusal = linked.remote_app.status_bar.flash_text().map(str::to_owned);
    let armed = app
        .hook_state()
        .and_then(|state| state.find(NOTIFIER).map(|script| script.armed));
    linked.close();

    assert!(
        refusal.is_some_and(|refusal| refusal.contains(NOTIFIER) && refusal.contains(CAPPED)),
        "{CAP_IGNORED}"
    );
    assert_eq!(armed, None, "{CAP_IGNORED}");
}

/// Who paused the host's hooks once `side` paused them, and whether they still were once
/// a person then sent input there.
fn pausing(side: Side, app: &mut App, remote: &mut App) -> (Option<PauseSource>, bool) {
    let paused_by = |app: &App| {
        app.hook_state()
            .and_then(|state: Arc<HookState>| state.session.controls.pause.clone())
            .map(|pause| pause.source)
    };
    let acting = match side {
        Side::Host => &mut *app,
        Side::Remote => &mut *remote,
    };
    acting.pause_hooks();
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
fn a_remote_tab_pauses_and_resumes_its_hosts_hooks_as_the_hosts_tab_does() {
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

    let idle = linked.remote_app.hook_delivery_due();
    linked.remote_app.open_hooks_modal(None);
    let inspecting = linked.remote_app.hook_delivery_due();
    linked.close();

    assert_eq!((idle, inspecting), (true, false), "{DUE_DIVERGED}");
}

/// A remote tab finds no hooks on a host that runs none, as the host's tab does.
#[test]
fn a_remote_tab_finds_no_hooks_where_its_host_runs_none() {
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
        app.execute_hooks("");
        (
            app.has_hooks(),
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

/// Whether `app` shows a permission prompt once it heard what its session published through
/// `handles`.
fn prompted(app: &mut App, handles: &AgentHandles) -> bool {
    within(|| {
        while let Ok(envelope) = handles.agent_rx.try_recv() {
            app.update(Msg::Agent(Box::new(envelope)));
        }
        app.permission_prompt.is_open()
    })
}

/// Arming again a hook that stopped once YOLO no longer settled it shows the arming's permission
/// prompt, and arms the hook only once the person approves it.
#[test_case(PermissionAnswer::AllowOnce, true ; "approved")]
#[test_case(PermissionAnswer::Deny, false ; "rejected")]
fn arming_again_a_hook_that_needs_approval_asks_on_the_tab(
    answer: PermissionAnswer,
    approved: bool,
) {
    let mut app = test_app();
    let fixture = HookFixture::default();
    fixture.script(KEPT, ARMED_TRIGGER, "");
    let linked = linked(&mut app, &fixture, &[KEPT], None);
    let availability = |app: &App| {
        app.hook_state()
            .and_then(|state| state.find(KEPT).map(|hook| hook.availability.clone()))
    };

    app.permissions.set_session_mode(Some(PermissionMode::Ask));
    let stopped = within(|| matches!(availability(&app), Some(Availability::NeedsApproval { .. })));
    app.execute_hooks(&format!("arm {KEPT}"));
    let asked = prompted(&mut app, &linked.local);
    let request_id = app.permission_prompt.request_id().map(str::to_owned);
    if let Some(request_id) = request_id {
        app.apply_permission_decision(PermissionDecision { request_id, answer });
        app.finish_permission_jobs();
    }
    app.await_hook_reply();
    let flashed = app.status_bar.flash_text().map(str::to_owned);
    let armed = within(|| (availability(&app) == Some(Availability::Armed)) == approved);
    linked.close();

    assert!(stopped, "{NOT_STOPPED}");
    assert!(asked, "{NOT_ASKED}");
    assert!(armed, "{NOT_ARMED_ONCE_APPROVED}");
    assert_eq!(
        flashed.is_some_and(|flash| flash == format!("{ARMED_PREFIX}{KEPT}")),
        approved,
        "{NOT_ARMED_ONCE_APPROVED}"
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

/// A move restarts the host's hooks runtime where the session moved, and the runtime announces
/// nothing as it boots there: a remote tab still shows its mirror, as the host's tab does once
/// it took the boundary.
#[test]
fn a_remote_tab_shows_the_runtime_a_move_restarted_as_the_hosts_tab_does() {
    let mut app = test_app();
    let fixture = HookFixture::default();
    fixture.script(KEPT, ARMED_TRIGGER, "");
    let mut linked = linked(&mut app, &fixture, &[KEPT], None);
    let first = linked.local.hooks().expect(NEVER_BOOTED);
    let listed = |app: &App| {
        app.hook_state()
            .is_some_and(|state| state.find(KEPT).is_some())
    };
    let joined_listing = within(|| listed(&linked.remote_app));
    let moved_to = TempDir::new().unwrap();

    move_to(&app, moved_to.path());
    let restarted = within(|| {
        linked
            .local
            .hooks()
            .is_some_and(|hooks| !Arc::ptr_eq(&hooks, &first) && hooks.handle().is_booted())
    });
    linked.local.apply_to_app(&mut app);
    let followed = within(|| mirrored(&linked.remote_app, &app));
    let now = Timestamp::now().as_millisecond();
    let locally = hooks_shown(&mut app, KEPT, now);
    let remotely = hooks_shown(&mut linked.remote_app, KEPT, now);
    linked.close();

    assert!(joined_listing, "{MIRROR_DIVERGED}");
    assert!(restarted, "{NOT_RESTARTED}");
    assert!(followed, "{RESTART_UNSHOWN}");
    assert_eq!(remotely, locally, "{RESTART_UNSHOWN}");
}
