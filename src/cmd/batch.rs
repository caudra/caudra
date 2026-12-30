//! `caudra batch`: one structured call per row of a JSONL file, a few at a time per model, with
//! an output file that a later run continues.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{self, ExitCode};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use color_eyre::Result;
use color_eyre::eyre::{Context as _, bail, eyre};
use flume::{Receiver, Sender};
use futures_lite::future;
use indicatif::ProgressBar;
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use tempfile::NamedTempFile;
use tokio::runtime::Builder;
use tokio::signal::ctrl_c;

use caudra_agent::memory::compactor::Ledger;
use caudra_agent::speed::now_ms;
use caudra_agent::structured::{
    Answer, Caller, Effort, Outcome, Report, Request, Schema, Target, complete, parse_effort,
};
use caudra_agent::{AgentEvent, CancelToken, CancelTrigger, EventSender};
use caudra_config::spaces::SpaceContext;
use caudra_providers::{AgentError, CacheKey, Message, Role};
use caudra_storage::usage_ledger::LedgerPurpose;

use super::message::local_time;
use super::structured::{Context, account_notice, load_schema};
use crate::cli::{BatchArgs, Cli};
use crate::progress::{self, BAR_REFRESH};
use crate::setup::MODE_BATCH;

const NO_ROWS: &str = "holds no rows";
const EMPTY_ID: &str = "id is empty";
const LAST_MESSAGE: &str = "messages must end with a user message";
const NOT_AN_ANSWER: &str = "is not an answer of caudra batch, so nothing was changed";
/// How every line of an output file starts.
const ANSWER_START: &[u8] = br#"{"id":""#;
const IN_USE: &str = "another caudra batch is writing";
const STOPPING: &str =
    "Finishing the requests already sent. Press Ctrl+C again to quit without their answers.";
const RESUME_HINT: &str = "Run the same command again to send them.";
/// What a shell reports for a command that Ctrl+C ended.
const INTERRUPTED_EXIT: i32 = 130;
/// Shorter waits are retries that pass on their own and would only be noise.
const NOTED_WAIT_MS: u64 = 60_000;
const PROGRESS_TEMPLATE: &str = "  {spinner} [{bar:30}] {pos}/{len} {elapsed_precise} {msg}";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputRow {
    id: String,
    model: Option<String>,
    system: Option<String>,
    messages: Vec<InputMessage>,
    json_schema: Option<Value>,
    effort: Option<String>,
    temperature: Option<Number>,
    seed: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputMessage {
    role: Role,
    content: String,
}

/// What a row that names no value of its own gets.
struct Defaults {
    schema: Option<Arc<Schema>>,
    effort: Effort,
}

/// A checked row, ready to send.
struct Job {
    id: String,
    target: Target,
    request: Request,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RowOutcome {
    Ok,
    SchemaFailure,
    Refusal,
    Error,
}

impl RowOutcome {
    const ALL: [(Self, &str); 4] = [
        (Self::Ok, "ok"),
        (Self::SchemaFailure, "schema_failure"),
        (Self::Refusal, "refusal"),
        (Self::Error, "error"),
    ];
}

impl From<Outcome> for RowOutcome {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Ok => Self::Ok,
            Outcome::SchemaFailure => Self::SchemaFailure,
            Outcome::Refusal => Self::Refusal,
        }
    }
}

/// One line of the output file.
#[derive(Serialize)]
struct OutputRow {
    id: String,
    model: String,
    outcome: RowOutcome,
    /// How the answer falls short, or why there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(flatten)]
    report: Option<Report>,
}

/// What a later run needs of a line an earlier one wrote.
#[derive(Deserialize)]
struct WrittenRow {
    id: String,
    outcome: RowOutcome,
}

pub(super) fn run(args: BatchArgs, cli: &Cli) -> Result<ExitCode> {
    let schema = args.json_schema.as_deref().map(load_schema).transpose()?;
    let effort = args
        .effort
        .as_deref()
        .map(parse_effort)
        .transpose()
        .map_err(|error| eyre!("--effort: {error}"))?;
    let context = Context::start(cli, MODE_BATCH)?;
    let defaults = Defaults {
        schema,
        effort: effort.map_or(context.effort.clone(), Effort::Exact),
    };
    let input = BufReader::new(
        File::open(&args.input).wrap_err_with(|| format!("open {}", args.input.display()))?,
    );
    let mut default_model = None;
    let jobs = read_jobs(input, &defaults, &context.space, |spec| {
        let spec = match spec {
            Some(spec) => spec.to_owned(),
            None => default_model
                .get_or_insert_with(|| {
                    context
                        .default_model(cli.model.as_deref())
                        .map(|model| model.spec())
                        .map_err(|error| format!("{error:#}"))
                })
                .clone()?,
        };
        smol::block_on(Target::load(&spec, &context.policy, context.timeouts))
    })
    .wrap_err_with(|| args.input.display().to_string())?;

    let output = Output::open(&args.output)?;
    let run = Run::new(
        context.ledger.clone(),
        context.space.clone(),
        usize::from(args.concurrency),
        args.include_reasoning,
    );
    run.listen_for_interrupts()?;
    let tally = run.send(jobs, output)?;
    Ok(match tally.complete() {
        true => ExitCode::SUCCESS,
        false => ExitCode::FAILURE,
    })
}

