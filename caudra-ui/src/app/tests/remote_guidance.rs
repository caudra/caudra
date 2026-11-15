//! A remote tab's task chats: the guidance waiting for a task its host runs, which it shows and
//! edits as the host's tab does.

use std::collections::HashSet;
use std::ops::Range;

use async_lock::MutexGuardArc;

use caudra_agent::native::{CopiedQueue, QueueNotice};
use caudra_agent::session::control::{
    ControlCapabilities, ControlError, QueueListing, SessionCommand, SessionController,
    SessionRequest,
};
use caudra_agent::task_guidance::TaskGuidanceListing;
use caudra_agent::{AgentConfig, EventSender, QueueDelivery, SteeringQueue, SteeringQueueReceiver};
use test_case::test_case;

use super::remote_tab::{COUNTED_WITHIN, Linked, within};
use super::*;
use crate::app::queue::{AGENT_GUIDANCE_ERR, ALREADY_SENT_ERR};
use crate::app::tasks::GUIDE_UNANSWERED;
use crate::input_document::InputDraft;

const FIRST: &str = "first";
const SECOND: &str = "second";
const EDITED: &str = "edited";
const WORKING: &str = "working";
const UNLISTED: &str = "a remote task panel must list the guidance the host's tab lists";
const HOST_ID_SHOWN: &str = "a remote tab must never show a host's id";
const UNLIKE_IN_PROCESS: &str = "an edit on a remote tab must land as it does on the host's tab";
const NOT_AT_ONCE: &str = "a remote tab must show its own edit at once";
const UNREFUSED: &str = "a refused remote edit must revert, flash, and keep its text unsent";
const AGENT_EDITED: &str = "a remote tab must refuse to change the agent's guidance";
const UNGUIDED: &str = "a remote tab's guidance must reach the host's task as the host's would";
const OPTIMISTIC: &str = "a remote tab must show its guidance only once its host lists it";
const CLAIM_UNSEEN: &str = "a task reading its guidance must empty the remote panel too";
const WITHDRAWN_REMOTELY: &str = "withdrawn guidance must go to the host's tab alone";
const GUIDE_REFUSED: &str = "the task stopped before the guidance reached it";
const REFUSED_SEND_LOST: &str =
    "guidance the host refused must wait in the remote tab's unsent list";
const UNASKED: &str = "the task's question must open on the remote tab";
const UNRELEASED: &str = "only a replacement the host took may close the task's question";
const DRAFT: &str = "a draft in the composer";
const REMOTE_TAB: &str = "a remote tab copies its host's queue";
const OPENED_TWICE: &str = "a remote tab must not keep open an edit the host's tab opened first, and must give the composer back";
/// What of [`FIRST`] a refused send pasted, clear of the caret at either end so Enter sends it.
const PASTED: Range<usize> = 2..3;
const QUEUE_ANNOUNCED: &str =
    "guidance waiting for a task must not announce a change of the session's queue";
const LISTED_REVISION: u64 = 1;

/// What a task panel shows: each row's text and lane, and the delivery it shows.
type Shown = (
    Vec<(String, Option<PromptAdmission>)>,
    Option<QueueDelivery>,
);

#[derive(Clone, Copy, Debug)]
enum Edit {
    Remove,
    Text,
    Move,
    Promote,
    Delivery,
}

fn config() -> AgentConfig {
    AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    }
}

/// Links a remote tab to `app`'s session, with [`TASK_ID`] running on the host and each tab on
/// its chat.
fn running_task(app: &mut App) -> (Linked, SteeringQueue, SteeringQueueReceiver) {
    let mut linked = Linked::open_with(app, &config(), |_| {}, |_| {});
    let (steer_tx, steer_rx) = caudra_agent::steering_queue();
    let mut info = subagent_info(TASK_ID, RESEARCH_NAME);
    info.steer_tx = Some(steer_tx.clone());
    let working = || {
        subagent_msg_with_info(
            AgentEvent::TextDelta {
                text: WORKING.into(),
            },
            info.clone(),
        )
    };
    for tab in [&mut *app, &mut linked.remote_app] {
        tab.run_id = 1;
    }
    observed(app, working());
    linked.remote_app.update(working());
    for tab in [&mut *app, &mut linked.remote_app] {
        tab.active_chat = 1;
        tab.sync_subagent_input_target();
    }
    (linked, steer_tx, steer_rx)
}

