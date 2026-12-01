//! Media a running `code` call has shown its session's clients, which no save names until the
//! call settles. A server serving stored files asks here for what its stored sessions do not name
//! yet, so a page a snippet rendered opens while the snippet still runs.

use std::iter;
use std::sync::{Mutex, MutexGuard};

use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::media::MediaHash;

use crate::automation::frontend::run_end;
use crate::code::output::CodeCall;
use crate::session::shown_media::ShownMedia;
use crate::tools::native::batch::child_parent;
use crate::types::{AgentEvent, Envelope};

/// What a running call published, in the forms the media routes serve.
static GRANTS: Mutex<Vec<Grant>> = Mutex::new(Vec::new());

/// How a stored file is asked for, which decides what reference to it lets it through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Served {
    /// As an HTML page, which only a rendered page lets through.
    Page,
    /// As the stored bytes, which any reference lets through.
    File,
}

struct Grant {
    dir: StateDir,
    session: SessionId,
    call: String,
    media: ShownMedia,
}

fn grants() -> MutexGuard<'static, Vec<Grant>> {
    GRANTS.lock().unwrap_or_else(|error| error.into_inner())
}

/// The sessions in `dir` whose running calls published `hash` in a form `served` serves.
pub fn publishers(dir: &StateDir, hash: &MediaHash, served: Served) -> Vec<SessionId> {
    grants()
        .iter()
        .filter(|grant| grant.dir == *dir && grant.media.holds(hash, served))
        .map(|grant| grant.session)
        .collect()
}

/// The grants of one session, which last while it runs here: a call's go when its result is
/// saved or it is abandoned, and all of them when the run ends, the conversation moves, or the
/// session closes.
pub struct LiveMedia {
    dir: StateDir,
    session: SessionId,
}

impl LiveMedia {
    pub fn new(dir: StateDir, session: SessionId) -> Self {
        Self { dir, session }
    }

    /// Grants what `envelope` shows the session's clients, or drops what it settles. Call it
    /// after the save that stores a settled result is queued, so a request that finds no grant
    /// finds the save once the queue is written.
    pub fn observe(&self, envelope: &Envelope) {
        match &envelope.event {
            AgentEvent::CodeProgress(progress) => self.publish(&progress.id, &progress.call),
            AgentEvent::ToolDone(done) => self.settle(&done.id),
            AgentEvent::ToolAbandoned { id, .. } => self.settle(id),
            event
                if envelope.subagent.is_none()
                    && envelope.task.is_none()
                    && run_end(event).is_some() =>
            {
                self.clear();
            }
            _ => {}
        }
    }

    pub fn clear(&self) {
        grants().retain(|grant| !self.owns(grant));
    }

    /// Grants the media the tool `call` reached produced, and never a hash the snippet only
    /// named in the call's input.
    fn publish(&self, id: &str, call: &CodeCall) {
        let Some(output) = call
            .hosted
            .as_ref()
            .and_then(|hosted| hosted.output.as_ref())
        else {
            return;
        };
        let media = ShownMedia::of_output(output);
        if media.is_empty() {
            return;
        }
        let mut grants = grants();
        match grants
            .iter_mut()
            .find(|grant| self.owns(grant) && grant.call == id)
        {
            Some(grant) => grant.media.extend(media),
            None => grants.push(Grant {
                dir: self.dir.clone(),
                session: self.session,
                call: id.to_owned(),
                media,
            }),
        }
    }

    /// Drops the grants of call `id` and of every call a batch `id` ran, whose results its own
    /// result saves.
    fn settle(&self, id: &str) {
        grants().retain(|grant| !(self.owns(grant) && ran_within(&grant.call, id)));
    }

    fn owns(&self, grant: &Grant) -> bool {
        grant.session == self.session && grant.dir == self.dir
    }
}

/// Whether `call` is `id` or a child of the batch `id`, at any depth.
fn ran_within(call: &str, id: &str) -> bool {
    iter::successors(Some(call), |call| child_parent(call)).any(|call| call == id)
}

impl Drop for LiveMedia {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_storage::media::StoredMedia;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::code::output::{CodeCallStatus, CodeProgressEvent, HostedResult};
    use crate::tools::native::batch::child_tool_use_id;
    use crate::types::{AbandonReason, ToolDoneEvent, ToolOutput};

    const CALL: &str = "code-1";
    const OTHER_CALL: &str = "code-2";
    const BATCH: &str = "batch-1";
    const PAGE: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const FILE: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    const NOT_GRANTED: &str = "only the session whose running call published it holds a grant";
    const SETTLED: &str = "a settled call's grant goes, and its saved result stands instead";

    fn hash(text: &str) -> MediaHash {
        text.parse().unwrap()
    }

    fn envelope(event: AgentEvent) -> Envelope {
        Envelope {
            event,
            subagent: None,
            run_id: 1,
            task: None,
        }
    }