/// Reads and checks every row, so a mistake in the last one costs nothing. `load` answers the
/// model a row names, or the default for `None`.
fn read_jobs(
    input: impl BufRead,
    defaults: &Defaults,
    space: &SpaceContext,
    mut load: impl FnMut(Option<&str>) -> Result<Target, String>,
) -> Result<Vec<Job>> {
    let mut jobs = Vec::new();
    let mut ids = HashMap::new();
    let mut targets = HashMap::new();
    let mut schemas = HashMap::new();
    for (number, line) in (1..).zip(input.lines()) {
        let line = line.wrap_err_with(|| format!("line {number}"))?;
        if line.trim().is_empty() {
            continue;
        }
        let row: InputRow =
            serde_json::from_str(&line).map_err(|error| eyre!("line {number}: {error}"))?;
        if let Some(first) = ids.insert(row.id.clone(), number) {
            bail!("line {number}: id {:?} is already on line {first}", row.id);
        }
        let job = job(row, defaults, space, &mut targets, &mut schemas, &mut load)
            .map_err(|error| eyre!("line {number}: {error}"))?;
        jobs.push(job);
    }
    if jobs.is_empty() {
        bail!(NO_ROWS);
    }
    Ok(jobs)
}

fn job(
    row: InputRow,
    defaults: &Defaults,
    space: &SpaceContext,
    targets: &mut HashMap<Option<String>, Target>,
    schemas: &mut HashMap<String, Arc<Schema>>,
    load: &mut impl FnMut(Option<&str>) -> Result<Target, String>,
) -> Result<Job, String> {
    if row.id.is_empty() {
        return Err(EMPTY_ID.to_owned());
    }
    if row
        .messages
        .last()
        .is_none_or(|message| message.role != Role::User)
    {
        return Err(LAST_MESSAGE.to_owned());
    }
    let target = match targets.get(&row.model) {
        Some(target) => target.clone(),
        None => {
            let target = load(row.model.as_deref())?;
            targets.insert(row.model, target.clone());
            target
        }
    };
    let schema = match row.json_schema {
        None => defaults.schema.clone(),
        Some(value) => {
            let text = value.to_string();
            Some(match schemas.get(&text) {
                Some(schema) => Arc::clone(schema),
                None => {
                    let schema = Schema::compile(value)
                        .map(Arc::new)
                        .map_err(|error| format!("json_schema: {error}"))?;
                    schemas.insert(text, Arc::clone(&schema));
                    schema
                }
            })
        }
    };
    let request = Request {
        system: row.system.unwrap_or_default(),
        messages: row
            .messages
            .into_iter()
            .map(|message| Message {
                role: message.role,
                ..Message::user(message.content)
            })
            .collect(),
        schema,
        effort: match row.effort {
            Some(level) => Effort::Exact(parse_effort(&level)?),
            None => defaults.effort.clone(),
        },
        temperature: row.temperature,
        seed: row.seed,
    };
    request.check(&target, space)?;
    Ok(Job {
        id: row.id,
        target,
        request,
    })
}

/// The output file, locked for as long as this run writes to it.
struct Output {
    file: File,
    /// The file this run replaced, whose lock keeps out a run that opened it before.
    _replaced: Option<File>,
    written: HashMap<String, RowOutcome>,
}