/// Sends `text` to the task from `app`'s composer.
fn guide(app: &mut App, text: &str) {
    app.subagent_input_box.set_input(text.into());
    app.update(Msg::Key(key(KeyCode::Enter)));
}

fn shown(app: &App) -> Shown {
    (task_queue_rows(app), app.active_queue_delivery())
}

fn ids(app: &App) -> Vec<QueueItemId> {
    app.active_queue_entries()
        .into_iter()
        .map(|entry| entry.id)
        .collect()
}

/// Hands `app` what its copy of the host's queue said.
fn hear_notices(app: &mut App) -> Vec<QueueNotice> {
    let notices = app
        .queue
        .remote
        .as_ref()
        .map(|copy| copy.notices().try_iter().collect::<Vec<_>>())
        .unwrap_or_default();
    for notice in &notices {
        app.hear_queue_notice(*notice);
    }
    notices
}

fn unsent(app: &App) -> Vec<&str> {
    app.unsent_subagent_steers
        .get(TASK_ID)
        .into_iter()
        .flatten()
        .map(|steer| steer.text.as_str())
        .collect()
}

/// Holds off the host's listings and the copy's refusals of what `app` asks until dropped, so
/// what the tab shows meanwhile is its own doing.
fn listings_held(app: &App) -> MutexGuardArc<()> {
    app.queue.remote.as_ref().expect(REMOTE_TAB).changing()
}

#[test]
fn a_remote_task_panel_lists_the_hosts_guidance() {
    let mut app = test_app();
    let (linked, _queue, _receiver) = running_task(&mut app);
    guide(&mut app, FIRST);
    agent_guides(&mut app, false);

    let listed = within(|| shown(&linked.remote_app) == shown(&app));
    let remote = shown(&linked.remote_app);
    let host_ids = ids(&app).into_iter().collect::<HashSet<_>>();
    let remote_ids = ids(&linked.remote_app);
    let holds = linked.remote_app.task_guidance_holds(TASK_ID);
    linked.close();

    assert!(listed, "{UNLISTED}");
    assert_eq!(remote.0.len(), 2, "{UNLISTED}");
    assert!(holds, "{UNLISTED}");
    assert!(
        remote_ids.iter().all(|id| !host_ids.contains(id)),
        "{HOST_ID_SHOWN}"
    );
}

/// Makes `edit` on the first guidance `app`'s task panel shows.
fn make(app: &mut App, edit: Edit) {
    let first = ids(app)[0];
    match edit {
        Edit::Remove => assert!(app.delete_active_queue_item(first)),
        Edit::Text => {
            app.begin_queue_edit(first);
            app.subagent_input_box.set_input(EDITED.into());
            app.update(Msg::Key(key(KeyCode::Enter)));
        }
        Edit::Move => assert!(app.move_active_queue_item(first, false)),
        Edit::Promote => {
            app.replace_with_queued_item(first);
        }
        Edit::Delivery => app.toggle_active_queue_delivery(),
    }
}

