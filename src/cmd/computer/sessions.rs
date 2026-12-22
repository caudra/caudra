//! `caudra computer sessions`: the transcripts this machine keeps of sessions that ran inside
//! computers. They are read from the database, so they show while a computer is off or gone.

use std::io::{self, Write};
use std::mem::take;
use std::process::ExitCode;

use caudra_serve::{linked_machine, own_node_id};
use caudra_storage::StateDir;
use caudra_storage::computer_history::{self, Archive, ArchiveEntry, Binding, Content, Item};
use caudra_storage::computers::ComputerStore;
use caudra_storage::id::{ComputerId, NodeId, SessionId};
use caudra_storage::sessions::SessionDatabase;
use caudra_terminal_host::alert::visible_text;
use color_eyre::Result;
use color_eyre::eyre::{Context, bail, eyre};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::Serialize;

use super::linked;

const TIME_FORMAT: &str = "%Y-%m-%d %H:%M";
const NO_TIME: &str = "-";
const NO_SESSIONS: &str = "This machine keeps no session of the computer.";
const NO_SUCH_COMPUTER: &str = "no computer has this name. Pass the ID of a removed one";
const NO_SUCH_MACHINE: &str =
    "no linked machine has this name. Start `caudra serve`, or pass the machine's ID";
const NOT_KEPT: &str = "this machine keeps no such session of the computer";
const INCOMPLETE: &str = "incomplete";
const INCOMPLETE_DETAIL: &str =
    "The computer may hold newer messages. They are copied once it is connected.";
const PARTIAL: &str = "Part of this stayed in the computer.";
const YOU: &str = "You";
const CAUDRA: &str = "Caudra";
const SUMMARY: &str = "Summary of the earlier conversation";
const REASONING: &str = "Reasoning";
const FAILED: &str = "failed";
const RESULT: &str = "Result";

/// A computer whose sessions this machine may keep.
struct Source {
    hub: NodeId,
    host: NodeId,
    computer: ComputerId,
}

#[derive(Serialize)]
struct Transcript<'a> {
    session: SessionId,
    title: &'a str,
    model: &'a str,
    created_at: u64,
    updated_at: u64,
    incomplete: bool,
    items: &'a [Item],
}

/// Lists the kept sessions of the computer `given` names, or prints `session`. The computer is on
/// linked machine `node`, or on this one without it.
pub(super) fn run(
    node: Option<&str>,
    given: &str,
    session: Option<SessionId>,
    json: bool,
) -> Result<ExitCode> {
    let state = StateDir::resolve().context("resolve state directory")?;
    let host = node
        .map(|node| linked_machine(&state, node).map_err(|error| eyre!(error)))
        .transpose()?;
    let computer = match (given.parse(), &host) {
        (Ok(id), _) => id,
        (Err(_), Some(host)) => linked::computer_id(state.clone(), host, given)?,
        (Err(_), None) => {
            ComputerStore::open(&state)?
                .list()?
                .into_iter()
                .find(|computer| computer.name == given)
                .ok_or_else(|| eyre!(NO_SUCH_COMPUTER))?
                .id
        }
    };
    let own = own_node_id(&state)?.parse()?;
    let host = match host {
        Some(host) => host.parse().map_err(|_| eyre!(NO_SUCH_MACHINE))?,
        None => own,
    };
    let source = Source {
        hub: own,
        host,
        computer,
    };
    source.print(&state, session, json, &mut io::stdout().lock())?;
    Ok(ExitCode::SUCCESS)
}

impl Source {
    fn print(
        &self,
        state: &StateDir,
        session: Option<SessionId>,
        json: bool,
        out: &mut impl Write,
    ) -> Result<()> {
        let Some(db) = SessionDatabase::open_existing_state(state)? else {
            bail!(NOT_KEPT);
        };
        let entries = self.entries(&db)?;
        match session {
            None => write_list(out, &entries, json),
            Some(session) => {
                write_transcript(out, session, self.archive(&db, &entries, session)?, json)
            }
        }
    }