impl Output {
    /// Opens `path` to continue it: keeps every answer it holds, and drops the errors and the line
    /// a killed run left half written.
    fn open(path: &Path) -> Result<Self> {
        let shown = path.display();
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .wrap_err_with(|| format!("open {shown}"))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => bail!("{IN_USE} {shown}"),
            Err(TryLockError::Error(error)) => {
                return Err(error).wrap_err_with(|| format!("lock {shown}"));
            }
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .wrap_err_with(|| format!("read {shown}"))?;
        let mut kept = Vec::with_capacity(bytes.len());
        let mut written = HashMap::new();
        for (number, line) in (1..).zip(bytes.split_inclusive(|byte| *byte == b'\n')) {
            if line.trim_ascii().is_empty() {
                continue;
            }
            match serde_json::from_slice::<WrittenRow>(line) {
                Ok(row) if row.outcome == RowOutcome::Error || written.contains_key(&row.id) => {}
                Ok(row) => {
                    kept.extend_from_slice(line.trim_ascii_end());
                    kept.push(b'\n');
                    written.insert(row.id, row.outcome);
                }
                Err(error) if error.is_eof() && starts_an_answer(line) => {}
                Err(_) => bail!("{shown} line {number} {NOT_AN_ANSWER}"),
            }
        }
        if kept == bytes {
            return Ok(Self {
                file,
                _replaced: None,
                written,
            });
        }
        Ok(Self {
            file: replace(path, &file, &kept).wrap_err_with(|| format!("rewrite {shown}"))?,
            _replaced: Some(file),
            written,
        })
    }

    /// One write per line, so a killed run leaves at most the last one incomplete.
    fn append(&mut self, row: &OutputRow) -> Result<()> {
        let mut line = serde_json::to_vec(row)?;
        line.push(b'\n');
        self.file.write_all(&line).context("write the output file")
    }
}

/// Whether `line`, which a killed run may have cut short, is the start of an answer.
fn starts_an_answer(line: &[u8]) -> bool {
    !line.ends_with(b"\n") && (line.starts_with(ANSWER_START) || ANSWER_START.starts_with(line))
}

/// Swaps `path` for a locked file that holds `kept`, so a crash leaves the old one or the new
/// one.
fn replace(path: &Path, old: &File, kept: &[u8]) -> io::Result<File> {
    let path = fs::canonicalize(path)?;
    let directory = path.parent().map(PathBuf::from).unwrap_or_default();
    let (mut file, temporary) = NamedTempFile::new_in(directory)?.into_parts();
    file.set_permissions(old.metadata()?.permissions())?;
    file.lock()?;
    file.write_all(kept)?;
    file.sync_all()?;
    fs::rename(&temporary, &path)?;
    let _ = temporary.keep();
    file.seek(SeekFrom::End(0))?;
    Ok(file)
}

/// How the rows of the input stand.
struct Tally {
    counts: HashMap<RowOutcome, usize>,
    rows: usize,
}

impl Tally {
    fn count(&mut self, outcome: RowOutcome) {
        *self.counts.entry(outcome).or_default() += 1;
    }

    fn of(&self, outcome: RowOutcome) -> usize {
        self.counts.get(&outcome).copied().unwrap_or_default()
    }

    fn complete(&self) -> bool {
        self.of(RowOutcome::Ok) == self.rows
    }

    /// Rows a later run would send.
    fn unanswered(&self) -> usize {
        self.rows - self.counts.values().sum::<usize>() + self.of(RowOutcome::Error)
    }