/// What both tabs show once `edit` was made on the remote tab, or on the host's, with
/// [`FIRST`] and [`SECOND`] sent to the task before.
fn edited(edit: Edit, on_remote: bool) -> Shown {
    let mut app = test_app();
    let (mut linked, _queue, _receiver) = running_task(&mut app);
    for text in [FIRST, SECOND] {
        guide(&mut app, text);
    }
    assert!(
        within(|| shown(&linked.remote_app) == shown(&app)),
        "{UNLISTED}"
    );
    let before = shown(&app);
    if on_remote {
        make(&mut linked.remote_app, edit);
        assert_ne!(shown(&linked.remote_app), before, "{NOT_AT_ONCE}");
    } else {
        make(&mut app, edit);
    }
    let converged = within(|| shown(&app) != before && shown(&linked.remote_app) == shown(&app));
    let shown = shown(&app);
    linked.close();
    assert!(converged, "{UNLIKE_IN_PROCESS}");
    shown
}

#[test_case(Edit::Remove ; "remove")]
#[test_case(Edit::Text ; "text")]
#[test_case(Edit::Move ; "move")]
#[test_case(Edit::Promote ; "promote")]
#[test_case(Edit::Delivery ; "delivery")]
fn a_task_edit_on_either_tab_lands_the_same_on_both(edit: Edit) {
    let host_edited = edited(edit, false);
    let remote_edited = edited(edit, true);

    assert_eq!(remote_edited, host_edited, "{UNLIKE_IN_PROCESS}");
}

/// The host's tab cancels an edit the remote tab opened, so the host refuses the remote save.
#[test]
fn a_refused_remote_task_edit_reverts_and_flashes() {
    let mut app = test_app();
    let (mut linked, _queue, _receiver) = running_task(&mut app);
    guide(&mut app, FIRST);
    let listed = within(|| shown(&linked.remote_app) == shown(&app));
    let registry = app.task_guidance.clone().expect(REGISTRY_HELD);
    let host_id = ids(&app)[0];
    let remote_id = ids(&linked.remote_app)[0];
    linked.remote_app.begin_queue_edit(remote_id);
    let editing = within(|| {
        registry
            .listing(TASK_ID)
            .is_some_and(|listing| listing.items[0].editing)
    });
    registry.cancel_edit(TASK_ID, host_id).unwrap();

    linked
        .remote_app
        .subagent_input_box
        .set_input(EDITED.into());
    let held = listings_held(&linked.remote_app);
    linked.remote_app.update(Msg::Key(key(KeyCode::Enter)));
    let optimistic = shown(&linked.remote_app);
    drop(held);
    let steer = Some(PromptAdmission::Steer);
    let mut refused = false;
    let reverted = within(|| {
        refused |= hear_notices(&mut linked.remote_app).contains(&QueueNotice::TaskRefused);
        refused && shown(&linked.remote_app).0 == [(FIRST.into(), steer), (EDITED.into(), steer)]
    });
    let kept = unsent(&linked.remote_app)
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let kept_id = linked.remote_app.unsent_subagent_steers[TASK_ID][0].id;
    let flashed = linked.remote_app.status_bar.flash_text().map(str::to_owned);
    let host = shown(&app);
    linked.close();

    assert!(listed && editing, "{UNLISTED}");
    assert_eq!(optimistic.0[0].0, EDITED, "{NOT_AT_ONCE}");
    assert!(reverted, "{UNREFUSED}");
    assert_eq!(host.0[0].0, FIRST, "{UNREFUSED}");
    assert_eq!(kept, [EDITED], "{UNREFUSED}");
    assert_ne!(kept_id, remote_id, "{UNREFUSED}");
    assert_eq!(flashed.as_deref(), Some(ALREADY_SENT_ERR), "{UNREFUSED}");
}

