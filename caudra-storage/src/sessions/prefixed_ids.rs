use std::collections::HashMap;
#[cfg(test)]
use std::env;
use std::path::{Component, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use flume::{Receiver, Sender};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, Transaction, params, params_from_iter};
use serde_json::Value;
use tracing::info;
use zstd::bulk::Compressor;

use crate::StorageError;
use crate::id::{self, IdKind, SlugKind, canonical};

use super::{PAYLOAD_COMPRESSION_LEVEL, SessionError, decompress_payload, from_i64};
use crate::sessions::progress::{MIGRATION, MigrationEvent};

#[path = "prefixed_id_files.rs"]
mod files;

pub(super) use files::finish as finish_files;

pub(super) const VERSION: i64 = 56;
pub(super) const PENDING_KEY: &str = "migration.prefixed_ids.pending";
const BATCH_ROWS: usize = 128;
const BATCH_BYTES: usize = 4 * 1024 * 1024;
const MAX_WORKERS: usize = 8;
const MIN_ROWS_PER_WORKER: usize = 16;
const MIGRATION_CACHE_KIB: i64 = -64 * 1024;
const FIELD: &str = "prefixed id migration";
const WORKER_PANICKED: &str = "id migration worker panicked";
const OUTPUT_VARIANTS: [&str; 4] = ["\"Tasks\"", "\"WorkflowRun\"", "\"Peers\"", "\"Batch\""];
#[cfg(test)]
const BENCHMARK_ENV: &str = "CAUDRA_PREFIXED_IDS_BENCHMARK_COPY";
const SESSION: Kind = Kind::Uuid(id::Session::PREFIX);
const ITEM: Kind = Kind::Uuid(id::Item::PREFIX);
const MESSAGE: Kind = Kind::Uuid(id::Message::PREFIX);
const INVOCATION: Kind = Kind::Uuid(id::Invocation::PREFIX);
const FIRING: Kind = Kind::Uuid(id::Firing::PREFIX);
const TASK: Kind = Kind::Slug(id::Task::PREFIX);
const OUTPUT: Kind = Kind::Slug(id::Output::PREFIX);
const PEER: Kind = Kind::Slug(id::PeerMessage::PREFIX);
const RUN: Kind = Kind::Run;
const HISTORY: &[Rule] = &[
    ("id", ITEM),
    ("parent_id", ITEM),
    ("supersedes", ITEM),
    ("stands_for", ITEM),
    ("group_id", MESSAGE),
    ("task_event/task_id", TASK),
    ("task_event/invocation_id", INVOCATION),
    ("task_event/event_id", Kind::Uuid(id::Event::PREFIX)),
    ("workflow_event/run_id", RUN),
    ("automation_event/fire_id", FIRING),
    ("peer_event/message_id", PEER),
    ("peer_event/sender_session", SESSION),
    ("peer_event/reply_to", PEER),
    ("output_ref/id", OUTPUT),
    ("retained_output_refs/*/id", OUTPUT),
    ("retained_subagent_ids/*", TASK),
    ("caudra_identity/id", MESSAGE),
    (
        "caudra_identity/generation",
        Kind::Uuid(id::Generation::PREFIX),
    ),
    ("peer_event/reply_target", Kind::Route),
];
const BACKGROUND: &[Rule] = &[
    ("task_id", TASK),
    ("invocation_id", INVOCATION),
    ("owner/invocation_id", INVOCATION),
    ("events/*/event_id", Kind::Uuid(id::Event::PREFIX)),
    ("output_ref/id", OUTPUT),
    ("request/task_id", TASK),
    ("request/parent_task_id", TASK),
    ("request/workflow/run_id", RUN),
    ("request/workflow_run_id", RUN),
    ("request/owner_task_id", TASK),
    ("request/restart_continuation/invocation_id", INVOCATION),
    ("request/human_continuation/invocation_id", INVOCATION),
    ("outcome/task_id", TASK),
];
const RULES: &[Rule] = &[
    ("*/id", Kind::Uuid(id::Rule::PREFIX)),
    ("*/replaces/record_id", Kind::Uuid(id::Rule::PREFIX)),
    ("*/replaces/owner/Conversation", SESSION),
];
const METADATA: &[Rule] = &[
    ("history_head", ITEM),
    ("pending_revert/original_head", ITEM),
    ("pending_revert/target_head", ITEM),
    ("activity/last_user_group", MESSAGE),
    ("unrecorded/*/at", ITEM),
    ("record_coverage/since", ITEM),
    ("unsent_subagent_messages/#", TASK),
];
const SHELL: &[Rule] = &[
    ("execution_id", Kind::Uuid(id::Execution::PREFIX)),
    ("owner/job/invocation_id", INVOCATION),
    ("owner/task_id", TASK),
    ("owner/workflow/run_id", RUN),
];
const AUTOMATION_EVENT: &[Rule] = &[
    ("fire_id", FIRING),
    ("session/id", SESSION),
    ("started_by/fire_id", FIRING),
    ("started_by/message_id", Kind::PeerKey),
    ("message_id", Kind::PeerKey),
    ("reply_to", Kind::PeerKey),
    ("run_id", RUN),
    ("scratch_dir", Kind::ScratchPath),
];
const TASK_CARD: &[Rule] = &[
    ("task_id", TASK),
    ("invocation_id", INVOCATION),
    ("owner/invocation_id", INVOCATION),
    ("output_ref/id", OUTPUT),
];
const WORKFLOW_CARD: &[Rule] = &[
    ("run_id", RUN),
    ("roster/*/agent_id", TASK),
    ("roster/*/task_id", TASK),
    ("scratch_path", Kind::ScratchPath),
];
const PERMISSION_RECEIPT: &[Rule] = &[
    ("operation_id", Kind::Uuid(id::Operation::PREFIX)),
    ("revisions/*/owner/Conversation", SESSION),
];

