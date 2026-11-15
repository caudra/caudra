//! A remote tab's queue: what it shows and what its edits do, as against the host's tab.

use std::iter;

use caudra_agent::native::{CopiedQueue, QueueAsk, QueueNotice};
use caudra_agent::session::control::{
    ControlError, QueueControl, QueueLane, QueuedMode, UnsupportedControl,
};
use caudra_agent::{AgentConfig, EventSender};
use test_case::test_case;

use super::remote_tab::{Linked, within};
use super::*;
use crate::agent::shared_queue::QueueItem;
use crate::app::queue::ALREADY_SENT_ERR;

const RUNNING: &str = "running";
const FIRST: &str = "first";
const SECOND: &str = "second";
const EDITED: &str = "edited";
const DIVERGED: &str = "a remote tab must show the queue the host's tab shows";
const UNLIKE_IN_PROCESS: &str = "an edit on a remote tab must land as it does on the host's tab";
const NOT_AT_ONCE: &str = "a remote tab must show its own edit at once";
const UNREFUSED: &str = "a refused edit must revert and flash as the host's tab's does";
const HOST_EDIT_UNSEEN: &str = "an edit on the host's tab must reach the remote tab's panel";
const MID_EDIT: &str = "a tab joining mid-edit must show the queue, then the edit once finished";
const LISTED_APART: &str =
    "a remote tab must list each prompt's mode and attachments as the host's tab does";
const UNANNOUNCED: &str =
    "a remote tab must announce each revision a host's listing moves its queue to";
const REPLACED_ONCE: &str =
    "a replace on a remote tab must run the prompt in place of the host's turn, and only then";
const PLAN_FILE: &str = "plan.md";
const IMAGE_DATA: &str = "aW1hZ2U=";

#[derive(Clone, Copy, Debug)]
enum Edit {
    Queue,
    Text,
    Remove,
    Move,
    Hold,
}

fn config() -> AgentConfig {
    AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    }
}

fn message(text: &str) -> QueuedMessage {
    QueuedMessage {
        text: text.to_owned(),
        images: Vec::new(),
        mentions: Vec::new(),
        commits: Vec::new(),
        paste_ranges: Vec::new(),
    }
}

/// Queues `text` on `app`'s queue alone, where a host's tab never hears of it.
fn stale(app: &App, text: &str) -> QueueItemId {
    pushed(app, app.build_agent_input(&message(text)))
}

/// Queues `input` on `app`'s queue alone, as [`stale`] does.
fn pushed(app: &App, input: AgentInput) -> QueueItemId {
    app.queue.sender().unwrap().push(QueueItem::Message {
        text: input.message.clone(),
        image_count: input.images.len(),
        paste_ranges: Vec::new(),
        input: Box::new(input),
        run_id: 0,
        admission: PromptAdmission::Queue,
        displayed: false,
        prepared: false,
        controller: None,
    })
}

/// Starts a run on the host's tab that never ends, so what it queues next waits.
fn occupy(app: &App) {
    stale(app, RUNNING);
    assert!(
        within(|| app.queue.snapshot_entries().is_empty()),
        "{RUNNING}"
    );
}

/// What `app` shows of its queue: each prompt's lane and text, in order.
fn shown(app: &App) -> Vec<(QueueLane, String)> {
    app.queue
        .snapshot_entries()
        .into_iter()
        .map(|entry| (entry.lane, entry.summary))
        .collect()
}

/// Makes `edit` on `app`'s queue, which shows [`FIRST`] then [`SECOND`].
fn make(app: &mut App, edit: Edit) {
    let first = app.queue.snapshot_entries()[0].id;
    let made = match edit {
        Edit::Queue => app.queue_with_admission(message(EDITED), PromptAdmission::Queue),
        Edit::Text => {
            app.queue.begin_edit(first).is_some() && app.queue.finish_edit(first, message(EDITED))
        }
        Edit::Remove => app.queue.remove_id(first).is_some(),
        Edit::Move => app.queue.move_item(first, false),
        Edit::Hold => app.queue.hold_item(first),
    };
    assert!(made, "{edit:?} was not made");
}