#[test]
fn agent_guidance_is_read_only_on_a_remote_tab() {
    let mut app = test_app();
    let (mut linked, _queue, _receiver) = running_task(&mut app);
    agent_guides(&mut app, false);
    let listed = within(|| shown(&linked.remote_app) == shown(&app));
    let agents = ids(&linked.remote_app)[0];
    let editable = linked.remote_app.active_queue_entries()[0].editable;

    let removed = linked.remote_app.delete_active_queue_item(agents);
    let flashed = linked.remote_app.status_bar.flash_text().map(str::to_owned);
    let unchanged = shown(&linked.remote_app) == shown(&app);
    let host = shown(&app);
    linked.close();

    assert!(listed, "{UNLISTED}");
    assert!(!editable && !removed && unchanged, "{AGENT_EDITED}");
    assert_eq!(host.0.len(), 1, "{AGENT_EDITED}");
    assert_eq!(
        flashed.as_deref(),
        Some(AGENT_GUIDANCE_ERR),
        "{AGENT_EDITED}"
    );
}

#[test_case(false ; "guide")]
#[test_case(true ; "interrupt")]
fn remote_guidance_reaches_a_held_task_with_guide_task(interrupt: bool) {
    let mut app = test_app();
    let (mut linked, _queue, _receiver) = running_task(&mut app);
    let listed = within(|| linked.remote_app.task_guidance_holds(TASK_ID));

    linked.remote_app.subagent_input_box.set_input(FIRST.into());
    let held = listings_held(&linked.remote_app);
    if interrupt {
        press_chord(&mut linked.remote_app, chord::INTERRUPT_PROMPT);
    } else {
        linked.remote_app.update(Msg::Key(key(KeyCode::Enter)));
    }
    let at_once = shown(&linked.remote_app).0;
    drop(held);
    linked
        .remote_app
        .update(subagent_msg(server_question(None), TASK_ID, None));
    let asked = linked.remote_app.question_form.is_open();
    let reached = within(|| {
        let _ = linked.remote_app.poll_remote_guides();
        linked.remote_app.remote_guides.is_empty()
            && !shown(&app).0.is_empty()
            && shown(&linked.remote_app) == shown(&app)
    });
    let host = shown(&app).0;
    let kept = unsent(&linked.remote_app).len();
    let released = linked.remote_app.question_subagent.is_none();
    linked.close();

    let admission = if interrupt {
        PromptAdmission::Interrupt
    } else {
        PromptAdmission::Steer
    };
    assert!(listed, "{UNLISTED}");
    assert!(at_once.is_empty(), "{OPTIMISTIC}");
    assert!(reached, "{UNGUIDED}");
    assert_eq!(host, [(FIRST.to_owned(), Some(admission))], "{UNGUIDED}");
    assert_eq!(kept, 0, "{UNGUIDED}");
    assert!(asked, "{UNASKED}");
    assert_eq!(released, interrupt, "{UNRELEASED}");
}

/// Guidance waiting for a task leaves the session's queue as it was, so the remote tab's
/// controllers hear of no change to it. The tab announces into a channel the test reads once
/// it heard every notice of the listing that first named the task.
#[test]
fn guidance_alone_announces_no_queue_change() {
    let mut app = test_app();
    let (mut linked, _queue, _receiver) = running_task(&mut app);
    let mut task_listed = false;
    let held = within(|| {
        task_listed |= hear_notices(&mut linked.remote_app).contains(&QueueNotice::TaskChanged);
        task_listed && linked.remote_app.task_guidance_holds(TASK_ID)
    });
    let (events, heard) = flume::unbounded();
    linked.remote_app.session_event_tx = Some(EventSender::new(events, linked.remote_app.run_id));

    guide(&mut app, FIRST);
    let listed = within(|| {
        hear_notices(&mut linked.remote_app);
        !shown(&app).0.is_empty() && shown(&linked.remote_app) == shown(&app)
    });
    linked.close();
    let announced = heard
        .try_iter()
        .filter(|envelope| matches!(envelope.event, AgentEvent::QueueChanged { .. }))
        .count();

    assert!(held && listed, "{UNLISTED}");
    assert_eq!(announced, 0, "{QUEUE_ANNOUNCED}");
}