// Paths are relative to a particular serializer, never a recursive search for names like `id`.
// `*` visits array elements; `#` renames map keys. Opaque script state, tool inputs/results,
// provider call ids, prose, hashes and Workcell identifiers are not ID namespaces.
type Rule = (&'static str, Kind);

#[derive(Clone)]
enum Kind {
    Uuid(&'static str),
    Slug(&'static str),
    Run,
    Origin,
    Route,
    PeerKey,
    WorkflowKey,
    AdmissionKey,
    ScratchPath,
}

impl Kind {
    fn rewrite(&self, value: &str) -> Option<String> {
        let rewritten = match self {
            Self::Uuid(prefix) => canonical(prefix, value).ok()?,
            Self::Run => canonical(id::ScriptRun::PREFIX, value)
                .ok()
                .or_else(|| slug("run", value))?,
            Self::Slug(prefix) => slug(prefix, value)?,
            Self::Origin => format!(
                "session:{}",
                canonical(id::Session::PREFIX, value.strip_prefix("session:")?).ok()?
            ),
            Self::Route => route(value)?,
            Self::PeerKey => {
                if let Some((sender, message)) = value.rsplit_once(':') {
                    format!("{}:{}", route(sender)?, slug("pmsg", message)?)
                } else {
                    slug("pmsg", value)?
                }
            }
            Self::WorkflowKey => {
                let (run, epoch) = value.rsplit_once(':')?;
                epoch.parse::<u64>().ok()?;
                format!(
                    "{}:{epoch}",
                    RUN.rewrite(run).unwrap_or_else(|| run.to_owned())
                )
            }
            Self::AdmissionKey => {
                let (admission, key) = value.split_once(':')?;
                format!(
                    "{admission}:{}",
                    Kind::PeerKey.rewrite(key).unwrap_or_else(|| key.to_owned())
                )
            }
            Self::ScratchPath => scratch_path(value)?,
        };
        (rewritten != value).then_some(rewritten)
    }
}

fn scratch_path(value: &str) -> Option<String> {
    let original = PathBuf::from(value);
    let mut rewritten = PathBuf::new();
    let mut next = None;
    let mut changed = false;
    for component in original.components() {
        match (next.take(), component) {
            (Some(kind), Component::Normal(name)) => {
                let name = name.to_str()?;
                if matches!(kind, Kind::Uuid(_)) {
                    next = Some(RUN);
                }
                let spelling = kind.rewrite(name);
                changed |= spelling.is_some();
                rewritten.push(spelling.as_deref().unwrap_or(name));
            }
            (_, component) => {
                if component.as_os_str() == "workflow-scratch" {
                    next = Some(SESSION);
                }
                rewritten.push(component);
            }
        }
    }
    changed
        .then(|| rewritten.into_os_string().into_string().ok())
        .flatten()
}

fn route(value: &str) -> Option<String> {
    let parts: Vec<_> = value.split(':').collect();
    let ["p1", host, session, generation] = parts.as_slice() else {
        return None;
    };
    Some(format!(
        "p1:{host}:{}:{generation}",
        canonical(id::Session::PREFIX, session).ok()?
    ))
}

fn slug(prefix: &str, value: &str) -> Option<String> {
    if value.starts_with(&format!("{prefix}_")) {
        return Some(value.to_owned());
    }
    if value.contains('_') {
        return None;
    }
    let valid = !value.is_empty()
        && value.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        });
    (valid || canonical(id::Session::PREFIX, value).is_ok()).then(|| format!("{prefix}_{value}"))
}

#[derive(Clone)]
enum Json {
    Paths(&'static [Rule]),
    History,
    Messages,
    Output,
    Metadata,
    State,
}

#[derive(Clone)]
enum Format {
    Text(Kind),
    Json(Json),
    Compressed(Json),
}

#[derive(Clone)]
struct Column {
    name: &'static str,
    format: Format,
}

struct Table {
    name: &'static str,
    keys: &'static [&'static str],
    columns: Vec<Column>,
    accounting: Option<&'static str>,
    logical: bool,
    filter: &'static str,
}

fn text(name: &'static str, kind: Kind) -> Column {
    Column {
        name,
        format: Format::Text(kind),
    }
}

fn json(name: &'static str, schema: Json) -> Column {
    Column {
        name,
        format: Format::Json(schema),
    }
}

fn compressed(name: &'static str, schema: Json) -> Column {
    Column {
        name,
        format: Format::Compressed(schema),
    }
}

fn table(name: &'static str, keys: &'static [&'static str], columns: Vec<Column>) -> Table {
    Table {
        name,
        keys,
        columns,
        accounting: None,
        logical: false,
        filter: "1",
    }
}

fn manifest() -> Vec<Table> {
    let tables = vec![
        table(
            "sessions",
            &["id"],
            vec![
                json("metadata", Json::Metadata),
                json(
                    "workspace_binding",
                    Json::Paths(&[("sandbox_record", Kind::Uuid(id::Sandbox::PREFIX))]),
                ),
            ],
        ),
        table(
            "main_history_items",
            &["session_id", "ordinal"],
            vec![compressed("payload", Json::History)],
        ),
        table(
            "subagent_streams",
            &["session_id", "subagent_id"],
            vec![text("subagent_id", TASK)],
        ),
        table(
            "subagent_history_items",
            &["session_id", "subagent_id", "ordinal"],
            vec![
                text("subagent_id", TASK),
                compressed("payload", Json::History),
            ],
        ),
        table(
            "tool_outputs",
            &["session_id", "tool_id"],
            vec![compressed("payload", Json::Output)],
        ),
        table(
            "background_tasks",
            &["session_id", "invocation_id"],
            vec![
                text("invocation_id", INVOCATION),
                json("payload", Json::Paths(BACKGROUND)),
            ],
        ),
        table(
            "background_receipts",
            &["session_id", "event_id"],
            vec![text("event_id", Kind::Uuid(id::Event::PREFIX))],
        ),
        table(
            "background_transcripts",
            &["session_id", "invocation_id"],
            vec![
                text("invocation_id", INVOCATION),
                compressed("payload", Json::Messages),
            ],
        ),
        table(
            "job_owner_checkpoints",
            &["session_id", "invocation_id"],
            vec![
                text("invocation_id", INVOCATION),
                text("task_id", TASK),
                compressed("payload", Json::Messages),
            ],
        ),
        table(
            "shell_executions",
            &["session_id", "execution_id"],
            vec![
                text("execution_id", Kind::Uuid(id::Execution::PREFIX)),
                json("summary", Json::Paths(SHELL)),
                json("output", Json::Output),
            ],
        ),
        table(
            "workflow_runs",
            &["rowid"],
            vec![
                text("run_id", RUN),
                json("result", Json::Paths(&[("path", Kind::ScratchPath)])),
                json(
                    "roster",
                    Json::Paths(&[("*/agent_id", TASK), ("*/task_id", TASK)]),
                ),
            ],
        ),
        table(
            "workflow_calls",
            &["rowid"],
            vec![
                text("run_id", RUN),
                text("task_id", TASK),
                json(
                    "result",
                    Json::Paths(&[("agent_id", TASK), ("*/agent_id", TASK)]),
                ),
            ],
        ),
        table(
            "workflow_receipts",
            &["session_id", "run_id", "revision"],
            vec![text("run_id", RUN)],
        ),
        table("workflow_run_events", &["rowid"], vec![text("run_id", RUN)]),
        table(
            "automation_bindings",
            &["rowid"],
            vec![text("state_writer", FIRING)],
        ),
        table(
            "automation_firings",
            &["rowid"],
            vec![
                text("fire_id", FIRING),
                json("event", Json::Paths(AUTOMATION_EVENT)),
                json(
                    "delivery",
                    Json::Paths(&[
                        ("delivery/message_id", PEER),
                        ("delivery/sender/route/session", SESSION),
                        ("delivery/target", Kind::Route),
                        ("delivery/reply_to", PEER),
                        ("delivery/reply_sender", Kind::Route),
                    ]),
                ),
            ],
        ),
        table(
            "automation_actions",
            &["rowid"],
            vec![text("fire_id", FIRING)],
        ),
        table("script_runs", &["rowid"], vec![text("run_id", RUN)]),
        table(
            "script_calls",
            &["run_id", "call_id"],
            vec![text("run_id", RUN)],
        ),
        table("script_reports", &["run_id"], vec![text("run_id", RUN)]),
        table(
            "messages",
            &["seq"],
            vec![
                text("sender_session", SESSION),
                text("sender_route", Kind::Route),
                text("message_id", PEER),
                text("reply_to", Kind::PeerKey),
            ],
        ),
        table(
            "deliveries",
            &["rowid"],
            vec![text("recipient_session", SESSION)],
        ),
        table("cursors", &["rowid"], vec![text("session", SESSION)]),
        table("decisions", &["id"], vec![text("session", SESSION)]),
        table(
            "engine_decisions",
            &["session_id", "seq"],
            vec![text("agent", TASK)],
        ),
        table(
            "group_work",
            &["id"],
            vec![
                text("owner_session", SESSION),
                text("owner_route", Kind::Route),
            ],
        ),
        table(
            "work_attempts",
            &["rowid"],
            vec![text("owner_session", SESSION)],
        ),
        table(
            "memory_entries",
            &["rowid"],
            vec![text("origin", Kind::Origin)],
        ),
        table(
            "memory_nodes",
            &["scope", "level", "idx"],
            vec![text("lease_owner", Kind::Uuid(id::Owner::PREFIX))],
        ),
        table(
            "learning_projects",
            &["project"],
            vec![text("lease_owner", Kind::Uuid(id::Owner::PREFIX))],
        ),
        table(
            "learning_transcripts",
            &["run_id"],
            vec![compressed("body", Json::Messages)],
        ),
        table(
            "memory_nudges",
            &["rowid"],
            vec![text("session_id", SESSION)],
        ),
        table(
            "cache_warm_episodes",
            &["id"],
            vec![text("session_id", SESSION)],
        ),
        table(
            "saved_tool_outputs",
            &["rowid"],
            vec![text("output_id", OUTPUT)],
        ),
        table(
            "permission_receipts",
            &["sequence"],
            vec![json("receipt", Json::Paths(PERMISSION_RECEIPT))],
        ),
        table("state", &["scope", "key"], vec![json("value", Json::State)]),
    ];
    let mut automation_journals = vec![
        table(
            "script_calls",
            &["run_id", "call_id"],
            vec![text("run_id", FIRING)],
        ),
        table("script_reports", &["run_id"], vec![text("run_id", FIRING)]),
    ];
    for entry in &mut automation_journals {
        entry.filter = "run_id IN (SELECT run_id FROM script_runs WHERE surface = 'automation')";
    }
    let mut firing_run = table("script_runs", &["rowid"], vec![text("run_id", FIRING)]);
    firing_run.filter = "surface = 'automation'";
    automation_journals.push(firing_run);
    automation_journals.extend(tables);
    let mut tables = automation_journals;
    let mut workflow_owner = table("script_runs", &["rowid"], vec![text("owner", RUN)]);
    workflow_owner.filter = "surface = 'workflow'";
    tables.push(workflow_owner);
    for (filter, kind) in [
        ("trigger_kind = 'workflow_finished'", Kind::WorkflowKey),
        ("trigger_kind = 'message_received'", Kind::AdmissionKey),
    ] {
        let mut event_key = table(
            "automation_firings",
            &["rowid"],
            vec![text("event_key", kind)],
        );
        event_key.filter = filter;
        tables.push(event_key);
    }
    let mut workflow_action = table(
        "automation_actions",
        &["rowid"],
        vec![
            text("target", RUN),
            json("result", Json::Paths(&[("run_id", RUN)])),
        ],
    );
    workflow_action.filter = "kind = 'start_workflow'";
    tables.push(workflow_action);
    let mut message_action = table(
        "automation_actions",
        &["rowid"],
        vec![
            json("request", Json::Paths(&[("reply_to", Kind::PeerKey)])),
            json("result", Json::Paths(&[("message_id", Kind::PeerKey)])),
        ],
    );
    message_action.filter = "kind IN ('reply', 'send', 'publish', 'broadcast')";
    tables.push(message_action);
    for entry in &mut tables {
        match entry.name {
            "sessions" | "main_history_items" | "subagent_history_items" | "tool_outputs" => {
                entry.logical = true
            }
            _ => {}
        }
        entry.accounting = match entry.name {
            "main_history_items"
            | "subagent_history_items"
            | "tool_outputs"
            | "background_transcripts"
            | "job_owner_checkpoints" => Some("byte_count"),
            "background_tasks" | "shell_executions" => Some("bytes"),
            _ => None,
        };
    }
    tables
}

fn path(value: &mut Value, selector: &str, kind: &Kind) -> bool {
    if selector.is_empty() {
        if let Some(rewritten) = value.as_str().and_then(|value| kind.rewrite(value)) {
            *value = Value::String(rewritten);
            return true;
        }
        return false;
    }
    let (head, tail) = selector.split_once('/').unwrap_or((selector, ""));
    match head {
        "*" => match value {
            Value::Array(values) => values
                .iter_mut()
                .fold(false, |changed, value| path(value, tail, kind) | changed),
            Value::Object(values) => values
                .values_mut()
                .fold(false, |changed, value| path(value, tail, kind) | changed),
            _ => false,
        },
        "#" => {
            let Some(object) = value.as_object_mut() else {
                return false;
            };
            let renames: Vec<_> = object
                .keys()
                .filter_map(|key| kind.rewrite(key).map(|new| (key.clone(), new)))
                .collect();
            let mut changed = false;
            for (old, new) in renames {
                if !object.contains_key(&new)
                    && let Some(value) = object.remove(&old)
                {
                    object.insert(new, value);
                    changed = true;
                }
            }
            changed
        }
        _ => value
            .get_mut(head)
            .is_some_and(|value| path(value, tail, kind)),
    }
}

fn paths(value: &mut Value, rules: &[Rule]) -> bool {
    rules.iter().fold(false, |changed, (selector, kind)| {
        path(value, selector, kind) | changed
    })
}

fn output(value: &mut Value) -> bool {
    let mut changed = false;
    if let Some(cards) = value.get_mut("Tasks").and_then(Value::as_array_mut) {
        for card in cards {
            changed |= paths(card, TASK_CARD);
        }
    }
    if let Some(card) = value.get_mut("WorkflowRun") {
        changed |= paths(card, WORKFLOW_CARD);
    }
    if let Some(peers) = value.get_mut("Peers") {
        changed |= paths(
            peers,
            &[
                ("receipt/message_id", PEER),
                ("target", Kind::Route),
                ("sessions/*/target", Kind::Route),
                ("receipt/recipients/*/target", Kind::Route),
            ],
        );
    }
    if let Some(entries) = value
        .pointer_mut("/Batch/entries")
        .and_then(Value::as_array_mut)
    {
        for entry in entries {
            if let Some(inner) = entry.get_mut("output") {
                changed |= output(inner);
            }
        }
    }
    changed
}

fn rewrite_json(value: &mut Value, schema: &Json, key: &[SqlValue]) -> bool {
    match schema {
        Json::Paths(rules) => paths(value, rules),
        Json::History => history(value),
        Json::Messages => value.as_array_mut().is_some_and(|messages| {
            messages
                .iter_mut()
                .fold(false, |changed, message| paths(message, HISTORY) | changed)
        }),
        Json::Output => output(value),
        Json::Metadata => {
            let mut changed = paths(value, METADATA);
            if let Some(rules) = value.get_mut("structured_permission_rules") {
                changed |= paths(rules, RULES);
            }
            changed
        }
        Json::State => match key.last() {
            Some(SqlValue::Text(name)) => match name.as_str() {
                "permission.rules" => paths(value, RULES),
                "workspace.tabs" => paths(value, &[("open/*", SESSION), ("focused", SESSION)]),
                "input.stash" => paths(value, &[("*/id", Kind::Uuid(id::Stash::PREFIX))]),
                "sandbox.last_source" => paths(value, &[("", Kind::Uuid(id::Sandbox::PREFIX))]),
                _ => false,
            },
            _ => false,
        },
    }
}

fn history(value: &mut Value) -> bool {
    let mut changed = paths(value, HISTORY);
    if value.get("type").and_then(Value::as_str) == Some("tool_call") {
        changed |= tool_input(value);
    }
    changed
}

fn tool_input(call: &mut Value) -> bool {
    let name = call
        .get("name")
        .or_else(|| call.get("tool"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let Some(input) = call.get_mut("input") else {
        return false;
    };
    match name.strip_prefix("functions.").unwrap_or(&name) {
        "task" | "task_control" => paths(
            input,
            &[("task_id", TASK), ("before/invocation_id", INVOCATION)],
        ),
        "workflow" => paths(input, &[("run_id", RUN)]),
        "tool_output" => paths(input, &[("output_id", OUTPUT)]),
        "send_message" => paths(
            input,
            &[("target", Kind::Route), ("reply_to", Kind::PeerKey)],
        ),
        "batch" => input
            .get_mut("tool_calls")
            .and_then(Value::as_array_mut)
            .is_some_and(|calls| {
                calls
                    .iter_mut()
                    .fold(false, |changed, call| tool_input(call) | changed)
            }),
        _ => false,
    }
}

struct Pending {
    key: Vec<SqlValue>,
    values: Vec<SqlValue>,
    delta: i64,
}

#[derive(Default, Debug)]
struct RewriteMetrics {
    stored_bytes: u64,
    decoded_bytes: u64,
    decoding: Duration,
    transforming: Duration,
    encoding: Duration,
    updating: Duration,
    reading: Duration,
    rewriting: Duration,
}

struct RewriteWorker {
    input: Sender<Vec<Pending>>,
    output: Receiver<Result<(Vec<Pending>, RewriteMetrics), SessionError>>,
}

pub(super) fn pending(connection: &Connection) -> Result<bool, SessionError> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM state WHERE scope = 'global' AND key = ?1)",
        [PENDING_KEY],
        |row| row.get(0),
    )?)
}