/// What both tabs show once `edit` was made on the remote tab, or on the host's, with
/// [`FIRST`] and [`SECOND`] queued on the host's tab before.
fn edited(edit: Edit, on_remote: bool) -> Vec<(QueueLane, String)> {
    let mut app = test_app();
    let mut linked = Linked::open_with(&mut app, &config(), |_| {}, occupy);
    for text in [FIRST, SECOND] {
        assert!(app.queue_with_admission(message(text), PromptAdmission::Queue));
    }
    assert!(
        within(|| shown(&linked.remote_app) == shown(&app)),
        "{DIVERGED}"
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
    assert!(converged, "{DIVERGED}");
    shown
}

#[test_case(Edit::Queue ; "queue")]
#[test_case(Edit::Text ; "edit")]
#[test_case(Edit::Remove ; "remove")]
#[test_case(Edit::Move ; "move")]
#[test_case(Edit::Hold ; "hold")]
fn an_edit_on_either_tab_lands_the_same_on_both(edit: Edit) {
    let host_edited = edited(edit, false);
    let remote_edited = edited(edit, true);

    assert_eq!(remote_edited, host_edited, "{UNLIKE_IN_PROCESS}");
}

#[test]
fn an_edit_on_the_host_tab_reaches_the_remote_panel() {
    let mut app = test_app();
    let linked = Linked::open_with(&mut app, &config(), |_| {}, occupy);
    assert!(app.queue_with_admission(message(FIRST), PromptAdmission::Queue));
    let first = app.queue.snapshot_entries()[0].id;
    let listed = within(|| shown(&linked.remote_app) == shown(&app));
    assert!(app.queue.begin_edit(first).is_some());
    assert!(app.queue.finish_edit(first, message(EDITED)));
    let edited = within(|| shown(&linked.remote_app) == shown(&app));
    let remote = shown(&linked.remote_app);
    linked.close();

    assert!(listed && edited, "{HOST_EDIT_UNSEEN}");
    assert_eq!(
        remote,
        vec![(QueueLane::Queue, EDITED.to_owned())],
        "{HOST_EDIT_UNSEEN}"
    );
}

#[test]
fn a_refused_remote_edit_reverts_and_flashes() {
    let mut app = test_app();
    let mut linked = Linked::open_with(&mut app, &config(), |_| {}, occupy);
    assert!(app.queue_with_admission(message(FIRST), PromptAdmission::Queue));
    let listed = within(|| shown(&linked.remote_app) == shown(&app));
    let remote = linked.remote_app.queue.remote.take().unwrap();
    let changing = remote.changing();
    let gone = stale(&linked.remote_app, SECOND);

    // Stage the stale edit before forwarding it, so neither a listing nor its refusal
    // can replace the queue before the optimistic state is observed.
    let held = linked.remote_app.queue.hold_item(gone);
    let optimistic = shown(&linked.remote_app);
    linked.remote_app.queue.remote = Some(remote.clone());
    remote.ask_host(QueueAsk::Hold(gone));
    drop(changing);
    let mut refused = false;
    let reverted = within(|| {
        for notice in remote.notices().try_iter() {
            linked.remote_app.hear_queue_notice(notice);
            refused |= notice == QueueNotice::Refused;
        }
        refused
    });
    let after = shown(&linked.remote_app);
    let host = shown(&app);
    let flashed = linked.remote_app.status_bar.flash_text().map(str::to_owned);
    linked.close();

    assert!(listed && held, "{UNREFUSED}");
    assert!(
        optimistic.contains(&(QueueLane::Held, SECOND.to_owned())),
        "{NOT_AT_ONCE}"
    );
    assert!(reverted, "{UNREFUSED}");
    assert_eq!(after, host, "{UNREFUSED}");
    assert_eq!(flashed.as_deref(), Some(ALREADY_SENT_ERR), "{UNREFUSED}");
}

/// A host's listing moves the revision a remote tab lists its queue at, so its controllers hear
/// of the listing as of a change made on the tab.
#[test]
fn a_host_listing_announces_the_remote_tab_s_new_revision() {
    let mut app = test_app();
    let mut linked = Linked::open_with(&mut app, &config(), |_| {}, occupy);
    let heard = linked.remote.events.subscribe_envelopes();
    let remote = linked.remote_app.queue.remote.clone().unwrap();
    assert!(app.queue_with_admission(message(FIRST), PromptAdmission::Queue));
    let mut announced = Vec::new();

    let current_announced = within(|| {
        for notice in remote.notices().try_iter() {
            linked.remote_app.hear_queue_notice(notice);
        }
        announced.extend(
            iter::from_fn(|| heard.try_recv().ok()).filter_map(|envelope| match envelope.event {
                AgentEvent::QueueChanged { revision } => Some(revision),
                _ => None,
            }),
        );
        shown(&linked.remote_app) == shown(&app)
            && linked
                .remote_app
                .queue
                .revision()
                .is_some_and(|revision| announced.contains(&revision))
    });
    linked.close();

    assert!(current_announced, "{UNANNOUNCED}");
}

#[test_case(false; "empty")]
#[test_case(true; "queued")]
fn a_repeated_listing_keeps_the_reported_revision_announced(queued: bool) {
    let mut app = test_app();
    let remote = CopiedQueue::default();
    app.queue.set_shared(remote.shown().clone());
    app.queue.remote = Some(remote.clone());
    if queued {
        stale(&app, FIRST);
    }
    let listing = remote.shown().listing();
    let (events, heard) = flume::unbounded();
    app.session_event_tx = Some(EventSender::new(events, app.run_id));
    let mut announced = Vec::new();

    for listing in [listing.clone(), listing] {
        remote.install(remote.read_listing(), listing, None);
        for notice in remote.notices().try_iter() {
            app.hear_queue_notice(notice);
        }
        announced.extend(
            heard
                .try_iter()
                .filter_map(|envelope| match envelope.event {
                    AgentEvent::QueueChanged { revision } => Some(revision),
                    _ => None,
                }),
        );
        assert!(
            app.queue
                .revision()
                .is_some_and(|revision| announced.contains(&revision)),
            "{UNANNOUNCED}"
        );
    }
}

/// A copy of another host's queue holds only each prompt's text, and that host takes no
/// order, read, send or takeover from a copy, so the remote tab refuses them for a controller.
#[test]
fn a_remote_tab_refuses_a_controller_the_queued_prompts_it_cannot_ask_its_host_for() {
    let mut app = test_app();
    let mut linked = Linked::open_with(&mut app, &config(), |_| {}, occupy);
    assert!(app.queue_with_admission(message(FIRST), PromptAdmission::Queue));
    let listed = within(|| shown(&linked.remote_app) == shown(&app));
    let first = linked.remote_app.queue.snapshot_entries()[0].id;
    let unsupported = |refused: Result<(), ControlError>| {
        matches!(
            refused,
            Err(ControlError::Unsupported(UnsupportedControl::QueuedPrompts))
        )
    };

    let placed = unsupported(linked.remote_app.queue.place_item(first, None).map(drop));
    let read = unsupported(linked.remote_app.queue.input(first).map(drop));
    let sent = unsupported(linked.remote_app.send_held_for_controller(first));
    let taken = unsupported(
        linked
            .remote_app
            .take_for_controller_takeover(first)
            .map(drop),
    );
    let host = shown(&app);
    let remote = shown(&linked.remote_app);
    linked.close();

    assert!(listed, "{DIVERGED}");
    assert!(placed && read && sent && taken);
    assert_eq!(remote, host, "{DIVERGED}");
}

/// A controller lists a linked session's queue from the remote tab's copy, and trusts each
/// entry's attachments to tell whether a text edit loses one.
#[test]
fn a_remote_tab_lists_each_prompt_s_mode_and_attachments_as_its_host_does() {
    let mut app = test_app();
    let linked = Linked::open_with(&mut app, &config(), |_| {}, occupy);
    for text in [FIRST, SECOND] {
        let mut input = app.build_agent_input(&message(text));
        input.mode = AgentMode::Plan(PathBuf::from(PLAN_FILE));
        input.images = vec![ImageSource::new(ImageMediaType::Png, Arc::from(IMAGE_DATA))];
        pushed(&app, input);
    }
    let second = app.queue.snapshot_entries()[1].id;
    assert!(app.queue.hold_item(second));
    let host = app.queue.snapshot_entries();
    let listed = within(|| linked.remote_app.queue.snapshot_entries() == host);
    let remote = linked.remote_app.queue.snapshot_entries();
    linked.close();

    assert!(listed, "{LISTED_APART}");
    assert_eq!(
        remote
            .into_iter()
            .map(|entry| (entry.lane, entry.mode, entry.attachments.images))
            .collect::<Vec<_>>(),
        vec![
            (QueueLane::Queue, Some(QueuedMode::Plan), 1),
            (QueueLane::Held, Some(QueuedMode::Plan), 1),
        ],
        "{LISTED_APART}"
    );
}

/// Replace on a remote tab asks the host to take the prompt over, which takes it out of its
/// queue as it replaces the turn, so the prompt runs once, in place of that turn.
#[test]
fn a_replace_on_a_remote_tab_runs_the_prompt_once_in_place_of_the_host_s_turn() {
    let mut app = test_app();
    let mut linked = Linked::open_with(&mut app, &config(), |_| {}, occupy);
    assert!(app.queue_with_admission(message(FIRST), PromptAdmission::Queue));
    let listed = within(|| shown(&linked.remote_app) == shown(&app));
    let heard = linked.local.events.subscribe_envelopes();
    let first = linked.remote_app.queue.snapshot_entries()[0].id;
    let mut ran = Vec::new();

    linked.remote_app.replace_with_queued_item(first);
    let taken_at_once = shown(&linked.remote_app).is_empty();
    let replaced = within(|| {
        ran.extend(
            iter::from_fn(|| heard.try_recv().ok()).filter_map(|envelope| match envelope.event {
                AgentEvent::QueueItemConsumed { text, .. } => Some(text),
                _ => None,
            }),
        );
        !ran.is_empty() && shown(&app).is_empty() && shown(&linked.remote_app).is_empty()
    });
    linked.close();

    assert!(listed, "{DIVERGED}");
    assert!(taken_at_once, "{NOT_AT_ONCE}");
    assert!(replaced, "{REPLACED_ONCE}");
    assert_eq!(ran, [FIRST], "{REPLACED_ONCE}");
}

#[test]
fn a_tab_joining_mid_edit_shows_the_queue_then_the_finished_edit() {
    let mut app = test_app();
    let mut editing = None;
    let linked = Linked::open_with(
        &mut app,
        &config(),
        |_| {},
        |app| {
            occupy(app);
            for text in [FIRST, SECOND] {
                stale(app, text);
            }
            let first = app.queue.snapshot_entries()[0].id;
            editing = app.queue.sender().unwrap().begin_edit(first).map(|_| first);
        },
    );
    let first = editing.expect(MID_EDIT);
    let joined = within(|| shown(&linked.remote_app) == shown(&app));
    let marked = linked
        .remote_app
        .queue
        .snapshot_entries()
        .first()
        .is_some_and(|entry| entry.editing);

    assert!(app.queue.finish_edit(first, message(EDITED)));
    let finished = within(|| shown(&linked.remote_app) == shown(&app));
    let remote = shown(&linked.remote_app);
    linked.close();

    assert!(joined && marked && finished, "{MID_EDIT}");
    assert_eq!(remote[0].1, EDITED, "{MID_EDIT}");
}