    fn summary(&self) -> String {
        RowOutcome::ALL
            .into_iter()
            .map(|(outcome, name)| format!("{} {name}", self.of(outcome)))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// What every worker of a run shares.
struct Run {
    ledger: Ledger,
    space: SpaceContext,
    concurrency: usize,
    include_reasoning: bool,
    /// Ends once no further row may be sent.
    stopped: CancelToken,
    stop: Mutex<Option<CancelTrigger>>,
    /// Why the run cannot go on, when that is not the user's Ctrl+C.
    failure: Mutex<Option<String>>,
    bar: ProgressBar,
    /// What stderr said and until when that holds, since every worker meets the same spent account.
    noted: Mutex<HashMap<String, u64>>,
}

impl Run {
    fn new(
        ledger: Ledger,
        space: SpaceContext,
        concurrency: usize,
        include_reasoning: bool,
    ) -> Arc<Self> {
        let (stop, stopped) = CancelToken::new();
        Arc::new(Self {
            ledger,
            space,
            concurrency,
            include_reasoning,
            stopped,
            stop: Mutex::new(Some(stop)),
            failure: Mutex::default(),
            bar: ProgressBar::new_spinner().with_style(progress::style(PROGRESS_TEMPLATE)),
            noted: Mutex::default(),
        })
    }

    fn stop(&self) {
        self.stop.lock().unwrap().take();
    }

    fn fail(&self, reason: String) {
        self.failure.lock().unwrap().get_or_insert(reason);
        self.stop();
    }

    fn say(&self, line: &str) {
        self.bar.suspend(|| eprintln!("{line}"));
    }

    /// Says `line` unless a line about `subject` still holds.
    fn note(&self, subject: &str, until_ms: u64, line: &str) {
        let mut noted = self.noted.lock().unwrap();
        if noted.get(subject).is_none_or(|until| *until <= now_ms()) {
            noted.insert(subject.to_owned(), until_ms);
            self.say(line);
        }
    }

    /// The first Ctrl+C lets the requests already sent finish, the second ends the process.
    fn listen_for_interrupts(self: &Arc<Self>) -> Result<()> {
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .context("listen for Ctrl+C")?;
        let run = Arc::clone(self);
        thread::spawn(move || {
            runtime.block_on(async {
                if ctrl_c().await.is_err() {
                    return;
                }
                run.say(STOPPING);
                run.stop();
                if ctrl_c().await.is_ok() {
                    process::exit(INTERRUPTED_EXIT);
                }
            });
        });
        Ok(())
    }

    /// Sends every row `output` has no answer to, and writes the answers as they come.
    fn send(self: &Arc<Self>, jobs: Vec<Job>, mut output: Output) -> Result<Tally> {
        let mut tally = Tally {
            counts: HashMap::new(),
            rows: jobs.len(),
        };
        let mut queues: HashMap<String, Vec<Job>> = HashMap::new();
        for job in jobs {
            match output.written.get(&job.id) {
                Some(outcome) => tally.count(*outcome),
                None => queues.entry(job.target.model.spec()).or_default().push(job),
            }
        }
        let pending: usize = queues.values().map(Vec::len).sum();
        self.say(&format!(
            "{} rows, {} already answered, {pending} to send",
            tally.rows,
            tally.rows - pending
        ));
        self.bar.set_length(pending as u64);
        self.bar.enable_steady_tick(BAR_REFRESH);

        let (answers, answered) = flume::unbounded();
        for (spec, jobs) in queues {
            let lanes = self.concurrency.min(jobs.len());
            let (queue, waiting) = flume::unbounded();
            for job in jobs {
                let _ = queue.send(job);
            }
            for lane in 0..lanes {
                let key = CacheKey::structured(&format!("{spec}/{lane}"));
                smol::spawn(Arc::clone(self).work(waiting.clone(), key, answers.clone())).detach();
            }
        }
        drop(answers);
        let written: Result<()> = smol::block_on(async {
            while let Ok(row) = answered.recv_async().await {
                output.append(&row)?;
                tally.count(row.outcome);
                self.bar.inc(1);
                self.bar.set_message(tally.summary());
            }
            Ok(())
        });
        self.bar.finish_and_clear();
        eprintln!("{}", tally.summary());
        written?;
        if let Some(failure) = self.failure.lock().unwrap().take() {
            bail!(failure);
        }
        let unanswered = tally.unanswered();
        if unanswered > 0 {
            eprintln!("{unanswered} rows have no answer. {RESUME_HINT}");
        }
        Ok(tally)
    }

    /// Sends one row after another until none is left or the run stops.
    async fn work(
        self: Arc<Self>,
        waiting: Receiver<Job>,
        key: CacheKey,
        answers: Sender<OutputRow>,
    ) {
        while !self.stopped.is_cancelled()
            && let Ok(job) = waiting.try_recv()
        {
            let row = match self.ask(&job, &key).await {
                Ok(answer) => OutputRow {
                    model: job.target.model.spec(),
                    outcome: answer.outcome.into(),
                    error: answer.shortfall(),
                    report: Some(Report::of(
                        answer,
                        job.request.schema.is_some(),
                        self.include_reasoning,
                    )),
                    id: job.id,
                },
                Err(AgentError::Cancelled) => return,
                // Every row was checked before the first was sent, so these are about the account or
                // the space.
                Err(error)
                    if error.is_auth_error()
                        || matches!(error, AgentError::Config { .. } | AgentError::Refused(_)) =>
                {
                    return self.fail(error.user_message());
                }
                Err(error) => OutputRow {
                    model: job.target.model.spec(),
                    outcome: RowOutcome::Error,
                    error: Some(error.user_message()),
                    report: None,
                    id: job.id,
                },
            };
            if answers.send(row).is_err() {
                return;
            }
        }
    }

    /// Sends `job`, and gives it up when the run stops while it only waits to be sent again.
    async fn ask(&self, job: &Job, key: &CacheKey) -> Result<Answer, AgentError> {
        let (events, seen) = flume::unbounded();
        let progress = EventSender::new(events, 0);
        let (give_up, cancel) = CancelToken::new();
        let watch = async {
            let mut resumes = Instant::now();
            let mut stopping = false;
            loop {
                let event = async { seen.recv_async().await.ok() };
                let event = match stopping {
                    true => event.await,
                    false => {
                        future::or(event, async {
                            self.stopped.cancelled().await;
                            None
                        })
                        .await
                    }
                };
                stopping |= self.stopped.is_cancelled();
                if let Some(envelope) = event {
                    resumes = self.watch(job, &envelope.event, resumes);
                }
                if stopping && resumes > Instant::now() {
                    drop(give_up);
                    return future::pending().await;
                }
            }
        };
        future::or(
            complete(
                &job.target,
                &job.request,
                Caller {
                    cache_key: key,
                    purpose: LedgerPurpose::Structured,
                    space: &self.space,
                    ledger: Some(&self.ledger),
                    progress: Some(&progress),
                    cancel: &cancel,
                },
            ),
            watch,
        )
        .await
    }

    /// Says what holds a request up, and answers when it goes out again.
    fn watch(&self, job: &Job, event: &AgentEvent, resumes: Instant) -> Instant {
        if let Some(notice) = account_notice(event) {
            let soon = now_ms() + NOTED_WAIT_MS;
            match event {
                AgentEvent::ProviderAccountExhausted(spent) => {
                    self.note(&spent.provider, spent.until_ms.unwrap_or(soon), &notice);
                }
                _ => self.note(&notice, soon, &notice),
            }
        }
        let AgentEvent::Retry {
            message, delay_ms, ..
        } = event
        else {
            return resumes;
        };
        if *delay_ms >= NOTED_WAIT_MS {
            let model = &job.target.model;
            let until = now_ms() + delay_ms;
            self.note(
                &model.provider,
                until,
                &format!(
                    "{}: {message}; waiting until {}",
                    model.spec(),
                    local_time(until)
                ),
            );
        }
        Instant::now() + Duration::from_millis(*delay_ms)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Once;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use caudra_providers::provider::{BoxFuture, Provider};
    use caudra_providers::timing::timed_for_tests;
    use caudra_providers::{
        ContentBlock, Model, ModelInfo, ProviderEvent, RequestOptions, StopReason, StreamResponse,
    };
    use caudra_storage::StateDir;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::limits::Limits;
    use caudra_storage::spaces::{GENERAL, Space};
    use caudra_storage::usage_ledger::UsageLedger;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const PROVIDER: &str = "anthropic";
    const HAIKU: &str = "anthropic/claude-haiku-5-5";
    const OPUS: &str = "anthropic/claude-opus-5-6";
    const UNKNOWN_MODEL: &str = "no such model";
    const REFUSAL: &str = "seeds are refused";
    const NEW_CALL_REFUSAL: &str = "the account for a new call refuses temperature";
    const SIGN_IN: &str = "sign in again";
    const ANSWER: &str = r#"{"label":"good"}"#;
    const ROWS: usize = 200;
    const CONCURRENCY: usize = 8;
    const SHORT_WAIT: Duration = Duration::from_millis(20);
    const LONG_WAIT: Duration = Duration::from_secs(3_600);
    const TOO_MANY: u16 = 429;
    const UNAUTHORIZED: u16 = 401;
    const BAD_REQUEST: u16 = 400;

    type Answers = Box<dyn Fn(usize) -> Result<&'static str, AgentError> + Send + Sync>;

    /// Answers each call by its number, counting how many run at once.
    struct FakeProvider {
        answers: Answers,
        calls: AtomicUsize,
        running: AtomicUsize,
        peak: AtomicUsize,
    }

    impl FakeProvider {
        fn new(
            answers: impl Fn(usize) -> Result<&'static str, AgentError> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                answers: Box::new(answers),
                calls: AtomicUsize::new(0),
                running: AtomicUsize::new(0),
                peak: AtomicUsize::new(0),
            })
        }
    }

    impl Provider for FakeProvider {
        fn stream_message<'a>(
            &'a self,
            _: &'a Model,
            _: &'a [Message],
            _: &'a str,
            _: &'a Value,
            _: &'a Sender<ProviderEvent>,
            _: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                let running = self.running.fetch_add(1, Ordering::SeqCst) + 1;
                self.peak.fetch_max(running, Ordering::SeqCst);
                future::yield_now().await;
                let answer = (self.answers)(self.calls.fetch_add(1, Ordering::SeqCst));
                self.running.fetch_sub(1, Ordering::SeqCst);
                Ok(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![ContentBlock::Text {
                            text: answer?.into(),
                        }],
                        ..Message::default()
                    },
                    stop_reason: Some(StopReason::EndTurn),
                    ..StreamResponse::default()
                })
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn refuses(&self, _: &Model, opts: &RequestOptions) -> Option<String> {
            opts.seed().map(|_| REFUSAL.to_owned())
        }

