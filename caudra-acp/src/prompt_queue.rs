use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use agent_client_protocol_schema::v1::{
    AgentResponse, ContentBlock, Error as AcpError, PromptResponse, SessionId, StopReason,
};
use caudra_agent::session::control::{
    CONTINUE_BUSY_ERR, CONTINUE_EMPTY_ERR, ControlError, Controller, PlanChoice, QueueAdmission,
    QueueAttachments, QueueLane, QueueListing, QueueOutcome, QueuePrompt, QueueRequest, QueuedMode,
    SessionCommand,
};
use caudra_agent::{AgentInput, PromptAdmission, QueueDelivery, QueueItemId};
use caudra_storage::id::MessageId;
use caudra_storage::media::MediaStore;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::{info, info_span, warn};

use crate::dispatch::{SESSION_PROMPT, ext_response};
use crate::errors::{STEER_COMPACT, control_error, invalid_request, parse_params, session_ended};
use crate::locked;
use crate::methods::{MODE_BUILD, MODE_PLAN};
use crate::outbound::{Caller, Outbound, Pending, QueueReach};
use crate::owner::{Owner, tell};
use crate::server::Server;
use crate::session::{SessionState, Submission};
use crate::translate::prompt_blocks;
use crate::turn::{Delivery, Prompt, PromptDirective};

