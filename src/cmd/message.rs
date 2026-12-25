//! `caudra message`: agent messages from scripts and CI jobs, sent as
//! commands to the hub that holds this machine's mail.

mod subscriptions;
pub(in crate::cmd) mod tokens;

use std::env;
use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;

use caudra_agent::decisions::resolve_active_decisions;
use caudra_agent::origin_capture::SESSION_VARIABLE;
use caudra_agent::peers::hub::OWNER_ONLY;
use caudra_agent::peers::mail::{CommandAnswer, LogChannel, MailActor, MailCommand};
use caudra_agent::peers::setup::{Screening, SetupFacts, SetupLine, check, passed};
use caudra_agent::peers::{
    MAX_BODY_BYTES, PublishReceipt, RecipientReceipt, handle_address, literal,
};
use caudra_config::providers::ProvidersConfig;
use caudra_config::{Config, LinkConfig, LinkService};
use caudra_lua::PluginHost;
use caudra_providers::{PEER_SCRIPT_SENDER, PEER_SESSION_SENDER, PeerAudience};
use caudra_serve::{hub_reach, mail_command, pause_mail, services_in_force};
use caudra_storage::StateDir;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::messages::{
    DeliveryRecord, GroupChange, GroupPolicy, MessageRef, MessageSender, StoredMessage,
    WorkAttempt, WorkCounts, WorkDetail, WorkFilter, WorkGroup, WorkItem, WorkOwner, WorkState,
};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::{GENERAL, SpaceError, SpaceTree, is_divided};
use color_eyre::Result;
use color_eyre::eyre::{Context, Report, bail, eyre};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::Serialize;

use super::load_config;
use crate::cli::{Cli, GroupAction, MessageAction, MessageArgs, WorkAction, WorkTarget};

const LOCAL_ONLY: &str = "agent messaging uses this machine's persistent storage; drop --ephemeral";
const NEEDS_TEXT: &str = "pass the message text as an argument or pipe it on stdin";
const NO_RECIPIENT: &str = "name the recipient with --to or --to-session";
const SAVED_NAME_UNREAD: &str = "warning: could not read the session's saved messaging name, so the message reaches it only while it is live";
const TEXT_TOO_LONG: &str = "message text exceeds 32 KiB";
const NOT_UTF8: &str = "message text on stdin is not UTF-8";
const UNEXPECTED_ANSWER: &str =
    "the messaging hub answered with something other than what was asked";
const NEWLINE: &[u8] = b"\n";
const CARRIAGE_RETURN: &[u8] = b"\r";
const TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";
const ADMITTED: [&str; 2] = ["queued", "held"];
const INDENT: &str = "  ";
const RECIPIENT_PREFIX: &str = "  -> ";
pub(in crate::cmd) const SEPARATOR: &str = " · ";
const UNKNOWN_SESSION: &str = "unknown session";
const UNKNOWN_TIME: &str = "-";
const NO_MESSAGES: &str = "No recorded messages";
const RECIPIENT: &str = "recipient";
const RECIPIENTS: &str = "recipients";
const SKIPPED: &str = "skipped past max_fanout";
const QUEUED_WORK: &str = "Queued work";
const NO_GROUPS: &str = "No consumer groups";
const NO_WORK: &str = "No work items";
const NO_WORK_YET: &str = "no work yet";
const PAUSED_GROUP: &str = "Paused group";
const RESUMED_GROUP: &str = "Resumed group";
const DELETED_GROUP: &str = "Deleted group";
const PAUSED: &str = "paused";
const MAIL_PAUSED: &str =
    "Mail paused: the hub queues messages and wakes no agent until you resume";
const MAIL_RESUMED: &str = "Mail resumed: the hub delivers what it queued";
/// Work a member holds, whether leased or pausing.
const ACTIVE: &str = "active";
const PATTERN_SEPARATOR: &str = ", ";
const REASON_LABEL: &str = "reason";
const RESULT_LABEL: &str = "result";
const ATTEMPT_LABEL: &str = "attempt";
const RETRY_REPEATS: &str = "warning: earlier attempts may already have had effects; the next member repeats the work from the start";

/// Refuses a command that shows every space in the shell of a session, once
/// the machine of `state` has a space besides General.
pub(super) fn require_owner(state: &StateDir) -> Result<()> {
    if env::var_os(SESSION_VARIABLE).is_some() && is_divided(state)? {
        bail!(OWNER_ONLY);
    }
    Ok(())
}

/// Who runs this command: the session whose shell started it, else the owner.
fn calling_actor(state: &StateDir) -> Result<MailActor> {
    let Some(session) = env::var_os(SESSION_VARIABLE) else {
        return Ok(MailActor::Owner);
    };
    let session = session.to_str().and_then(|id| id.parse().ok());
    session_actor(state, session.ok_or_else(|| eyre!(UNKNOWN_SESSION))?)
}

fn session_actor(state: &StateDir, session: SessionId) -> Result<MailActor> {
    let space = match SessionDatabase::open_with_spaces(state)? {
        Some(database) => database.spaces().settled_space(session)?,
        None => Some(GENERAL),
    };
    let space = space.ok_or_else(|| eyre!(UNKNOWN_SESSION))?;
    Ok(MailActor::Session { session, space })
}

pub fn run(action: MessageAction, cli: &Cli) -> Result<ExitCode> {
    if cli.ephemeral {
        bail!(LOCAL_ONLY);
    }
    let cwd = env::current_dir().context("read the working directory")?;
    let config = load_config(&PluginHost::disabled(), cli, &cwd)?;
    let state = StateDir::resolve().context("resolve data directory")?;
    if !matches!(
        action,
        MessageAction::Send { .. }
            | MessageAction::Publish { .. }
            | MessageAction::Broadcast { .. }
    ) {
        require_owner(&state)?;
    }
    let actor = calling_actor(&state)?;
    if let MessageAction::Check = action {
        let facts = setup_facts(&state, &config, actor)?;
        return write_check(&check(&facts), &mut io::stdout().lock());
    }
    on_machine(
        &state,
        &config.link,
        actor,
        action,
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    )
}

/// What the setup check of `actor` reads of this machine: its link, the hub
/// that holds its mail, and the decision engine its sessions screen with.
/// Messaging works wherever the state directory resolves, which `state` shows
/// it did; only the server knows whether its push sender started.
fn setup_facts(state: &StateDir, config: &Config, actor: MailActor) -> Result<SetupFacts> {
    let decisions = resolve_active_decisions(&config.decisions, state, ProvidersConfig::load)
        .context("resolve the active decision endpoint")?;
    Ok(SetupFacts {
        messaging: true,
        mail_service: services_in_force(state.persistent_path())
            .ok()
            .map(|services| services.contains(&LinkService::Mail)),
        hub: hub_reach(state, &config.link, actor),
        screening: Some(Screening {
            engine: decisions.endpoint.map(|endpoint| endpoint.name),
            mode: decisions.features.content_screening,
        }),
        push: None,
    })
}