pub(super) fn rewrite_stored(transaction: &Transaction<'_>) -> Result<u64, SessionError> {
    transaction.pragma_update(None, "defer_foreign_keys", true)?;
    let cache_size: i64 = transaction.pragma_query_value(None, "cache_size", |row| row.get(0))?;
    transaction.pragma_update(None, "cache_size", MIGRATION_CACHE_KIB)?;
    let mut changed = 0;
    for table in manifest() {
        changed += rewrite_table(transaction, &table)?;
    }
    if changed > 0 {
        transaction.execute_batch("DROP TABLE history_search_docs; DROP TABLE history_search_cursors; DROP TABLE history_search;")?;
        transaction.execute_batch(crate::history_search::TABLES)?;
    }
    transaction.execute("INSERT OR IGNORE INTO state(scope, key, value, updated_at) VALUES ('global', ?1, 'true', unixepoch())", [PENDING_KEY])?;
    transaction.pragma_update(None, "cache_size", cache_size)?;
    Ok(changed)
}

fn rewrite_table(transaction: &Transaction<'_>, table: &Table) -> Result<u64, SessionError> {
    thread::scope(|scope| {
        let count = thread::available_parallelism()
            .map_or(1, usize::from)
            .min(MAX_WORKERS);
        let mut workers = Vec::new();
        let mut handles = Vec::new();
        for _ in 0..count {
            let (input, requests) = flume::bounded(1);
            let (responses, output) = flume::bounded(1);
            workers.push(RewriteWorker { input, output });
            handles.push(scope.spawn(move || -> Result<(), SessionError> {
                let mut compressor =
                    Compressor::new(PAYLOAD_COMPRESSION_LEVEL).map_err(|error| {
                        SessionError::CorruptDatabaseValue {
                            field: FIELD,
                            reason: error.to_string(),
                        }
                    })?;
                while let Ok(rows) = requests.recv() {
                    if responses
                        .send(rewrite_rows(rows, &table.columns, &mut compressor))
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(())
            }));
        }
        let result = rewrite_table_with(transaction, table, &workers);
        drop(workers);
        for handle in handles {
            handle
                .join()
                .map_err(|_| SessionError::CorruptDatabaseValue {
                    field: FIELD,
                    reason: WORKER_PANICKED.to_owned(),
                })??;
        }
        result
    })
}

fn rewrite_table_with(
    transaction: &Transaction<'_>,
    table: &Table,
    workers: &[RewriteWorker],
) -> Result<u64, SessionError> {
    let started = Instant::now();
    let mut metrics = RewriteMetrics::default();
    let mut logical_update = table
        .logical
        .then(|| {
            transaction
                .prepare("UPDATE sessions SET logical_bytes = logical_bytes + ?1 WHERE id = ?2")
        })
        .transpose()?;
    let keys = table.keys.join(", ");
    let names = table
        .columns
        .iter()
        .map(|column| column.name)
        .collect::<Vec<_>>()
        .join(", ");
    let select = format!(
        "SELECT {keys}, {names} FROM {} WHERE ({})",
        table.name, table.filter
    );
    let assignments = table
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| format!("{} = ?{}", column.name, index + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let count_index = table.columns.len() + 1;
    let accounting = table.accounting.map_or_else(String::new, |column| {
        format!(", {column} = {column} + ?{count_index}")
    });
    let first_key = count_index + usize::from(table.accounting.is_some());
    let matches = table
        .keys
        .iter()
        .enumerate()
        .map(|(index, key)| format!("{key} = ?{}", first_key + index))
        .collect::<Vec<_>>()
        .join(" AND ");
    let mut update = transaction.prepare(&format!(
        "UPDATE {} SET {assignments}{accounting} WHERE {matches}",
        table.name
    ))?;
    let total = from_i64(
        transaction.query_row(
            &format!("SELECT count(*) FROM {} WHERE {}", table.name, table.filter),
            [],
            |row| row.get(0),
        )?,
        FIELD,
    )?;
    let mut resume: Option<Vec<SqlValue>> = None;
    let mut scanned = 0;
    let mut rewritten = 0;
    loop {
        let reading = Instant::now();
        let after = resume.as_ref().map_or_else(String::new, |_| {
            format!(
                " AND ({keys}) > ({})",
                vec!["?"; table.keys.len()].join(", ")
            )
        });
        let mut select = transaction.prepare(&format!(
            "{select}{after} ORDER BY {keys} LIMIT {BATCH_ROWS}"
        ))?;
        let mut rows = select.query(params_from_iter(resume.iter().flatten()))?;
        let mut batch = Vec::new();
        let mut bytes = 0;
        let mut count = 0;
        while let Some(row) = rows.next()? {
            let key: Vec<SqlValue> = (0..table.keys.len())
                .map(|index| row.get(index))
                .collect::<Result<_, _>>()?;
            resume = Some(key.clone());
            count += 1;
            scanned += 1;
            let mut values = Vec::new();
            for index in 0..table.columns.len() {
                let stored: SqlValue = row.get(table.keys.len() + index)?;
                bytes += match &stored {
                    SqlValue::Text(text) => text.len(),
                    SqlValue::Blob(blob) => blob.len(),
                    _ => 0,
                };
                values.push(stored);
            }
            batch.push(Pending {
                key,
                values,
                delta: 0,
            });
            if bytes >= BATCH_BYTES {
                break;
            }
        }
        drop(rows);
        drop(select);
        metrics.reading += reading.elapsed();
        let rewriting = Instant::now();
        let pending = rewrite_batch(batch, workers, &mut metrics)?;
        metrics.rewriting += rewriting.elapsed();
        rewritten += pending.len() as u64;
        let updating = Instant::now();
        let mut logical_deltas = HashMap::<Vec<u8>, i64>::new();
        for Pending {
            key,
            mut values,
            delta,
        } in pending
        {
            if table.accounting.is_some() {
                values.push(SqlValue::Integer(delta));
            }
            values.extend(key.iter().cloned());
            update.execute(params_from_iter(values))?;
            if table.logical
                && delta != 0
                && let SqlValue::Blob(session) = &key[0]
            {
                *logical_deltas.entry(session.clone()).or_default() += delta;
            }
        }
        for (session, delta) in logical_deltas {
            if let Some(update) = &mut logical_update {
                update.execute(params![delta, session])?;
            }
        }
        metrics.updating += updating.elapsed();
        MIGRATION.report(MigrationEvent::Rewrite {
            table: table.name,
            done: scanned.min(total),
            total,
        });
        if count == 0 {
            break;
        }
    }
    info!(
        table = table.name,
        scanned, rewritten, elapsed = ?started.elapsed(), ?metrics, "migrated stored ids"
    );
    #[cfg(test)]
    if env::var_os(BENCHMARK_ENV).is_some() {
        eprintln!(
            "prefixed_ids profile: table={}, rows={scanned}, rewritten={rewritten}, elapsed={:?}, {metrics:?}",
            table.name,
            started.elapsed()
        );
    }
    Ok(rewritten)
}

fn rewrite_batch(
    rows: Vec<Pending>,
    workers: &[RewriteWorker],
    metrics: &mut RewriteMetrics,
) -> Result<Vec<Pending>, SessionError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let workers = &workers[..workers.len().min(rows.len() / MIN_ROWS_PER_WORKER).max(1)];
    let chunk_size = rows.len().div_ceil(workers.len());
    let mut rows = rows.into_iter();
    for worker in workers {
        worker
            .input
            .send(rows.by_ref().take(chunk_size).collect())
            .map_err(|error| SessionError::CorruptDatabaseValue {
                field: FIELD,
                reason: error.to_string(),
            })?;
    }
    let mut pending = Vec::new();
    for worker in workers {
        let (rows, measured) =
            worker
                .output
                .recv()
                .map_err(|error| SessionError::CorruptDatabaseValue {
                    field: FIELD,
                    reason: error.to_string(),
                })??;
        pending.extend(rows);
        metrics.stored_bytes += measured.stored_bytes;
        metrics.decoded_bytes += measured.decoded_bytes;
        metrics.decoding += measured.decoding;
        metrics.transforming += measured.transforming;
        metrics.encoding += measured.encoding;
    }
    Ok(pending)
}

fn rewrite_rows(
    rows: Vec<Pending>,
    columns: &[Column],
    compressor: &mut Compressor<'_>,
) -> Result<(Vec<Pending>, RewriteMetrics), SessionError> {
    let mut metrics = RewriteMetrics::default();
    let mut pending = Vec::new();
    for mut row in rows {
        let mut changed = false;
        for (stored, column) in row.values.iter_mut().zip(columns) {
            metrics.stored_bytes += match stored {
                SqlValue::Text(text) => text.len() as u64,
                SqlValue::Blob(blob) => blob.len() as u64,
                _ => 0,
            };
            let replacement = match (&*stored, &column.format) {
                (SqlValue::Text(text), Format::Text(kind)) => {
                    kind.rewrite(text).map(|text| (SqlValue::Text(text), 0))
                }
                (SqlValue::Text(text), Format::Json(schema)) => {
                    let started = Instant::now();
                    let replacement = rewrite_payload(text, schema, &row.key)?.map(|new| {
                        let delta = new.len() as i64 - text.len() as i64;
                        (SqlValue::Text(new), delta)
                    });
                    metrics.decoded_bytes += text.len() as u64;
                    metrics.transforming += started.elapsed();
                    replacement
                }
                (SqlValue::Blob(blob), Format::Compressed(schema)) => {
                    let started = Instant::now();
                    let text = decompress_payload(blob, FIELD)?;
                    metrics.decoding += started.elapsed();
                    metrics.decoded_bytes += text.len() as u64;
                    let started = Instant::now();
                    let replacement = rewrite_payload(&text, schema, &row.key)?;
                    metrics.transforming += started.elapsed();
                    match replacement {
                        Some(new) => {
                            let delta = new.len() as i64 - text.len() as i64;
                            let started = Instant::now();
                            let compressed =
                                compressor.compress(new.as_bytes()).map_err(|error| {
                                    SessionError::CorruptDatabaseValue {
                                        field: FIELD,
                                        reason: error.to_string(),
                                    }
                                })?;
                            metrics.encoding += started.elapsed();
                            Some((SqlValue::Blob(compressed), delta))
                        }
                        None => None,
                    }
                }
                _ => None,
            };
            if let Some((new, delta)) = replacement {
                *stored = new;
                row.delta += delta;
                changed = true;
            }
        }
        if changed {
            pending.push(row);
        }
    }
    Ok((pending, metrics))
}

fn rewrite_payload(
    text: &str,
    schema: &Json,
    key: &[SqlValue],
) -> Result<Option<String>, SessionError> {
    if matches!(schema, Json::Output)
        && !text.contains("\\u")
        && !OUTPUT_VARIANTS.iter().any(|key| text.contains(key))
    {
        return Ok(None);
    }
    let Ok(mut value) = serde_json::from_str::<Value>(text) else {
        return Ok(None);
    };
    if !rewrite_json(&mut value, schema, key) {
        return Ok(None);
    }
    Ok(Some(
        serde_json::to_string(&value).map_err(StorageError::from)?,
    ))
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use rusqlite::types::Value as SqlValue;
    use rusqlite::{Connection, TransactionBehavior, params, params_from_iter};
    use serde_json::{Value, json};
    use test_case::test_case;

    use crate::StateDir;
    use crate::history_search::HistoryScope;
    use crate::id::{self, IdKind, SessionId, SlugKind};
    use crate::sessions::SessionDatabase;
    use crate::sessions::database::{compress_payload, full_schema};
    use crate::sessions::progress::{MIGRATION, MigrationEvent};

    use super::{
        AUTOMATION_EVENT, BACKGROUND, BATCH_ROWS, BENCHMARK_ENV, Format, HISTORY, ITEM, Json, Kind,
        METADATA, PERMISSION_RECEIPT, RULES, Rule, SHELL, TASK_CARD, WORKFLOW_CARD, canonical,
        decompress_payload, manifest, path, paths, rewrite_json, rewrite_payload, rewrite_stored,
        rewrite_table,
    };

    const LEGACY: &str = "CGWcftzBDBipcFr3QKcFi";
    const SLUG: &str = "find-the-callers";
    const PROSE: &str = "Leave this sentence and its embedded ids untouched.";
    const PROVIDER: &str = "call_provider_123";
    const PRESERVED: &str = "prose and provider ids must not change";
    const CANONICAL: &str = "every declared id path must be canonical";
    const IDEMPOTENT: &str = "running the migration again must change no rows";
    const ACCOUNTING: &str = "logical and row byte counts must match their payloads";
    const FOREIGN_KEYS: &str = "id references must remain valid";
    const COPY_REQUIRED: &str =
        "benchmark requires an explicit scratch copy, never the source database";
    const BACKFILL_ENV: &str = "CAUDRA_PREFIXED_IDS_BACKFILL_COPY";
    const BACKFILL_SAMPLE: Duration = Duration::from_secs(60);

    fn fixture(selector: &str, text: &str) -> Value {
        if selector.is_empty() {
            return Value::String(text.to_owned());
        }
        let (head, tail) = selector.split_once('/').unwrap_or((selector, ""));
        match head {
            "*" => json!([fixture(tail, text)]),
            "#" => json!({ text: PROSE }),
            _ => json!({head: fixture(tail, text)}),
        }
    }

    fn spelling(kind: &Kind) -> String {
        match kind {
            Kind::Slug(_) => SLUG.to_owned(),
            Kind::Origin => format!("session:{LEGACY}"),
            Kind::Route => format!("p1:host:{LEGACY}:generation"),
            Kind::PeerKey => format!("p1:host:{LEGACY}:generation:{SLUG}"),
            Kind::WorkflowKey => format!("{SLUG}:3"),
            Kind::AdmissionKey => format!("queued:p1:host:{LEGACY}:generation:{SLUG}"),
            Kind::ScratchPath => format!("/state/workflow-scratch/{LEGACY}/{SLUG}"),
            Kind::Uuid(_) | Kind::Run => LEGACY.to_owned(),
        }
    }

    #[test_case(HISTORY; "history")]
    #[test_case(BACKGROUND; "background")]
    #[test_case(RULES; "permissions")]
    #[test_case(METADATA; "metadata")]
    #[test_case(SHELL; "shell")]
    #[test_case(AUTOMATION_EVENT; "automation")]
    #[test_case(TASK_CARD; "tasks")]
    #[test_case(WORKFLOW_CARD; "workflow")]
    #[test_case(PERMISSION_RECEIPT; "receipt")]
    fn every_json_path_is_conservative_and_idempotent(rules: &[Rule]) {
        for (selector, kind) in rules {
            let old = spelling(kind);
            let mut value = fixture(selector, &old);
            let expected = fixture(selector, &kind.rewrite(&old).unwrap());
            assert!(paths(&mut value, rules), "{CANONICAL}: {selector}");
            assert_eq!(value, expected, "{CANONICAL}: {selector}");
            assert!(!paths(&mut value, rules), "{IDEMPOTENT}: {selector}");
            let mut invalid = fixture(selector, PROSE);
            let before = invalid.clone();
            assert!(!paths(&mut invalid, rules), "{PRESERVED}: {selector}");
            assert_eq!(invalid, before, "{PRESERVED}");
        }
    }

    #[test_case("permission.rules", "*/id", Kind::Uuid(id::Rule::PREFIX); "global_permission")]
    #[test_case("workspace.tabs", "open/*", Kind::Uuid(id::Session::PREFIX); "open_tabs")]
    #[test_case("workspace.tabs", "focused", Kind::Uuid(id::Session::PREFIX); "focused_tab")]
    #[test_case("input.stash", "*/id", Kind::Uuid(id::Stash::PREFIX); "stash")]
    #[test_case("sandbox.last_source", "", Kind::Uuid(id::Sandbox::PREFIX); "last_sandbox")]
    fn state_is_dispatched_by_its_key(name: &str, selector: &str, kind: Kind) {
        let mut value = fixture(selector, LEGACY);
        let key = [SqlValue::Text("global".into()), SqlValue::Text(name.into())];
        assert!(rewrite_json(&mut value, &Json::State, &key), "{CANONICAL}");
        assert_eq!(
            value,
            fixture(selector, &kind.rewrite(LEGACY).unwrap()),
            "{CANONICAL}"
        );
        let mut unknown = fixture(selector, LEGACY);
        assert!(
            !rewrite_json(
                &mut unknown,
                &Json::State,
                &[SqlValue::Text("unknown".into())]
            ),
            "{PRESERVED}"
        );
    }

    #[test_case("Tasks", "*/invocation_id", Kind::Uuid(id::Invocation::PREFIX); "task_output")]
    #[test_case("WorkflowRun", "run_id", Kind::Run; "workflow_output")]
    #[test_case("Peers", "receipt/message_id", Kind::Slug(id::PeerMessage::PREFIX); "peer_output")]
    fn batch_output_rewrites_only_typed_metadata(tag: &str, selector: &str, kind: Kind) {
        let old = spelling(&kind);
        let mut value = json!({"Batch": {"text": LEGACY, "entries": [{"output": {tag: fixture(selector, &old)}}]}});
        assert!(super::output(&mut value), "{CANONICAL}");
        assert_eq!(value["Batch"]["text"], LEGACY, "{PRESERVED}");
        assert_eq!(
            value["Batch"]["entries"][0]["output"][tag],
            fixture(selector, &kind.rewrite(&old).unwrap()),
            "{CANONICAL}"
        );
        assert!(!super::output(&mut value), "{IDEMPOTENT}");
    }

    fn database() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(&full_schema()).unwrap();
        connection
            .execute_batch(concat!(
                memory_collections_downgrade!(),
                speed_samples_downgrade!(),
                project_registry_downgrade!(),
                app_session_uses_downgrade!(),
                app_activity_downgrade!(),
                hooks_downgrade!(),
                apps_downgrade!(),
                usage_place_downgrade!(),
                remote_content_downgrade!(),
                credential_tables_downgrade!(),
                local_sessions_downgrade!(),
                call_state_downgrade!(),
                mail_requests_downgrade!(),
                browser_profiles_downgrade!(),
                memory_downgrade!(),
                turn_invocations_downgrade!(),
                workflows_downgrade!(),
                worktree_origins_downgrade!(),
                messaging_downgrade!(),
                sessions_listing_downgrade!(),
                prefixed_ids_downgrade!()
            ))
            .unwrap();
        connection.pragma_update(None, "user_version", 55).unwrap();
        connection
            .pragma_update(None, "foreign_keys", true)
            .unwrap();
        connection
    }

    fn session(connection: &Connection) -> SessionId {
        let id = LEGACY.parse::<SessionId>().unwrap();
        connection.execute("INSERT INTO sessions(id, format_version, title, cwd, model, created_at, updated_at, token_usage, metadata, logical_bytes) VALUES (?1, 1, '', '', '', 0, 0, '{}', '{}', 6)", [id.as_bytes().as_slice()]).unwrap();
        id
    }

    #[test]
    fn manifest_matches_the_full_schema() {
        let mut connection = database();
        let transaction = connection.transaction().unwrap();
        assert_eq!(rewrite_stored(&transaction).unwrap(), 0, "{IDEMPOTENT}");
        transaction.commit().unwrap();
    }

    fn json_cases(schema: &Json) -> Vec<(Value, Value)> {
        let rules = match schema {
            Json::Paths(rules) => rules,
            Json::History | Json::Messages => HISTORY,
            Json::Metadata => METADATA,
            Json::State => RULES,
            Json::Output => TASK_CARD,
        };
        rules
            .iter()
            .map(|(selector, kind)| {
                let old = spelling(kind);
                let wrap = |value| match schema {
                    Json::Messages => json!([value]),
                    Json::Output => json!({"Tasks": [value]}),
                    _ => value,
                };
                (
                    wrap(fixture(selector, &old)),
                    wrap(fixture(selector, &kind.rewrite(&old).unwrap())),
                )
            })
            .collect()
    }

    #[test]
    fn every_manifest_column_rewrites_schema_55_rows() {
        let mut connection = database();
        // Each column is exercised in isolation. Relational fixtures below retain all checks.
        connection
            .pragma_update(None, "foreign_keys", false)
            .unwrap();
        connection
            .pragma_update(None, "ignore_check_constraints", true)
            .unwrap();
        for mut table in manifest() {
            table.filter = "1";
            let columns = table.columns.clone();
            let mut statement = connection
                .prepare(&format!("PRAGMA table_xinfo({})", table.name))
                .unwrap();
            let fields: Vec<(String, String)> = statement
                .query_map([], |row| {
                    Ok((row.get(1)?, row.get(2)?, row.get::<_, i64>(6)?))
                })
                .unwrap()
                .map(Result::unwrap)
                .filter_map(|(name, kind, hidden)| (hidden == 0).then_some((name, kind)))
                .collect();
            drop(statement);
            let names = fields
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let insert = format!(
                "INSERT INTO {} ({names}) VALUES ({})",
                table.name,
                vec!["?"; fields.len()].join(", ")
            );
            for column in columns {
                let cases = match &column.format {
                    Format::Text(kind) => {
                        let old = spelling(kind);
                        vec![(
                            Value::String(old.clone()),
                            Value::String(kind.rewrite(&old).unwrap()),
                        )]
                    }
                    Format::Json(schema) | Format::Compressed(schema) => json_cases(schema),
                };
                for (old, expected) in cases {
                    let encode = |value: &Value| match &column.format {
                        Format::Text(_) => SqlValue::Text(value.as_str().unwrap().to_owned()),
                        Format::Json(_) => SqlValue::Text(value.to_string()),
                        Format::Compressed(_) => {
                            SqlValue::Blob(compress_payload(&value.to_string()).unwrap())
                        }
                    };
                    let values = fields.iter().map(|(name, kind)| {
                        if name == column.name {
                            encode(&old)
                        } else if table.name == "state" && name == "key" {
                            SqlValue::Text("permission.rules".to_owned())
                        } else {
                            match kind.as_str() {
                                "INTEGER" => SqlValue::Integer(0),
                                "REAL" => SqlValue::Real(0.0),
                                "BLOB" => SqlValue::Blob(vec![0; 16]),
                                _ => SqlValue::Text("{}".to_owned()),
                            }
                        }
                    });
                    let transaction = connection.transaction().unwrap();
                    transaction
                        .execute(&insert, params_from_iter(values))
                        .unwrap();
                    table.columns = vec![column.clone()];
                    assert_eq!(
                        rewrite_table(&transaction, &table).unwrap(),
                        1,
                        "{CANONICAL}: {}.{}",
                        table.name,
                        column.name
                    );
                    let actual: SqlValue = transaction
                        .query_row(
                            &format!("SELECT {} FROM {}", column.name, table.name),
                            [],
                            |row| row.get(0),
                        )
                        .unwrap();
                    assert_eq!(
                        actual,
                        encode(&expected),
                        "{CANONICAL}: {}.{}",
                        table.name,
                        column.name
                    );
                    assert_eq!(
                        rewrite_table(&transaction, &table).unwrap(),
                        0,
                        "{IDEMPOTENT}"
                    );
                    transaction.rollback().unwrap();
                }
            }
        }
    }

    #[test]
    fn migration_preserves_foreign_keys_and_accounting() {
        let mut connection = database();
        let id = session(&connection);
        let history = json!({"id": LEGACY, "parent_id": LEGACY, "group_id": LEGACY, "type": "tool_call", "call_id": PROVIDER, "input": {"id": LEGACY}, "text": PROSE}).to_string();
        connection
            .execute(
                "INSERT INTO main_history_items VALUES (?1, 0, ?2, ?3)",
                params![
                    id.as_bytes().as_slice(),
                    compress_payload(&history).unwrap(),
                    history.len() as i64
                ],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE sessions SET logical_bytes = logical_bytes + ?1",
                [history.len() as i64],
            )
            .unwrap();
        let background = json!({"task_id": SLUG, "invocation_id": LEGACY, "owner": {"kind": "child", "invocation_id": LEGACY}, "events": [{"event_id": LEGACY}]}).to_string();
        connection.execute("INSERT INTO background_tasks(session_id, invocation_id, payload, bytes) VALUES (?1, ?2, ?3, ?4)", params![id.as_bytes().as_slice(), LEGACY, background, background.len() as i64]).unwrap();
        let transcript = json!([{"caudra_identity": {"id": LEGACY, "generation": LEGACY}, "content": [{"type":"tool_use", "id": PROVIDER}]}]).to_string();
        connection
            .execute(
                "INSERT INTO background_transcripts VALUES (?1, ?2, ?3, ?4)",
                params![
                    id.as_bytes().as_slice(),
                    LEGACY,
                    compress_payload(&transcript).unwrap(),
                    transcript.len() as i64
                ],
            )
            .unwrap();
        connection.execute("INSERT INTO script_runs(run_id, session_id, surface, start, status, created_at, updated_at) VALUES (?1, ?2, 'code', '{}', 'fulfilled', 0, 0)", params![LEGACY, id.as_bytes().as_slice()]).unwrap();
        connection.execute("INSERT INTO script_calls(run_id, call_id, name, request, replay_safe) VALUES (?1, 0, 'mcp.opaque', ?2, 0)", params![LEGACY, history]).unwrap();
        connection
            .execute(
                "INSERT INTO script_reports VALUES (?1, ?2)",
                params![LEGACY, PROSE],
            )
            .unwrap();
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .unwrap();
        assert!(rewrite_stored(&transaction).unwrap() >= 6, "{CANONICAL}");
        transaction.commit().unwrap();
        let faults: i64 = connection
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(faults, 0, "{FOREIGN_KEYS}");
        let (blob, bytes): (Vec<u8>, i64) = connection
            .query_row(
                "SELECT payload, byte_count FROM main_history_items",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        let encoded = decompress_payload(&blob, "test").unwrap();
        assert_eq!(bytes, encoded.len() as i64, "{ACCOUNTING}");
        let payload: Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(
            payload["id"],
            canonical(id::Item::PREFIX, LEGACY).unwrap(),
            "{CANONICAL}"
        );
        assert_eq!(payload["call_id"], PROVIDER, "{PRESERVED}");
        assert_eq!(payload["input"]["id"], LEGACY, "{PRESERVED}");
        let logical: i64 = connection
            .query_row("SELECT logical_bytes FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(logical, bytes + 6, "{ACCOUNTING}");
        let transaction = connection.transaction().unwrap();
        assert_eq!(rewrite_stored(&transaction).unwrap(), 0, "{IDEMPOTENT}");
        transaction.commit().unwrap();
    }

    #[test]
    fn parallel_batches_keep_accounting_and_reset_the_derived_index() {
        let mut connection = database();
        let id = SessionId::generate();
        let payload = json!({"id":LEGACY,"text":PROSE}).to_string();
        let count = (BATCH_ROWS * 2 + 1) as i64;
        connection.execute("INSERT INTO sessions(id, format_version, title, cwd, model, created_at, updated_at, token_usage, metadata, logical_bytes) VALUES (?1, 1, '', '', '', 0, 0, '{}', '{}', ?2)", params![id.as_bytes().as_slice(), count * payload.len() as i64]).unwrap();
        for ordinal in 0..count {
            connection.execute("INSERT INTO main_history_items(session_id, ordinal, payload, byte_count) VALUES (?1, ?2, ?3, ?4)", params![id.as_bytes().as_slice(), ordinal, compress_payload(&payload).unwrap(), payload.len() as i64]).unwrap();
        }
        connection.execute("INSERT INTO history_search_docs(doc, session_id, stream, ordinal, item_id, kind, at_ms) VALUES (1, ?1, '', 0, ?1, 1, 0)", [id.as_bytes().as_slice()]).unwrap();
        connection
            .execute(
                "INSERT INTO history_search(rowid, body) VALUES (1, ?1)",
                [PROSE],
            )
            .unwrap();
        let cache: i64 = connection
            .pragma_query_value(None, "cache_size", |row| row.get(0))
            .unwrap();
        let transaction = connection.transaction().unwrap();
        rewrite_stored(&transaction).unwrap();
        transaction.commit().unwrap();
        assert_eq!(
            connection
                .pragma_query_value::<i64, _>(None, "cache_size", |row| row.get(0))
                .unwrap(),
            cache,
            "{PRESERVED}"
        );
        let expected = json!({"id":canonical(id::Item::PREFIX, LEGACY).unwrap(),"text":PROSE})
            .to_string()
            .len() as i64
            * count;
        let actual: (i64, i64) = connection.query_row("SELECT logical_bytes, (SELECT sum(byte_count) FROM main_history_items) FROM sessions", [], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!(actual, (expected, expected), "{ACCOUNTING}");
        let indexed: i64 = connection
            .query_row("SELECT count(*) FROM history_search", [], |row| row.get(0))
            .unwrap();
        assert_eq!(indexed, 0, "{CANONICAL}");
        assert_eq!(scan_remaining(&connection), 0, "{IDEMPOTENT}");
    }

    #[test_case(r#"{"Tasks":[{"task_id":"calm-crane"}]}"#)]
    #[test_case(r#"{"\u0054asks":[{"task_id":"calm-crane"}]}"#)]
    fn output_prefilter_keeps_escaped_variant_keys(text: &str) {
        let rewritten = rewrite_payload(text, &Json::Output, &[]).unwrap().unwrap();
        let value: Value = serde_json::from_str(&rewritten).unwrap();
        assert_eq!(
            value["Tasks"][0]["task_id"], "tsk_calm-crane",
            "{CANONICAL}"
        );
    }

    #[test_case("code", "run"; "code_journal")]
    #[test_case("workflow", "run"; "workflow_journal")]
    #[test_case("automation", "fire"; "automation_journal")]
    fn script_journals_keep_the_owners_kind(surface: &str, prefix: &'static str) {
        let mut connection = database();
        let id = session(&connection);
        connection.execute("INSERT INTO script_runs(run_id, session_id, surface, start, status, created_at, updated_at) VALUES (?1, ?2, ?3, '{}', 'fulfilled', 0, 0)", params![LEGACY, id.as_bytes().as_slice(), surface]).unwrap();
        connection.execute("INSERT INTO script_calls(run_id, call_id, name, request, replay_safe) VALUES (?1, 0, 'opaque', '{}', 0)", [LEGACY]).unwrap();
        connection
            .execute(
                "INSERT INTO script_reports VALUES (?1, ?2)",
                params![LEGACY, PROSE],
            )
            .unwrap();
        let transaction = connection.transaction().unwrap();
        rewrite_stored(&transaction).unwrap();
        transaction.commit().unwrap();
        for table in ["script_runs", "script_calls", "script_reports"] {
            let actual: String = connection
                .query_row(&format!("SELECT run_id FROM {table}"), [], |row| row.get(0))
                .unwrap();
            assert_eq!(actual, canonical(prefix, LEGACY).unwrap(), "{CANONICAL}");
        }
        let transaction = connection.transaction().unwrap();
        assert_eq!(rewrite_stored(&transaction).unwrap(), 0, "{IDEMPOTENT}");
        transaction.commit().unwrap();
    }

    #[test_case(1; "single_item")]
    #[test_case(BATCH_ROWS + 1; "multiple_batches")]
    fn subagent_keys_and_metadata_maps_move_together(count: usize) {
        let mut connection = database();
        let id = session(&connection);
        let history = json!({"id": LEGACY, "group_id": LEGACY}).to_string();
        connection
            .execute(
                "INSERT INTO subagent_streams(session_id, subagent_id) VALUES (?1, ?2)",
                params![id.as_bytes().as_slice(), SLUG],
            )
            .unwrap();
        for ordinal in 0..count {
            connection
                .execute(
                    "INSERT INTO subagent_history_items VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        id.as_bytes().as_slice(),
                        SLUG,
                        ordinal as i64,
                        compress_payload(&history).unwrap(),
                        history.len() as i64
                    ],
                )
                .unwrap();
        }
        let metadata = json!({"unsent_subagent_messages": {SLUG: [{"text": PROSE}]}}).to_string();
        connection
            .execute(
                "UPDATE sessions SET metadata = ?1, logical_bytes = ?2",
                params![
                    metadata,
                    metadata.len() as i64 + 4 + (count * history.len()) as i64
                ],
            )
            .unwrap();
        let transaction = connection.transaction().unwrap();
        rewrite_stored(&transaction).unwrap();
        transaction.commit().unwrap();
        let faults: i64 = connection
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(faults, 0, "{FOREIGN_KEYS}");
        let migrated: i64 = connection
            .query_row(
                "SELECT count(*) FROM subagent_history_items WHERE subagent_id = ?1",
                [format!("tsk_{SLUG}")],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(migrated, count as i64, "{CANONICAL}");
        let metadata: String = connection
            .query_row("SELECT metadata FROM sessions", [], |row| row.get(0))
            .unwrap();
        let value: Value = serde_json::from_str(&metadata).unwrap();
        assert_eq!(
            value["unsent_subagent_messages"][format!("tsk_{SLUG}")][0]["text"],
            PROSE,
            "{PRESERVED}"
        );
        let (logical, expected): (i64, i64) = connection.query_row("SELECT logical_bytes, length(CAST(metadata AS BLOB)) + 4 + (SELECT sum(byte_count) FROM subagent_history_items) FROM sessions", [], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!(logical, expected, "{ACCOUNTING}");
    }

    #[test_case(false; "text_event")]
    #[test_case(true; "nested_delivery")]
    fn automation_firing_and_actions_keep_references(delivery: bool) {
        let mut connection = database();
        let id = session(&connection);
        connection.execute("INSERT INTO automation_bindings(session_id, automation, scope, origin, armed, args, state, limiter, schedule, work_cursor, created_ms, updated_ms) VALUES (?1, 'test', 'session', 'manual', 0, '{}', '{}', '{}', '{}', '{}', 0, 0)", [id.as_bytes().as_slice()]).unwrap();
        let event = json!({"fire_id":LEGACY,"session":{"id":LEGACY}}).to_string();
        let stored_delivery = delivery.then(|| {
            json!({"delivery":{"message_id":SLUG,"sender":{"route":{"session":LEGACY}}}})
                .to_string()
        });
        connection.execute("INSERT INTO automation_firings(fire_id, session_id, automation, digest, trigger_kind, trigger_index, consumed, event_cut, event, delivery, status, queued_ms) VALUES (?1, ?2, 'test', 'digest', 'idle', 0, 0, 0, ?3, ?4, 'completed', 0)", params![LEGACY, id.as_bytes().as_slice(), event, stored_delivery]).unwrap();
        connection.execute("INSERT INTO automation_actions(fire_id, seq, kind, request_hash, request_cut, request, status, started_ms) VALUES (?1, 0, 'message', 'digest', 0, '{}', 'done', 0)", [LEGACY]).unwrap();
        let transaction = connection.transaction().unwrap();
        rewrite_stored(&transaction).unwrap();
        transaction.commit().unwrap();
        let faults: i64 = connection
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(faults, 0, "{FOREIGN_KEYS}");
        let actual: String = connection
            .query_row("SELECT fire_id FROM automation_actions", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(
            actual,
            canonical(id::Firing::PREFIX, LEGACY).unwrap(),
            "{CANONICAL}"
        );
        let transaction = connection.transaction().unwrap();
        assert_eq!(rewrite_stored(&transaction).unwrap(), 0, "{IDEMPOTENT}");
        transaction.commit().unwrap();
    }

    #[test]
    fn keyset_batches_do_not_skip_rows() {
        let mut connection = database();
        let id = session(&connection);
        let count = BATCH_ROWS * 3;
        for _ in 0..count {
            connection
                .execute(
                    "INSERT INTO background_receipts VALUES (?1, ?2)",
                    params![
                        id.as_bytes().as_slice(),
                        SessionId::generate().legacy_base58()
                    ],
                )
                .unwrap();
        }
        let transaction = connection.transaction().unwrap();
        assert_eq!(
            rewrite_stored(&transaction).unwrap(),
            count as u64,
            "{CANONICAL}"
        );
        transaction.commit().unwrap();
        let remaining: i64 = connection
            .query_row(
                "SELECT count(*) FROM background_receipts WHERE event_id NOT LIKE 'evt_%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 0, "{CANONICAL}");
    }

    #[test]
    fn every_text_column_has_a_conservative_kind() {
        for table in manifest() {
            for column in table.columns {
                if let Format::Text(kind) = column.format {
                    let old = spelling(&kind);
                    let new = kind.rewrite(&old).unwrap();
                    assert!(
                        kind.rewrite(&new).is_none(),
                        "{IDEMPOTENT}: {}.{}",
                        table.name,
                        column.name
                    );
                    assert!(
                        kind.rewrite(PROSE).is_none(),
                        "{PRESERVED}: {}.{}",
                        table.name,
                        column.name
                    );
                    assert!(
                        kind.rewrite(&canonical(id::Session::PREFIX, LEGACY).unwrap())
                            .is_none(),
                        "{PRESERVED}"
                    );
                }
            }
        }
    }

    #[test]
    fn map_keys_do_not_overwrite_existing_values() {
        let new = canonical(id::Item::PREFIX, LEGACY).unwrap();
        let mut value = json!({ LEGACY: PROSE, &new: PROVIDER });
        assert!(!path(&mut value, "#", &ITEM), "{PRESERVED}");
        assert_eq!(value[&new], PROVIDER, "{PRESERVED}");
    }

    fn scan_remaining(connection: &Connection) -> u64 {
        let mut remaining = 0;
        for table in manifest() {
            let names = table
                .keys
                .iter()
                .copied()
                .chain(table.columns.iter().map(|column| column.name))
                .collect::<Vec<_>>()
                .join(", ");
            let mut statement = connection
                .prepare(&format!(
                    "SELECT {names} FROM {} WHERE {}",
                    table.name, table.filter
                ))
                .unwrap();
            let mut rows = statement.query([]).unwrap();
            let mut scanned = 0;
            let mut legacy = 0;
            while let Some(row) = rows.next().unwrap() {
                scanned += 1;
                let key = (0..table.keys.len())
                    .map(|index| row.get(index).unwrap())
                    .collect::<Vec<SqlValue>>();
                for (index, column) in table.columns.iter().enumerate() {
                    let stored: SqlValue = row.get(table.keys.len() + index).unwrap();
                    let old = match (&stored, &column.format) {
                        (SqlValue::Text(text), Format::Text(kind)) => kind.rewrite(text).is_some(),
                        (SqlValue::Text(text), Format::Json(schema)) => {
                            rewrite_payload(text, schema, &key).unwrap().is_some()
                        }
                        (SqlValue::Blob(blob), Format::Compressed(schema)) => rewrite_payload(
                            &decompress_payload(blob, "scanner").unwrap(),
                            schema,
                            &key,
                        )
                        .unwrap()
                        .is_some(),
                        _ => false,
                    };
                    legacy += u64::from(old);
                }
            }
            eprintln!(
                "prefixed_ids scanner: table={}, scanned={scanned}, legacy_columns={legacy}",
                table.name
            );
            remaining += legacy;
        }
        remaining
    }

    #[test]
    #[ignore = "requires an explicitly provided scratch database copy"]
    fn prefixed_ids_backfill_sample() {
        let copy = PathBuf::from(env::var_os(BACKFILL_ENV).expect(COPY_REQUIRED));
        assert!(
            copy.to_string_lossy().contains("migration-benchmark"),
            "{COPY_REQUIRED}"
        );
        let temporary = tempfile::TempDir::new().unwrap();
        let mut database =
            SessionDatabase::open_state(&StateDir::from_path(temporary.path().to_owned())).unwrap();
        database.connection = Connection::open(&copy).unwrap();
        database
            .connection
            .pragma_update(None, "journal_mode", "WAL")
            .unwrap();
        let transaction = database.connection.transaction().unwrap();
        transaction.execute_batch("DROP TABLE history_search_docs; DROP TABLE history_search_cursors; DROP TABLE history_search;").unwrap();
        transaction
            .execute_batch(crate::history_search::TABLES)
            .unwrap();
        transaction.commit().unwrap();
        let total: i64 = database.connection.query_row("SELECT (SELECT count(*) FROM main_history_items) + (SELECT count(*) FROM subagent_history_items)", [], |row| row.get(0)).unwrap();
        let started = Instant::now();
        let progress = database
            .catch_up_history(&HistoryScope::All, started + BACKFILL_SAMPLE)
            .unwrap();
        let docs: i64 = database
            .connection
            .query_row("SELECT count(*) FROM history_search_docs", [], |row| {
                row.get(0)
            })
            .unwrap();
        eprintln!(
            "prefixed_ids backfill: indexed_items={}, docs={docs}, pending_sessions={}, total_items={total}, elapsed={:?}",
            progress.indexed_items,
            progress.pending_sessions,
            started.elapsed()
        );
        assert!(docs > 0, "{CANONICAL}");
    }

    #[test]
    #[ignore = "requires an explicitly provided scratch database copy"]
    fn prefixed_ids_real_copy_benchmark() {
        let path = PathBuf::from(env::var(BENCHMARK_ENV).expect(COPY_REQUIRED));
        assert!(
            path.to_string_lossy().contains("migration-benchmark"),
            "{COPY_REQUIRED}"
        );
        let mut connection = Connection::open(path).unwrap();
        connection
            .pragma_update(None, "foreign_keys", true)
            .unwrap();
        let started = Instant::now();
        let current_table = Mutex::new(None);
        MIGRATION.set(move |event| {
            if let MigrationEvent::Rewrite { table, total, .. } = event {
                let mut current = current_table.lock().unwrap();
                if *current != Some(table) {
                    eprintln!(
                        "prefixed_ids benchmark: table={table}, rows={total}, elapsed={:?}",
                        started.elapsed()
                    );
                    *current = Some(table);
                }
            }
        });
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .unwrap();
        let changed = rewrite_stored(&transaction).unwrap();
        transaction.commit().unwrap();
        MIGRATION.clear();
        eprintln!(
            "prefixed_ids benchmark: rewritten={changed}, elapsed={:?}",
            started.elapsed()
        );
        let scan_started = Instant::now();
        let remaining = scan_remaining(&connection);
        let faults: i64 = connection
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })
            .unwrap();
        eprintln!(
            "prefixed_ids scanner: remaining={remaining}, foreign_key_faults={faults}, elapsed={:?}",
            scan_started.elapsed()
        );
        assert_eq!(remaining, 0, "{IDEMPOTENT}");
        assert_eq!(faults, 0, "{FOREIGN_KEYS}");
    }
}
