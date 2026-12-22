//! What the `/computers` modal shows, read from the state directory into plain
//! rows. It only reads, so it answers while a computer is off or gone.

use std::collections::HashMap;
use std::mem::take;

use caudra_storage::auth::now_millis;
use caudra_storage::computer_history::{self, Archive, ArchiveEntry, Binding, Content, Item};
use caudra_storage::computers::{ComputerNode, ComputerStore};
use caudra_storage::id::{ComputerId, NodeId, SessionId};
use caudra_storage::sessions::{SessionDatabase, SessionError};
use caudra_storage::{StateClass, StateDir, StorageError};
use caudra_terminal_host::alert::{printable_text, visible_text};

use crate::components::audit_log::local_time;
use crate::components::counted;
use crate::components::list_picker::PickerItem;

pub(super) const CAUDRA_ON: &str = "Caudra on";
pub(super) const CAUDRA_OFF: &str = "Caudra off";
pub(super) const CAUDRA_EXPIRED: &str = "Caudra expired";
pub(super) const REMOVED: &str = "Removed";
pub(super) const INCOMPLETE: &str = "Incomplete";
pub(super) const NOT_KEPT: &str = "This machine no longer keeps this session.";
pub(super) const YOU: &str = "You";
pub(super) const CAUDRA: &str = "Caudra";
pub(super) const SUMMARY: &str = "Summary of the earlier conversation";
pub(super) const REASONING: &str = "Reasoning";
pub(super) const TOOL: &str = "Tool";
pub(super) const FAILED: &str = "Failed";
const SEPARATOR: &str = " · ";
const TURN: &str = "turn";
const TIME_FORMAT: &str = "%Y-%m-%d %H:%M";
const MILLIS_PER_SECOND: u64 = 1_000;

/// The machines this one knows by node id.
#[derive(Default)]
pub struct KnownMachines {
    /// This machine's own id, once it has a link key.
    pub own: Option<NodeId>,
    /// What this machine calls the ones linked to it.
    pub labels: HashMap<NodeId, String>,
}

/// Reads [`KnownMachines`] from a state directory.
pub type MachinesReader = fn(&StateDir) -> Result<KnownMachines, String>;

/// Where the computers and their kept sessions are read from.
#[derive(Clone)]
pub(crate) struct Reader {
    state: StateDir,
    machines: MachinesReader,
}