pub(crate) const QUEUE_LIST: &str = "_caudra/queue/list";
pub(crate) const META_QUEUE: &str = "queue";
pub(crate) const QUEUE_EDIT: &str = "_caudra/queue/edit";
/// Takes a prompt out of the queue and answers it `cancelled`.
pub(crate) const QUEUE_REMOVE: &str = "_caudra/queue/remove";
pub(crate) const QUEUE_MOVE: &str = "_caudra/queue/move";
pub(crate) const QUEUE_ADMISSION: &str = "_caudra/queue/admission";
pub(crate) const QUEUE_DELIVERY: &str = "_caudra/queue/delivery";
/// Puts a waiting prompt before another of its lane, or at the lane's end.
pub(crate) const QUEUE_PLACE: &str = "_caudra/queue/place";
/// Sends a held prompt on, as the TUI's Send now does.
pub(crate) const QUEUE_SEND: &str = "_caudra/queue/send";
/// Reads the whole content of a waiting or held prompt.
pub(crate) const QUEUE_GET: &str = "_caudra/queue/get";
/// Tells every connection attached to a session what its queue holds now.
pub(crate) const QUEUE_CHANGED: &str = "_caudra/queue/changed";
const EDIT_INTO_COMPACT: &str = "a queued prompt cannot be edited into /compact";
const EDIT_INTO_CONTINUE: &str = "a queued prompt cannot be edited into /continue";
pub(crate) const STATUS_APPLIED: &str = "applied";
pub(crate) const STATUS_NOT_APPLIED: &str = "notApplied";
pub(crate) const STATUS_STALE: &str = "stale";
pub(crate) const REASON_BEING_EDITED: &str = "beingEdited";
pub(crate) const DELIVERY_SEPARATE: &str = "separate";
pub(crate) const DELIVERY_BATCH: &str = "batch";
pub(crate) const OUTCOME_SUBMITTED: &str = "submitted";
const OUTCOME_REPEATED: &str = "repeated";
const OUTCOME_STORED: &str = "stored";
pub(crate) const OUTCOME_REFUSED: &str = "refused";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueTarget {
    session_id: SessionId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwnerTarget {
    id: QueueItemId,
    expected_revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwnerEdit {
    #[serde(flatten)]
    target: OwnerTarget,
    prompt: Vec<ContentBlock>,
    /// The prompt is the entry's whole content, so attachments it leaves out are dropped.
    #[serde(default)]
    replace_attachments: bool,
}

#[derive(Deserialize)]
struct OwnerPlace {
    #[serde(flatten)]
    target: OwnerTarget,
    before: Option<QueueItemId>,
}

#[derive(Deserialize)]
struct EntryTarget {
    id: QueueItemId,
}

#[derive(Deserialize)]
struct OwnerMove {
    #[serde(flatten)]
    target: OwnerTarget,
    up: bool,
}

#[derive(Deserialize)]
struct OwnerAdmission {
    #[serde(flatten)]
    target: OwnerTarget,
    admission: PromptAdmission,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwnerDelivery {
    expected_revision: u64,
    delivery: DeliveryMode,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum DeliveryMode {
    Separate,
    Batch,
}

enum Mutation {
    Edit {
        input: Box<AgentInput>,
        replace_attachments: bool,
    },
    Move(bool),
    Place(Option<QueueItemId>),
    Send,
    Remove,
    Admission(PromptAdmission),
}

type AdmissionFuture = Pin<Box<dyn Future<Output = Result<QueueAdmission, ControlError>> + Send>>;

type MutationFuture = Pin<Box<dyn Future<Output = Result<bool, ControlError>> + Send>>;

impl Mutation {
    fn apply(self, owner: &Owner, target: OwnerTarget) -> MutationFuture {
        let id = target.id;
        let expected_revision = Some(target.expected_revision);
        match self {
            Self::Edit {
                mut input,
                replace_attachments,
            } => {
                let control = owner.detached_control();
                let earlier = owner
                    .command(move |reply| SessionCommand::Queue(QueueRequest::Get { id, reply }));
                Box::pin(async move {
                    match earlier.await {
                        Ok(Some(earlier)) if replace_attachments => {
                            input.keep_references_of(earlier.commits, earlier.mentions);
                        }
                        Ok(Some(earlier)) => input.keep_attachments_of(*earlier),
                        Ok(None) | Err(ControlError::Unsupported(_)) => {}
                        Err(error) => return Err(error),
                    }
                    tell(control.as_ref(), move |reply| {
                        SessionCommand::Queue(QueueRequest::Edit {
                            id,
                            expected_revision,
                            input,
                            reply,
                        })
                    })
                    .await
                })
            }
            Self::Place(before) => {
                let changed = owner.command(move |reply| {
                    SessionCommand::Queue(QueueRequest::Place {
                        id,
                        expected_revision,
                        before,
                        reply,
                    })
                });
                Box::pin(changed)
            }
            Self::Send => {
                let changed = owner.command(move |reply| {
                    SessionCommand::Queue(QueueRequest::Release {
                        id,
                        expected_revision,
                        reply,
                    })
                });
                Box::pin(async move { changed.await.map(|()| true) })
            }
            Self::Move(up) => {
                let changed = owner.command(move |reply| {
                    SessionCommand::Queue(QueueRequest::Move {
                        id,
                        expected_revision,
                        up,
                        reply,
                    })
                });
                Box::pin(changed)
            }
            Self::Remove => {
                let changed = owner.command(move |reply| {
                    SessionCommand::Queue(QueueRequest::Remove {
                        id,
                        expected_revision,
                        reply,
                    })
                });
                Box::pin(async move { changed.await.map(|removed| removed.is_some()) })
            }
            Self::Admission(admission) => {
                let changed = owner.command(move |reply| {
                    SessionCommand::Queue(QueueRequest::SetAdmission {
                        id,
                        expected_revision,
                        admission,
                        reply,
                    })
                });
                Box::pin(changed)
            }
        }
    }
}

/// A session's queue as `_caudra/queue/list` and `_caudra/queue/changed`
/// show it.
pub(crate) fn queue_listing(listing: QueueListing) -> Value {
    let items: Vec<_> = listing
        .entries
        .into_iter()
        .map(|entry| {
            let lane = match entry.lane {
                QueueLane::Submitted => "submitted",
                QueueLane::Queue => "queue",
                QueueLane::Steer => "steer",
                QueueLane::Interrupt => "interrupt",
                QueueLane::Held => "held",
                QueueLane::Compact => "compact",
            };
            let controller = entry
                .controller
                .map(|controller| json!({"id": controller.id, "label": controller.label}));
            let mode = entry.mode.map(|mode| match mode {
                QueuedMode::Build => MODE_BUILD,
                QueuedMode::Plan => MODE_PLAN,
            });
            let QueueAttachments {
                images,
                documents,
                commits,
                mentions,
            } = entry.attachments;
            json!({
                "id": entry.id,
                "messageId": entry.message_id,
                "lane": lane,
                "controller": controller,
                "summary": entry.summary,
                "editing": entry.editing,
                "mode": mode,
                "attachments": {"images": images, "documents": documents, "commits": commits, "mentions": mentions},
            })
        })
        .collect();
    let delivery = match listing.delivery {
        QueueDelivery::Separate => DELIVERY_SEPARATE,
        QueueDelivery::TogetherNextTurn => DELIVERY_BATCH,
    };
    json!({"revision": listing.revision, "delivery": delivery, "items": items})
}

/// Tells the connections `reach` names attached to session `sid` what its queue holds,
/// as [`queue_listing`] shows it, unless they were told it at its revision.
pub(crate) fn announce_queue(
    outbound: &Outbound,
    sid: &SessionId,
    queue: &Value,
    reach: QueueReach,
) {
    outbound.notify_queue(
        queue["revision"].as_u64().unwrap_or_default(),
        reach,
        QUEUE_CHANGED,
        json!({"sessionId": sid, "revision": queue["revision"], "delivery": queue["delivery"], "items": queue["items"]}),
    );
}

impl SessionState {
    fn queue_request(&self, method: &str, caller: Caller, raw: &Value) {
        let outbound = self.outbound.clone();
        if method == QUEUE_LIST {
            let listing = self.listing();
            self.owner.dispatch(async move {
                let result = listing
                    .await
                    .map_err(control_error)
                    .and_then(|listing| ext_response(&queue_listing(listing)));
                outbound.reply(caller, result);
            });
            return;
        }
        if method == QUEUE_GET {
            return self.queue_entry(caller, raw);
        }
        let changed: MutationFuture = if method == QUEUE_DELIVERY {
            let target = match parse_params::<OwnerDelivery>(raw) {
                Ok(target) => target,
                Err(error) => return outbound.reply(caller, Err(error)),
            };
            let changed = self.owner.command(move |reply| {
                SessionCommand::Queue(QueueRequest::SetDelivery {
                    delivery: match target.delivery {
                        DeliveryMode::Separate => QueueDelivery::Separate,
                        DeliveryMode::Batch => QueueDelivery::TogetherNextTurn,
                    },
                    expected_revision: Some(target.expected_revision),
                    reply,
                })
            });
            Box::pin(async move { changed.await.map(|()| true) })
        } else {
            let parsed = match method {
                QUEUE_EDIT => parse_params::<OwnerEdit>(raw).and_then(|edit| {
                    let input = match self.submission(&edit.prompt, None)? {
                        Submission::Turn(input) => input,
                        Submission::Compact => return Err(invalid_request(EDIT_INTO_COMPACT)),
                        Submission::Continue(_) => {
                            return Err(invalid_request(EDIT_INTO_CONTINUE));
                        }
                    };
                    let mutation = Mutation::Edit {
                        input,
                        replace_attachments: edit.replace_attachments,
                    };
                    Ok((edit.target, mutation))
                }),
                QUEUE_MOVE => parse_params::<OwnerMove>(raw)
                    .map(|moved| (moved.target, Mutation::Move(moved.up))),
                QUEUE_PLACE => parse_params::<OwnerPlace>(raw)
                    .map(|place| (place.target, Mutation::Place(place.before))),
                QUEUE_SEND => {
                    parse_params::<OwnerTarget>(raw).map(|target| (target, Mutation::Send))
                }
                QUEUE_REMOVE => {
                    parse_params::<OwnerTarget>(raw).map(|target| (target, Mutation::Remove))
                }
                QUEUE_ADMISSION => parse_params::<OwnerAdmission>(raw)
                    .map(|admission| (admission.target, Mutation::Admission(admission.admission))),
                _ => Err(AcpError::method_not_found()),
            };
            let (target, mutation) = match parsed {
                Ok(parsed) => parsed,
                Err(error) => return outbound.reply(caller, Err(error)),
            };
            mutation.apply(&self.owner, target)
        };
        let control = self.owner.detached_control();
        let sid = self.id();
        self.owner.dispatch(async move {
            let result = async {
                let changed = changed.await;
                let listing = tell(control.as_ref(), |reply| {
                    SessionCommand::Queue(QueueRequest::List { reply })
                });
                let applied = matches!(changed, Ok(true));
                let outcome = match changed {
                    Ok(applied) => {
                        json!({"status": if applied { STATUS_APPLIED } else { STATUS_NOT_APPLIED }})
                    }
                    Err(ControlError::StaleQueue { expected, actual }) => {
                        json!({"status": STATUS_STALE, "expectedRevision": expected, "actualRevision": actual})
                    }
                    Err(ControlError::QueueEditing { id }) => {
                        json!({"status": STATUS_NOT_APPLIED, "reason": REASON_BEING_EDITED, "id": id})
                    }
                    Err(ControlError::QueueRefused(reason)) => {
                        json!({"status": STATUS_NOT_APPLIED, "reason": reason})
                    }
                    Err(error) => return Err(control_error(error)),
                };
                let queue = queue_listing(listing.await.map_err(control_error)?);
                if applied {
                    announce_queue(&outbound, &sid, &queue, QueueReach::Everyone);
                }
                ext_response(&json!({"outcome": outcome, "queue": queue}))
            }.await;
            outbound.reply(caller, result);
        });
    }

    /// Answers the whole content of the prompt `raw` names as the blocks a client edits it
    /// in, as a rewind hands a prompt back, or `null` once it no longer waits.
    fn queue_entry(&self, caller: Caller, raw: &Value) {
        let target = match parse_params::<EntryTarget>(raw) {
            Ok(target) => target,
            Err(error) => return self.outbound.reply(caller, Err(error)),
        };
        let id = target.id;
        let entry = self
            .owner
            .command(move |reply| SessionCommand::Queue(QueueRequest::Get { id, reply }));
        let outbound = self.outbound.clone();
        let media = MediaStore::new(self.owner.storage());
        let root = self.cwd.clone();
        self.owner.dispatch(async move {
            let result = match entry.await {
                Ok(input) => {
                    let prompt = smol::unblock(move || {
                        input.map(|input| {
                            let root = root.canonicalize().ok();
                            prompt_blocks(
                                &input.message,
                                &input.paste_ranges,
                                &input.images,
                                &input.documents,
                                &media,
                                root.as_deref(),
                            )
                        })
                    })
                    .await;
                    ext_response(&json!({ "prompt": prompt }))
                }
                Err(error) => Err(control_error(error)),
            };
            outbound.reply(caller, result);
        });
    }

    /// What the session's queue holds, once whatever was asked of it before
    /// was applied.
    fn listing(&self) -> impl Future<Output = Result<QueueListing, ControlError>> + Send + use<> {
        self.owner
            .command(|reply| SessionCommand::Queue(QueueRequest::List { reply }))
    }

    /// Hands a prompt to the session's queue under its message id, once
    /// [`Turns::admits`] lets it in. Its receipt, or the turn that takes it
    /// in, answers it.
    pub(crate) fn queue_prompt(
        &self,
        caller: Caller,
        directive: PromptDirective,
        prepare: impl FnOnce(MessageId) -> Result<Submission, AcpError>,
    ) -> Result<(), AcpError> {
        let group = directive.message.unwrap_or_else(MessageId::generate);
        let submission = prepare(group);
        let delivery = directive.delivery;
        let plan_choice = directive.plan_choice;
        let (message_len, images) = match &submission {
            Ok(Submission::Turn(input)) => (input.message.len(), input.images.len()),
            _ => (0, 0),
        };
        let span = info_span!(
            "prompt_intake",
            source = SESSION_PROMPT,
            session_id = %self.owner.session(),
            message_id = %group,
            client_message_id = directive.message.is_some(),
            prompt_id = %directive.identity.id,
            ?delivery,
            connection = ?caller.connection,
            request_id = ?caller.request,
            message_len,
            images,
        );
        let (submission, controller) = match self.intake(group, caller, directive, submission) {
            Ok(Intake::Taken(submission, controller)) => (submission, controller),
            Ok(Intake::Repeated) => {
                info!(
                    parent: &span,
                    outcome = OUTCOME_REPEATED,
                    "a prompt repeated one the session owes or answered lately"
                );
                return Ok(());
            }
            Ok(Intake::Stored) => {
                info!(
                    parent: &span,
                    outcome = OUTCOME_STORED,
                    "a prompt repeated a message the conversation holds"
                );
                return Ok(());
            }
            Err(error) => {
                info!(
                    parent: &span,
                    outcome = OUTCOME_REFUSED,
                    error = %error.message,
                    "a prompt was refused"
                );
                return Err(error);
            }
        };
        info!(
            parent: &span,
            outcome = OUTCOME_SUBMITTED,
            "a prompt went to the session's queue"
        );
        let admitting: AdmissionFuture = match submission {
            Submission::Compact => Box::pin(self.owner.command(move |reply| {
                SessionCommand::Queue(QueueRequest::Compact {
                    message_id: group,
                    controller,
                    reply,
                })
            })),
            Submission::Turn(input) => {
                let admission = match delivery {
                    Delivery::Start | Delivery::Queue => PromptAdmission::Queue,
                    Delivery::Steer => PromptAdmission::Steer,
                    Delivery::Interrupt => PromptAdmission::Interrupt,
                };
                self.submit(input, admission, controller, plan_choice)
            }
            Submission::Continue(input) => {
                self.submit(input, PromptAdmission::Queue, controller, plan_choice)
            }
        };
        let listing = (delivery != Delivery::Start).then(|| self.owner.handle().queue.listing());
        let pending = Arc::clone(&self.pending);
        let outbound = self.outbound.clone();
        let sid = self.id();
        self.owner.dispatch(async move {
            let outcome = admitting.await.map_err(control_error);
            info!(
                parent: &span,
                admission = admission_name(&outcome),
                "the session's queue answered a prompt"
            );
            let taken = locked(&pending).turns.receipt(group, outcome, &outbound);
            if taken && let Some(listing) = listing {
                announce_queue(
                    &outbound,
                    &sid,
                    &queue_listing(listing),
                    QueueReach::Everyone,
                );
            }
        });
        Ok(())
    }

    /// Takes a prompt in among those the session owes answers, once
    /// [`Turns::admits`] lets it in, unless its message id repeats one the
    /// session owes, answered lately, or holds, which answers it instead.
    fn intake(
        &self,
        group: MessageId,
        caller: Caller,
        directive: PromptDirective,
        submission: Result<Submission, AcpError>,
    ) -> Result<Intake, AcpError> {
        let delivery = directive.delivery;
        let mut pending = locked(&self.pending);
        if directive.message.is_some() {
            if pending.turns.duplicate(group, &caller, &self.outbound) {
                return Ok(Intake::Repeated);
            }
            if self.owner.handle().holds_message(group) {
                // History remembers the message, not the original ACP outcome or usage.
                self.outbound.reply(
                    caller,
                    Ok(AgentResponse::PromptResponse(PromptResponse::new(
                        StopReason::EndTurn,
                    ))),
                );
                return Ok(Intake::Stored);
            }
        }
        if pending.agent_gone {
            return Err(session_ended());
        }
        if matches!(submission, Ok(Submission::Continue(_))) {
            self.continuable(&pending)?;
        }
        pending.turns.admits(delivery)?;
        let submission = submission?;
        let compact = matches!(submission, Submission::Compact);
        if compact && delivery == Delivery::Steer {
            return Err(invalid_request(STEER_COMPACT));
        }
        let controller = pending.turns.controller(caller.connection, &self.outbound);
        pending.turns.push(Prompt::new(
            group,
            caller,
            directive,
            controller.clone(),
            compact,
        ))?;
        Ok(Intake::Taken(submission, controller))
    }

    fn continuable(&self, pending: &Pending) -> Result<(), AcpError> {
        let handle = self.owner.handle();
        if pending.turns.busy()
            || handle.cancels.current().is_some()
            || handle.queue.sender().is_processing()
        {
            return Err(invalid_request(CONTINUE_BUSY_ERR));
        }
        if handle.shares().history.load().messages.is_empty() {
            return Err(invalid_request(CONTINUE_EMPTY_ERR));
        }
        Ok(())
    }

    fn submit(
        &self,
        input: Box<AgentInput>,
        admission: PromptAdmission,
        controller: Controller,
        plan_choice: Option<PlanChoice>,
    ) -> AdmissionFuture {
        Box::pin(self.owner.command(move |reply| {
            SessionCommand::Queue(QueueRequest::Submit {
                prompt: QueuePrompt::Prepared(input),
                admission,
                controller: Some(controller),
                plan_choice,
                reply,
            })
        }))
    }

    /// Takes the prompt `caller` sent out of the queue. Its removal answers
    /// it `cancelled`, as any other does. `false` when none of its prompts
    /// waits there.
    pub(crate) fn withdraw_queued(&self, caller: &Caller) -> bool {
        let Some(id) = locked(&self.pending).turns.queued_item(caller) else {
            return false;
        };
        let removing = self.owner.command(move |reply| {
            SessionCommand::Queue(QueueRequest::Remove {
                id,
                expected_revision: None,
                reply,
            })
        });
        self.owner.dispatch(async move {
            if let Err(error) = removing.await {
                warn!(%id, %error, "a queued prompt could not be withdrawn");
            }
        });
        true
    }
}

/// How [`SessionState::intake`] took a prompt in.
enum Intake {
    /// Among those the session owes answers, to hand to its queue.
    Taken(Submission, Controller),
    /// Its message id names a prompt the session owes, or answered lately, whose answer is its own.
    Repeated,
    /// Its message id names a message the conversation holds, so it was answered at once.
    Stored,
}

/// What the session's queue did with a prompt, for the log.
fn admission_name(outcome: &Result<QueueAdmission, AcpError>) -> &'static str {
    match outcome {
        Ok(admission) => match admission.outcome {
            QueueOutcome::Started { .. } => "started",
            QueueOutcome::Queued(_) => "queued",
            QueueOutcome::Steered(_) => "steered",
            QueueOutcome::Replaced { .. } => "replaced",
            QueueOutcome::Refused(_) => "refused",
        },
        Err(_) => "failed",
    }
}

impl Server {
    pub(crate) fn queue_request(&self, method: &str, caller: Caller, raw: &Value) {
        match parse_params::<QueueTarget>(raw)
            .and_then(|target| self.attached(&target.session_id, caller.connection))
        {
            Ok(state) => state.queue_request(method, caller, raw),
            Err(error) => self.respond(caller, Err(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::iter;
    use std::ops::RangeInclusive;
    use std::sync::Arc;

    use agent_client_protocol_schema::v1::{ErrorCode, RequestId};
    use caudra_agent::session::control::{
        Controller, QueueControl, QueueEntrySnapshot, QueueItem, QueuedMessage,
    };
    use caudra_agent::session::{EnvelopeSender, SessionEvents};
    use caudra_agent::types::{AgentEvent, CompactOutcome, HOST_EVENT_RUN_ID};
    use caudra_agent::{
        AgentMode, CommitRef, DoneReason, Envelope, HistorySnapshot, ImageMediaType, ImageSource,
        Mention, QueueChangeRefusal,
    };
    use caudra_providers::{DocumentSource, Message, PDF_MEDIA_TYPE, ThinkingConfig};

    use test_case::test_case;

    use super::*;
    use crate::asks::CLIENT_PLAN_CHOICE;
    use crate::commands::{COMPACT_COMMAND, CONTINUE_COMMAND};
    use crate::dispatch::INITIALIZE;
    use crate::errors::{
        DATA_DETAILS, DATA_KIND, PLAN_CHOICE_KIND, PLAN_CHOICE_NEEDED, SESSION_ENDED,
        STOP_FAILED_KIND,
    };
    use crate::outbound::ConnectionId;
    use crate::paste::PASTE_RANGES;
    use crate::server::{Hosting, Incoming};
    use crate::test_support::{
        AgentQueue, CANCELLED, FIXTURE_MESSAGE_ID, FIXTURE_SESSION_ID, FRAME_TIMEOUT, PDF_DATA,
        PDF_QUESTION, PDF_URI, PROMPT_ID, SECOND_PROMPT_ID, TestServer, assert_turn_of, blob_block,
        history_items, web_fixture,
    };
    use crate::translate::META_NAMESPACE;
    use crate::turn::{
        DELIVERY_INTERRUPT, DELIVERY_QUEUE, DELIVERY_STEER, META_DELIVERY, META_MESSAGE_ID,
        META_PLAN_CHOICE, META_PROMPT_ID, PLAN_CHOICE_QUEUE,
    };
    use caudra_storage::id::ControllerId;

    const SESSION_PROMPT: &str = "session/prompt";
    const RUNNING: &str = "rename foo to bar";
    const FIRST: &str = "then rename baz";
    const SECOND: &str = "then run the tests";
    const EDITED: &str = "then rename qux";
    const FIRST_PASTE: &str = " é漢";
    const SECOND_PASTE: &str = "😀! ";
    const THIRD_PROMPT_ID: i64 = 9;
    const FOURTH_PROMPT_ID: i64 = 10;
    const STEERED: &str = "and keep the old name as an alias";
    const QUEUE_REQUEST_ID: i64 = 20;
    const TURN_RUN: u64 = 1;
    const NEXT_RUN: u64 = 2;
    const END_TURN: &str = "end_turn";
    const QUEUE_REVISION: u64 = 17;
    const NEXT_REVISION: u64 = 19;
    const CONTROLLER: &str = "same display label";
    const FIXTURE_ITEM_ID: u64 = 3;
    const FIXTURE_CONTROLLER_ID: &str = "ctl_1n1s2n50b3b5sdbchx6j36nsan";
    const FIXTURE_CONTROLLER: &str = "Browser on this computer";
    const COMMIT_ID: &str = "a1b2c3d";
    const COMMIT_PROMPT: &str = "explain #a1b2c3d";
    const IMAGE_DATA: &str = "aGVsbG8=";
    const MENTIONED_FILE: &str = "src/main.rs";
    const MENTIONED_LINES: RangeInclusive<usize> = 1..=2;
    const PLAN_FILE: &str = "plan.md";

    fn queued(id: i64, sid: &SessionId, text: &str, delivery: &str) -> Value {
        request(
            id,
            SESSION_PROMPT,
            json!({
                "sessionId": sid,
                "prompt": [{"type": "text", "text": text}],
                "_meta": {META_NAMESPACE: {META_DELIVERY: delivery}},
            }),
        )
    }

    /// A session whose turn, started by [`PROMPT_ID`], runs as [`TURN_RUN`],
    /// with an agent that announces what leaves its queue untaken.
    fn running() -> (TestServer, AgentQueue, EnvelopeSender) {
        let (test, inputs, events, _hub) = running_on_hub();
        (test, inputs, events)
    }

    /// [`running`], with the hub its events come from, which ends the session once closed.
    fn running_on_hub() -> (TestServer, AgentQueue, EnvelopeSender, SessionEvents) {
        let mut test = TestServer::with_session();
        let inputs = AgentQueue::attach(test.session_mut().headless_mut());
        let (events, hub) = test.pumped_hub();
        inputs.announce_removals(events.clone());
        let sid = test.sid.clone();
        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_PROMPT,
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": RUNNING}]}),
        ));
        inputs.started_turn(&test, &events, TURN_RUN);
        (test, inputs, events, hub)
    }

    fn run_event(run_id: u64, event: AgentEvent) -> Envelope {
        Envelope {
            event,
            run_id,
            subagent: None,
            task: None,
        }
    }

    fn done() -> AgentEvent {
        AgentEvent::Done {
            usage: Default::default(),
            num_turns: 1,
            reason: DoneReason::EndTurn,
        }
    }

    /// What reaches the client until every request in `ids` is answered.
    fn until_answered(test: &TestServer, ids: &[i64]) -> Vec<Value> {
        let mut waiting: HashSet<i64> = ids.iter().copied().collect();
        let mut seen = Vec::new();
        while !waiting.is_empty() {
            let frame = test.awaited_message();
            if let Some(id) = frame["id"].as_i64() {
                waiting.remove(&id);
            }
            seen.push(frame);
        }
        seen
    }

    fn lanes(listing: &Value) -> Vec<&str> {
        listing["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["lane"].as_str().unwrap())
            .collect()
    }

    fn changed(frames: &[Value]) -> Vec<&Value> {
        frames
            .iter()
            .filter(|frame| frame["method"] == QUEUE_CHANGED)
            .map(|frame| &frame["params"])
            .collect()
    }

    fn answer(frames: &[Value], id: i64) -> &Value {
        frames.iter().find(|frame| frame["id"] == id).unwrap()
    }

    /// A listing as the web client's fixtures hold it: under the fixture
    /// session, with the ids and revision a run picks at random fixed.
    fn fixed_listing(listing: &Value) -> Value {
        let mut fixed = listing.clone();
        if fixed.get("sessionId").is_some() {
            fixed["sessionId"] = json!(FIXTURE_SESSION_ID);
        }
        fixed["revision"] = json!(QUEUE_REVISION);
        for (id, item) in (FIXTURE_ITEM_ID..).zip(fixed["items"].as_array_mut().unwrap()) {
            item["id"] = json!(id);
            item["messageId"] = json!(FIXTURE_MESSAGE_ID);
            item["controller"] = json!({"id": FIXTURE_CONTROLLER_ID, "label": FIXTURE_CONTROLLER});
        }
        fixed
    }

    /// Checks a mutation's `params` against the web client's fixture `name`,
    /// then readdresses them to `item` at `revision` in the test session.
    fn as_mutation_fixture(
        name: &str,
        mut params: Value,
        sid: &SessionId,
        item: &Value,
        revision: &Value,
    ) -> Value {
        params["sessionId"] = json!(FIXTURE_SESSION_ID);
        params["expectedRevision"] = json!(QUEUE_REVISION);
        if params.get("id").is_some() {
            params["id"] = json!(FIXTURE_ITEM_ID);
        }
        web_fixture(name, &params);
        params["sessionId"] = json!(sid);
        params["expectedRevision"] = revision.clone();
        if params.get("id").is_some() {
            params["id"] = item.clone();
        }
        params
    }

    /// What the web client parses: the prompt it queues, the queue as listed
    /// and as announced, how it changes a waiting prompt, and what a change
    /// returns. A removal answers the prompt `cancelled`.
    #[test]
    fn the_native_queue_speaks_what_the_web_client_reads() {
        let (mut test, _inputs, _events) = running();
        let sid = test.sid.clone();
        let mut sent = queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE);
        sent["params"]["sessionId"] = json!(FIXTURE_SESSION_ID);
        sent["params"]["_meta"] = json!({
            META_PROMPT_ID: FIRST,
            META_NAMESPACE: {META_DELIVERY: DELIVERY_QUEUE, META_MESSAGE_ID: FIXTURE_MESSAGE_ID},
        });
        web_fixture("prompt-queued", &sent["params"]);
        sent["params"]["sessionId"] = json!(sid);

        test.server.handle_message(sent);

        let announced = test.awaited_message();
        assert_eq!(announced["method"], QUEUE_CHANGED);
        assert_eq!(lanes(&announced["params"]), [DELIVERY_QUEUE]);
        web_fixture("queue-changed", &fixed_listing(&announced["params"]));
        let list = request(QUEUE_REQUEST_ID, QUEUE_LIST, json!({"sessionId": sid}));
        test.server.handle_message(list.clone());
        web_fixture(
            "queue-list",
            &fixed_listing(&test.awaited_message()["result"]),
        );
        test.server
            .handle_message(queued(THIRD_PROMPT_ID, &sid, SECOND, DELIVERY_QUEUE));
        assert_eq!(test.awaited_message()["method"], QUEUE_CHANGED);
        test.server.handle_message(list);
        let mut listing = test.awaited_message()["result"].clone();
        let item = listing["items"][1]["id"].clone();
        let changes = [
            (
                "queue-edit",
                QUEUE_EDIT,
                json!({"id": 0, "prompt": [{"type": "text", "text": EDITED}]}),
            ),
            ("queue-move", QUEUE_MOVE, json!({"id": 0, "up": true})),
            (
                "queue-admission",
                QUEUE_ADMISSION,
                json!({"id": 0, "admission": "steer"}),
            ),
            (
                "queue-delivery",
                QUEUE_DELIVERY,
                json!({"delivery": "batch"}),
            ),
            ("queue-remove", QUEUE_REMOVE, json!({"id": 0})),
        ];
        for (name, method, params) in changes {
            let params = as_mutation_fixture(name, params, &sid, &item, &listing["revision"]);
            test.server
                .handle_message(request(QUEUE_REQUEST_ID, method, params));
            let removing = method == QUEUE_REMOVE;
            let answered = if removing {
                vec![QUEUE_REQUEST_ID, THIRD_PROMPT_ID]
            } else {
                vec![QUEUE_REQUEST_ID]
            };
            let frames = until_answered(&test, &answered);
            let mutation = &answer(&frames, QUEUE_REQUEST_ID)["result"];
            assert_eq!(mutation["outcome"], json!({"status": "applied"}), "{name}");
            assert!(!changed(&frames).is_empty(), "{name}");
            let items = mutation["queue"]["items"].as_array().unwrap();
            let listed = items.iter().find(|listed| listed["id"] == item);
            if removing {
                assert_eq!(
                    answer(&frames, THIRD_PROMPT_ID)["result"]["stopReason"],
                    CANCELLED
                );
                assert!(listed.is_none());
            } else {
                assert!(listed.is_some(), "{name}");
            }
            if method == QUEUE_ADMISSION {
                assert_eq!(listed.unwrap()["lane"], "steer");
                web_fixture(
                    "queue-mutation",
                    &json!({"outcome": mutation["outcome"], "queue": fixed_listing(&mutation["queue"])}),
                );
            }
            listing = mutation["queue"].clone();
        }
        assert_eq!(owed_prompts(&test), [PROMPT_ID, SECOND_PROMPT_ID]);
    }

    /// A prompt sent to start a turn, which the queue's own change notice showed a structured
    /// client waiting, is shown leaving once the run takes it, so the tray never keeps listing a
    /// prompt that already runs. A plain client hears of neither.
    #[test_case(true ; "structured")]
    #[test_case(false ; "plain")]
    fn a_start_prompt_shown_waiting_is_shown_taken(structured: bool) {
        let mut test = TestServer::with_session();
        let inputs = AgentQueue::attach(test.session_mut().headless_mut());
        let (events, _hub) = test.pumped_hub();
        test.session().outbound.structured(structured);
        let sid = test.sid.clone();
        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_PROMPT,
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": RUNNING}]}),
        ));
        let revision = inputs.queue.listing().revision;
        events
            .send(run_event(
                HOST_EVENT_RUN_ID,
                AgentEvent::QueueChanged { revision },
            ))
            .unwrap();
        if structured {
            let waiting = iter::repeat_with(|| test.awaited_message())
                .find(|frame| frame["method"] == QUEUE_CHANGED)
                .unwrap();
            assert_eq!(lanes(&waiting["params"]), [DELIVERY_QUEUE]);
        }

        let frames = inputs.started_turn(&test, &events, TURN_RUN);

        let listed: Vec<usize> = changed(&frames)
            .iter()
            .map(|listing| listing["items"].as_array().unwrap().len())
            .collect();
        let expected: &[usize] = if structured { &[0] } else { &[] };
        assert_eq!(listed, expected);
    }

    /// A client that announced `caudra/planChoice` has a steer that would plan behind Build
    /// work refused until it says how it goes in, as the TUI asks a person; the choice it sends
    /// then decides. A client that never announced it has its prompt queued to wait for the
    /// work, as **Queue in Plan** does.
    #[test_case(true, None, None ; "an_announcing_client_is_asked")]
    #[test_case(true, Some(PLAN_CHOICE_QUEUE), Some(DELIVERY_QUEUE) ; "queue_waits_next")]
    #[test_case(false, None, Some(DELIVERY_QUEUE) ; "a_client_that_never_announced_queues")]
    fn a_plan_steer_over_build_work_takes_its_plan_choice(
        announced: bool,
        choice: Option<&str>,
        lane: Option<&str>,
    ) {
        let mut test = TestServer::with_session();
        test.server.handle_message(request(
            QUEUE_REQUEST_ID,
            INITIALIZE,
            json!({"protocolVersion": 1, "clientCapabilities": {"_meta": {CLIENT_PLAN_CHOICE: announced}}}),
        ));
        assert!(test.next_message()["error"].is_null());
        let inputs = AgentQueue::attach(test.session_mut().headless_mut());
        let (events, _hub) = test.pumped_hub();
        inputs.announce_removals(events.clone());
        let sid = test.sid.clone();
        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_PROMPT,
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": RUNNING}]}),
        ));
        inputs.started_turn(&test, &events, TURN_RUN);
        let _running = test.session().headless().cancels.arm(TURN_RUN);
        test.session()
            .current_mode
            .set(AgentMode::Plan(PLAN_FILE.into()));
        let mut sent = queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_STEER);
        if let Some(choice) = choice {
            sent["params"]["_meta"][META_NAMESPACE][META_PLAN_CHOICE] = json!(choice);
        }

        test.server.handle_message(sent);

        let answered = test.awaited_message();
        match lane {
            Some(lane) => {
                assert_eq!(answered["method"], QUEUE_CHANGED, "{answered}");
                assert_eq!(lanes(&answered["params"]), [lane]);
            }
            None => {
                assert_eq!(answered["id"], SECOND_PROMPT_ID, "{answered}");
                assert_eq!(answered["error"]["message"], PLAN_CHOICE_NEEDED);
                assert_eq!(answered["error"]["data"][DATA_KIND], PLAN_CHOICE_KIND);
                assert!(inputs.queue.entries().is_empty());
            }
        }
    }

    fn owed_prompts(test: &TestServer) -> Vec<i64> {
        locked(&test.session().pending)
            .turns
            .prompts
            .iter()
            .filter_map(|prompt| match prompt.caller.request {
                RequestId::Number(id) => Some(id),
                _ => None,
            })
            .collect()
    }

    #[test_case(Delivery::Start ; "start")]
    #[test_case(Delivery::Queue ; "queue")]
    fn a_resend_during_preparation_shares_one_submission(delivery: Delivery) {
        let mut test = TestServer::with_session();
        let inputs = AgentQueue::attach(test.session_mut().headless_mut());
        let (events, _hub) = test.pumped_hub();
        let state = test.session();
        let message = MessageId::generate();
        let directive = || {
            let mut directive = PromptDirective::of(None).unwrap();
            directive.message = Some(message);
            directive.delivery = delivery;
            directive
        };
        let caller = |id| Caller {
            connection: ConnectionId::TEST,
            request: RequestId::Number(id),
        };
        let blocks = [ContentBlock::from(RUNNING)];
        state
            .queue_prompt(caller(PROMPT_ID), directive(), |group| {
                state.queue_prompt(caller(SECOND_PROMPT_ID), directive(), |id| {
                    state.submission(&blocks, Some(id))
                })?;
                state.submission(&blocks, Some(group))
            })
            .unwrap();
        assert_eq!(inputs.queue.entries().len(), 1);
        inputs.started_turn(&test, &events, TURN_RUN);
        events.send(run_event(TURN_RUN, done())).unwrap();
        let frames = until_answered(&test, &[PROMPT_ID, SECOND_PROMPT_ID]);
        assert_eq!(answer(&frames, PROMPT_ID)["result"]["stopReason"], END_TURN);
        assert_eq!(
            answer(&frames, PROMPT_ID)["result"],
            answer(&frames, SECOND_PROMPT_ID)["result"]
        );
    }

    /// A prompt a takeover refused after the take put in the held lane still has its
    /// `session/prompt` waiting, answered `cancelled` once a controller removes it, or with the
    /// session's end once the session closes.
    #[test_case(true ; "removed")]
    #[test_case(false ; "closed")]
    fn a_prompt_held_after_a_refused_takeover_answers_its_prompt(removed: bool) {
        let (mut test, inputs, _events, hub) = running_on_hub();
        let sid = test.sid.clone();
        test.server
            .handle_message(queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE));
        assert_eq!(test.awaited_message()["method"], QUEUE_CHANGED);
        let queue = &inputs.queue;
        let taken = queue.entries()[0].id;
        let ahead = queue.sender().ahead_of(taken);
        let item = queue.sender().remove_id(taken).unwrap();
        assert!(queue.fence());
        queue.restore_taken(taken, item, &ahead);
        queue.lift_fence();
        assert_eq!(queue.entries()[0].lane, QueueLane::Held);

        let frames = if removed {
            test.server.handle_message(request(
                QUEUE_REQUEST_ID,
                QUEUE_REMOVE,
                json!({"sessionId": sid, "id": taken, "expectedRevision": queue.listing().revision}),
            ));
            until_answered(&test, &[QUEUE_REQUEST_ID, SECOND_PROMPT_ID])
        } else {
            hub.close();
            until_answered(&test, &[PROMPT_ID, SECOND_PROMPT_ID])
        };

        let answered = answer(&frames, SECOND_PROMPT_ID);
        if removed {
            assert_eq!(answered["result"]["stopReason"], CANCELLED, "{answered}");
        } else {
            assert_eq!(answered["error"]["message"], SESSION_ENDED, "{answered}");
        }
        let still_owed: &[i64] = if removed { &[PROMPT_ID] } else { &[] };
        assert_eq!(owed_prompts(&test), still_owed);
    }

    /// A Plan prompt the session took, whose start could not stop the work running outside
    /// Plan, is answered with why as `stopFailed`.
    #[test]
    fn a_failed_plan_stop_answers_the_prompt_stop_failed() {
        const STOP_FAILURE: &str = "the background work did not stop";
        let (mut test, inputs, events) = running();
        let sid = test.sid.clone();
        test.server
            .handle_message(queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE));
        assert_eq!(test.awaited_message()["method"], QUEUE_CHANGED);
        let taken = &inputs.queue.entries()[0];

        events
            .send(run_event(
                HOST_EVENT_RUN_ID,
                AgentEvent::QueueItemRemoved {
                    id: taken.id,
                    message_id: taken.message_id,
                    failure: Some(STOP_FAILURE.into()),
                },
            ))
            .unwrap();

        let frames = until_answered(&test, &[SECOND_PROMPT_ID]);
        let error = &answer(&frames, SECOND_PROMPT_ID)["error"];
        assert_eq!(error["data"][DATA_KIND], STOP_FAILED_KIND, "{error}");
        assert_eq!(error["data"][DATA_DETAILS], STOP_FAILURE, "{error}");
        assert_eq!(owed_prompts(&test), [PROMPT_ID]);
    }

    /// An interrupt stops the running turn, which answers its prompt, and
    /// waits ahead of every queued prompt for the next run, which answers it.
    #[test]
    fn an_interrupt_stops_the_turn_and_runs_ahead_of_the_queue() {
        let (mut test, inputs, events) = running();
        let armed = test.session().headless().cancels.arm(TURN_RUN);
        let sid = test.sid.clone();
        test.server
            .handle_message(queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE));
        test.server
            .handle_message(queued(THIRD_PROMPT_ID, &sid, SECOND, DELIVERY_INTERRUPT));

        assert!(armed.token().is_cancelled(), "the running turn is stopped");
        drop(armed);
        let listed: Vec<_> = (0..2)
            .map(|_| {
                let announced = test.awaited_message();
                assert_eq!(announced["method"], QUEUE_CHANGED);
                announced["params"]["items"].as_array().unwrap().len()
            })
            .collect();
        assert_eq!(listed.iter().max(), Some(&2));
        events.send(run_event(TURN_RUN, done())).unwrap();
        let interrupted = test.awaited_message();
        assert_eq!(interrupted["id"], PROMPT_ID);
        let [started, echo, emptied] = inputs
            .started_turn(&test, &events, NEXT_RUN)
            .try_into()
            .unwrap();
        assert_turn_of(&started, &echo);
        assert_eq!(echo["params"]["update"]["content"]["text"], SECOND);
        assert_eq!(lanes(&emptied["params"]), [DELIVERY_QUEUE]);
        events.send(run_event(NEXT_RUN, done())).unwrap();
        let replaced = test.awaited_message();
        assert_eq!(replaced["id"], THIRD_PROMPT_ID);
        assert_eq!(replaced["result"]["stopReason"], END_TURN);
        assert_eq!(owed_prompts(&test), [SECOND_PROMPT_ID]);
    }

    /// `/compact` sent while a turn runs waits in the queue for its turn, as
    /// the TUI's does, and its compaction's end answers it.
    #[test]
    fn compact_waits_in_the_queue() {
        let (mut test, inputs, events) = running();
        let sid = test.sid.clone();

        test.server.handle_message(queued(
            SECOND_PROMPT_ID,
            &sid,
            &format!("/{COMPACT_COMMAND}"),
            DELIVERY_QUEUE,
        ));

        let announced = test.awaited_message();
        assert_eq!(lanes(&announced["params"]), ["compact"]);
        events.send(run_event(TURN_RUN, done())).unwrap();
        assert_eq!(test.awaited_message()["id"], PROMPT_ID);
        let (id, message_id) = inputs
            .queue
            .sender()
            .entries(|id, item, _| match item {
                QueueItem::Compact { message_id, .. } => Some((id, message_id.unwrap())),
                QueueItem::Message { .. } => None,
            })
            .into_iter()
            .flatten()
            .next()
            .expect("the compaction waits in the queue");
        inputs.queue.sender().remove_id(id);
        for event in [
            AgentEvent::QueueCompactStarted { id, message_id },
            AgentEvent::QueueCompactFinished {
                id,
                message_id,
                outcome: CompactOutcome::Done,
            },
        ] {
            events.send(run_event(NEXT_RUN, event)).unwrap();
        }
        let frames = until_answered(&test, &[SECOND_PROMPT_ID]);
        assert_eq!(
            answer(&frames, SECOND_PROMPT_ID)["result"]["stopReason"],
            END_TURN
        );
        assert!(owed_prompts(&test).is_empty());
    }

    fn continued(id: i64, sid: &SessionId, delivery: Option<&str>) -> Value {
        request(
            id,
            SESSION_PROMPT,
            json!({
                "sessionId": sid,
                "prompt": [{"type": "text", "text": format!("/{CONTINUE_COMMAND}")}],
                "_meta": {META_NAMESPACE: {META_DELIVERY: delivery}},
            }),
        )
    }

    fn hold_conversation(test: &TestServer) {
        let items = history_items(&[Message::user(RUNNING.into())]);
        test.session()
            .owner
            .handle()
            .shares()
            .history
            .store(Arc::new(HistorySnapshot::new(items)));
    }

    #[test]
    fn continue_resumes_the_conversation_without_a_message() {
        let mut test = TestServer::with_session();
        let inputs = AgentQueue::attach(test.session_mut().headless_mut());
        hold_conversation(&test);
        let sid = test.sid.clone();

        test.server.handle_message(continued(PROMPT_ID, &sid, None));

        let input = inputs
            .next_prompt()
            .expect("the continuation reaches the agent");
        assert!(input.resume);
        assert!(input.message.is_empty());
        assert!(input.message_id.is_some());
        assert!(test.session().busy(), "the prompt waits on its run");
    }

    #[test_case(None ; "start")]
    #[test_case(Some(DELIVERY_QUEUE) ; "queue")]
    #[test_case(Some(DELIVERY_STEER) ; "steer")]
    #[test_case(Some(DELIVERY_INTERRUPT) ; "interrupt")]
    fn continue_is_refused_while_a_turn_runs(delivery: Option<&str>) {
        let (mut test, inputs, _events) = running();
        let sid = test.sid.clone();

        test.server
            .handle_message(continued(SECOND_PROMPT_ID, &sid, delivery));

        let refused = test.awaited_message();
        assert_eq!(refused["id"], SECOND_PROMPT_ID);
        assert_eq!(refused["error"]["message"], CONTINUE_BUSY_ERR);
        assert_eq!(inputs.prompts(), 0);
        assert!(inputs.next_steer().is_none());
        assert_eq!(owed_prompts(&test), [PROMPT_ID]);
    }

    #[test]
    fn continue_is_refused_while_another_front_end_runs() {
        let mut test = TestServer::with_session();
        let inputs = AgentQueue::attach(test.session_mut().headless_mut());
        hold_conversation(&test);
        let _armed = test.session().headless().cancels.arm(TURN_RUN);
        let sid = test.sid.clone();

        test.server.handle_message(continued(PROMPT_ID, &sid, None));

        assert_eq!(test.next_message()["error"]["message"], CONTINUE_BUSY_ERR);
        assert!(inputs.next_prompt().is_none());
    }

    #[test]
    fn continue_is_refused_with_nothing_to_resume() {
        let mut test = TestServer::with_session();
        let inputs = AgentQueue::attach(test.session_mut().headless_mut());
        let sid = test.sid.clone();

        test.server.handle_message(continued(PROMPT_ID, &sid, None));

        let refused = test.next_message();
        assert_eq!(
            refused["error"]["code"],
            i32::from(ErrorCode::InvalidRequest)
        );
        assert_eq!(refused["error"]["message"], CONTINUE_EMPTY_ERR);
        assert!(inputs.next_prompt().is_none());
        assert!(!test.session().busy());
    }

    /// A queued prompt edited before its turn shows its new text once a run
    /// takes it in, under the message id it was queued with.
    #[test]
    fn queued_prompt_echo_shows_the_edit_in_a_native_session() {
        let (mut test, inputs, events) = running();
        let sid = test.sid.clone();
        test.server
            .handle_message(queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE));
        let listing = test.awaited_message()["params"].clone();
        let item = &listing["items"][0];
        test.server.handle_message(request(
            QUEUE_REQUEST_ID,
            QUEUE_EDIT,
            json!({
                "sessionId": sid,
                "expectedRevision": listing["revision"],
                "id": item["id"],
                "prompt": [{"type": "text", "text": EDITED}],
            }),
        ));
        let frames = until_answered(&test, &[QUEUE_REQUEST_ID]);
        assert_eq!(
            answer(&frames, QUEUE_REQUEST_ID)["result"]["outcome"],
            json!({"status": "applied"})
        );

        events.send(run_event(TURN_RUN, done())).unwrap();
        assert_eq!(test.awaited_message()["id"], PROMPT_ID);
        let [started, echo, _emptied] = inputs
            .started_turn(&test, &events, NEXT_RUN)
            .try_into()
            .unwrap();
        assert_turn_of(&started, &echo);
        assert_eq!(echo["params"]["update"]["content"]["text"], EDITED);
        assert_eq!(echo["params"]["update"]["messageId"], item["messageId"]);
    }

    /// How an edit reaches a queued prompt behind the back of the connection
    /// that queued it.
    #[derive(Clone, Copy)]
    enum EditPath {
        /// As `_caudra/queue/edit` applies it, before its answer comes back.
        Prepared,
        /// As a controller that drafts in the queue, as the TUI does, applies it.
        Drafted,
    }

    fn edit_in_the_queue(test: &TestServer, path: EditPath, id: QueueItemId, revision: u64) {
        let state = test.session();
        let expected_revision = Some(revision);
        let applied = match path {
            EditPath::Prepared => {
                let Ok(Submission::Turn(input)) =
                    state.submission(&[ContentBlock::from(EDITED)], None)
                else {
                    panic!("the edit is a turn's prompt");
                };
                smol::block_on(state.owner.command(|reply| {
                    SessionCommand::Queue(QueueRequest::Edit {
                        id,
                        expected_revision,
                        input,
                        reply,
                    })
                }))
            }
            EditPath::Drafted => {
                let draft = smol::block_on(state.owner.command(|reply| {
                    SessionCommand::Queue(QueueRequest::BeginEdit {
                        id,
                        expected_revision,
                        reply,
                    })
                }));
                assert!(matches!(draft, Ok(Some(_))));
                smol::block_on(state.owner.command(|reply| {
                    SessionCommand::Queue(QueueRequest::FinishEdit {
                        id,
                        expected_revision: None,
                        message: QueuedMessage {
                            text: EDITED.into(),
                            images: Vec::new(),
                            mentions: Vec::new(),
                            commits: Vec::new(),
                            paste_ranges: Vec::new(),
                        },
                        reply,
                    })
                }))
            }
        };
        assert!(matches!(applied, Ok(true)));
    }

    /// A run takes a queued prompt as the last edit left it, though the
    /// connection that queued it never heard of that edit, and its echo
    /// shows what the run took.
    #[test_case(EditPath::Prepared ; "edit_request")]
    #[test_case(EditPath::Drafted ; "drafted_edit")]
    fn a_queued_prompt_echo_shows_what_the_run_took(path: EditPath) {
        let (mut test, inputs, events) = running();
        let sid = test.sid.clone();
        test.server
            .handle_message(queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE));
        let listing = test.awaited_message()["params"].clone();
        let item = &listing["items"][0];
        let id = serde_json::from_value(item["id"].clone()).unwrap();
        edit_in_the_queue(&test, path, id, listing["revision"].as_u64().unwrap());

        events.send(run_event(TURN_RUN, done())).unwrap();
        assert_eq!(test.awaited_message()["id"], PROMPT_ID);
        let [started, echo, _emptied] = inputs
            .started_turn(&test, &events, NEXT_RUN)
            .try_into()
            .unwrap();
        assert_turn_of(&started, &echo);
        assert_eq!(echo["params"]["update"]["content"]["text"], EDITED);
        assert_eq!(echo["params"]["update"]["messageId"], item["messageId"]);
    }

    /// An edit sent against the queue as it stood before a run took the
    /// prompt is refused as stale, and the echo shows the prompt as the run
    /// took it.
    #[test]
    fn an_edit_the_run_took_the_prompt_before_is_refused_as_stale() {
        let (mut test, inputs, events) = running();
        let sid = test.sid.clone();
        test.server
            .handle_message(queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE));
        let listing = test.awaited_message()["params"].clone();
        events.send(run_event(TURN_RUN, done())).unwrap();
        assert_eq!(test.awaited_message()["id"], PROMPT_ID);
        let [started, echo, emptied] = inputs
            .started_turn(&test, &events, NEXT_RUN)
            .try_into()
            .unwrap();
        assert_turn_of(&started, &echo);
        assert_eq!(echo["params"]["update"]["content"]["text"], FIRST);

        test.server.handle_message(request(
            QUEUE_REQUEST_ID,
            QUEUE_EDIT,
            json!({
                "sessionId": sid,
                "expectedRevision": listing["revision"],
                "id": listing["items"][0]["id"],
                "prompt": [{"type": "text", "text": EDITED}],
            }),
        ));

        let answered = test.awaited_message();
        assert_eq!(answered["id"], QUEUE_REQUEST_ID);
        assert_eq!(
            answered["result"]["outcome"],
            json!({
                "status": "stale",
                "expectedRevision": listing["revision"],
                "actualRevision": emptied["params"]["revision"],
            })
        );
        assert_eq!(answered["result"]["queue"]["items"], json!([]));
    }

    /// A queued prompt is the session's: the connection that queued it
    /// leaving, as a reloading browser tab does, leaves it waiting for every
    /// other connection to list and for the next run to take.
    #[test]
    fn a_queued_prompt_outlives_the_connection_that_queued_it() {
        let (mut test, inputs, events) = running();
        test.server.hosting = Hosting::Shared { budget: usize::MAX };
        let (other, other_frames) = test.connect();
        let outbound = test.server.reach(other).unwrap().clone();
        test.session().outbound.join(&outbound);
        let sid = test.sid.clone();
        test.server
            .handle_message(queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE));
        assert_eq!(test.awaited_message()["method"], QUEUE_CHANGED);

        assert!(
            test.server
                .handle_incoming(Incoming::Disconnected(ConnectionId::TEST))
                .is_continue()
        );
        test.server.server.handle_message(
            other,
            request(QUEUE_REQUEST_ID, QUEUE_LIST, json!({"sessionId": sid})),
        );

        let listing = loop {
            let frame = other_frames.recv_timeout(FRAME_TIMEOUT).unwrap().message();
            if frame["id"] == QUEUE_REQUEST_ID {
                break frame["result"].clone();
            }
        };
        assert_eq!(lanes(&listing), [DELIVERY_QUEUE]);
        assert_eq!(owed_prompts(&test), [PROMPT_ID, SECOND_PROMPT_ID]);
        events.send(run_event(TURN_RUN, done())).unwrap();
        assert_eq!(inputs.start_turn(&events, NEXT_RUN).message, FIRST);
    }

    fn native_listing() -> QueueListing {
        QueueListing {
            revision: NEXT_REVISION,
            delivery: Default::default(),
            entries: [
                QueueLane::Submitted,
                QueueLane::Queue,
                QueueLane::Steer,
                QueueLane::Interrupt,
                QueueLane::Held,
                QueueLane::Compact,
            ]
            .into_iter()
            .map(|lane| QueueEntrySnapshot {
                id: QueueItemId::new(),
                message_id: Some(MessageId::generate()),
                lane,
                controller: Some(Controller {
                    id: ControllerId::generate(),
                    label: CONTROLLER.into(),
                }),
                summary: FIRST.into(),
                editing: true,
                mode: None,
                attachments: QueueAttachments::default(),
            })
            .collect(),
        }
    }

    #[test]
    fn a_listing_shows_the_owner_revision_and_every_lane() {
        let listing = native_listing();
        let ids: Vec<_> = listing
            .entries
            .iter()
            .map(|entry| json!(entry.id))
            .collect();
        let controllers: Vec<_> = listing
            .entries
            .iter()
            .map(|entry| json!(entry.controller.as_ref().unwrap().id))
            .collect();

        let shown = queue_listing(listing);

        assert_eq!(shown["revision"], NEXT_REVISION);
        let items = shown["items"].as_array().unwrap();
        let lanes = [
            "submitted",
            "queue",
            "steer",
            "interrupt",
            "held",
            "compact",
        ];
        assert_eq!(items.len(), lanes.len());
        for (((item, lane), id), controller) in items.iter().zip(lanes).zip(ids).zip(controllers) {
            assert_eq!(item["id"], id);
            assert_eq!(item["lane"], lane);
            assert_eq!(item["controller"]["id"], controller);
            assert_eq!(item["controller"]["label"], CONTROLLER);
            assert_eq!(item["summary"], FIRST);
            assert_eq!(item["editing"], true);
        }
        assert_ne!(items[0]["controller"]["id"], items[1]["controller"]["id"]);
    }

    /// A running session with [`FIRST`] queued behind its turn, and the queue as announced.
    fn running_with_one_queued() -> (TestServer, AgentQueue, EnvelopeSender, Value) {
        let (mut test, inputs, events) = running();
        let sid = test.sid.clone();
        test.server
            .handle_message(queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE));
        let announced = test.awaited_message();
        assert_eq!(announced["method"], QUEUE_CHANGED);
        (test, inputs, events, announced["params"].clone())
    }

    #[test_case(QUEUE_EDIT; "edit")]
    #[test_case(QUEUE_MOVE; "move")]
    #[test_case(QUEUE_PLACE; "place")]
    #[test_case(QUEUE_SEND; "send")]
    #[test_case(QUEUE_REMOVE; "remove")]
    #[test_case(QUEUE_ADMISSION; "admission")]
    fn a_stale_queue_change_is_refused_with_the_current_view(method: &str) {
        let (mut test, _inputs, _events, listing) = running_with_one_queued();
        let actual = listing["revision"].as_u64().unwrap();
        let expected = actual + 1;

        test.server.handle_message(request(
            QUEUE_REQUEST_ID,
            method,
            json!({
                "sessionId": test.sid, "id": listing["items"][0]["id"], "expectedRevision": expected,
                "prompt": [{"type": "text", "text": EDITED}], "up": false, "admission": "steer",
            }),
        ));

        let response = test.awaited_message();
        assert_eq!(response["id"], QUEUE_REQUEST_ID);
        assert_eq!(
            response["result"]["outcome"],
            json!({"status": "stale", "expectedRevision": expected, "actualRevision": actual})
        );
        assert_eq!(response["result"]["queue"]["revision"], actual);
        assert_eq!(response["result"]["queue"]["items"], listing["items"]);
        assert!(test.frames.drain().next().is_none());
    }

    #[test]
    fn a_change_to_an_entry_being_edited_returns_a_typed_refusal_with_the_current_view() {
        let (mut test, _inputs, _events, listing) = running_with_one_queued();
        let id: QueueItemId = serde_json::from_value(listing["items"][0]["id"].clone()).unwrap();
        let editing = test.session().owner.command(|reply| {
            SessionCommand::Queue(QueueRequest::BeginEdit {
                id,
                expected_revision: None,
                reply,
            })
        });
        assert!(smol::block_on(editing).unwrap().is_some());
        test.server.handle_message(request(
            QUEUE_REQUEST_ID,
            QUEUE_LIST,
            json!({"sessionId": test.sid}),
        ));
        let revision = test.awaited_message()["result"]["revision"].clone();

        test.server.handle_message(request(
            QUEUE_REQUEST_ID,
            QUEUE_REMOVE,
            json!({"sessionId": test.sid, "id": id, "expectedRevision": revision}),
        ));

        let response = test.awaited_message();
        assert!(response.get("error").is_none());
        assert_eq!(
            response["result"]["outcome"],
            json!({"status": "notApplied", "reason": "beingEdited", "id": id})
        );
        let entry = &response["result"]["queue"]["items"][0];
        assert_eq!(entry["id"], json!(id));
        assert_eq!(entry["editing"], true);
        assert!(test.frames.drain().next().is_none());
    }

    #[test_case(QUEUE_EDIT; "edit")]
    #[test_case(QUEUE_MOVE; "move")]
    #[test_case(QUEUE_PLACE; "place")]
    #[test_case(QUEUE_SEND; "send")]
    #[test_case(QUEUE_REMOVE; "remove")]
    #[test_case(QUEUE_ADMISSION; "admission")]
    fn queue_mutations_require_a_revision(method: &str) {
        let mut test = TestServer::with_session();
        test.server.handle_message(request(QUEUE_REQUEST_ID, method, json!({
            "sessionId": test.sid, "id": QueueItemId::new(), "prompt": [{"type": "text", "text": EDITED}], "up": false, "admission": "queue",
        })));
        assert_eq!(
            test.next_message()["error"]["code"],
            i32::from(ErrorCode::InvalidParams)
        );
    }

    fn request(id: i64, method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }

    fn summaries(listing: &Value) -> Vec<&str> {
        listing["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["summary"].as_str().unwrap())
            .collect()
    }

    /// Sends `method` with `params` to the session's queue and hands back its answer's result.
    fn change(test: &mut TestServer, method: &str, params: Value) -> Value {
        test.server
            .handle_message(request(QUEUE_REQUEST_ID, method, params));
        let frames = until_answered(test, &[QUEUE_REQUEST_ID]);
        answer(&frames, QUEUE_REQUEST_ID)["result"].clone()
    }

    /// A refusal and the queue it leaves, as the web client's fixture `name` holds them.
    fn refusal_fixture(name: &str, result: &Value) {
        web_fixture(
            name,
            &json!({"outcome": result["outcome"], "queue": fixed_listing(&result["queue"])}),
        );
    }

    /// What the web client sends and parses to place, read, send on and replace a waiting
    /// prompt, and what each refusal answers.
    #[test]
    fn the_queue_tray_controls_speak_what_the_web_client_reads() {
        let (mut test, _inputs, _events) = running();
        let armed = test.session().headless().cancels.arm(TURN_RUN);
        let sid = test.sid.clone();
        for (id, text, delivery) in [
            (SECOND_PROMPT_ID, FIRST, DELIVERY_QUEUE),
            (THIRD_PROMPT_ID, SECOND, DELIVERY_QUEUE),
            (FOURTH_PROMPT_ID, STEERED, DELIVERY_STEER),
        ] {
            test.server.handle_message(queued(id, &sid, text, delivery));
            assert_eq!(test.awaited_message()["method"], QUEUE_CHANGED);
        }
        test.server.handle_message(request(
            QUEUE_REQUEST_ID,
            QUEUE_LIST,
            json!({"sessionId": sid}),
        ));
        let listing = test.awaited_message()["result"].clone();
        assert_eq!(summaries(&listing), [FIRST, SECOND, STEERED]);
        let [first, second, steered] = [0, 1, 2].map(|index| listing["items"][index]["id"].clone());

        let mut params = as_mutation_fixture(
            "queue-place",
            json!({"id": 0, "before": FIXTURE_ITEM_ID}),
            &sid,
            &second,
            &listing["revision"],
        );
        params["before"] = first.clone();
        let placed = change(&mut test, QUEUE_PLACE, params);
        assert_eq!(placed["outcome"], json!({"status": STATUS_APPLIED}));
        assert_eq!(summaries(&placed["queue"]), [SECOND, FIRST, STEERED]);
        let revision = placed["queue"]["revision"].clone();

        let crossed = change(
            &mut test,
            QUEUE_PLACE,
            json!({"sessionId": sid, "expectedRevision": revision, "id": first, "before": steered}),
        );
        assert_eq!(
            crossed["outcome"],
            json!({"status": STATUS_NOT_APPLIED, "reason": QueueChangeRefusal::OtherLane})
        );
        assert_eq!(crossed["queue"], placed["queue"]);
        refusal_fixture("queue-place-refused", &crossed);

        let mut get = json!({"sessionId": FIXTURE_SESSION_ID, "id": FIXTURE_ITEM_ID});
        web_fixture("queue-get", &get);
        get["sessionId"] = json!(sid);
        get["id"] = first.clone();
        let read = change(&mut test, QUEUE_GET, get);
        assert_eq!(read, json!({"prompt": [{"type": "text", "text": FIRST}]}));
        web_fixture("queue-get-result", &read);
        let gone = change(
            &mut test,
            QUEUE_GET,
            json!({"sessionId": sid, "id": QueueItemId::new()}),
        );
        assert_eq!(gone, json!({"prompt": null}));

        let waiting = change(
            &mut test,
            QUEUE_SEND,
            json!({"sessionId": sid, "expectedRevision": revision, "id": first}),
        );
        assert_eq!(
            waiting["outcome"],
            json!({"status": STATUS_NOT_APPLIED, "reason": QueueChangeRefusal::NotHeld})
        );
        refusal_fixture("queue-send-refused", &waiting);
        let id: QueueItemId = serde_json::from_value(first.clone()).unwrap();
        assert!(test.session().headless().queue.hold(id));
        let held = test.session().headless().queue.listing();
        assert_eq!(
            held.entries.last().map(|entry| entry.lane.clone()),
            Some(QueueLane::Held)
        );
        let params = as_mutation_fixture(
            "queue-send",
            json!({"id": 0}),
            &sid,
            &first,
            &json!(held.revision),
        );
        let sent = change(&mut test, QUEUE_SEND, params);
        assert_eq!(sent["outcome"], json!({"status": STATUS_APPLIED}));
        assert_eq!(
            lanes(&sent["queue"]),
            [DELIVERY_QUEUE, DELIVERY_STEER, DELIVERY_QUEUE]
        );

        let replaced = change(
            &mut test,
            QUEUE_ADMISSION,
            json!({"sessionId": sid, "expectedRevision": sent["queue"]["revision"], "id": second, "admission": DELIVERY_INTERRUPT}),
        );
        assert_eq!(replaced["outcome"], json!({"status": STATUS_APPLIED}));
        assert!(armed.token().is_cancelled(), "the running turn is stopped");
        let items = replaced["queue"]["items"].as_array().unwrap();
        assert!(items.iter().all(|item| item["id"] != second));
        let taken = items.iter().find(|item| item["summary"] == SECOND);
        assert_eq!(
            taken.map(|item| &item["lane"]),
            Some(&json!(DELIVERY_INTERRUPT))
        );
    }

    enum Placed {
        Held,
        Interrupting,
        InPlace,
    }

    /// A place that moves nothing answers `notApplied`, with the reason when the entry waits
    /// in no order a controller changes, and leaves the queue's revision alone.
    #[test_case(Placed::Held, Some(QueueChangeRefusal::OtherLane); "a_held_entry")]
    #[test_case(Placed::Interrupting, Some(QueueChangeRefusal::OtherLane); "an_interrupt_entry")]
    #[test_case(Placed::InPlace, None; "an_entry_already_in_place")]
    fn a_place_that_moves_nothing_is_not_applied(
        placed: Placed,
        reason: Option<QueueChangeRefusal>,
    ) {
        let (mut test, _inputs, _events) = running();
        let _armed = test.session().headless().cancels.arm(TURN_RUN);
        let sid = test.sid.clone();
        test.server
            .handle_message(queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE));
        assert_eq!(test.awaited_message()["method"], QUEUE_CHANGED);
        let listing = change(&mut test, QUEUE_LIST, json!({"sessionId": sid}));
        let id = listing["items"][0]["id"].clone();
        match placed {
            Placed::Held => {
                let id = serde_json::from_value(id.clone()).unwrap();
                assert!(test.session().headless().queue.hold(id));
            }
            Placed::Interrupting => {
                let admitted = change(
                    &mut test,
                    QUEUE_ADMISSION,
                    json!({"sessionId": sid, "expectedRevision": listing["revision"], "id": id, "admission": DELIVERY_INTERRUPT}),
                );
                assert_eq!(admitted["outcome"], json!({"status": STATUS_APPLIED}));
            }
            Placed::InPlace => {}
        }
        let before = change(&mut test, QUEUE_LIST, json!({"sessionId": sid}));
        let id = before["items"][0]["id"].clone();

        let answer = change(
            &mut test,
            QUEUE_PLACE,
            json!({"sessionId": sid, "expectedRevision": before["revision"], "id": id, "before": null}),
        );

        let mut outcome = json!({"status": STATUS_NOT_APPLIED});
        if let Some(reason) = reason {
            outcome["reason"] = json!(reason);
        }
        assert_eq!(answer["outcome"], outcome);
        assert_eq!(answer["queue"], before);
    }

    #[test_case(false; "waiting")]
    #[test_case(true; "held")]
    fn paste_ranges_round_trip_through_queue_get_and_edit(held: bool) {
        let (mut test, _inputs, _events) = running();
        let sid = test.sid.clone();
        let block = |text: &str, ranges: Value| {
            json!({
                "type": "text", "text": text, "_meta": {META_NAMESPACE: {PASTE_RANGES: ranges}},
            })
        };
        let mut request = queued(SECOND_PROMPT_ID, &sid, FIRST_PASTE, DELIVERY_QUEUE);
        request["params"]["prompt"] = json!([
            block(FIRST_PASTE, json!([1..3])),
            block(SECOND_PASTE, json!([0..2]))
        ]);
        test.server.handle_message(request);
        let listing = test.awaited_message()["params"].clone();
        let id = serde_json::from_value(listing["items"][0]["id"].clone()).unwrap();
        let queue = test.session().owner.handle().queue.clone();
        if held {
            assert!(queue.hold(id));
        }
        assert_eq!(queue.input(id).unwrap().paste_ranges, [1..6, 7..11]);
        let target = json!({"sessionId": sid, "id": id});
        let read = change(&mut test, QUEUE_GET, target.clone());
        assert_eq!(
            read["prompt"],
            json!([block(
                &format!("{FIRST_PASTE}\n{SECOND_PASTE}"),
                json!([1..3, 4..6])
            )])
        );

        let mut edit = target.clone();
        edit["expectedRevision"] = json!(queue.listing().revision);
        edit["prompt"] = json!([block(SECOND_PASTE, json!([2..4]))]);
        assert_eq!(
            change(&mut test, QUEUE_EDIT, edit.clone())["outcome"]["status"],
            STATUS_APPLIED
        );
        assert!(matches!(queue.input(id).unwrap().paste_ranges.as_slice(), [r] if *r == (4..6)));
        assert_eq!(
            change(&mut test, QUEUE_GET, target)["prompt"],
            edit["prompt"]
        );
    }

    /// A text-only edit keeps the images and documents a prompt waits with, unless it says the
    /// prompt it sends is the whole content.
    #[test_case(false, 1; "keeps_them")]
    #[test_case(true, 0; "replaces_them")]
    fn a_text_edit_keeps_the_attachments_it_does_not_name(replace: bool, documents: usize) {
        let (mut test, _inputs, _events) = running();
        let sid = test.sid.clone();
        test.server.handle_message(request(
            SECOND_PROMPT_ID,
            SESSION_PROMPT,
            json!({
                "sessionId": sid,
                "prompt": [{"type": "text", "text": PDF_QUESTION}, blob_block(PDF_DATA, Some(PDF_MEDIA_TYPE))],
                "_meta": {META_NAMESPACE: {META_DELIVERY: DELIVERY_QUEUE}},
            }),
        ));
        let listing = test.awaited_message()["params"].clone();
        let item = &listing["items"][0];
        assert_eq!(
            item["attachments"],
            json!({"images": 0, "documents": 1, "commits": 0, "mentions": 0})
        );
        assert_eq!(item["mode"], MODE_BUILD);

        let edited = change(
            &mut test,
            QUEUE_EDIT,
            json!({
                "sessionId": sid, "expectedRevision": listing["revision"], "id": item["id"],
                "prompt": [{"type": "text", "text": EDITED}], "replaceAttachments": replace,
            }),
        );

        assert_eq!(edited["outcome"], json!({"status": STATUS_APPLIED}));
        let entry = &edited["queue"]["items"][0];
        assert_eq!(entry["summary"], EDITED);
        assert_eq!(entry["attachments"]["documents"], documents);
        let read = change(
            &mut test,
            QUEUE_GET,
            json!({"sessionId": sid, "id": item["id"]}),
        );
        assert_eq!(read["prompt"].as_array().unwrap().len(), 1 + documents);
        assert_eq!(read["prompt"][0], json!({"type": "text", "text": EDITED}));
    }

    /// A client that reads a prompt whole and sends it back as the whole content keeps its
    /// image, document, commit and mention, though `queue/get` has no block for the last two;
    /// one that drops their text drops them.
    #[test_case(true, 1; "keeps_the_references_its_text_names")]
    #[test_case(false, 0; "drops_the_references_its_text_left")]
    fn a_whole_content_edit_keeps_what_its_prompt_still_holds(kept: bool, references: usize) {
        let (mut test, _inputs, _events) = running();
        let sid = test.sid.clone();
        let mention = Mention::new(MENTIONED_FILE, Some(MENTIONED_LINES));
        let message = format!("{COMMIT_PROMPT} in {}", mention.raw);
        let text = if kept { message.as_str() } else { EDITED };
        let input = AgentInput {
            paste_ranges: Vec::new(),
            message: message.clone(),
            message_id: None,
            mode: AgentMode::Build,
            plan: None,
            images: vec![ImageSource::new(ImageMediaType::Png, Arc::from(IMAGE_DATA))],
            documents: vec![DocumentSource::attached(PDF_URI, PDF_DATA).unwrap()],
            mentions: vec![mention],
            commits: vec![CommitRef::new(COMMIT_ID)],
            preamble: Vec::new(),
            thinking: ThinkingConfig::Off,
            fast: false,
            prompt: None,
            resume: false,
        };
        let id = test
            .session()
            .headless()
            .queue
            .submit(input, PromptAdmission::Queue, None)
            .unwrap();
        let listing = change(&mut test, QUEUE_LIST, json!({"sessionId": sid}));
        assert_eq!(
            listing["items"][0]["attachments"],
            json!({"images": 1, "documents": 1, "commits": 1, "mentions": 1})
        );
        let read = change(&mut test, QUEUE_GET, json!({"sessionId": sid, "id": id}));
        let mut prompt = read["prompt"].clone();
        assert_eq!(prompt[0], json!({"type": "text", "text": message}));
        prompt[0] = json!({"type": "text", "text": text});

        let edited = change(
            &mut test,
            QUEUE_EDIT,
            json!({
                "sessionId": sid, "expectedRevision": listing["revision"], "id": id,
                "prompt": prompt, "replaceAttachments": true,
            }),
        );

        assert_eq!(edited["outcome"], json!({"status": STATUS_APPLIED}));
        assert_eq!(
            edited["queue"]["items"][0]["attachments"],
            json!({"images": 1, "documents": 1, "commits": references, "mentions": references})
        );
    }
}