    fn entries(&self, db: &SessionDatabase) -> Result<Vec<ArchiveEntry>> {
        let mut entries: Vec<ArchiveEntry> = Vec::new();
        loop {
            let before = entries.last().map(|entry| entry.session);
            let page = computer_history::archives(db, self.hub, self.host, self.computer, before)?;
            if page.is_empty() {
                return Ok(entries);
            }
            entries.extend(page);
        }
    }

    fn archive(
        &self,
        db: &SessionDatabase,
        entries: &[ArchiveEntry],
        session: SessionId,
    ) -> Result<Archive> {
        let entry = entries
            .iter()
            .find(|entry| entry.session == session)
            .ok_or_else(|| eyre!(NOT_KEPT))?;
        let binding = Binding {
            hub: self.hub,
            host: self.host,
            computer: self.computer,
            enrollment: entry.enrollment,
        };
        computer_history::archive(db, &binding, session)?.ok_or_else(|| eyre!(NOT_KEPT))
    }
}

fn write_list(out: &mut impl Write, entries: &[ArchiveEntry], json: bool) -> Result<()> {
    if json {
        for entry in entries {
            writeln!(out, "{}", serde_json::to_string(entry)?)?;
        }
        return Ok(());
    }
    if entries.is_empty() {
        writeln!(out, "{NO_SESSIONS}")?;
    }
    for entry in entries {
        let turns = if entry.turns == 1 { "turn" } else { "turns" };
        let incomplete = if entry.incomplete {
            format!(", {INCOMPLETE}")
        } else {
            String::new()
        };
        writeln!(
            out,
            "{}  {}  {}\n    {}, {} {turns}{incomplete}",
            entry.session,
            time(entry.updated_at),
            visible_text(&entry.title),
            visible_text(&entry.model),
            entry.turns,
        )?;
    }
    Ok(())
}

fn write_transcript(
    out: &mut impl Write,
    session: SessionId,
    Archive {
        mut snapshot,
        incomplete,
    }: Archive,
    json: bool,
) -> Result<()> {
    let title = take(&mut snapshot.title);
    let model = take(&mut snapshot.model);
    let (created_at, updated_at) = (snapshot.created_at, snapshot.updated_at);
    let items = snapshot.transcript();
    if json {
        let transcript = Transcript {
            session,
            title: &title,
            model: &model,
            created_at,
            updated_at,
            incomplete,
            items: &items,
        };
        writeln!(out, "{}", serde_json::to_string(&transcript)?)?;
        return Ok(());
    }
    writeln!(
        out,
        "{}\n{}, {}",
        visible_text(&title),
        visible_text(&model),
        time(updated_at)
    )?;
    if incomplete {
        writeln!(out, "{INCOMPLETE_DETAIL}")?;
    }
    for item in &items {
        writeln!(out, "\n{}", heading(&item.content))?;
        let text = printable(item.content.text());
        for line in text.lines() {
            writeln!(out, "  {line}")?;
        }
        if item.partial {
            writeln!(out, "  [{PARTIAL}]")?;
        }
    }
    Ok(())
}

fn heading(content: &Content) -> String {
    match content {
        Content::User { .. } => YOU.to_owned(),
        Content::Assistant { summary: true, .. } => SUMMARY.to_owned(),
        Content::Assistant { .. } => CAUDRA.to_owned(),
        Content::Reasoning { .. } => REASONING.to_owned(),
        Content::ToolCall { name, .. } => format!("Tool {}", visible_text(name)),
        Content::ToolResult { is_error: true, .. } => format!("{RESULT}, {FAILED}"),
        Content::ToolResult { .. } => RESULT.to_owned(),
    }
}

/// `text` without the control characters a program in the computer could steer a terminal with.
fn printable(text: &str) -> String {
    text.chars()
        .filter(|character| matches!(character, '\n' | '\t') || !character.is_control())
        .collect()
}