/// A task reading its guidance moves only its queue's revision, which the host's link watches.
#[test]
fn a_claim_reaches_the_remote_panel() {
    let mut app = test_app();
    let (linked, queue, _receiver) = running_task(&mut app);
    guide(&mut app, FIRST);
    let listed = within(|| shown(&linked.remote_app) == shown(&app));
    let host_id = ids(&app)[0];

    assert!(queue.remove(host_id).is_some());
    let emptied = within(|| shown(&linked.remote_app).0.is_empty());
    linked.close();

    assert!(listed, "{UNLISTED}");
    assert!(emptied, "{CLAIM_UNSEEN}");
}

#[test]
fn a_withdrawal_lands_only_in_the_host_tabs_unsent_list() {
    let mut app = test_app();
    let (mut linked, _queue, _receiver) = running_task(&mut app);
    linked.remote_app.subagent_input_box.set_input(FIRST.into());
    let held = within(|| linked.remote_app.task_guidance_holds(TASK_ID));
    linked.remote_app.update(Msg::Key(key(KeyCode::Enter)));
    let listed = within(|| {
        let _ = linked.remote_app.poll_remote_guides();
        !shown(&app).0.is_empty() && shown(&linked.remote_app) == shown(&app)
    });
    let registry = app.task_guidance.clone().expect(REGISTRY_HELD);
    let changes = registry.changes();

    registry.observe_as_session(&subagent_closed(TASK_ID));
    hear_guidance(&mut app, &changes);
    let ended = within(|| {
        hear_notices(&mut linked.remote_app);
        !linked.remote_app.task_guidance_holds(TASK_ID)
    });
    let host = unsent(&app)
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let remote = unsent(&linked.remote_app).len();
    linked.close();

    assert!(held && listed && ended, "{UNLISTED}");
    assert_eq!(host, [FIRST], "{WITHDRAWN_REMOTELY}");
    assert_eq!(remote, 0, "{WITHDRAWN_REMOTELY}");
}

/// A copy of a host's queue that holds `task_id` with nothing waiting for it.
pub(super) fn holding_task(task_id: &str) -> CopiedQueue {
    let copy = CopiedQueue::default();
    copy.install(
        copy.read_listing(),
        QueueListing {
            revision: LISTED_REVISION,
            delivery: QueueDelivery::Separate,
            entries: Vec::new(),
        },
        Some(vec![(
            task_id.to_owned(),
            TaskGuidanceListing {
                revision: LISTED_REVISION,
                items: Vec::new(),
                delivery: QueueDelivery::Separate,
            },
        )]),
    );
    copy
}

#[test_case(Some(GUIDE_REFUSED), GUIDE_REFUSED ; "refused")]
#[test_case(None, GUIDE_UNANSWERED ; "unanswered")]
fn a_refused_remote_guide_waits_unsent_and_flashes(refusal: Option<&'static str>, flashed: &str) {
    let mut app = test_app();
    let (control, session) = SessionController::channel(ControlCapabilities::all());
    app.session_runtime = Some(Arc::new(control));
    app.runtime_in_process = false;
    app.queue.remote = Some(holding_task(TASK_ID));
    app.run_id = 1;
    app.update(subagent_msg_with_info(
        AgentEvent::TextDelta {
            text: WORKING.into(),
        },
        subagent_info(TASK_ID, RESEARCH_NAME),
    ));
    app.active_chat = 1;
    app.sync_subagent_input_target();
    let host = std::thread::spawn(move || {
        let Ok(SessionRequest::Command(SessionCommand::GuideTask { task_id, reply, .. })) =
            session.recv_timeout(COUNTED_WITHIN)
        else {
            panic!("{UNGUIDED}");
        };
        match refusal {
            Some(refusal) => reply.send(Err(ControlError::Failed(refusal.into()))),
            None => drop(reply),
        }
        task_id
    });
    let pasted = InputDraft {
        text: FIRST.into(),
        paste_ranges: vec![PASTED],
    };

    app.subagent_input_box.set_draft(pasted.clone());
    app.update(Msg::Key(key(KeyCode::Enter)));
    let at_once = shown(&app).0;
    let guided = host.join().unwrap();
    let _ = app.poll_remote_guides();

    assert_eq!(guided, TASK_ID, "{UNGUIDED}");
    assert!(at_once.is_empty(), "{OPTIMISTIC}");
    assert!(app.remote_guides.is_empty(), "{REFUSED_SEND_LOST}");
    assert_eq!(unsent(&app), [FIRST], "{REFUSED_SEND_LOST}");
    assert_eq!(
        app.unsent_subagent_steers[TASK_ID][0].draft, pasted,
        "{REFUSED_SEND_LOST}"
    );
    assert_eq!(
        app.status_bar.flash_text(),
        Some(flashed),
        "{REFUSED_SEND_LOST}"
    );
}

