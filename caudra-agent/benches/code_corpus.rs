//! Times the code corpus: the type checker's cold load, then for each snippet a check and strip
//! on the warm checker, a whole run with its check, and a resume that replays every call but the
//! last, which was in flight when its first attempt stopped.

use std::sync::Arc;
use std::time::Instant;

use caudra_agent::StoredSession;
use caudra_agent::cancel::CancelToken;
use caudra_agent::code::js::JsRunner;
use caudra_agent::code::runner::{
    ErrorCode, ReplLease, ReplSlot, RunRecord, ScriptCall, ScriptError, ScriptErrorKind,
    ScriptHost, ScriptInvocation, ScriptOutcome, ScriptReply, ScriptResume, ScriptRun,
    ScriptRunner,
};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::SessionDatabase;
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use futures_lite::future;
use tempfile::TempDir;
use workcell_js_runtime::{Checker, Phase, PhaseSink};

#[path = "../src/code/js/corpus/host.rs"]
mod host;

use self::host::{CORPUS, CorpusHost, Dispatches, Hang};

const MODEL: &str = "bench/model";
const CWD: &str = "/project";
const TOOL_USE_ID: &str = "bench";

/// A saved session to keep crashed runs in.
struct Stored {
    _temp: TempDir,
    state_dir: StateDir,
    session: SessionId,
}

impl Stored {
    fn new() -> Self {
        let temp = TempDir::new().expect("a temporary directory");
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = StoredSession::new(MODEL, CWD);
        session.save(&state_dir).expect("the session saves");
        Self {
            _temp: temp,
            state_dir,
            session: session.id,
        }
    }

    fn record(&self) -> RunRecord {
        RunRecord {
            state_dir: self.state_dir.clone(),
            session_id: self.session,
            tool_use_id: TOOL_USE_ID.to_owned(),
            conversation: vec![TOOL_USE_ID.to_owned()],
        }
    }
}

async fn run(code: &str, host: Arc<CorpusHost>, record: Option<RunRecord>) -> ScriptOutcome {
    let slot = ReplSlot::shared(false);
    JsRunner::default()
        .run(ScriptRun {
            code: code.to_owned(),
            host,
            state: ReplLease::acquire(&slot).await,
            cancel: CancelToken::none(),
            reset: true,
            timeout: None,
            record,
        })
        .await
}

/// How many calls a run of `code` makes.
fn calls(code: &str) -> usize {
    let dispatches = Dispatches::default();
    smol::block_on(run(code, CorpusHost::new(dispatches.clone(), None), None));
    dispatches.lock().expect("the dispatch log").len()
}

/// Stops a stored run of `code` once its call `last` is in flight, as a crash would, and returns
/// the run's id.
fn crashed(code: &str, stored: &Stored, last: usize) -> String {
    let (reached, hung) = flume::unbounded();
    let host = CorpusHost::new(Dispatches::default(), Some(Hang { at: last, reached }));
    let stopped = smol::block_on(future::or(
        async { Some(run(code, host, Some(stored.record())).await) },
        async {
            hung.recv_async().await.expect("the call hangs");
            None
        },
    ));
    assert!(stopped.is_none(), "the run finished before its last call");
    let database = SessionDatabase::open(&stored.state_dir).expect("the session database");
    let [run] = database
        .running_script_runs(stored.session)
        .expect("the running runs")
        .try_into()
        .expect("one run left running");
    run.run_id
}

fn corpus(criterion: &mut Criterion) {
    let progress: Arc<dyn PhaseSink> = Arc::new(|_: Phase| {});
    let declarations = CorpusHost::new(Dispatches::default(), None).declarations();
    let (_, first) = CORPUS[0];
    let cold = Instant::now();
    let checker = Checker::new().expect("the checker loads");
    checker
        .check_and_strip(&declarations, first, &progress)
        .expect("the snippet checks");
    println!("cold checker load and first check: {:?}", cold.elapsed());

    let stored = Stored::new();
    for (name, code) in CORPUS {
        criterion.bench_function(&format!("check/{name}"), |bench| {
            bench.iter(|| checker.check_and_strip(&declarations, code, &progress));
        });
        criterion.bench_function(&format!("run/{name}"), |bench| {
            bench.iter(|| {
                smol::block_on(run(
                    code,
                    CorpusHost::new(Dispatches::default(), None),
                    None,
                ))
            });
        });
        let last = calls(code) - 1;
        criterion.bench_function(&format!("replay/{name}"), |bench| {
            bench.iter_batched(
                || crashed(code, &stored, last),
                |run_id| {
                    smol::block_on(JsRunner::default().resume(ScriptResume {
                        state_dir: stored.state_dir.clone(),
                        run_id,
                        code: code.to_owned(),
                        host: CorpusHost::new(Dispatches::default(), None),
                        cancel: CancelToken::none(),
                    }))
                },
                BatchSize::PerIteration,
            );
        });
    }
}

criterion_group!(benches, corpus);
criterion_main!(benches);