/// Prints `lines` as `level: text`, failing when one is an error.
fn write_check(lines: &[SetupLine], out: &mut impl Write) -> Result<ExitCode> {
    for line in lines {
        writeln!(out, "{}: {}", line.level.label(), line.text)?;
    }
    Ok(if passed(lines) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Runs `action` of `actor` for the machine whose state is `state`: its
/// ingress tokens on the hub its own server runs, and every other command on
/// the hub that `link` chooses to hold its mail.
pub(in crate::cmd) fn on_machine(
    state: &StateDir,
    link: &LinkConfig,
    actor: MailActor,
    action: MessageAction,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> Result<ExitCode> {
    match action {
        MessageAction::Tokens { action } => {
            tokens::run(state, action, out, warnings)?;
            return Ok(ExitCode::SUCCESS);
        }
        MessageAction::Subscriptions { action } => {
            subscriptions::run(state, action, out)?;
            return Ok(ExitCode::SUCCESS);
        }
        MessageAction::Pause | MessageAction::Resume => {
            let paused = pause_mail(state, matches!(action, MessageAction::Pause))?.paused;
            writeln!(out, "{}", if paused { MAIL_PAUSED } else { MAIL_RESUMED })?;
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }
    let saved_name = match &action {
        MessageAction::Send {
            to_session: Some(session),
            ..
        } => match saved_name(state, &actor, *session) {
            Ok(name) => name,
            Err(error) => {
                writeln!(warnings, "{SAVED_NAME_UNREAD}: {error}")?;
                None
            }
        },
        _ => None,
    };
    let mut hub = |command| {
        mail_command(
            state,
            link,
            MailCommand::As {
                actor: actor.clone(),
                request: Box::new(command),
            },
        )
        .map_err(Report::new)
    };
    execute(&mut hub, action, saved_name, out, warnings)
}

/// The messaging name `session` saved, which a session of another space does
/// not learn.
fn saved_name(
    state: &StateDir,
    actor: &MailActor,
    session: SessionId,
) -> Result<Option<String>, SpaceError> {
    let database = SessionDatabase::open_read_only(state)?;
    if let MailActor::Session { space, .. } = actor
        && database.spaces().settled_space(session)?.as_ref() != Some(space)
    {
        return Ok(None);
    }
    Ok(database.saved_messaging_name(session)?)
}

/// Runs `action` with the hub `ask` answers for, printing on `out` and
/// warnings on `warnings`. A send to a session goes to `saved_name` while no
/// copy of the session is live.
fn execute(
    ask: &mut impl FnMut(MailCommand) -> Result<CommandAnswer>,
    action: MessageAction,
    saved_name: Option<String>,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> Result<ExitCode> {
    let (message, command) = match action {
        MessageAction::Log {
            topic,
            broadcast,
            with,
            limit,
            json,
        } => {
            let channel = match (topic, with) {
                (Some(pattern), _) => LogChannel::Topics { pattern },
                (None, Some(handle)) => LogChannel::With { handle },
                (None, None) if broadcast => LogChannel::Broadcast,
                (None, None) => LogChannel::All,
            };
            print_log(ask, channel, limit, json, out)?;
            return Ok(ExitCode::SUCCESS);
        }
        MessageAction::Group { action } => {
            manage_group(ask, action, out)?;
            return Ok(ExitCode::SUCCESS);
        }
        MessageAction::Work { action } => {
            manage_work(ask, action, out, warnings)?;
            return Ok(ExitCode::SUCCESS);
        }
        MessageAction::Tokens { .. }
        | MessageAction::Subscriptions { .. }
        | MessageAction::Pause
        | MessageAction::Resume
        | MessageAction::Check => {
            unreachable!(
                "tokens, subscriptions, the pause switch and the setup check never reach a mail hub"
            )
        }
        MessageAction::Publish { topic, message } => {
            let text = message_text(&message)?;
            let command = MailCommand::Publish {
                from: message.from.clone(),
                topic,
                text,
                key: message.key.clone(),
                quiet: message.quiet,
            };
            (message, command)
        }
        MessageAction::Broadcast { message } => {
            let text = message_text(&message)?;
            let command = MailCommand::Broadcast {
                from: message.from.clone(),
                text,
                key: message.key.clone(),
                quiet: message.quiet,
            };
            (message, command)
        }
        MessageAction::Send {
            to,
            to_session,
            message,
        } => {
            let text = message_text(&message)?;
            let (from, key, quiet) = (message.from.clone(), message.key.clone(), message.quiet);
            let command = match (to, to_session) {
                (Some(to), _) => MailCommand::Send {
                    from,
                    to,
                    text,
                    key,
                    quiet,
                },
                (None, Some(session)) => MailCommand::SendToSession {
                    from,
                    session,
                    saved_name,
                    text,
                    key,
                    quiet,
                },
                (None, None) => bail!(NO_RECIPIENT),
            };
            (message, command)
        }
    };
    let receipt = receipt(ask(command)?)?;
    if message.json {
        writeln!(out, "{}", serde_json::to_string(&receipt)?)?;
    } else {
        write!(out, "{}", render_receipt(&receipt))?;
    }
    Ok(if succeeded(&receipt) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn message_text(message: &MessageArgs) -> Result<String> {
    match &message.text {
        Some(text) => Ok(text.clone()),
        None if io::stdin().is_terminal() => Err(eyre!(NEEDS_TEXT)),
        None => read_text(io::stdin().lock()),
    }
}

/// Reads at most the body limit plus the line ending a pipe such as `echo`
/// adds, which the message drops.
fn read_text(reader: impl Read) -> Result<String> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_BODY_BYTES + CARRIAGE_RETURN.len() + NEWLINE.len() + 1) as u64)
        .read_to_end(&mut bytes)
        .context("read the message text from stdin")?;
    let body = bytes.strip_suffix(NEWLINE).map_or(&bytes[..], |line| {
        line.strip_suffix(CARRIAGE_RETURN).unwrap_or(line)
    });
    if body.len() > MAX_BODY_BYTES {
        bail!(TEXT_TOO_LONG);
    }
    String::from_utf8(body.to_vec()).map_err(|_| eyre!(NOT_UTF8))
}

/// The hub's refusal as the error it is, or [`UNEXPECTED_ANSWER`].
fn unexpected(answer: CommandAnswer) -> Report {
    match answer {
        CommandAnswer::Refused { reason } => eyre!(reason),
        _ => eyre!(UNEXPECTED_ANSWER),
    }
}

fn receipt(answer: CommandAnswer) -> Result<PublishReceipt> {
    match answer {
        CommandAnswer::Receipt { receipt, .. } => Ok(receipt),
        answer => Err(unexpected(answer)),
    }
}

fn group(answer: CommandAnswer) -> Result<WorkGroup> {
    match answer {
        CommandAnswer::Group { group } => Ok(group),
        answer => Err(unexpected(answer)),
    }
}

fn work_item(answer: CommandAnswer) -> Result<WorkItem> {
    match answer {
        CommandAnswer::WorkItem { item } => Ok(item),
        answer => Err(unexpected(answer)),
    }
}

fn work_detail(answer: CommandAnswer) -> Result<WorkDetail> {
    match answer {
        CommandAnswer::WorkDetail { detail } => Ok(detail),
        answer => Err(unexpected(answer)),
    }
}

/// A publication succeeds once recorded, even with no live recipient,
/// because its record serves catch-up. A direct message succeeds only when
/// its recipient admitted it.
fn succeeded(receipt: &PublishReceipt) -> bool {
    !receipt.audience.is_direct()
        || receipt
            .recipients
            .iter()
            .all(|recipient| ADMITTED.contains(&recipient.status.as_str()))
}

fn render_receipt(receipt: &PublishReceipt) -> String {
    let count = receipt.recipients.len();
    let noun = if count == 1 { RECIPIENT } else { RECIPIENTS };
    let mut summary = format!("{count} {noun}");
    if receipt.skipped > 0 {
        summary.push_str(&format!(", {} {SKIPPED}", receipt.skipped));
    }
    let name = &receipt.message_id;
    let mut text = match &receipt.audience {
        PeerAudience::Direct => format!("Sent {name} ({summary})\n"),
        audience => format!(
            "Published {name} to {} ({summary})\n",
            literal(&audience.to_string(), false)
        ),
    };
    for recipient in &receipt.recipients {
        text.push_str(&format!(
            "{INDENT}{}: {}",
            recipient_name(recipient),
            literal(&recipient.status, false)
        ));
        if let Some(reason) = &recipient.reason {
            text.push_str(SEPARATOR);
            text.push_str(&literal(reason, false));
        }
        text.push('\n');
    }
    for queued in &receipt.queued {
        text.push_str(&format!(
            "{QUEUED_WORK} {} for group {}\n",
            queued.work,
            literal(&queued.group, false)
        ));
    }
    text
}

fn recipient_name(recipient: &RecipientReceipt) -> String {
    match &recipient.handle {
        Some(handle) => literal(&handle_address(handle), false),
        None => literal(&recipient.title, false),
    }
}

/// Prints the newest `limit` messages on `channel`, oldest first.
fn print_log(
    ask: &mut impl FnMut(MailCommand) -> Result<CommandAnswer>,
    channel: LogChannel,
    limit: u32,
    json: bool,
    out: &mut impl Write,
) -> Result<()> {
    let mut entries = match ask(MailCommand::Log { channel, limit })? {
        CommandAnswer::Log { entries } => entries,
        answer => return Err(unexpected(answer)),
    };
    entries.reverse();
    if entries.is_empty() && !json {
        writeln!(out, "{NO_MESSAGES}")?;
    }
    for entry in &entries {
        if json {
            let entry = LogEntry::new(&entry.message, &entry.deliveries);
            writeln!(out, "{}", serde_json::to_string(&entry)?)?;
        } else {
            write!(out, "{}", render_entry(&entry.message, &entry.deliveries))?;
        }
    }
    Ok(())
}

fn manage_group(
    ask: &mut impl FnMut(MailCommand) -> Result<CommandAnswer>,
    action: GroupAction,
    out: &mut impl Write,
) -> Result<()> {
    match action {
        GroupAction::Create {
            group: name,
            topics,
            policy,
            json,
        } => {
            let defaults = GroupPolicy::default();
            let policy = GroupPolicy {
                concurrency: policy.concurrency.unwrap_or(defaults.concurrency),
                max_attempts: policy.attempts.unwrap_or(defaults.max_attempts),
                max_backlog: policy.backlog.unwrap_or(defaults.max_backlog),
            };
            let created = group(ask(MailCommand::CreateGroup {
                name: name.name,
                patterns: topics,
                policy,
            })?)?;
            write_group(out, &created, json)
        }
        GroupAction::List { json } => {
            let groups = match ask(MailCommand::Groups)? {
                CommandAnswer::Groups { groups } => groups,
                answer => return Err(unexpected(answer)),
            };
            if groups.is_empty() && !json {
                writeln!(out, "{NO_GROUPS}")?;
            }
            groups
                .iter()
                .try_for_each(|group| write_group(out, group, json))
        }
        GroupAction::Show { group: name, json } => {
            let shown = group(ask(MailCommand::Group { name: name.name })?)?;
            write_group(out, &shown, json)
        }
        GroupAction::Update {
            group: name,
            topics,
            policy,
            json,
        } => {
            let change = GroupChange {
                patterns: (!topics.is_empty()).then_some(topics),
                concurrency: policy.concurrency,
                max_attempts: policy.attempts,
                max_backlog: policy.backlog,
                paused: None,
            };
            let changed = group(ask(MailCommand::ChangeGroup {
                name: name.name,
                change,
            })?)?;
            write_group(out, &changed, json)
        }
        GroupAction::Pause(name) => pause_group(ask, name.name, true, out),
        GroupAction::Resume(name) => pause_group(ask, name.name, false, out),
        GroupAction::Delete(name) => {
            match ask(MailCommand::DeleteGroup {
                name: name.name.clone(),
            })? {
                CommandAnswer::Deleted => {}
                answer => return Err(unexpected(answer)),
            }
            Ok(writeln!(
                out,
                "{DELETED_GROUP} {}",
                literal(&name.name, false)
            )?)
        }
    }
}

fn pause_group(
    ask: &mut impl FnMut(MailCommand) -> Result<CommandAnswer>,
    name: String,
    paused: bool,
    out: &mut impl Write,
) -> Result<()> {
    let change = GroupChange {
        paused: Some(paused),
        ..GroupChange::default()
    };
    let changed = group(ask(MailCommand::ChangeGroup { name, change })?)?;
    let done = if paused { PAUSED_GROUP } else { RESUMED_GROUP };
    Ok(writeln!(out, "{done} {}", literal(&changed.name, false))?)
}

/// Runs a work command. Retrying an item that was attempted before warns on
/// `warnings`, because the next member starts it over.
fn manage_work(
    ask: &mut impl FnMut(MailCommand) -> Result<CommandAnswer>,
    action: WorkAction,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> Result<()> {
    match action {
        WorkAction::List {
            group,
            states,
            limit,
            before,
            json,
        } => {
            let filter = WorkFilter {
                group,
                states: states.into_iter().map(WorkState::from).collect(),
                ..WorkFilter::default()
            };
            let items = match ask(MailCommand::Work {
                filter,
                before,
                limit,
            })? {
                CommandAnswer::Work { items } => items,
                answer => return Err(unexpected(answer)),
            };
            if items.is_empty() && !json {
                writeln!(out, "{NO_WORK}")?;
            }
            items
                .iter()
                .try_for_each(|item| write_work(out, item, json))
        }
        WorkAction::Show(WorkTarget { work, json }) => {
            let detail = work_detail(ask(MailCommand::WorkDetail { work })?)?;
            if json {
                let entry = WorkDetailEntry::new(&detail);
                writeln!(out, "{}", serde_json::to_string(&entry)?)?;
            } else {
                write!(out, "{}", render_work_detail(&detail))?;
            }
            Ok(())
        }
        WorkAction::Retry(WorkTarget { work, json }) => {
            let attempted = !work_detail(ask(MailCommand::WorkDetail { work: work.clone() })?)?
                .attempts
                .is_empty();
            let item = work_item(ask(MailCommand::RetryWork { work })?)?;
            if attempted {
                writeln!(warnings, "{RETRY_REPEATS}")?;
            }
            write_work(out, &item, json)
        }
        WorkAction::Pause(WorkTarget { work, json }) => {
            write_work(out, &work_item(ask(MailCommand::HoldWork { work })?)?, json)
        }
        WorkAction::Cancel(WorkTarget { work, json }) => write_work(
            out,
            &work_item(ask(MailCommand::CancelWork { work })?)?,
            json,
        ),
    }
}

fn write_group(out: &mut impl Write, group: &WorkGroup, json: bool) -> Result<()> {
    if json {
        writeln!(out, "{}", serde_json::to_string(&GroupEntry::new(group))?)?;
    } else {
        write!(out, "{}", render_group(group))?;
    }
    Ok(())
}

fn write_work(out: &mut impl Write, item: &WorkItem, json: bool) -> Result<()> {
    if json {
        writeln!(out, "{}", serde_json::to_string(&WorkEntry::new(item))?)?;
    } else {
        write!(out, "{}", render_work(item))?;
    }
    Ok(())
}

/// One stored message as a script reads it. Session ids and routes stay out.
#[derive(Serialize)]
struct LogEntry<'a> {
    seq: i64,
    message_id: &'a str,
    sent_ms: u64,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    topic: Option<&'a str>,
    sender: LogSender<'a>,
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread: Option<LogThread<'a>>,
    recipients: Vec<LogRecipient<'a>>,
}

/// The first message of the topic thread a reply belongs to, and the message it answers.
#[derive(Serialize)]
struct LogThread<'a> {
    root: LogReference<'a>,
    parent: LogReference<'a>,
}

#[derive(Serialize)]
struct LogReference<'a> {
    seq: i64,
    message_id: &'a str,
}

impl<'a> LogReference<'a> {
    fn new(reference: &'a MessageRef) -> Self {
        Self {
            seq: reference.seq,
            message_id: &reference.message_id,
        }
    }
}

#[derive(Serialize)]
struct LogSender<'a> {
    name: &'a str,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    handle: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<&'a str>,
}

#[derive(Serialize)]
struct LogRecipient<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    handle: Option<&'a str>,
    status: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
}