#[test]
fn a_remote_tab_never_opens_guidance_the_host_tab_edits() {
    let mut app = test_app();
    let (mut linked, _queue, _receiver) = running_task(&mut app);
    guide(&mut app, FIRST);
    let registry = app.task_guidance.clone().expect(REGISTRY_HELD);
    let listed = within(|| shown(&linked.remote_app) == shown(&app));
    registry.begin_edit(TASK_ID, ids(&app)[0]).unwrap();
    let seen = within(|| remote_editing(&linked.remote_app));
    linked.remote_app.subagent_input_box.set_input(DRAFT.into());

    linked
        .remote_app
        .begin_queue_edit(ids(&linked.remote_app)[0]);
    let opened = linked.remote_app.queue_editor_active();
    let composer = linked
        .remote_app
        .subagent_input_box
        .buffer
        .value()
        .to_owned();
    let flashed = linked.remote_app.status_bar.flash_text().map(str::to_owned);
    linked.close();

    assert!(listed && seen, "{UNLISTED}");
    assert!(!opened, "{OPENED_TWICE}");
    assert_eq!(composer, DRAFT, "{OPENED_TWICE}");
    assert_eq!(flashed.as_deref(), Some(ALREADY_SENT_ERR), "{OPENED_TWICE}");
}

/// Both tabs open the same guidance before the remote tab hears of the host tab's edit, so the
/// host refuses the remote tab's.
#[test]
fn a_remote_edit_the_host_will_not_open_closes_and_gives_the_draft_back() {
    let mut app = test_app();
    let (mut linked, _queue, _receiver) = running_task(&mut app);
    guide(&mut app, FIRST);
    let registry = app.task_guidance.clone().expect(REGISTRY_HELD);
    let listed = within(|| shown(&linked.remote_app) == shown(&app));
    linked.remote_app.subagent_input_box.set_input(DRAFT.into());

    let held = listings_held(&linked.remote_app);
    registry.begin_edit(TASK_ID, ids(&app)[0]).unwrap();
    linked
        .remote_app
        .begin_queue_edit(ids(&linked.remote_app)[0]);
    let opened = linked.remote_app.queue_editor_active();
    drop(held);
    let closed = within(|| {
        hear_notices(&mut linked.remote_app);
        !linked.remote_app.queue_editor_active()
    });
    let composer = linked
        .remote_app
        .subagent_input_box
        .buffer
        .value()
        .to_owned();
    let host_editing = registry
        .listing(TASK_ID)
        .is_some_and(|listing| listing.items[0].editing);
    linked.close();

    assert!(listed, "{UNLISTED}");
    assert!(opened, "{OPENED_TWICE}");
    assert!(closed, "{OPENED_TWICE}");
    assert_eq!(composer, DRAFT, "{OPENED_TWICE}");
    assert!(host_editing, "{OPENED_TWICE}");
}

fn remote_editing(app: &App) -> bool {
    app.task_queues()
        .and_then(|queues| queues.listing(TASK_ID))
        .is_some_and(|listing| listing.items.first().is_some_and(|item| item.editing))
}