/// The machine that keeps a computer's sessions, and the one the computer is
/// or was on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Place {
    hub: NodeId,
    host: NodeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ComputerRow {
    id: ComputerId,
    /// `None` while this machine has no id, and so keeps no sessions.
    pub(super) place: Option<Place>,
    pub(super) name: String,
    detail: String,
    search: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SessionRow {
    id: SessionId,
    enrollment: u64,
    title: String,
    detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EntryKind {
    User,
    Answer,
    Summary,
    Reasoning,
    Tool { failed: bool },
}

pub(super) struct Entry {
    pub(super) kind: EntryKind,
    /// The name of a tool.
    pub(super) name: Option<String>,
    pub(super) text: String,
    /// Whether part of it stayed in the computer.
    pub(super) partial: bool,
}

pub(super) struct Transcript {
    pub(super) title: String,
    pub(super) detail: String,
    pub(super) incomplete: bool,
    pub(super) entries: Vec<Entry>,
}

impl Reader {
    /// Kept sessions are in the persistent database, so a run that discards
    /// its own state still shows them.
    pub(crate) fn new(state: &StateDir, machines: MachinesReader) -> Self {
        Self {
            state: state.for_class(StateClass::Persistent),
            machines,
        }
    }

    /// This machine's computers, then the ones it only has sessions of.
    pub(super) fn computers(&self) -> Result<Vec<ComputerRow>, String> {
        let Some(db) = self.database()? else {
            return Ok(Vec::new());
        };
        let store = ComputerStore::open_read_only(&self.state).map_err(shown)?;
        let known = (self.machines)(&self.state)?;
        let records = store.list().map_err(shown)?;
        let kept = match known.own {
            Some(own) => computer_history::kept_computers(&db, own).map_err(shown)?,
            None => Vec::new(),
        };
        let gone: Vec<_> = kept
            .into_iter()
            .filter(|(host, id)| {
                known.own != Some(*host) || records.iter().all(|record| record.id != *id)
            })
            .collect();
        let now = now_millis();
        let mut rows = Vec::with_capacity(records.len() + gone.len());
        for record in records {
            let node = store.node_enrollment(record.id).map_err(shown)?;
            let detail = enrollment(node.as_ref(), now);
            let place = known.own.map(|own| Place {
                hub: own,
                host: own,
            });
            rows.push(ComputerRow::new(
                record.id,
                place,
                visible_text(&record.name),
                detail.to_owned(),
            ));
        }
        for (host, id) in gone {
            let detail = if known.own == Some(host) {
                REMOVED.to_owned()
            } else {
                on_machine(host, &known.labels)
            };
            let place = known.own.map(|hub| Place { hub, host });
            rows.push(ComputerRow::new(id, place, id.to_string(), detail));
        }
        Ok(rows)
    }

    pub(super) fn sessions(&self, computer: &ComputerRow) -> Result<Vec<SessionRow>, String> {
        let (Some(Place { hub, host }), Some(db)) = (computer.place, self.database()?) else {
            return Ok(Vec::new());
        };
        let entries =
            computer_history::every_archive(&db, hub, host, computer.id).map_err(shown)?;
        Ok(entries.into_iter().map(SessionRow::new).collect())
    }

    pub(super) fn transcript(
        &self,
        computer: &ComputerRow,
        session: &SessionRow,
    ) -> Result<Transcript, String> {
        let (Some(Place { hub, host }), Some(db)) = (computer.place, self.database()?) else {
            return Err(NOT_KEPT.to_owned());
        };
        let binding = Binding {
            hub,
            host,
            computer: computer.id,
            enrollment: session.enrollment,
        };
        computer_history::archive(&db, &binding, session.id)
            .map_err(shown)?
            .map(|archive| Transcript::new(session.id, archive))
            .ok_or_else(|| NOT_KEPT.to_owned())
    }

    /// `None` while there is no database, which this never makes.
    fn database(&self) -> Result<Option<SessionDatabase>, String> {
        match SessionDatabase::open_read_only(&self.state) {
            Ok(db) => Ok(Some(db)),
            Err(SessionError::Storage(StorageError::NotFound(_))) => Ok(None),
            Err(error) => Err(shown(error)),
        }
    }
}

impl ComputerRow {
    fn new(id: ComputerId, place: Option<Place>, name: String, detail: String) -> Self {
        Self {
            search: format!("{name} {detail}"),
            id,
            place,
            name,
            detail,
        }
    }

    pub(super) fn same(&self, other: &Self) -> bool {
        self.id == other.id && self.place == other.place
    }
}

impl PickerItem for ComputerRow {
    fn label(&self) -> &str {
        &self.name
    }

    fn search_text(&self) -> &str {
        &self.search
    }

    fn detail(&self) -> Option<&str> {
        Some(&self.detail)
    }
}

impl SessionRow {
    fn new(entry: ArchiveEntry) -> Self {
        Self {
            id: entry.session,
            enrollment: entry.enrollment,
            title: session_title(&entry.title, entry.session),
            detail: session_detail(
                &entry.model,
                entry.turns,
                entry.updated_at,
                entry.incomplete,
            ),
        }
    }

    pub(super) fn same(&self, other: &Self) -> bool {
        self.id == other.id && self.enrollment == other.enrollment
    }
}

impl PickerItem for SessionRow {
    fn label(&self) -> &str {
        &self.title
    }

    fn detail(&self) -> Option<&str> {
        Some(&self.detail)
    }
}

impl Entry {
    pub(super) fn heading(&self) -> String {
        let word = match self.kind {
            EntryKind::User => YOU,
            EntryKind::Answer => CAUDRA,
            EntryKind::Summary => SUMMARY,
            EntryKind::Reasoning => REASONING,
            EntryKind::Tool { .. } => TOOL,
        };
        let mut heading = word.to_owned();
        if let Some(name) = &self.name {
            heading.push(' ');
            heading.push_str(name);
        }
        if self.kind == (EntryKind::Tool { failed: true }) {
            heading.push_str(SEPARATOR);
            heading.push_str(FAILED);
        }
        heading
    }
}

impl Transcript {
    fn new(
        id: SessionId,
        Archive {
            mut snapshot,
            incomplete,
        }: Archive,
    ) -> Self {
        Self {
            title: session_title(&take(&mut snapshot.title), id),
            detail: session_detail(
                &snapshot.model,
                snapshot.turns,
                snapshot.updated_at,
                incomplete,
            ),
            incomplete,
            entries: entries(snapshot.transcript()),
        }
    }
}

/// One entry for each message, with a tool's result under its call.
fn entries(items: Vec<Item>) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::with_capacity(items.len());
    let mut calls = HashMap::new();
    for item in items {
        let (kind, name, text) = match item.content {
            Content::User { text } => (EntryKind::User, None, text),
            Content::Assistant {
                text,
                summary: true,
            } => (EntryKind::Summary, None, text),
            Content::Assistant { text, .. } => (EntryKind::Answer, None, text),
            Content::Reasoning { text } => (EntryKind::Reasoning, None, text),
            Content::ToolCall { call_id, name } => {
                calls.insert((item.subagent, call_id), entries.len());
                let kind = EntryKind::Tool { failed: false };
                (kind, Some(visible_text(&name)), String::new())
            }
            Content::ToolResult {
                call_id,
                text,
                is_error: failed,
            } => {
                let kind = EntryKind::Tool { failed };
                if let Some(call) = calls.remove(&(item.subagent, call_id)) {
                    let call: &mut Entry = &mut entries[call];
                    call.kind = kind;
                    call.text = printable_text(&text);
                    call.partial |= item.partial;
                    continue;
                }
                (kind, None, text)
            }
        };
        entries.push(Entry {
            kind,
            name,
            text: printable_text(&text),
            partial: item.partial,
        });
    }
    entries
}

pub(super) fn enrollment(node: Option<&ComputerNode>, now: u64) -> &'static str {
    match node {
        None => CAUDRA_OFF,
        Some(node) if node.expires_at.is_some_and(|end| end <= now) => CAUDRA_EXPIRED,
        Some(_) => CAUDRA_ON,
    }
}

fn on_machine(host: NodeId, labels: &HashMap<NodeId, String>) -> String {
    let label = labels
        .get(&host)
        .map(|label| visible_text(label))
        .filter(|label| !label.is_empty());
    format!("On {}", label.unwrap_or_else(|| host.to_string()))
}

fn session_title(title: &str, id: SessionId) -> String {
    let title = visible_text(title);
    if title.is_empty() {
        id.to_string()
    } else {
        title
    }
}

fn session_detail(model: &str, turns: u64, updated_at: u64, incomplete: bool) -> String {
    let mut detail = [
        visible_text(model),
        counted(usize::try_from(turns).unwrap_or(usize::MAX), TURN),
        local_time(updated_at.saturating_mul(MILLIS_PER_SECOND), TIME_FORMAT),
    ]
    .join(SEPARATOR);
    if incomplete {
        detail.push_str(SEPARATOR);
        detail.push_str(INCOMPLETE);
    }
    detail
}

fn shown(error: impl ToString) -> String {
    visible_text(&error.to_string())
}