        fn refuses_new_call(&self, model: &Model, opts: &RequestOptions) -> Option<String> {
            if opts.temperature().is_some() {
                return Some(NEW_CALL_REFUSAL.to_owned());
            }
            self.refuses(model, opts)
        }
    }

    fn failing(status: u16, retry_after: Option<Duration>) -> AgentError {
        AgentError::Api {
            status,
            message: SIGN_IN.into(),
            retry_after,
        }
    }

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": { "label": { "type": "string" } },
            "required": ["label"],
        })
    }

    fn limits(limits: Value) -> Limits {
        serde_json::from_value(limits).unwrap()
    }

    fn defaults() -> Defaults {
        Defaults {
            schema: Some(Arc::new(Schema::compile(schema()).unwrap())),
            effort: Effort::default(),
        }
    }

    fn row(id: usize) -> String {
        json!({ "id": id.to_string(), "messages": [{ "role": "user", "content": "Judge." }] })
            .to_string()
    }

    fn read(input: &str, provider: &Arc<FakeProvider>) -> Result<Vec<Job>> {
        read_jobs(
            input.as_bytes(),
            &defaults(),
            &SpaceContext::detached(),
            |spec| {
                let model = Model::from_spec(spec.unwrap_or(HAIKU))
                    .map_err(|_| UNKNOWN_MODEL.to_owned())?;
                Ok(Target {
                    provider: Arc::clone(provider) as Arc<dyn Provider>,
                    model: Arc::new(model),
                })
            },
        )
    }

    fn jobs(rows: usize, provider: &Arc<FakeProvider>) -> Vec<Job> {
        let input: Vec<String> = (0..rows).map(row).collect();
        read(&input.join("\n"), provider).unwrap()
    }

    struct Fixture {
        temp: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                temp: TempDir::new().unwrap(),
            }
        }

        fn path(&self) -> PathBuf {
            self.temp.path().join("output.jsonl")
        }

        fn ledger(&self) -> Ledger {
            Ledger {
                state: StateDir::from_path(self.temp.path().join("state")),
                cwd: "/project".into(),
            }
        }

        fn run(&self) -> Arc<Run> {
            Run::new(self.ledger(), SpaceContext::detached(), CONCURRENCY, false)
        }

        fn send(&self, run: &Arc<Run>, jobs: Vec<Job>) -> Result<Tally> {
            run.send(jobs, Output::open(&self.path())?)
        }

        fn rows(&self) -> Vec<Value> {
            fs::read_to_string(self.path())
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }
    }

    #[test_case(json!({ "id": "", "messages": [{ "role": "user", "content": "a" }] }), EMPTY_ID ; "empty_id")]
    #[test_case(json!({ "messages": [{ "role": "user", "content": "a" }] }), "missing field `id`" ; "no_id")]
    #[test_case(json!({ "id": "a", "messages": [] }), LAST_MESSAGE ; "no_messages")]
    #[test_case(json!({ "id": "a", "messages": [{ "role": "assistant", "content": "a" }] }), LAST_MESSAGE ; "ends_with_the_assistant")]
    #[test_case(json!({ "id": "a", "messages": [{ "role": "user", "content": "a" }], "top_p": 1 }), "unknown field `top_p`" ; "unknown_field")]
    #[test_case(json!({ "id": "a", "messages": [{ "role": "user", "content": "a" }], "model": "none" }), UNKNOWN_MODEL ; "unknown_model")]
    #[test_case(json!({ "id": "a", "messages": [{ "role": "user", "content": "a" }], "effort": "extreme" }), "extreme is not an effort level" ; "unknown_effort")]
    #[test_case(json!({ "id": "a", "messages": [{ "role": "user", "content": "a" }], "model": OPUS, "effort": "none" }), "does not take effort none" ; "effort_the_model_lacks")]
    #[test_case(json!({ "id": "a", "messages": [{ "role": "user", "content": "a" }], "json_schema": { "type": "array" } }), "root must have type object" ; "schema_without_an_object")]
    #[test_case(json!({ "id": "a", "messages": [{ "role": "user", "content": "a" }], "seed": 1 }), REFUSAL ; "control_the_provider_lacks")]
    #[test_case(json!({ "id": "a", "messages": [{ "role": "user", "content": "a" }], "temperature": 0 }), NEW_CALL_REFUSAL ; "control_only_another_account_takes")]
    #[test_case(json!({ "id": "0", "messages": [{ "role": "user", "content": "a" }] }), "already on line 1" ; "id_used_before")]
    fn a_bad_row_names_its_line(bad: Value, reason: &str) {
        let provider = FakeProvider::new(|_| Ok(ANSWER));
        let input = format!("{}\n\n{bad}\n", row(0));

        let error = read(&input, &provider).err().unwrap().to_string();

        assert!(error.starts_with("line 3: "), "{error}");
        assert!(error.contains(reason), "{error}");
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_stopped_run_continues_without_asking_twice() {
        let fixture = Fixture::new();
        let run = fixture.run();
        let stopping = Arc::clone(&run);
        let first = FakeProvider::new(move |call| {
            if call == ROWS / 2 {
                stopping.stop();
            }
            Ok(ANSWER)
        });
        let tally = fixture.send(&run, jobs(ROWS, &first)).unwrap();
        let sent = first.calls.load(Ordering::SeqCst);
        assert_eq!(tally.of(RowOutcome::Ok), sent);
        assert!(sent > ROWS / 2 && sent <= ROWS / 2 + CONCURRENCY, "{sent}");
        assert!(!tally.complete());
        assert!(first.peak.load(Ordering::SeqCst) <= CONCURRENCY);

        let second = FakeProvider::new(|_| Ok(ANSWER));
        let tally = fixture.send(&fixture.run(), jobs(ROWS, &second)).unwrap();

        assert!(tally.complete());
        assert_eq!(second.calls.load(Ordering::SeqCst), ROWS - sent);
        let rows = fixture.rows();
        assert_eq!(rows.len(), ROWS);
        let ids: BTreeSet<_> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
        assert_eq!(ids.len(), ROWS);
        assert!(
            rows.iter()
                .all(|row| row["structured_output"] == json!({ "label": "good" }))
        );
        let recorded: u64 = UsageLedger::open(&fixture.ledger().state)
            .unwrap()
            .buckets(None)
            .unwrap()
            .iter()
            .map(|bucket| {
                assert_eq!(bucket.purpose, LedgerPurpose::Structured.storage_name());
                bucket.priced_turns + bucket.unpriced_turns
            })
            .sum();
        assert_eq!(recorded, ROWS as u64);
    }

    #[test]
    fn a_spent_quota_pauses_the_run_and_fails_no_row() {
        let fixture = Fixture::new();
        let provider = FakeProvider::new(|call| match call {
            0..CONCURRENCY => Err(failing(TOO_MANY, Some(SHORT_WAIT))),
            _ => Ok(ANSWER),
        });
        let tally = fixture
            .send(&fixture.run(), jobs(2 * CONCURRENCY, &provider))
            .unwrap();
        assert!(tally.complete());
        assert_eq!(fixture.rows().len(), 2 * CONCURRENCY);
    }

    #[test]
    fn a_run_stopped_while_the_quota_is_spent_ends_at_once() {
        let fixture = Fixture::new();
        let run = fixture.run();
        let stopping = Arc::clone(&run);
        let provider = FakeProvider::new(move |call| {
            if call + 1 == CONCURRENCY {
                stopping.stop();
            }
            Err(failing(TOO_MANY, Some(LONG_WAIT)))
        });
        let tally = fixture
            .send(&run, jobs(2 * CONCURRENCY, &provider))
            .unwrap();
        assert_eq!(tally.unanswered(), 2 * CONCURRENCY);
        assert!(fixture.rows().is_empty());
    }

    #[test]
    fn a_refused_sign_in_stops_the_run_without_error_rows() {
        let fixture = Fixture::new();
        let provider = FakeProvider::new(|_| Err(failing(UNAUTHORIZED, None)));
        let error = fixture
            .send(&fixture.run(), jobs(ROWS, &provider))
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            failing(UNAUTHORIZED, None).user_message()
        );
        assert!(provider.calls.load(Ordering::SeqCst) <= CONCURRENCY);
        assert!(fixture.rows().is_empty());
    }

    /// The first request changes the space, and those already under way still get their answers.
    #[test_case(|space| space.paused = true ; "a_paused_space")]
    #[test_case(|space| space.limits = limits(json!({ "budget": { "tokens": 1, "per": "day" } })) ; "a_budget_it_spends")]
    #[test_case(|space| space.limits = limits(json!({ "models": { "chat": { "except": [HAIKU] } } })) ; "a_model_it_blocks")]
    fn a_run_its_space_refuses_stops_and_says_why(change: fn(&mut Space)) {
        let fixture = Fixture::new();
        let state = fixture.ledger().state;
        let space = SpaceContext::enter(&state, None, GENERAL).unwrap();
        let changed = Once::new();
        let provider = FakeProvider::new(move |_| {
            changed.call_once(|| {
                let database = SessionDatabase::open_state(&state).unwrap();
                database.spaces().changed(GENERAL, change);
            });
            Ok(ANSWER)
        });
        let provider = Box::new(Arc::into_inner(provider).unwrap());
        let gated = Arc::<dyn Provider>::from(timed_for_tests(PROVIDER, provider));
        let mut jobs = jobs(ROWS, &FakeProvider::new(|_| Ok(ANSWER)));
        for job in &mut jobs {
            job.target.provider = Arc::clone(&gated);
        }
        let run = Run::new(fixture.ledger(), space.clone(), CONCURRENCY, false);

        let error = fixture.send(&run, jobs).err().unwrap().to_string();

        assert!(space.refusal_in(&error).is_some(), "{error}");
        let rows = fixture.rows();
        assert!((1..=CONCURRENCY).contains(&rows.len()), "{}", rows.len());
        assert!(rows.iter().all(|row| row["outcome"] == "ok"));
    }

    #[test]
    fn a_failed_row_is_sent_again_and_a_mismatch_is_kept() {
        let fixture = Fixture::new();
        let provider = FakeProvider::new(|call| match call {
            0 => Err(failing(BAD_REQUEST, None)),
            1 => Ok("Looks good."),
            _ => Ok(ANSWER),
        });
        let tally = fixture.send(&fixture.run(), jobs(3, &provider)).unwrap();
        assert_eq!(tally.of(RowOutcome::Error), 1);
        assert_eq!(tally.of(RowOutcome::SchemaFailure), 1);
        assert_eq!(tally.unanswered(), 1);

        let tally = fixture.send(&fixture.run(), jobs(3, &provider)).unwrap();
        assert_eq!(provider.calls.load(Ordering::SeqCst), 4);
        assert_eq!(tally.of(RowOutcome::Ok), 2);
        assert_eq!(tally.unanswered(), 0);
        assert!(!tally.complete());
        assert_eq!(fixture.rows().len(), 3);
    }

    fn written(id: &str, outcome: &str) -> String {
        format!("{}\n", json!({ "id": id, "outcome": outcome }))
    }

    #[test_case(written("a", "ok"), &["a"] ; "nothing_to_repair")]
    #[test_case(written("a", "ok") + r#"{"id":"b","outc"#, &["a"] ; "torn_last_line")]
    #[test_case(written("a", "ok") + r#"{"i"#, &["a"] ; "torn_in_its_first_key")]
    #[test_case(written("a", "ok") + written("b", "refusal").trim_end(), &["a", "b"] ; "no_last_newline")]
    #[test_case(written("a", "error") + &written("b", "schema_failure"), &["b"] ; "errors_go")]
    #[test_case(written("a", "ok") + &written("a", "ok"), &["a"] ; "each_id_once")]
    #[test_case(String::new(), &[] ; "empty")]
    fn an_output_file_is_continued(before: String, kept: &[&str]) {
        let fixture = Fixture::new();
        fs::write(fixture.path(), before).unwrap();

        let mut output = Output::open(&fixture.path()).unwrap();
        assert_eq!(
            output.written.keys().cloned().collect::<BTreeSet<_>>(),
            kept.iter().map(ToString::to_string).collect()
        );
        output
            .append(&OutputRow {
                id: "z".into(),
                model: HAIKU.into(),
                outcome: RowOutcome::Ok,
                error: None,
                report: None,
            })
            .unwrap();
        let ids: Vec<_> = fixture
            .rows()
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(ids, [kept, &["z"]].concat());
    }

    #[test_case(format!("{}{}\n{}", written("a", "ok"), row(1), written("b", "ok")), 2 ; "a_row_of_the_input_between_answers")]
    #[test_case(row(1).to_string(), 1 ; "an_input_of_one_row_without_a_last_newline")]
    #[test_case("notes".to_owned(), 1 ; "text_without_a_last_newline")]
    #[test_case(r#"{"name": "#.to_owned(), 1 ; "other_json_cut_short")]
    fn a_file_batch_did_not_write_is_left_alone(before: String, line: usize) {
        let fixture = Fixture::new();
        fs::write(fixture.path(), &before).unwrap();
        let error = Output::open(&fixture.path()).err().unwrap().to_string();
        assert!(error.contains(&format!("line {line} ")), "{error}");
        assert_eq!(fs::read_to_string(fixture.path()).unwrap(), before);
    }

    #[test_case(written("a", "ok") ; "as_opened")]
    #[test_case(written("a", "error") ; "as_rewritten")]
    fn one_run_writes_at_a_time(before: String) {
        let fixture = Fixture::new();
        fs::write(fixture.path(), before).unwrap();
        let _output = Output::open(&fixture.path()).unwrap();
        let error = Output::open(&fixture.path()).err().unwrap().to_string();
        assert!(error.starts_with(IN_USE), "{error}");
    }
}