impl<'a> LogEntry<'a> {
    fn new(stored: &'a StoredMessage, recipients: &'a [DeliveryRecord]) -> Self {
        let message = &stored.message;
        Self {
            seq: stored.seq,
            message_id: &message.message_id,
            sent_ms: message.created_ms,
            kind: message.audience.kind(),
            topic: message.audience.topic(),
            sender: LogSender::new(&message.sender),
            text: &message.text,
            reply_to: message.reply_to.as_deref(),
            thread: message.thread.as_ref().map(|thread| LogThread {
                root: LogReference::new(&thread.root),
                parent: LogReference::new(&thread.parent),
            }),
            recipients: recipients
                .iter()
                .map(|recipient| LogRecipient {
                    name: recipient.recipient_name.as_deref(),
                    handle: recipient.recipient_handle.as_deref(),
                    status: &recipient.status,
                    reason: recipient.reason.as_deref(),
                })
                .collect(),
        }
    }
}

impl<'a> LogSender<'a> {
    fn new(sender: &'a MessageSender) -> Self {
        Self {
            name: &sender.name,
            kind: if sender.external {
                PEER_SCRIPT_SENDER
            } else {
                PEER_SESSION_SENDER
            },
            handle: sender.handle.as_deref(),
            cwd: sender.cwd.as_deref(),
        }
    }
}

/// One consumer group as a script reads it.
#[derive(Serialize)]
struct GroupEntry<'a> {
    name: &'a str,
    patterns: &'a [String],
    concurrency: u32,
    max_attempts: u32,
    max_backlog: u32,
    paused: bool,
    created_ms: u64,
    counts: CountsEntry,
}

#[derive(Serialize)]
struct CountsEntry {
    pending: u64,
    active: u64,
    paused: u64,
    completed: u64,
    failed: u64,
    cancelled: u64,
}

/// One work item as a script reads it. Session ids, internal ids, and lease
/// tokens stay out.
#[derive(Serialize)]
struct WorkEntry<'a> {
    name: &'a str,
    group: &'a str,
    state: &'static str,
    attempts: u32,
    max_attempts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    topic: Option<&'a str>,
    message_id: &'a str,
    publisher: LogSender<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<OwnerEntry<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<&'a str>,
    available_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    lease_until_ms: Option<u64>,
    created_ms: u64,
    updated_ms: u64,
}

#[derive(Serialize)]
struct OwnerEntry<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    handle: Option<&'a str>,
}

/// A work item with the text it carries and every attempt at it, across retries.
#[derive(Serialize)]
struct WorkDetailEntry<'a> {
    #[serde(flatten)]
    item: WorkEntry<'a>,
    text: &'a str,
    attempt_history: Vec<AttemptEntry<'a>>,
}

#[derive(Serialize)]
struct AttemptEntry<'a> {
    attempt: u32,
    owner: OwnerEntry<'a>,
    started_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a str>,
}

