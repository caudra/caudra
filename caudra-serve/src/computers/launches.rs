use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_computer::backend::{Command, ExecEvent, Size};
use caudra_computer::firewall::Policy;
use caudra_computer::registry::{
    CloneRequest, Computer, Computers, DisposableRequest, ForegroundJob, RegistryError,
    USER_CREATOR,
};
use caudra_storage::id::ComputerId;
use caudra_storage::spaces::GENERAL;
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use workcell_output_filter::strip_escape_sequences;

use super::agent::read_whole;
use super::service::lock;
use super::{ComputerRefusal, ComputerService, ComputerView, service, versioned};
use crate::node::NodeState;

pub(crate) const PATH: &str = "/computers/_launches";
pub(super) const PROTOCOL: u32 = 1;
const MAX_OUTPUT: usize = 64 * 1024;
const HISTORY: Duration = Duration::from_secs(10 * 60);
const MAX_FINISHED: usize = 16;
const UNKNOWN_JOB: &str = "this task has ended or its output is no longer available";
const WRONG_PROTOCOL: &str = "update Caudra on both machines to use disposables and clones";
const EMPTY_COMMAND: &str = "choose a foreground program and its arguments";

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Start(DisposableRequest),
    Independent {
        name: String,
        template: ComputerId,
        version: u32,
        size: Size,
        home_gib: u32,
        #[serde(default = "Policy::offline")]
        firewall: Policy,
    },
    Clone(CloneRequest),
    RetryClone {
        source: ComputerId,
        revision: u64,
    },
    DiscardClone {
        source: ComputerId,
        revision: u64,
    },
    Run {
        request: DisposableRequest,
        command: Vec<String>,
    },
    Job {
        id: ComputerId,
    },
    Cancel {
        id: ComputerId,
    },
    Export {
        name: String,
        id: ComputerId,
        boot: u64,
        path: String,
    },
}

#[derive(Default)]
pub(super) struct Jobs(Mutex<HashMap<ComputerId, Job>>);

#[derive(Default)]
struct Job {
    output: VecDeque<u8>,
    offset: u64,
    cancel: CancellationToken,
    finished: Option<(Instant, Result<i32, String>)>,
}

impl Job {
    fn append(&mut self, bytes: &[u8]) {
        let retained = MAX_OUTPUT.saturating_sub(bytes.len());
        let dropped = self.output.len().saturating_sub(retained);
        self.offset = self
            .offset
            .saturating_add((dropped + bytes.len().saturating_sub(MAX_OUTPUT)) as u64);
        self.output.drain(..dropped);
        self.output
            .extend(&bytes[bytes.len().saturating_sub(MAX_OUTPUT)..]);
    }

    fn view(&mut self) -> Value {
        let result = self.finished.as_ref().map(|(_, result)| result.as_ref());
        let data = self.output.make_contiguous();
        let output = String::from_utf8_lossy(data);
        json!({
            "output":strip_escape_sequences(&output).0,
            "offset":self.offset,
            "data":STANDARD.encode(data),
            "truncated":self.offset != 0,
            "finished":result.is_some(),
            "code":result.and_then(Result::ok),
            "error":result.and_then(Result::err),
        })
    }
}

impl Jobs {
    pub(super) fn prune(&self) {
        let mut jobs = lock(&self.0);
        jobs.retain(|_, job| {
            job.finished
                .as_ref()
                .is_none_or(|(ended, _)| ended.elapsed() < HISTORY)
        });
        let mut finished: Vec<_> = jobs
            .iter()
            .filter_map(|(id, job)| Some((job.finished.as_ref()?.0, *id)))
            .collect();
        finished.sort_unstable_by_key(|(ended, _)| *ended);
        for (_, id) in finished
            .iter()
            .take(finished.len().saturating_sub(MAX_FINISHED))
        {
            jobs.remove(id);
        }
    }

    fn status(&self, id: ComputerId, cancel: bool) -> Result<Value, ComputerRefusal> {
        let mut jobs = lock(&self.0);
        let job = jobs.get_mut(&id).ok_or_else(|| ComputerRefusal::Request {
            status: StatusCode::NOT_FOUND,
            message: UNKNOWN_JOB.to_owned(),
        })?;
        if cancel && job.finished.is_none() {
            job.cancel.cancel();
        }
        Ok(job.view())
    }
}

fn supervise(service: Arc<ComputerService>, computers: Arc<Computers>, task: ForegroundJob) {
    let id = task.computer().record.id;
    let job = Job::default();
    let cancel = job.cancel.clone();
    lock(&service.jobs.0).insert(id, job);
    tokio::spawn(async move {
        let output = |event| {
            if let ExecEvent::Stdout(chunk) | ExecEvent::Stderr(chunk) = event
                && let Some(job) = lock(&service.jobs.0).get_mut(&id)
            {
                job.append(&chunk);
            }
            Ok(())
        };
        let result = task.wait(&computers, output, cancel.cancelled()).await;
        if let Some(job) = lock(&service.jobs.0).get_mut(&id) {
            job.finished = Some((Instant::now(), result.map_err(|error| error.to_string())));
        }
        service.jobs.prune();
        service.desktops().remove(id);
        service.codrives().forget(id);
        if let Err(error) = service.list().await {
            tracing::warn!(%error, computer = %id, "could not refresh the list after a disposable task");
        }
    });
}