    /// A `code` call `id` whose hosted tool rendered `PAGE` from an input naming `FILE`.
    fn rendered(id: &str) -> Envelope {
        let output = ToolOutput::HtmlRender {
            media: StoredMedia {
                sha256: hash(PAGE),
                bytes: 1,
                width: None,
                height: None,
            },
            title: None,
            bytes: 1,
        };
        envelope(AgentEvent::CodeProgress(Box::new(CodeProgressEvent {
            id: id.to_owned(),
            index: 0,
            call: CodeCall {
                input: json!({ "sha256": FILE }),
                status: CodeCallStatus::Success,
                hosted: Some(Box::new(HostedResult {
                    output: Some(output),
                    ..HostedResult::pending("render")
                })),
                ..CodeCall::default()
            },
        })))
    }

    fn state_dir(tmp: &TempDir) -> StateDir {
        StateDir::from_path(tmp.path().to_path_buf())
    }

    #[test_case(PAGE, Served::Page, true; "a_page_as_a_page")]
    #[test_case(PAGE, Served::File, true; "a_page_as_its_bytes")]
    #[test_case(FILE, Served::File, false; "a_hash_only_its_input_names_never_as_bytes")]
    #[test_case(FILE, Served::Page, false; "a_hash_only_its_input_names_never_as_a_page")]
    fn a_running_call_grants_what_it_published(published: &str, served: Served, granted: bool) {
        let tmp = TempDir::new().unwrap();
        let dir = state_dir(&tmp);
        let session = SessionId::generate();
        let live = LiveMedia::new(dir.clone(), session);

        live.observe(&rendered(CALL));

        let expected = if granted { vec![session] } else { Vec::new() };
        assert_eq!(publishers(&dir, &hash(published), served), expected);
    }

    #[test]
    fn a_grant_belongs_to_its_session_and_state_directory() {
        let tmp = TempDir::new().unwrap();
        let elsewhere = TempDir::new().unwrap();
        let dir = state_dir(&tmp);
        let publisher = SessionId::generate();
        let bystander = SessionId::generate();
        let live = LiveMedia::new(dir.clone(), publisher);
        let _quiet = LiveMedia::new(dir.clone(), bystander);

        live.observe(&rendered(CALL));

        assert_eq!(
            publishers(&dir, &hash(PAGE), Served::Page),
            vec![publisher],
            "{NOT_GRANTED}"
        );
        assert!(
            publishers(&state_dir(&elsewhere), &hash(PAGE), Served::Page).is_empty(),
            "{NOT_GRANTED}"
        );
    }

    #[test_case(AgentEvent::ToolDone(Box::new(ToolDoneEvent::success(CALL.into(), Arc::from("code"), "done"))); "its_result_arrives")]
    #[test_case(AgentEvent::ToolAbandoned { id: CALL.into(), reason: AbandonReason::TurnEnded, finished: false }; "it_is_abandoned")]
    #[test_case(AgentEvent::Error { message: "failed".into() }; "the_run_ends")]
    fn a_grant_goes_when_its_call_settles(settled: AgentEvent) {
        let tmp = TempDir::new().unwrap();
        let dir = state_dir(&tmp);
        let live = LiveMedia::new(dir.clone(), SessionId::generate());
        live.observe(&rendered(CALL));

        live.observe(&envelope(settled));

        assert!(
            publishers(&dir, &hash(PAGE), Served::Page).is_empty(),
            "{SETTLED}"
        );
    }

    #[test_case(AgentEvent::ToolDone(Box::new(ToolDoneEvent::success(BATCH.into(), Arc::from("batch"), "done"))); "its_result_arrives")]
    #[test_case(AgentEvent::ToolAbandoned { id: BATCH.into(), reason: AbandonReason::TurnEnded, finished: false }; "it_is_abandoned")]
    fn a_batched_calls_grant_goes_when_its_batch_settles(settled: AgentEvent) {
        let tmp = TempDir::new().unwrap();
        let dir = state_dir(&tmp);
        let live = LiveMedia::new(dir.clone(), SessionId::generate());
        live.observe(&rendered(&child_tool_use_id(Some(BATCH), 0)));

        live.observe(&envelope(settled));

        assert!(
            publishers(&dir, &hash(PAGE), Served::Page).is_empty(),
            "{SETTLED}"
        );
    }

    #[test]
    fn a_settled_call_leaves_another_running_calls_grant() {
        let tmp = TempDir::new().unwrap();
        let dir = state_dir(&tmp);
        let session = SessionId::generate();
        let live = LiveMedia::new(dir.clone(), session);
        live.observe(&rendered(CALL));
        live.observe(&rendered(OTHER_CALL));

        live.observe(&envelope(AgentEvent::ToolDone(Box::new(
            ToolDoneEvent::success(CALL.into(), Arc::from("code"), "done"),
        ))));

        assert_eq!(publishers(&dir, &hash(PAGE), Served::Page), vec![session]);
    }

    #[test]
    fn a_closed_session_holds_no_grant() {
        let tmp = TempDir::new().unwrap();
        let dir = state_dir(&tmp);
        let live = LiveMedia::new(dir.clone(), SessionId::generate());
        live.observe(&rendered(CALL));

        drop(live);

        assert!(publishers(&dir, &hash(PAGE), Served::Page).is_empty());
    }
}