impl<'a> GroupEntry<'a> {
    fn new(group: &'a WorkGroup) -> Self {
        let WorkCounts {
            pending,
            active,
            paused,
            completed,
            failed,
            cancelled,
        } = group.counts;
        Self {
            name: &group.name,
            patterns: &group.patterns,
            concurrency: group.policy.concurrency,
            max_attempts: group.policy.max_attempts,
            max_backlog: group.policy.max_backlog,
            paused: group.paused,
            created_ms: group.created_ms,
            counts: CountsEntry {
                pending,
                active,
                paused,
                completed,
                failed,
                cancelled,
            },
        }
    }
}

impl<'a> WorkEntry<'a> {
    fn new(item: &'a WorkItem) -> Self {
        let message = &item.message.message;
        Self {
            name: &item.name,
            group: &item.group,
            state: item.state.as_str(),
            attempts: item.attempts,
            max_attempts: item.max_attempts,
            topic: message.audience.topic(),
            message_id: &message.message_id,
            publisher: LogSender::new(&message.sender),
            owner: item.owner.as_ref().map(OwnerEntry::new),
            reason: item.reason.as_deref(),
            result: item.result.as_deref(),
            available_ms: item.available_ms,
            lease_until_ms: item.lease_until_ms,
            created_ms: item.created_ms,
            updated_ms: item.updated_ms,
        }
    }
}

impl<'a> OwnerEntry<'a> {
    fn new(owner: &'a WorkOwner) -> Self {
        Self {
            name: owner.name.as_deref(),
            handle: owner.handle.as_deref(),
        }
    }
}

impl<'a> WorkDetailEntry<'a> {
    fn new(detail: &'a WorkDetail) -> Self {
        Self {
            item: WorkEntry::new(&detail.item),
            text: &detail.item.message.message.text,
            attempt_history: detail
                .attempts
                .iter()
                .map(|attempt| AttemptEntry {
                    attempt: attempt.attempt,
                    owner: OwnerEntry::new(&attempt.owner),
                    started_ms: attempt.started_ms,
                    ended_ms: attempt.ended_ms,
                    outcome: attempt.outcome.as_deref(),
                    detail: attempt.detail.as_deref(),
                })
                .collect(),
        }
    }
}

fn render_entry(stored: &StoredMessage, recipients: &[DeliveryRecord]) -> String {
    let message = &stored.message;
    let sender = &message.sender;
    let mut from = literal(&sender.name, false);
    if let Some(handle) = &sender.handle {
        from.push(' ');
        from.push_str(&literal(&handle_address(handle), false));
    }
    if sender.external {
        from.push_str(&format!(" ({PEER_SCRIPT_SENDER})"));
    }
    let audience = match message.audience.topic() {
        Some(topic) => format!("{} {}", message.audience.kind(), literal(topic, false)),
        None => message.audience.kind().to_owned(),
    };
    let mut text = format!(
        "{}{SEPARATOR}{audience}{SEPARATOR}{from}\n",
        local_time(message.created_ms)
    );
    for line in literal(&message.text, true).lines() {
        text.push_str(INDENT);
        text.push_str(line);
        text.push('\n');
    }
    for recipient in recipients {
        let name = session_name(
            recipient.recipient_handle.as_deref(),
            recipient.recipient_name.as_deref(),
        );
        text.push_str(&format!(
            "{RECIPIENT_PREFIX}{name}: {}",
            literal(&recipient.status, false)
        ));
        if let Some(reason) = &recipient.reason {
            text.push_str(SEPARATOR);
            text.push_str(&literal(reason, false));
        }
        text.push('\n');
    }
    text
}

fn session_name(handle: Option<&str>, name: Option<&str>) -> String {
    match (handle, name) {
        (Some(handle), _) => literal(&handle_address(handle), false),
        (None, Some(name)) => literal(name, false),
        (None, None) => UNKNOWN_SESSION.to_owned(),
    }
}

fn owner_name(owner: &WorkOwner) -> String {
    session_name(owner.handle.as_deref(), owner.name.as_deref())
}

fn render_group(group: &WorkGroup) -> String {
    let patterns: Vec<String> = group
        .patterns
        .iter()
        .map(|pattern| literal(pattern, false))
        .collect();
    let policy = &group.policy;
    let mut text = format!(
        "{}{SEPARATOR}topics {}{SEPARATOR}concurrency {}{SEPARATOR}attempts {}{SEPARATOR}backlog {}",
        literal(&group.name, false),
        patterns.join(PATTERN_SEPARATOR),
        policy.concurrency,
        policy.max_attempts,
        policy.max_backlog
    );
    if group.paused {
        text.push_str(SEPARATOR);
        text.push_str(PAUSED);
    }
    let counts = &group.counts;
    let tallies: Vec<String> = [
        (counts.pending, WorkState::Pending.as_str()),
        (counts.active, ACTIVE),
        (counts.paused, WorkState::Paused.as_str()),
        (counts.completed, WorkState::Completed.as_str()),
        (counts.failed, WorkState::Failed.as_str()),
        (counts.cancelled, WorkState::Cancelled.as_str()),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, state)| format!("{count} {state}"))
    .collect();
    let tally = if tallies.is_empty() {
        NO_WORK_YET.to_owned()
    } else {
        tallies.join(SEPARATOR)
    };
    text.push_str(&format!("\n{INDENT}{tally}\n"));
    text
}

fn render_work(item: &WorkItem) -> String {
    let mut text = format!(
        "{}{SEPARATOR}{}{SEPARATOR}{}{SEPARATOR}{}{SEPARATOR}{}/{} attempts",
        local_time(item.created_ms),
        item.name,
        literal(&item.group, false),
        item.state,
        item.attempts,
        item.max_attempts
    );
    if let Some(topic) = item.message.message.audience.topic() {
        text.push_str(SEPARATOR);
        text.push_str(&literal(topic, false));
    }
    if let Some(owner) = &item.owner {
        text.push_str(SEPARATOR);
        text.push_str(&owner_name(owner));
    }
    text.push('\n');
    for (label, value) in [(REASON_LABEL, &item.reason), (RESULT_LABEL, &item.result)] {
        if let Some(value) = value {
            text.push_str(&format!("{INDENT}{label}: {}\n", literal(value, false)));
        }
    }
    text
}

/// The item, when it last changed, every attempt at it, and the message it carries.
fn render_work_detail(detail: &WorkDetail) -> String {
    let item = &detail.item;
    let mut text = render_work(item);
    text.push_str(&format!("{INDENT}updated {}", local_time(item.updated_ms)));
    if let Some(until) = item.lease_until_ms {
        text.push_str(&format!("{SEPARATOR}leased until {}", local_time(until)));
    }
    text.push('\n');
    for attempt in &detail.attempts {
        text.push_str(&render_attempt(attempt));
    }
    text.push_str(&render_entry(&item.message, &[]));
    text
}

fn render_attempt(attempt: &WorkAttempt) -> String {
    let mut text = format!(
        "{INDENT}{ATTEMPT_LABEL} {}{SEPARATOR}{}{SEPARATOR}{}",
        attempt.attempt,
        owner_name(&attempt.owner),
        local_time(attempt.started_ms)
    );
    if let Some(ended) = attempt.ended_ms {
        text.push_str(&format!(" to {}", local_time(ended)));
    }
    for value in [&attempt.outcome, &attempt.detail].into_iter().flatten() {
        text.push_str(SEPARATOR);
        text.push_str(&literal(value, false));
    }
    text.push('\n');
    text
}

/// The spaces that name what `homes` hold, read only when one of them is not
/// General.
pub(super) fn naming_spaces(
    state: &StateDir,
    homes: impl IntoIterator<Item = SpaceId>,
) -> Result<SpaceTree> {
    if homes.into_iter().all(|home| home == GENERAL) {
        return Ok(SpaceTree::default());
    }
    Ok(SessionDatabase::open_state(state)?.spaces().tree()?)
}