async fn copy<F>(
    service: &Arc<ComputerService>,
    source: ComputerId,
    work: impl FnOnce(Arc<Computers>) -> F + Send + 'static,
) -> Result<Value, ComputerRefusal>
where
    F: Future<Output = Result<Option<Computer>, RegistryError>> + Send,
{
    let node = Arc::clone(service);
    service
        .mutate(move |computers| async move {
            let copy = work(computers).await?;
            node.desktops().remove(source);
            node.codrives().forget(source);
            Ok(match copy {
                Some(copy) => json!({"computer":ComputerView::from(&copy)}),
                None => json!({}),
            })
        })
        .await
}

pub(super) async fn apply(
    State(state): State<Arc<NodeState>>,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Json<Value>, ComputerRefusal> {
    let Json(body) = body?;
    Ok(Json(request(service(&state)?, body).await?))
}

pub(super) async fn request(
    service: &Arc<ComputerService>,
    body: Value,
) -> Result<Value, ComputerRefusal> {
    let action = versioned(body, PROTOCOL, WRONG_PROTOCOL)?;
    match action {
        Action::Clone(request) => {
            copy(service, request.source, move |computers| async move {
                computers.clone_computer(request).await.map(Some)
            })
            .await
        }
        Action::RetryClone { source, revision } => {
            copy(service, source, move |computers| async move {
                computers.retry_clone(source, revision).await.map(Some)
            })
            .await
        }
        Action::DiscardClone { source, revision } => {
            copy(service, source, move |computers| async move {
                computers.discard_clone(source, revision).await?;
                Ok(None)
            })
            .await
        }
        Action::Independent {
            name,
            template,
            version,
            size,
            home_gib,
            firewall,
        } => {
            service
                .mutate(move |computers| async move {
                    let computer = computers
                        .independent_from_template(
                            name, template, version, size, home_gib, firewall,
                        )
                        .await?;
                    Ok(json!({"computer":ComputerView::from(&computer)}))
                })
                .await
        }
        Action::Start(request) => {
            service
                .mutate(move |computers| async move {
                    let computer = computers
                        .new_disposable(request, USER_CREATOR, GENERAL)
                        .await?;
                    Ok(json!({"computer":ComputerView::from(&computer)}))
                })
                .await
        }
        Action::Run { request, command } => {
            if command
                .first()
                .is_none_or(|program| program.trim().is_empty())
                || command.iter().any(|arg| arg.contains('\0'))
            {
                return Err(ComputerRefusal::Request {
                    status: StatusCode::BAD_REQUEST,
                    message: EMPTY_COMMAND.to_owned(),
                });
            }
            let node = Arc::clone(service);
            service
                .mutate(move |computers| async move {
                    let task = computers
                        .run_once(request, USER_CREATOR, Command::Argv(command))
                        .await?;
                    let reply = json!({"computer":ComputerView::from(task.computer())});
                    supervise(node, computers, task);
                    Ok(reply)
                })
                .await
        }
        Action::Job { id } => service.jobs.status(id, false),
        Action::Cancel { id } => service.jobs.status(id, true),
        Action::Export {
            name,
            id,
            boot,
            path,
        } => {
            if !path.starts_with('/') || path.contains('\0') {
                return Err(ComputerRefusal::Request {
                    status: StatusCode::BAD_REQUEST,
                    message: "choose an absolute file path in the computer".to_owned(),
                });
            }
            let bytes = read_whole(service, &name, &path, Some(&id), Some(boot)).await?;
            Ok(json!({"data":STANDARD.encode(bytes)}))
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{Job, MAX_OUTPUT};

    const END: &[u8] = b"\x1b[31mdone\x1b[0m";

    #[test_case(MAX_OUTPUT - END.len(), false; "fits")]
    #[test_case(MAX_OUTPUT, true; "drops_prior_output")]
    #[test_case(MAX_OUTPUT * 2, true; "oversized_chunk")]
    fn task_output_keeps_a_bounded_tail_and_strips_control_sequences(
        bytes: usize,
        truncated: bool,
    ) {
        let mut job = Job::default();
        job.append(&vec![b'x'; bytes]);
        job.append(END);
        assert_eq!(job.output.len(), MAX_OUTPUT);
        let result = job.view();
        assert_eq!(result["truncated"], truncated);
        assert_eq!(result["offset"], bytes + END.len() - MAX_OUTPUT);
        assert!(result["output"].as_str().unwrap().ends_with("xdone"));
    }
}