fn time(seconds: u64) -> String {
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| Timestamp::from_second(seconds).ok())
        .map_or_else(
            || NO_TIME.to_owned(),
            |at| {
                at.to_zoned_datetime(TimeZone::system())
                    .strftime(TIME_FORMAT)
                    .to_string()
            },
        )
}

#[cfg(test)]
mod tests {
    use caudra_storage::computer_history::{Retention, Snapshot, apply, authorize_archive};
    use caudra_storage::id::{ItemId, MessageId};
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;

    const MODEL: &str = "mock/model";
    const TITLE: &str = "Files";
    const PROMPT: &str = "List the files";
    const ANSWER: &str = "One file\u{1b}[2J";
    const PLAIN_ANSWER: &str = "One file[2J";

    fn item(content: Value) -> Value {
        json!({"id": ItemId::generate(), "parent_id": null, "supersedes": null,
            "group_id": MessageId::generate(), "subagent": null, "partial": false,
            "content": content})
    }

    /// A database that keeps one session of a computer of another machine, and that session.
    fn kept() -> (TempDir, StateDir, Source, SessionId) {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().into());
        let mut db = SessionDatabase::open_state(&state).unwrap();
        let source = Source {
            hub: NodeId::generate(),
            host: NodeId::generate(),
            computer: ComputerId::generate(),
        };
        let binding = Binding {
            hub: source.hub,
            host: source.host,
            computer: source.computer,
            enrollment: 1,
        };
        let session = SessionId::generate();
        let mut asked = item(json!({"user": {"text": PROMPT}}));
        let mut answered = item(json!({"assistant": {"text": ANSWER, "summary": false}}));
        asked["partial"] = json!(true);
        answered["parent_id"] = asked["id"].clone();
        let snapshot: Snapshot = serde_json::from_value(json!({
            "version": 1, "binding": binding, "session": session, "revision": 1, "generation": 0,
            "title": TITLE, "model": MODEL, "created_at": 1, "updated_at": 1, "turns": 1,
            "pinned": false, "archived": false, "head": answered["id"], "bookmarks": [],
            "items": [asked, answered],
        }))
        .unwrap();
        authorize_archive(&db, &binding, session, Retention::Hub).unwrap();
        apply(&mut db, &binding, &snapshot, 0).unwrap();
        (dir, state, source, session)
    }

    fn printed(
        source: &Source,
        state: &StateDir,
        session: Option<SessionId>,
        json: bool,
    ) -> String {
        let mut out = Vec::new();
        source.print(state, session, json, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_kept_session_is_listed_and_printed_without_terminal_controls() {
        let (_dir, state, source, session) = kept();
        let list = printed(&source, &state, None, false);
        assert!(list.starts_with(&session.to_string()), "{list}");
        assert!(list.contains(TITLE) && list.contains("1 turn\n"), "{list}");
        let text = printed(&source, &state, Some(session), false);
        assert!(
            text.contains(&format!("{YOU}\n  {PROMPT}\n  [{PARTIAL}]")),
            "{text}"
        );
        assert!(
            text.contains(&format!("{CAUDRA}\n  {PLAIN_ANSWER}")),
            "{text}"
        );
        let whole: Value =
            serde_json::from_str(&printed(&source, &state, Some(session), true)).unwrap();
        assert_eq!(whole["items"][1]["content"]["assistant"]["text"], ANSWER);
    }

    #[test]
    fn another_computers_session_is_not_printed() {
        let (_dir, state, mut source, session) = kept();
        source.computer = ComputerId::generate();
        assert_eq!(
            printed(&source, &state, None, false),
            format!("{NO_SESSIONS}\n")
        );
        let refused = source.print(&state, Some(session), false, &mut Vec::new());
        assert_eq!(refused.unwrap_err().to_string(), NOT_KEPT);
    }
}