pub(in crate::cmd) fn local_time(ms: u64) -> String {
    i64::try_from(ms)
        .ok()
        .and_then(|ms| Timestamp::from_millisecond(ms).ok())
        .map_or_else(
            || UNKNOWN_TIME.to_owned(),
            |timestamp| {
                timestamp
                    .to_zoned_datetime(TimeZone::system())
                    .strftime(TIME_FORMAT)
                    .to_string()
            },
        )
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::fs::{self, Permissions};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::process::ExitCode;

    use caudra_agent::peers::hub::{
        HubHistory, MailRouter, MemoryMailStore, REQUEST_CONFLICT, RouterOptions,
    };
    use caudra_agent::peers::mail::{CommandAnswer, MailActor, MailCommand, SenderNode};
    use caudra_agent::peers::setup::{HubReach, Level, SetupFacts, check};
    use caudra_agent::peers::{
        MAX_BODY_BYTES, NO_HUB, PublishReceipt, RecipientReceipt, history_retention,
    };
    use caudra_config::{LinkConfig, MessagingConfig};
    use caudra_providers::{PEER_SCRIPT_SENDER, PeerAudience};
    use caudra_serve::hub_reach;
    use caudra_storage::StateDir;
    use caudra_storage::id::SessionId;
    use caudra_storage::messages::{
        Assignment, DeliveryRecord, GroupPolicy, MessageAudience, MessageLog, MessageRef,
        MessageSender, MessageThread, NewMessage, QueuedWork, StoredMessage, WorkFence,
        WorkOutcome, WorkRefusal, WorkState, Worker,
    };
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::limits::Limits;
    use caudra_storage::spaces::{ALL_SPACES, GENERAL, NewSpace};
    use clap::Parser;
    use color_eyre::Result;
    use serde_json::{Value, json};
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    #[cfg(unix)]
    use super::on_machine;
    use super::{
        ATTEMPT_LABEL, DELETED_GROUP, INDENT, LogEntry, NO_GROUPS, NO_WORK, NO_WORK_YET, NOT_UTF8,
        PATTERN_SEPARATOR, PAUSED, PAUSED_GROUP, QUEUED_WORK, REASON_LABEL, RESUMED_GROUP,
        RETRY_REPEATS, SEPARATOR, SKIPPED, TEXT_TOO_LONG, UNKNOWN_SESSION, execute, read_text,
        render_entry, render_receipt, session_actor, succeeded, write_check,
    };
    use crate::cli::{Cli, Command};

    const TEXT: &str = "Nightly build 1042 failed";
    const HOSTILE: &str = "evil\u{1b}]0;forged\u{7}\u{202e}name";
    const HOSTILE_LINES: &str = "first\nsecond\u{1b}[31m";
    const MESSAGE_NAME: &str = "brisk-calm-otter";
    const TOPIC: &str = "ci.failures";
    const HANDLE: &str = "peer_ci-watcher";
    const LABEL: &str = "nightly-ci";
    const TITLE: &str = "Parser review";
    const SESSION: &str = "0193a5f6-0000-7000-8000-000000000001";
    const ROUTE: &str = "p1:host:session:generation";
    const ROOT_SEQ: i64 = 3;
    const ROOT_NAME: &str = "steady-pale-lark";
    const PARENT_SEQ: i64 = 5;
    const PARENT_NAME: &str = "quick-dark-moth";
    const CWD: &str = "/work/project";
    const QUEUED: &str = "queued";
    const HELD: &str = "held";
    const REFUSED: &str = "refused";
    const UNAVAILABLE: &str = "unavailable";
    const RATE_LIMITED: &str = "rate_limited";
    const UNKNOWN: &str = "unknown";
    const REASON: &str = "Receiver policy requires local approval";
    const SENT_MS: u64 = 1_790_000_000_000;
    const NOW_MS: u64 = SENT_MS + 60_000;
    const SECOND_MESSAGE_NAME: &str = "quiet-amber-heron";
    const THIRD_MESSAGE_NAME: &str = "bold-linen-finch";
    const GROUP: &str = "reviewers";
    const OTHER_GROUP: &str = "auditors";
    const EVERY_CI_TOPIC: &str = "ci.*";
    const DEPLOY_TOPIC: &str = "deploy";
    const WORK_NAME: &str = "steady-maple-wren";
    const WORKER_SESSION: &str = "0193a5f6-0000-7000-8000-000000000002";
    const WORKER_ROUTE: &str = "p1:host:worker:generation";
    const NOT_A_MESSAGE_COMMAND: &str = "expected a message command";
    const HUB_NODE: &str = "hub";
    const RETRY_KEY: &str = "build-1042";
    const OTHER_TEXT: &str = "Nightly build 1043 failed";
    const SPACE: &str = "Release";
    /// Keeps the fixed message times above within the hub's history.
    const KEPT_DAYS: u64 = 36_500;
    #[cfg(unix)]
    const OWNER_ONLY: u32 = 0o700;

    /// A hub with a history of its own, which `log` writes to as its sessions would.
    struct Fixture {
        log: MessageLog,
        hub: MailRouter<MemoryMailStore>,
        _root: TempDir,
    }

    fn history() -> Fixture {
        let root = tempdir().unwrap();
        let state = StateDir::from_path(root.path().to_path_buf());
        let messaging = MessagingConfig {
            history_days: KEPT_DAYS,
            ..MessagingConfig::default()
        };
        let log = MessageLog::open(&state, &history_retention(&messaging), NOW_MS).unwrap();
        let hub = MailRouter::with_history(
            MemoryMailStore::default(),
            SenderNode {
                id: HUB_NODE.into(),
                label: HUB_NODE.into(),
            },
            RouterOptions::default(),
            HubHistory::open(&state, &messaging).unwrap(),
        );
        Fixture {
            log,
            hub,
            _root: root,
        }
    }

    /// Runs `caudra message ARGS` against `ask`, returning its exit code, stdout and stderr.
    fn run_with(
        ask: &mut impl FnMut(MailCommand) -> Result<CommandAnswer>,
        args: &[&str],
    ) -> Result<(ExitCode, String, String)> {
        run_saved(ask, args, None)
    }

    /// [`run_with`] for a session that saved `saved_name` on this machine.
    fn run_saved(
        ask: &mut impl FnMut(MailCommand) -> Result<CommandAnswer>,
        args: &[&str],
        saved_name: Option<&str>,
    ) -> Result<(ExitCode, String, String)> {
        let cli = Cli::try_parse_from(["caudra", "message"].iter().chain(args)).unwrap();
        let Some(Command::Message { action }) = cli.command else {
            panic!("{NOT_A_MESSAGE_COMMAND}");
        };
        let (mut out, mut warnings) = (Vec::new(), Vec::new());
        let code = execute(
            ask,
            action,
            saved_name.map(str::to_owned),
            &mut out,
            &mut warnings,
        )?;
        Ok((
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(warnings).unwrap(),
        ))
    }

    /// Runs `caudra message ARGS` against the fixture's hub, returning stdout and stderr.
    fn run(fixture: &Fixture, args: &[&str]) -> Result<(String, String)> {
        let mut ask = |command| {
            Ok(smol::block_on(
                fixture.hub.command(fixture.hub.hub().clone(), command),
            ))
        };
        run_with(&mut ask, args).map(|(_, out, warnings)| (out, warnings))
    }

    fn create_group(fixture: &Fixture) {
        run(fixture, &["group", "create", GROUP, "--topic", TOPIC]).unwrap();
    }

    fn json_lines(text: &str) -> Vec<Value> {
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// Publishes `text` on `TOPIC` as `id` and returns the one work item it queued.
    fn publish(log: &mut MessageLog, id: &str, text: &str) -> String {
        let message = NewMessage {
            message_id: id.into(),
            text: text.into(),
            ..stored(LABEL, TEXT, true).message
        };
        let mut recorded = log.record_publication(&message, &[], usize::MAX).unwrap();
        recorded.work.remove(0).work
    }

    /// Claims the oldest item for a worker session that then reports it failed.
    fn fail_once(
        log: &mut MessageLog,
        owner: &str,
        handle: Option<&str>,
        reason: &str,
    ) -> Assignment {
        let worker = Worker {
            session: WORKER_SESSION.into(),
            route: WORKER_ROUTE.into(),
            name: Some(owner.into()),
            handle: handle.map(str::to_owned),
        };
        let assignment = log
            .claim_work(&worker, &[GROUP.into()], NOW_MS, |_| true)
            .unwrap()
            .unwrap();
        let fence = WorkFence::Lease(assignment.token.clone());
        let outcome = WorkOutcome::Failed(reason.into());
        log.finish_work(&assignment.work.name, &fence, &outcome, NOW_MS)
            .unwrap();
        assignment
    }

    fn recipient(status: &str, handle: Option<&str>, title: &str) -> RecipientReceipt {
        RecipientReceipt {
            target: String::new(),
            title: title.into(),
            handle: handle.map(str::to_owned),
            status: status.into(),
            reason: None,
        }
    }

    fn receipt(audience: PeerAudience, statuses: &[&str]) -> PublishReceipt {
        PublishReceipt {
            message_id: MESSAGE_NAME.into(),
            audience,
            recipients: statuses
                .iter()
                .map(|status| recipient(status, Some(HANDLE), TITLE))
                .collect(),
            skipped: 0,
            queued: Vec::new(),
        }
    }

    fn topic() -> PeerAudience {
        PeerAudience::Topic {
            topic: TOPIC.into(),
        }
    }

    fn stored(name: &str, text: &str, external: bool) -> StoredMessage {
        StoredMessage {
            seq: 7,
            message: NewMessage {
                message_id: MESSAGE_NAME.into(),
                audience: MessageAudience::Topic(TOPIC.into()),
                sender: MessageSender {
                    route: ROUTE.into(),
                    session: SESSION.into(),
                    name: name.into(),
                    handle: None,
                    cwd: Some(CWD.into()),
                    mode: "build".into(),
                    permission: "ask".into(),
                    external,
                    hook: None,
                    node: None,
                    token: None,
                    node_label: None,
                    hold: false,
                    space: None,
                },
                text: text.into(),
                reply_to: None,
                created_ms: SENT_MS,
                thread: None,
            },
            replies: 0,
        }
    }

    fn delivery(name: &str, handle: Option<&str>) -> DeliveryRecord {
        DeliveryRecord {
            seq: 7,
            recipient_session: SESSION.into(),
            recipient_name: Some(name.into()),
            recipient_handle: handle.map(str::to_owned),
            status: HELD.into(),
            reason: Some(REASON.into()),
            updated_ms: SENT_MS,
            space: None,
        }
    }

    #[test_case(b"text\n", Ok("text"); "line_feed")]
    #[test_case(b"text\r\n", Ok("text"); "carriage_return_line_feed")]
    #[test_case(b"text\n\n", Ok("text\n"); "only_one_line_end")]
    #[test_case(b"text", Ok("text"); "no_line_end")]
    #[test_case(b"\xff\xfe", Err(NOT_UTF8); "invalid_utf8")]
    fn stdin_text_drops_one_line_end(input: &[u8], expected: Result<&str, &str>) {
        let read = read_text(input).map_err(|error| error.to_string());
        assert_eq!(read, expected.map(str::to_owned).map_err(str::to_owned));
    }

    #[test_case(MAX_BODY_BYTES, "\r\n", true; "limit_with_line_end")]
    #[test_case(MAX_BODY_BYTES + 1, "", false; "one_byte_over")]
    #[test_case(MAX_BODY_BYTES * 4, "", false; "far_over")]
    fn stdin_text_is_bounded(length: usize, line_end: &str, fits: bool) {
        let input = format!("{}{line_end}", "a".repeat(length));
        let read = read_text(input.as_bytes());
        match read {
            Ok(text) => {
                assert!(fits);
                assert_eq!(text.len(), MAX_BODY_BYTES);
            }
            Err(error) => {
                assert!(!fits);
                assert_eq!(error.to_string(), TEXT_TOO_LONG);
            }
        }
    }

    #[test_case(topic(), &[], true; "publication_without_recipients")]
    #[test_case(PeerAudience::Broadcast, &[REFUSED, UNKNOWN], true; "publication_any_outcome")]
    #[test_case(PeerAudience::Direct, &[QUEUED], true; "direct_queued")]
    #[test_case(PeerAudience::Direct, &[HELD], true; "direct_held")]
    #[test_case(PeerAudience::Direct, &[REFUSED], false; "direct_refused")]
    #[test_case(PeerAudience::Direct, &[UNAVAILABLE], false; "direct_unavailable")]
    #[test_case(PeerAudience::Direct, &[RATE_LIMITED], false; "direct_rate_limited")]
    #[test_case(PeerAudience::Direct, &[UNKNOWN], false; "direct_unknown")]
    fn exit_status_follows_the_audience(audience: PeerAudience, statuses: &[&str], ok: bool) {
        assert_eq!(succeeded(&receipt(audience, statuses)), ok);
    }

    #[test]
    fn receipts_name_recipients_and_escape_their_titles() {
        let mut receipt = receipt(topic(), &[QUEUED]);
        receipt.recipients.push(RecipientReceipt {
            reason: Some(REASON.into()),
            ..recipient(HELD, None, HOSTILE)
        });
        receipt.skipped = 3;
        let text = render_receipt(&receipt);
        let mut lines = text.lines();
        let header = lines.next().unwrap();
        assert!(
            header.contains(MESSAGE_NAME) && header.contains(TOPIC),
            "{header}"
        );
        assert!(header.contains(&format!("3 {SKIPPED}")), "{header}");
        assert!(
            lines
                .next()
                .unwrap()
                .contains(&format!("@{HANDLE}: {QUEUED}"))
        );
        let held = lines.next().unwrap();
        assert!(held.contains(REASON), "{held}");
        assert!(!text.contains(['\u{1b}', '\u{7}', '\u{202e}']), "{text:?}");
    }

    #[test]
    fn log_entries_escape_stored_text_and_mark_scripts() {
        let message = stored(HOSTILE, HOSTILE_LINES, true);
        let text = render_entry(&message, &[delivery(TITLE, Some(HANDLE))]);
        assert!(!text.contains(['\u{1b}', '\u{7}', '\u{202e}']), "{text:?}");
        assert!(text.contains(&format!("({PEER_SCRIPT_SENDER})")), "{text}");
        assert!(text.contains(&format!("-> @{HANDLE}: {HELD}")), "{text}");
        assert_eq!(
            text.lines().filter(|line| line.starts_with("  ")).count(),
            3
        );
        let session = render_entry(&stored(LABEL, TEXT, false), &[]);
        assert!(!session.contains(PEER_SCRIPT_SENDER), "{session}");
    }

    #[test]
    fn json_log_entries_leave_out_sessions_and_routes() {
        let message = stored(LABEL, TEXT, true);
        let recipients = [delivery(TITLE, Some(HANDLE))];
        let entry: Value = serde_json::to_value(LogEntry::new(&message, &recipients)).unwrap();
        assert_eq!(
            entry,
            json!({
                "seq": 7,
                "message_id": MESSAGE_NAME,
                "sent_ms": SENT_MS,
                "kind": "topic",
                "topic": TOPIC,
                "sender": {"name": LABEL, "kind": PEER_SCRIPT_SENDER, "cwd": CWD},
                "text": TEXT,
                "recipients": [{"name": TITLE, "handle": HANDLE, "status": HELD, "reason": REASON}],
            })
        );
        let encoded = entry.to_string();
        assert!(
            !encoded.contains(SESSION) && !encoded.contains(ROUTE),
            "{encoded}"
        );
    }

    #[test]
    fn json_log_entries_name_the_thread_a_reply_belongs_to() {
        let mut message = stored(LABEL, TEXT, false);
        let reference = |seq, message_id: &str| MessageRef {
            seq,
            sender_route: ROUTE.into(),
            message_id: message_id.into(),
        };
        message.message.thread = Some(MessageThread {
            root: reference(ROOT_SEQ, ROOT_NAME),
            parent: reference(PARENT_SEQ, PARENT_NAME),
        });
        let entry: Value = serde_json::to_value(LogEntry::new(&message, &[])).unwrap();
        assert_eq!(
            entry["thread"],
            json!({
                "root": {"seq": ROOT_SEQ, "message_id": ROOT_NAME},
                "parent": {"seq": PARENT_SEQ, "message_id": PARENT_NAME},
            })
        );
        assert!(!entry.to_string().contains(ROUTE), "{entry}");
    }

    #[test]
    fn receipts_list_queued_work_apart_from_recipients() {
        let mut receipt = receipt(topic(), &[QUEUED]);
        receipt.queued = [GROUP, HOSTILE]
            .map(|group| QueuedWork {
                group: group.into(),
                work: WORK_NAME.into(),
            })
            .to_vec();
        let text = render_receipt(&receipt);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[1].contains(&format!("@{HANDLE}: {QUEUED}")), "{text}");
        assert_eq!(lines.len(), 4, "{text}");
        for queued in &lines[2..] {
            assert!(
                queued.starts_with(QUEUED_WORK) && queued.contains(WORK_NAME),
                "{text}"
            );
        }
        assert!(lines[2].ends_with(GROUP), "{text}");
        assert!(!text.contains(['\u{1b}', '\u{7}', '\u{202e}']), "{text:?}");
    }

    #[test_case(&[], &GroupPolicy::default(); "default_policy")]
    #[test_case(
        &["--concurrency", "2", "--attempts", "5", "--backlog", "10"],
        &GroupPolicy { concurrency: 2, max_attempts: 5, max_backlog: 10 };
        "given_policy"
    )]
    fn created_groups_print_their_policy_as_json(flags: &[&str], policy: &GroupPolicy) {
        let fixture = history();
        let args: Vec<&str> = ["group", "create", GROUP, "--topic", TOPIC, "--json"]
            .iter()
            .chain(flags)
            .copied()
            .collect();
        let (created, _) = run(&fixture, &args).unwrap();
        let mut created = json_lines(&created);
        let created_ms = created[0]["created_ms"].take();
        assert!(created_ms.is_u64(), "{created_ms}");
        assert_eq!(
            created,
            [json!({
                "name": GROUP,
                "patterns": [TOPIC],
                "concurrency": policy.concurrency,
                "max_attempts": policy.max_attempts,
                "max_backlog": policy.max_backlog,
                "paused": false,
                "created_ms": null,
                "counts": {"pending": 0, "active": 0, "paused": 0, "completed": 0, "failed": 0, "cancelled": 0},
            })]
        );
    }

    #[test]
    fn group_updates_change_only_the_given_fields() {
        let fixture = history();
        create_group(&fixture);
        let (attempts, _) = run(
            &fixture,
            &["group", "update", GROUP, "--attempts", "5", "--json"],
        )
        .unwrap();
        let group = &json_lines(&attempts)[0];
        assert_eq!(group["patterns"], json!([TOPIC]));
        assert_eq!(group["max_attempts"], 5);
        let args = [
            "group",
            "update",
            GROUP,
            "--topic",
            EVERY_CI_TOPIC,
            "--topic",
            DEPLOY_TOPIC,
            "--json",
        ];
        let (topics, _) = run(&fixture, &args).unwrap();
        let group = &json_lines(&topics)[0];
        assert_eq!(group["patterns"], json!([EVERY_CI_TOPIC, DEPLOY_TOPIC]));
        assert_eq!(group["max_attempts"], 5);
    }

    #[test]
    fn pausing_and_resuming_a_group_round_trips() {
        let fixture = history();
        create_group(&fixture);
        for (command, done, paused) in [
            ("pause", PAUSED_GROUP, true),
            ("resume", RESUMED_GROUP, false),
        ] {
            let (out, _) = run(&fixture, &["group", command, GROUP]).unwrap();
            assert_eq!(out, format!("{done} {GROUP}\n"));
            let (shown, _) = run(&fixture, &["group", "show", GROUP, "--json"]).unwrap();
            assert_eq!(json_lines(&shown)[0]["paused"], paused);
        }
    }

    #[test]
    fn groups_with_unfinished_work_are_kept() {
        let mut fixture = history();
        create_group(&fixture);
        let work = publish(&mut fixture.log, MESSAGE_NAME, TEXT);
        let refused = run(&fixture, &["group", "delete", GROUP]).unwrap_err();
        assert_eq!(
            refused.to_string(),
            WorkRefusal::GroupBusy(GROUP.into()).to_string()
        );
        run(&fixture, &["work", "cancel", &work]).unwrap();
        let (deleted, _) = run(&fixture, &["group", "delete", GROUP]).unwrap();
        assert_eq!(deleted, format!("{DELETED_GROUP} {GROUP}\n"));
        let (listed, _) = run(&fixture, &["group", "list"]).unwrap();
        assert_eq!(listed, format!("{NO_GROUPS}\n"));
    }

    #[test]
    fn group_lines_count_only_the_work_present() {
        let mut fixture = history();
        run(
            &fixture,
            &[
                "group",
                "create",
                GROUP,
                "--topic",
                TOPIC,
                "--topic",
                DEPLOY_TOPIC,
            ],
        )
        .unwrap();
        let (fresh, _) = run(&fixture, &["group", "show", GROUP]).unwrap();
        assert!(
            fresh.contains(&[TOPIC, DEPLOY_TOPIC].join(PATTERN_SEPARATOR)),
            "{fresh}"
        );
        assert_eq!(
            fresh.lines().nth(1),
            Some(format!("{INDENT}{NO_WORK_YET}").as_str())
        );
        let held = publish(&mut fixture.log, MESSAGE_NAME, TEXT);
        publish(&mut fixture.log, SECOND_MESSAGE_NAME, TEXT);
        run(&fixture, &["work", "pause", &held]).unwrap();
        run(&fixture, &["group", "pause", GROUP]).unwrap();
        let (listed, _) = run(&fixture, &["group", "list"]).unwrap();
        let lines: Vec<&str> = listed.lines().collect();
        assert!(
            lines[0].ends_with(&format!("{SEPARATOR}{PAUSED}")),
            "{listed}"
        );
        assert_eq!(
            lines[1],
            format!(
                "{INDENT}1 {}{SEPARATOR}1 {}",
                WorkState::Pending,
                WorkState::Paused
            )
        );
    }

    #[test]
    fn work_list_filters_and_pages_back_by_name() {
        let mut fixture = history();
        create_group(&fixture);
        run(
            &fixture,
            &["group", "create", OTHER_GROUP, "--topic", DEPLOY_TOPIC],
        )
        .unwrap();
        let queued = [MESSAGE_NAME, SECOND_MESSAGE_NAME, THIRD_MESSAGE_NAME]
            .map(|id| publish(&mut fixture.log, id, TEXT));
        let names = |out: &str| -> Vec<String> {
            json_lines(out)
                .iter()
                .map(|item| item["name"].as_str().unwrap().to_owned())
                .collect()
        };
        let (newest, _) = run(&fixture, &["work", "list", "-n", "2", "--json"]).unwrap();
        assert_eq!(names(&newest), [queued[2].clone(), queued[1].clone()]);
        let (older, _) = run(
            &fixture,
            &["work", "list", "--before", &queued[1], "--json"],
        )
        .unwrap();
        assert_eq!(names(&older), [queued[0].clone()]);
        run(&fixture, &["work", "pause", &queued[0]]).unwrap();
        let (paused, _) = run(&fixture, &["work", "list", "--state", "paused", "--json"]).unwrap();
        assert_eq!(names(&paused), [queued[0].clone()]);
        let (other, _) = run(&fixture, &["work", "list", "--group", OTHER_GROUP]).unwrap();
        assert_eq!(other, format!("{NO_WORK}\n"));
    }

    #[test_case(&["work", "show", WORK_NAME], &WorkRefusal::UnknownWork(WORK_NAME.into()); "show")]
    #[test_case(&["work", "list", "--before", WORK_NAME], &WorkRefusal::UnknownWork(WORK_NAME.into()); "page")]
    #[test_case(&["work", "list", "--group", GROUP], &WorkRefusal::UnknownGroup(GROUP.into()); "group_filter")]
    #[test_case(&["group", "show", GROUP], &WorkRefusal::UnknownGroup(GROUP.into()); "group")]
    fn unknown_names_are_refused(args: &[&str], refusal: &WorkRefusal) {
        let fixture = history();
        let error = run(&fixture, args).unwrap_err();
        assert_eq!(error.to_string(), refusal.to_string());
    }

    #[test]
    fn work_moves_through_pause_retry_and_cancel() {
        let mut fixture = history();
        create_group(&fixture);
        let work = publish(&mut fixture.log, MESSAGE_NAME, TEXT);
        for (command, state) in [
            ("pause", WorkState::Paused),
            ("retry", WorkState::Pending),
            ("cancel", WorkState::Cancelled),
        ] {
            let (out, warnings) = run(&fixture, &["work", command, &work, "--json"]).unwrap();
            assert_eq!(json_lines(&out)[0]["state"], state.as_str());
            assert!(warnings.is_empty(), "{warnings}");
        }
        let refused = run(&fixture, &["work", "pause", &work]).unwrap_err();
        assert!(
            refused.to_string().contains(WorkState::Cancelled.as_str()),
            "{refused}"
        );
    }

    #[test_case(true; "after_an_attempt")]
    #[test_case(false; "never_attempted")]
    fn retrying_warns_only_after_an_earlier_attempt(attempted: bool) {
        let mut fixture = history();
        create_group(&fixture);
        let work = publish(&mut fixture.log, MESSAGE_NAME, TEXT);
        if attempted {
            fail_once(&mut fixture.log, TITLE, None, REASON);
        } else {
            run(&fixture, &["work", "pause", &work]).unwrap();
        }
        let (out, warnings) = run(&fixture, &["work", "retry", &work, "--json"]).unwrap();
        assert_eq!(json_lines(&out)[0]["state"], WorkState::Pending.as_str());
        let expected = if attempted {
            format!("{RETRY_REPEATS}\n")
        } else {
            String::new()
        };
        assert_eq!(warnings, expected);
    }

    #[test]
    fn json_work_leaves_out_sessions_ids_and_tokens() {
        let mut fixture = history();
        create_group(&fixture);
        let work = publish(&mut fixture.log, MESSAGE_NAME, TEXT);
        let assignment = fail_once(&mut fixture.log, TITLE, Some(HANDLE), REASON);
        let owner = json!({"name": TITLE, "handle": HANDLE});
        let mut expected = json!({
            "name": work,
            "group": GROUP,
            "state": WorkState::Failed.as_str(),
            "attempts": 1,
            "max_attempts": GroupPolicy::default().max_attempts,
            "topic": TOPIC,
            "message_id": MESSAGE_NAME,
            "publisher": {"name": LABEL, "kind": PEER_SCRIPT_SENDER, "cwd": CWD},
            "owner": owner,
            "reason": REASON,
            "available_ms": SENT_MS,
            "created_ms": SENT_MS,
            "updated_ms": NOW_MS,
        });
        let (listed, _) = run(&fixture, &["work", "list", "--json"]).unwrap();
        assert_eq!(json_lines(&listed), [expected.clone()]);
        expected["text"] = json!(TEXT);
        expected["attempt_history"] = json!([{
            "attempt": 1,
            "owner": owner,
            "started_ms": NOW_MS,
            "ended_ms": NOW_MS,
            "outcome": WorkState::Failed.as_str(),
            "detail": REASON,
        }]);
        let (shown, _) = run(&fixture, &["work", "show", &work, "--json"]).unwrap();
        assert_eq!(json_lines(&shown), [expected]);
        for private in [
            SESSION,
            ROUTE,
            WORKER_SESSION,
            WORKER_ROUTE,
            assignment.token.as_str(),
        ] {
            assert!(!shown.contains(private), "{shown}");
        }
    }

    #[test]
    fn work_lines_escape_untrusted_text() {
        let mut fixture = history();
        create_group(&fixture);
        let work = publish(&mut fixture.log, MESSAGE_NAME, HOSTILE_LINES);
        fail_once(&mut fixture.log, HOSTILE, None, HOSTILE);
        let (listed, _) = run(&fixture, &["work", "list"]).unwrap();
        let (shown, _) = run(&fixture, &["work", "show", &work]).unwrap();
        for text in [&listed, &shown] {
            assert!(!text.contains(['\u{1b}', '\u{7}', '\u{202e}']), "{text:?}");
            assert!(
                text.contains(&format!("{INDENT}{REASON_LABEL}: ")),
                "{text}"
            );
        }
        assert_eq!(listed.lines().count(), 2, "{listed}");
        assert!(
            shown.contains(&format!("{INDENT}{ATTEMPT_LABEL} 1{SEPARATOR}")),
            "{shown}"
        );
        assert_eq!(
            shown
                .lines()
                .filter(|line| line.starts_with(INDENT))
                .count(),
            5,
            "{shown}"
        );
    }

    #[test_case(&["publish", "--topic", TOPIC], "topic", Some(TOPIC), ExitCode::SUCCESS; "publish")]
    #[test_case(&["broadcast"], "broadcast", None, ExitCode::SUCCESS; "broadcast")]
    #[test_case(&["send", "--to", HANDLE], "direct", None, ExitCode::FAILURE; "send_to_a_name_nobody_holds")]
    fn a_message_sent_through_the_hub_reads_back_from_its_log(
        command: &[&str],
        kind: &str,
        topic: Option<&str>,
        exit: ExitCode,
    ) {
        let fixture = history();
        let args: Vec<&str> = command
            .iter()
            .chain(&["--from", LABEL, "--json", TEXT])
            .copied()
            .collect();
        let mut ask = |command| {
            Ok(smol::block_on(
                fixture.hub.command(fixture.hub.hub().clone(), command),
            ))
        };

        let (code, sent, _) = run_with(&mut ask, &args).unwrap();
        let (logged, _) = run(&fixture, &["log", "--json"]).unwrap();

        assert_eq!(code, exit);
        let receipt = &json_lines(&sent)[0];
        let mut entries = json_lines(&logged);
        assert_eq!(entries.len(), 1, "{logged}");
        let entry = &mut entries[0];
        for volatile in ["seq", "sent_ms", "recipients"] {
            entry[volatile].take();
        }
        let mut expected = json!({
            "seq": null,
            "message_id": receipt["message_id"],
            "sent_ms": null,
            "kind": kind,
            "sender": {"name": LABEL, "kind": PEER_SCRIPT_SENDER},
            "text": TEXT,
            "recipients": null,
        });
        if let Some(topic) = topic {
            expected["topic"] = json!(topic);
        }
        assert_eq!(*entry, expected);
    }

    #[cfg(unix)]
    #[test]
    fn a_machine_without_a_hub_says_how_to_get_one() {
        let root = tempdir().unwrap();
        fs::set_permissions(root.path(), Permissions::from_mode(OWNER_ONLY)).unwrap();
        let state = StateDir::from_path(root.path().to_path_buf());
        let link = LinkConfig::default();
        let Some(Command::Message { action }) = Cli::try_parse_from(["caudra", "message", "log"])
            .unwrap()
            .command
        else {
            panic!("{NOT_A_MESSAGE_COMMAND}");
        };

        let refused = on_machine(
            &state,
            &link,
            MailActor::Owner,
            action,
            &mut Vec::new(),
            &mut Vec::new(),
        )
        .unwrap_err();

        assert_eq!(refused.to_string(), NO_HUB);
    }

    #[test]
    fn the_setup_check_of_a_machine_without_a_hub_fails_saying_how_to_get_one() {
        let root = tempdir().unwrap();
        #[cfg(unix)]
        fs::set_permissions(root.path(), Permissions::from_mode(OWNER_ONLY)).unwrap();
        let state = StateDir::from_path(root.path().to_path_buf());
        let facts = SetupFacts {
            messaging: true,
            mail_service: Some(true),
            hub: hub_reach(&state, &LinkConfig::default(), MailActor::Owner),
            screening: None,
            push: None,
        };
        let mut out = Vec::new();

        let code = write_check(&check(&facts), &mut out).unwrap();

        assert_eq!(facts.hub, HubReach::Missing);
        assert_eq!(code, ExitCode::FAILURE);
        let printed = String::from_utf8(out).unwrap();
        assert!(
            printed
                .lines()
                .any(|line| line == format!("{}: {NO_HUB}", Level::Error.label())),
            "{printed}"
        );
    }

    #[test_case(&["send", "--to", HANDLE]; "send")]
    #[test_case(&["publish", "--topic", TOPIC]; "publish")]
    #[test_case(&["broadcast"]; "broadcast")]
    fn key_flag_reaches_the_hub_command(args: &[&str]) {
        let mut asked = None;
        let mut ask = |command: MailCommand| {
            let audience = match command {
                MailCommand::Send { .. } => PeerAudience::Direct,
                _ => topic(),
            };
            asked = Some(command);
            Ok(CommandAnswer::Receipt {
                receipt: receipt(audience, &[QUEUED]),
                replay: false,
            })
        };
        let args: Vec<&str> = args
            .iter()
            .copied()
            .chain(["--key", RETRY_KEY, TEXT])
            .collect();

        let (code, ..) = run_with(&mut ask, &args).unwrap();

        assert_eq!(code, ExitCode::SUCCESS);
        let key = match asked {
            Some(
                MailCommand::Send { key, .. }
                | MailCommand::Publish { key, .. }
                | MailCommand::Broadcast { key, .. },
            ) => key,
            command => panic!("{NOT_A_MESSAGE_COMMAND}: {command:?}"),
        };
        assert_eq!(key.as_deref(), Some(RETRY_KEY));
    }

    #[test_case(Some(HANDLE); "saved")]
    #[test_case(None; "unsaved")]
    fn a_send_to_a_session_names_it_and_the_name_it_saved(saved: Option<&str>) {
        let session = SessionId::generate();
        let mut asked = None;
        let mut ask = |command| {
            asked = Some(command);
            Ok(CommandAnswer::Receipt {
                receipt: receipt(PeerAudience::Direct, &[QUEUED]),
                replay: false,
            })
        };
        let id = session.to_string();

        let (code, ..) = run_saved(&mut ask, &["send", "--to-session", &id, TEXT], saved).unwrap();

        assert_eq!(code, ExitCode::SUCCESS);
        let Some(MailCommand::SendToSession {
            session: sent,
            saved_name,
            text,
            ..
        }) = asked
        else {
            panic!("{NOT_A_MESSAGE_COMMAND}: {asked:?}");
        };
        assert_eq!(
            (sent, saved_name.as_deref(), text.as_str()),
            (session, saved, TEXT)
        );
    }

    #[test_case(&["send", "--to", HANDLE]; "send")]
    #[test_case(&["publish", "--topic", TOPIC]; "publish")]
    fn a_conflicting_key_exits_with_failure(args: &[&str]) {
        let fixture = history();
        let keyed = |text| {
            let args: Vec<&str> = args
                .iter()
                .copied()
                .chain(["--key", RETRY_KEY, text])
                .collect();
            run(&fixture, &args)
        };
        let (first, _) = keyed(TEXT).unwrap();
        let (replayed, _) = keyed(TEXT).unwrap();
        assert_eq!(replayed, first);

        let conflict = keyed(OTHER_TEXT).unwrap_err();

        assert_eq!(conflict.to_string(), REQUEST_CONFLICT);
    }

    #[test]
    fn a_session_without_a_row_sends_from_general_until_there_is_another_space() {
        let root = tempdir().unwrap();
        let state = StateDir::from_path(root.path().to_path_buf());
        let session = SessionId::generate();
        let mut senders = vec![session_actor(&state, session).unwrap()];
        let database = SessionDatabase::open_state(&state).unwrap();
        senders.push(session_actor(&state, session).unwrap());
        let space = NewSpace {
            name: SPACE.to_owned(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        };
        database.spaces().create(space, LABEL).unwrap();

        let refused = session_actor(&state, session).unwrap_err();

        let general = MailActor::Session {
            session,
            space: GENERAL,
        };
        assert_eq!(senders, [general.clone(), general]);
        assert_eq!(refused.to_string(), UNKNOWN_SESSION);
    }
}
