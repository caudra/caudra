//! What the sessions of a space used and were refused, and the limits that fit
//! what they used.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

use caudra_config::limits::{EffectiveLimits, LimitPart, Refusal, tool_entries};
use caudra_config::spaces::SpaceView;
use caudra_storage::StateDir;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::sessions::{ItemUse, PermissionMode, SessionDatabase, SessionError};
use caudra_storage::shell_history::{MAX_SHELL_EXECUTIONS, ShellExecutionState};
use caudra_storage::spaces::limits::{BLOCKED, CHANGES_ONLY_IN_PROJECTS, READ_ONLY_COMMANDS};
use caudra_storage::spaces::{ALL_SPACES, ItemKind, RecordedSession, Space, SpaceTree};
use serde::Serialize;

use super::owner::{OwnerError, model_of, unreadable};
use super::{InstalledNames, open, unrecorded_tools, used_tool};
use crate::code::gateway::guard_name;
use crate::code::names::APPS_MODULE;
use crate::tools::SHELL_TOOL_NAME;

/// What a session files under [`READ_ONLY_COMMANDS`] for a command its space
/// refused because it does more than read.
pub(crate) const REFUSED_COMMAND: &str = "refused";
/// The same for a command that reads, refused because the shell is blocked.
pub(crate) const READING_COMMAND: &str = "reads";
/// What it files under [`CHANGES_ONLY_IN_PROJECTS`] for a change outside them.
pub(crate) const REFUSED_CHANGE: &str = "refused";
/// How many sessions in a row have to do without a new tool before the tools
/// used so far are offered as a limit.
const LAST_SESSIONS: usize = 5;
const MOST_COMMANDS: usize = 10;
const MOST_BLOCKED: usize = 20;
const MILLIS_PER_SECOND: u64 = 1_000;

/// What a space and the spaces inside it did on this machine.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Activity {
    /// What most sessions used comes first.
    pub used: Vec<Used>,
    /// What a space still blocks, the session that changed last first.
    pub blocked: Vec<BlockedLately>,
    /// Shell commands of the last sessions, the newest first.
    pub commands: Vec<String>,
    /// The linked machines that worked in the space, which is not counted here.
    pub nodes: BTreeSet<String>,
    pub offer: Option<Offer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Used {
    /// The part of the limits that names the item, such as `tools`.
    pub part: &'static str,
    pub item: String,
    pub sessions: usize,
    /// The first session that used it, with when it began.
    pub first: SessionLink,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BlockedLately {
    pub refusal: Refusal,
    pub text: String,
    /// The session that was refused, with when it last changed.
    pub session: SessionLink,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionLink {
    pub id: SessionId,
    pub title: String,
    /// In milliseconds since the Unix epoch.
    pub at: u64,
}

impl SessionLink {
    fn new(session: &RecordedSession, at_seconds: u64) -> Self {
        Self {
            id: session.id,
            title: session.title.clone(),
            at: at_seconds.saturating_mul(MILLIS_PER_SECOND),
        }
    }
}

/// A limit the space could get. Only the user may see it and set it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Offer {
    pub tools: BTreeSet<String>,
}

/// A session with the part and the name of everything it used, as limits have
/// them.
type Named<'a> = (&'a RecordedSession, BTreeSet<(&'static str, String)>);

/// What was done in `space`, `None` when there is no such space. `linked` are
/// the machines that are linked now, `None` while nobody can tell, when no
/// limit is offered. Blocks on storage.
pub fn activity(
    state: &StateDir,
    config: &Path,
    space: SpaceId,
    linked: Option<&BTreeSet<String>>,
) -> Result<Option<Activity>, OwnerError> {
    let database = open(state)?;
    let (tree, managed, records) = database.spaces().at_once(|spaces| {
        let tree = spaces.tree()?;
        let records = database.space_records(&tree.within(space))?;
        Ok((Arc::new(tree), spaces.managed_by()?.is_some(), records))
    })?;
    let Some(space) = tree.get(space) else {
        return Ok(None);
    };
    let installed = InstalledNames::read(&database, config).map_err(unreadable)?;
    let sessions = named(&records.sessions, &installed);
    let used = used(&sessions);
    let last = last_with_a_tool(&sessions);
    let mut nodes = records.nodes;
    nodes.retain(|node| linked.is_some_and(|linked| linked.contains(node)));
    let offer = (!managed && linked.is_some() && nodes.is_empty())
        .then(|| offer(&tree, space, &used, &last, &installed))
        .flatten();
    Ok(Some(Activity {
        blocked: blocked(&records.sessions, &tree),
        commands: commands(&database, &last)?,
        used,
        nodes,
        offer,
    }))
}

fn named<'a>(sessions: &'a [RecordedSession], installed: &InstalledNames) -> Vec<Named<'a>> {
    let mut tools = HashMap::new();
    let names = |session: &'a RecordedSession| {
        let mut names = BTreeSet::new();
        for row in &session.used.tools {
            let (tool, source) = row;
            let known: &mut Vec<String> = tools
                .entry(row)
                .or_insert_with(|| used_tool(tool, source, installed));
            let known = known.iter().cloned();
            names.extend(known.map(|name| (LimitPart::Tool.path(), name)));
        }
        for key in &session.used.models {
            let (kind, model) = model_of(key);
            names.insert((LimitPart::Model(kind).path(), model.to_owned()));
        }
        let used = session.uses.iter().filter(|row| row.blocked_by.is_none());
        names.extend(used.filter_map(|row| {
            let part = LimitPart::from_path(&row.kind)?;
            Some((part.path(), row.item.clone()))
        }));
        (session, names)
    };
    sessions.iter().map(names).collect()
}

fn used(sessions: &[Named<'_>]) -> Vec<Used> {
    let mut used = BTreeMap::new();
    for (session, names) in sessions {
        for &(part, ref item) in names {
            let first = || Used {
                part,
                item: item.clone(),
                sessions: 0,
                first: SessionLink::new(session, session.created_at),
            };
            used.entry((part, item)).or_insert_with(first).sessions += 1;
        }
    }
    let mut used: Vec<Used> = used.into_values().collect();
    used.sort_by_key(|used| Reverse(used.sessions));
    used
}

/// The newest of the `sessions` that used a tool.
fn last_with_a_tool(sessions: &[Named<'_>]) -> Vec<SessionId> {
    let used_a_tool = |(_, names): &&Named<'_>| {
        let mut parts = names.iter().map(|(part, _)| *part);
        parts.any(|part| part == LimitPart::Tool.path())
    };
    let newest = sessions.iter().rev().filter(used_a_tool);
    newest
        .map(|(session, _)| session.id)
        .take(LAST_SESSIONS)
        .collect()
}

/// A limit for the tools of `space`, once none of its `last` sessions was the
/// first to use one of them. No session records what an app calls itself, so
/// the limit holds every tool granted to the `installed` ones that belong
/// there or were used.
fn offer(
    tree: &Arc<SpaceTree>,
    space: &Space,
    used: &[Used],
    last: &[SessionId],
    installed: &InstalledNames,
) -> Option<Offer> {
    let asks = matches!(space.default_mode, None | Some(PermissionMode::Ask));
    if !tree.is_used() || space.id == ALL_SPACES || space.limits.tools.is_some() || !asks {
        return None;
    }
    let tools = used
        .iter()
        .filter(|used| used.part == LimitPart::Tool.path());
    let is_new = |tool: &Used| last.contains(&tool.first.id);
    if last.len() < LAST_SESSIONS || tools.clone().any(is_new) {
        return None;
    }
    let within = tree.within(space.id);
    let apps = installed.apps.iter().filter(|(app, _)| {
        let calls = guard_name(APPS_MODULE, app, "");
        within.contains(&tree.home(ItemKind::App, app))
            || tools.clone().any(|tool| tool.item.starts_with(&calls))
    });
    let view = SpaceView::of(space.id, Arc::clone(tree)).ok()?;
    let mut allowed: BTreeSet<&str> = unrecorded_tools().collect();
    allowed.extend(apps.flat_map(|(_, tools)| tools.iter().map(String::as_str)));
    allowed.extend(tools.map(|tool| tool.item.as_str()));
    allowed.retain(|tool| view.limits().allows(LimitPart::Tool, tool));
    (!allowed.is_empty()).then(|| Offer {
        tools: tool_entries(&allowed),
    })
}

/// The refusals of `sessions` that the space behind them would repeat now.
fn blocked(sessions: &[RecordedSession], tree: &Arc<SpaceTree>) -> Vec<BlockedLately> {
    let mut sessions: Vec<_> = sessions.iter().collect();
    sessions.sort_by_key(|session| Reverse((session.updated_at, session.id)));
    let mut own = HashMap::new();
    let rows = sessions
        .into_iter()
        .flat_map(|session| session.uses.iter().map(move |row| (session, row)));
    rows.filter_map(|(session, row)| {
        let by = row.blocked_by?;
        let limits = own.entry(by).or_insert_with(|| own_limits(by, tree));
        let refusal = refusal(limits.as_ref()?, row, &session.uses)?;
        Some(BlockedLately {
            text: refusal.to_string(),
            refusal,
            session: SessionLink::new(session, session.updated_at),
        })
    })
    .take(MOST_BLOCKED)
    .collect()
}

/// What `space` itself limits, without the spaces around it. `None` once it is
/// gone.
fn own_limits(space: SpaceId, tree: &Arc<SpaceTree>) -> Option<EffectiveLimits> {
    let view = SpaceView::of(space, Arc::clone(tree)).ok()?;
    let own = view.limits().levels().last()?;
    Some(EffectiveLimits::new(vec![Arc::clone(own)]))
}

/// How `limits` refuse what `row` says was refused before, one of the `uses`
/// of a session.
fn refusal(limits: &EffectiveLimits, row: &ItemUse, uses: &BTreeSet<ItemUse>) -> Option<Refusal> {
    if row.kind == BLOCKED {
        let mut calls = limits.blocked_calls();
        let (by, call, _) = calls.find(|(_, call, _)| call.to_string() == row.item)?;
        return Some(Refusal::BlockedCall {
            call: call.clone(),
            by: by.clone(),
        });
    }
    if row.kind == READ_ONLY_COMMANDS {
        let by = limits.read_only_commands()?.clone();
        return (row.item == REFUSED_COMMAND).then_some(Refusal::NotReadOnly { by });
    }
    if row.kind == CHANGES_ONLY_IN_PROJECTS {
        let by = limits.changes_only_in_projects()?.clone();
        return Some(Refusal::OutsideProjects { by });
    }
    let part = LimitPart::from_path(&row.kind)?;
    let mut blocked = limits.check_either(part, &row.item, None).err()?;
    blocked.reads = (part, row.item.as_str()) == (LimitPart::Tool, SHELL_TOOL_NAME)
        && uses.contains(&ItemUse {
            kind: READ_ONLY_COMMANDS.to_owned(),
            item: READING_COMMAND.to_owned(),
            blocked_by: row.blocked_by,
        });
    Some(blocked.into())
}

fn commands(
    database: &SessionDatabase,
    sessions: &[SessionId],
) -> Result<Vec<String>, SessionError> {
    let mut runs = Vec::new();
    for session in sessions {
        runs.extend(database.shell_executions(*session, None, MAX_SHELL_EXECUTIONS)?);
    }
    runs.sort_by_key(|run| Reverse(run.created_at_ms));
    let mut seen = BTreeSet::new();
    Ok(runs
        .into_iter()
        .filter(|run| run.state == ShellExecutionState::Succeeded)
        .map(|run| run.command)
        .filter(|command| seen.insert(command.clone()))
        .take(MOST_COMMANDS)
        .collect())
}

#[cfg(test)]
pub(crate) mod tests {
    use caudra_apps::bindings::{MCP_SERVICE, WRITE_MARK};
    use caudra_config::config_file::CONFIG_FILE;
    use caudra_storage::apps::AppBinding;
    use caudra_storage::project_registry::DecidedBy;
    use caudra_storage::sessions::{RuntimeRetry, StoredTokenUsage};
    use caudra_storage::shell_history::{ShellExecutionOwner, ShellExecutionRecord};
    use caudra_storage::spaces::limits::Limits;
    use caudra_storage::spaces::{DaySpend, GENERAL, SpaceError, Spaces};
    use caudra_storage::tool_ledger::ToolOutcome;
    use caudra_storage::usage_ledger::LedgerPurpose;
    use serde_json::{Value, from_value, json};
    use test_case::test_case;

    use super::*;
    use crate::StoredSession;
    use crate::code::names::MCP_MODULE;
    use crate::code::output::CALL_SOURCE;
    use crate::spaces::tests::Fixture;
    use crate::tools::{FILE_READ_TOOL_NAME, SHELL_TOOL_NAME};

    const ACTOR: &str = "test";
    const HUB: &str = "hub";
    const MACHINE: &str = "machine";
    const INNER: &str = "Release";
    const RENAMED: &str = "Studio";
    const MODEL: &str = "openai/gpt-5.6-sol";
    const IMAGE_MODEL: &str = "openai/gpt-image-2";
    const FOLDER: &str = "/project";
    const NATIVE: &str = "native:workcell";
    const TOOLS: &str = LimitPart::Tool.path();
    const WEBSITES: &str = LimitPart::Website.path();
    const WEBSITE: &str = "docs.rs";
    const BLOCKED_CALL: &str = "shell git push *";
    const APP: &str = "builds";
    const APP_CALL: &str = "builds.run";
    const SERVER: &str = "github";
    const LIST_ISSUES: &str = "list_issues";
    const CREATE_ISSUE: &str = "create_issue";
    const SHELL: Option<&str> = Some(SHELL_TOOL_NAME);
    const READ: Option<&str> = Some(FILE_READ_TOOL_NAME);
    /// The first session changes at this second, each later one a second
    /// earlier.
    const LAST_CHANGE: u64 = 1_000;

    type Edited = Result<(), SpaceError>;

    /// Stores a session of `space` that began at the second `at` and did
    /// `work`. The earlier it began, the later it changed.
    fn store(
        state: &StateDir,
        space: SpaceId,
        at: u64,
        work: impl FnOnce(&mut StoredSession),
    ) -> SessionId {
        let mut session = StoredSession::new(MODEL, FOLDER);
        session.set_space(Some(space));
        session.set_title(at.to_string());
        work(&mut session);
        session.created_at = at;
        session.updated_at = LAST_CHANGE - at;
        open(state).unwrap().save(&session, None).unwrap();
        session.id
    }

    /// Files a call of `tool`, one with a dot being a call in a snippet.
    fn call(session: &mut StoredSession, tool: &str) {
        let source = if tool.contains('.') {
            CALL_SOURCE
        } else {
            NATIVE
        };
        session.add_tool_usage(tool, source, ToolOutcome::Ok, 1, 1);
    }

    fn item(kind: &str, item: &str, blocked_by: Option<SpaceId>) -> ItemUse {
        ItemUse {
            kind: kind.to_owned(),
            item: item.to_owned(),
            blocked_by,
        }
    }

    fn read(state: &StateDir, space: SpaceId) -> Activity {
        read_with(state, space, Some(&[MACHINE.to_owned()].into()))
    }

    fn read_with(state: &StateDir, space: SpaceId, linked: Option<&BTreeSet<String>>) -> Activity {
        let config = state.path().join(CONFIG_FILE);
        activity(state, &config, space, linked).unwrap().unwrap()
    }

    /// The tools `space` is offered once enough sessions did the same `work`.
    pub(crate) fn offered(
        state: &StateDir,
        space: SpaceId,
        work: impl Fn(&mut StoredSession),
    ) -> BTreeSet<String> {
        for at in 0..=LAST_SESSIONS {
            store(state, space, at as u64, &work);
        }
        read(state, space).offer.unwrap().tools
    }

    fn limit(spaces: &Spaces<'_>, space: SpaceId, limits: Value) -> Edited {
        let limits: Limits = from_value(limits).unwrap();
        let set = |space: &mut Space| space.limits = limits;
        spaces.update(space, None, ACTOR, set).map(drop)
    }

    fn start_in(spaces: &Spaces<'_>, mode: PermissionMode) -> Edited {
        let set = |space: &mut Space| space.default_mode = Some(mode);
        spaces.update(GENERAL, None, ACTOR, set).map(drop)
    }

    /// Creates a space inside the one of the fixture's project.
    fn inner(fixture: &Fixture) -> SpaceId {
        let database = open(&fixture.state).unwrap();
        let spaces = database.spaces();
        let inner = spaces.made(INNER);
        spaces.changed(inner, |space| space.parent = Some(fixture.home));
        inner
    }

    #[test_case(&[SHELL; 6], true; "six_alike")]
    #[test_case(&[SHELL; 5], false; "five_in_all")]
    #[test_case(&[SHELL, SHELL, SHELL, SHELL, SHELL, READ], false; "a_new_tool_in_the_last")]
    #[test_case(&[SHELL, READ, SHELL, SHELL, SHELL, SHELL], false; "four_since_a_new_tool")]
    #[test_case(&[SHELL, READ, SHELL, SHELL, SHELL, SHELL, SHELL], true; "five_since_a_new_tool")]
    #[test_case(&[SHELL, SHELL, SHELL, None, SHELL, SHELL, SHELL], true; "one_without_a_tool_among_them")]
    #[test_case(&[SHELL, SHELL, SHELL, SHELL, SHELL, None], false; "one_without_a_tool_after_five")]
    fn an_offer_waits_for_five_sessions_without_a_new_tool(tools: &[Option<&str>], offered: bool) {
        let fixture = Fixture::new(DecidedBy::Operator);
        for (at, tool) in (0..).zip(tools) {
            store(&fixture.state, fixture.home, at, |session| {
                let website = format!("{at}.{WEBSITE}");
                session.add_use(item(WEBSITES, &website, None));
                if let Some(tool) = tool {
                    call(session, tool);
                }
            });
        }
        let offer = read(&fixture.state, fixture.home).offer;
        assert_eq!(offer.is_some(), offered);
    }

    #[test_case(GENERAL, |_, spaces| limit(spaces, GENERAL, json!({"tools": {"except": ["browser"]}})); "by_a_space_that_limits_its_tools")]
    #[test_case(ALL_SPACES, |_, _| Ok(()); "by_all_spaces")]
    #[test_case(GENERAL, |fixture, spaces| [fixture.home, fixture.other].into_iter().try_for_each(|space| spaces.delete(space, GENERAL, ACTOR)); "while_there_is_only_general")]
    #[test_case(GENERAL, |_, spaces| start_in(spaces, PermissionMode::Auto); "by_a_space_that_starts_in_auto")]
    #[test_case(GENERAL, |_, spaces| start_in(spaces, PermissionMode::Yolo); "by_a_space_that_starts_in_yolo")]
    #[test_case(GENERAL, |_, spaces| spaces.take_spend(MACHINE, &[DaySpend { space: GENERAL, day: 1, micros: 1, tokens: 1 }]); "while_a_linked_machine_works_there")]
    #[test_case(GENERAL, |_, spaces| spaces.install(HUB, &spaces.tree_for(HUB)?).map(drop); "on_a_managed_machine")]
    #[test_case(GENERAL, |_, spaces| limit(spaces, ALL_SPACES, json!({"tools": {"only": []}})); "once_an_outer_space_blocks_every_tool")]
    fn an_offer_is_withheld(space: SpaceId, change: fn(&Fixture, &Spaces<'_>) -> Edited) {
        let fixture = Fixture::new(DecidedBy::Operator);
        let database = open(&fixture.state).unwrap();
        let spaces = database.spaces();
        start_in(&spaces, PermissionMode::Ask).unwrap();
        offered(&fixture.state, GENERAL, |session| {
            call(session, SHELL_TOOL_NAME);
        });

        change(&fixture, &spaces).unwrap();

        assert_eq!(read(&fixture.state, space).offer, None);
    }

    #[test]
    fn an_offer_waits_until_the_linked_machines_are_known() {
        let fixture = Fixture::new(DecidedBy::Operator);
        offered(&fixture.state, GENERAL, |session| {
            call(session, SHELL_TOOL_NAME);
        });
        assert_eq!(read_with(&fixture.state, GENERAL, None).offer, None);
    }

    #[test]
    fn an_offer_adds_what_no_session_records_and_leaves_out_what_is_blocked() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let database = open(&fixture.state).unwrap();
        let blocks = json!({"tools": {"except": ["mcp:search"]}});
        limit(&database.spaces(), ALL_SPACES, blocks).unwrap();

        let tools = offered(&fixture.state, fixture.home, |session| {
            for tool in [SHELL_TOOL_NAME, "history.search", "github.list_issues"] {
                call(session, tool);
            }
        });

        assert_eq!(
            tools.iter().collect::<Vec<_>>(),
            [
                "apps:call",
                "file_glob",
                "file_grep",
                "file_index",
                "file_read",
                "history",
                "mcp:github.list_issues",
                "mcp:read_resource",
                "mcp:resources",
                "mcp:servers",
                "memory",
                "shell",
                "source_code_context",
                "source_code_refs",
            ]
        );
    }

    #[test_case(inner, &[], true; "an_app_inside_the_space")]
    #[test_case(|fixture| fixture.other, &[APP_CALL], true; "an_app_it_used")]
    #[test_case(|fixture| fixture.other, &[], false; "an_app_of_another_space")]
    fn an_offer_holds_what_its_apps_are_granted(
        home: fn(&Fixture) -> SpaceId,
        calls: &[&str],
        held: bool,
    ) {
        let fixture = Fixture::new(DecidedBy::Operator);
        let home = home(&fixture);
        let database = open(&fixture.state).unwrap();
        let app = database.reinstall_app(APP, home).unwrap();
        let granted = AppBinding {
            role: MCP_SERVICE.to_owned(),
            service: MCP_SERVICE.to_owned(),
            connection: SERVER.to_owned(),
            label: SERVER.to_owned(),
            identity: String::new(),
            methods: vec![
                LIST_ISSUES.to_owned(),
                format!("{CREATE_ISSUE}{WRITE_MARK}"),
            ],
            revision: String::new(),
            granted_at: 0,
        };
        database.set_app_bindings(app, &[granted]).unwrap();

        let tools = offered(&fixture.state, fixture.home, |session| {
            for tool in calls.iter().chain(&[SHELL_TOOL_NAME]) {
                call(session, tool);
            }
        });

        for tool in [LIST_ISSUES, CREATE_ISSUE] {
            let tool = guard_name(MCP_MODULE, SERVER, tool);
            assert_eq!(tools.contains(&tool), held, "{tool}");
        }
    }

    #[test]
    fn what_most_sessions_used_comes_first() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let state = &fixture.state;
        let second = store(state, GENERAL, 2, |session| {
            call(session, SHELL_TOOL_NAME);
            session.add_use(item(WEBSITES, WEBSITE, None));
            session.add_use(item(TOOLS, FILE_READ_TOOL_NAME, Some(GENERAL)));
        });
        let first = store(state, GENERAL, 1, |session| {
            call(session, SHELL_TOOL_NAME);
            call(session, "history.search");
            let usage = StoredTokenUsage::default();
            session.add_model_usage(MODEL, LedgerPurpose::Chat, usage);
            let image = format!("images:{IMAGE_MODEL}");
            session.add_model_usage(&image, LedgerPurpose::Image, usage);
        });

        let used = read(state, GENERAL).used;

        let rows: Vec<_> = used
            .iter()
            .map(|used| (used.part, used.item.as_str(), used.sessions, used.first.id))
            .collect();
        assert_eq!(
            rows,
            [
                (TOOLS, SHELL_TOOL_NAME, 2, first),
                ("models.chat", MODEL, 1, first),
                ("models.images", IMAGE_MODEL, 1, first),
                (TOOLS, "history:search", 1, first),
                (WEBSITES, WEBSITE, 1, second),
            ]
        );
        assert_eq!(
            used[0].first,
            SessionLink {
                id: first,
                title: 1.to_string(),
                at: MILLIS_PER_SECOND,
            }
        );
    }

    #[test]
    fn a_session_counts_once_in_every_outer_space() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let inner = inner(&fixture);
        for (at, space) in [(1, inner), (2, fixture.home)] {
            store(&fixture.state, space, at, |session| {
                call(session, "send_message");
                call(session, "publish_message");
            });
        }
        let counted = [inner, fixture.home, ALL_SPACES, fixture.other].map(|space| {
            let used = read(&fixture.state, space).used;
            let rows = used.into_iter().map(|used| (used.item, used.sessions));
            rows.collect::<Vec<_>>()
        });
        let messaging = |sessions| vec![("messaging".to_owned(), sessions)];
        assert_eq!(counted, [messaging(1), messaging(2), messaging(2), vec![]]);
    }

    #[test_case(inner, TOOLS, SHELL_TOOL_NAME, |fixture, spaces| spaces.update(fixture.home, None, ACTOR, |space| space.name = RENAMED.to_owned()).map(drop), Some("The space \"Studio\" blocks the tool shell"); "still_blocked_by_an_outer_space")]
    #[test_case(|fixture| fixture.other, TOOLS, SHELL_TOOL_NAME, |_, _| Ok(()), Some("The space \"Caudra\" blocks the tool shell"); "still_blocked_by_the_home_of_a_shared_project")]
    #[test_case(inner, TOOLS, SHELL_TOOL_NAME, |fixture, spaces| { limit(spaces, ALL_SPACES, json!({"tools": {"only": []}}))?; limit(spaces, fixture.home, json!({})) }, None; "allowed_since")]
    #[test_case(inner, TOOLS, SHELL_TOOL_NAME, |fixture, spaces| { limit(spaces, fixture.other, json!({"tools": {"only": []}}))?; spaces.delete(fixture.home, fixture.other, ACTOR) }, None; "a_space_that_is_gone")]
    #[test_case(inner, BLOCKED, BLOCKED_CALL, |_, _| Ok(()), Some("The space \"Caudra\" blocks shell git push *"); "a_call_still_blocked")]
    #[test_case(inner, BLOCKED, BLOCKED_CALL, |fixture, spaces| limit(spaces, fixture.home, json!({"tools": {"only": []}})), None; "a_call_allowed_since")]
    #[test_case(inner, CHANGES_ONLY_IN_PROJECTS, REFUSED_CHANGE, |_, _| Ok(()), Some("The space \"Caudra\" lets agents change files only in the projects of their space"); "changes_still_kept_in_projects")]
    #[test_case(inner, CHANGES_ONLY_IN_PROJECTS, REFUSED_CHANGE, |fixture, spaces| limit(spaces, fixture.home, json!({"tools": {"only": []}})), None; "changes_allowed_everywhere_since")]
    fn a_blocked_row_goes_once_its_space_allows_it(
        works_in: fn(&Fixture) -> SpaceId,
        kind: &str,
        blocked: &str,
        change: fn(&Fixture, &Spaces<'_>) -> Edited,
        shown: Option<&str>,
    ) {
        let fixture = Fixture::new(DecidedBy::Operator);
        let database = open(&fixture.state).unwrap();
        let limits = json!({
            "tools": {"except": [SHELL_TOOL_NAME]},
            "blocked": [{"tool": SHELL_TOOL_NAME, "scope": "git push *"}],
            CHANGES_ONLY_IN_PROJECTS: true,
        });
        limit(&database.spaces(), fixture.home, limits).unwrap();
        let space = works_in(&fixture);
        store(&fixture.state, space, 1, |session| {
            session.add_use(item(kind, blocked, Some(fixture.home)));
        });

        change(&fixture, &database.spaces()).unwrap();

        let space = database.spaces().resolve(space).unwrap().unwrap();
        let rows = read(&fixture.state, space).blocked;
        let texts: Vec<_> = rows.iter().map(|row| row.text.as_str()).collect();
        assert_eq!(texts, Vec::from_iter(shown));
    }

    /// `shown` holds whether a refusal says that the command reads, and nothing
    /// for a command refused because it does more.
    #[test_case(json!({"tools": {"except": [SHELL_TOOL_NAME]}}), &[Some(true), Some(false)]; "without_the_shell")]
    #[test_case(json!({"read_only_commands": true}), &[None]; "with_commands_that_read")]
    #[test_case(json!({}), &[]; "with_every_command")]
    fn a_refused_command_shows_as_its_space_would_refuse_it_now(
        limits: Value,
        shown: &[Option<bool>],
    ) {
        let fixture = Fixture::new(DecidedBy::Operator);
        let database = open(&fixture.state).unwrap();
        limit(&database.spaces(), fixture.home, limits).unwrap();
        let shell = (TOOLS, SHELL_TOOL_NAME);
        let both = [REFUSED_COMMAND, READING_COMMAND].map(|item| (READ_ONLY_COMMANDS, item));
        for (at, rows) in [(1, &[shell, both[0], both[1]][..]), (2, &[shell][..])] {
            store(&fixture.state, fixture.home, at, |session| {
                for (kind, refused) in rows {
                    session.add_use(item(kind, refused, Some(fixture.home)));
                }
            });
        }

        let blocked = read(&fixture.state, fixture.home).blocked;

        let rows = blocked.iter().map(|row| match &row.refusal {
            Refusal::Blocked(blocked) => Some(blocked.reads),
            Refusal::NotReadOnly { .. } => None,
            other => panic!("{other}"),
        });
        assert_eq!(rows.collect::<Vec<_>>(), shown);
    }

    #[test]
    fn only_the_latest_refusals_are_listed() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let blocks = json!({"tools": {"except": [SHELL_TOOL_NAME]}});
        let database = open(&fixture.state).unwrap();
        limit(&database.spaces(), fixture.home, blocks).unwrap();
        let refused = item(TOOLS, SHELL_TOOL_NAME, Some(fixture.home));
        let sessions: Vec<_> = (0..=MOST_BLOCKED)
            .map(|at| {
                store(&fixture.state, fixture.home, at as u64, |session| {
                    session.add_use(refused.clone());
                })
            })
            .collect();

        let blocked = read(&fixture.state, fixture.home).blocked;

        let listed: Vec<_> = blocked.iter().map(|row| row.session.id).collect();
        assert_eq!(listed, sessions[..MOST_BLOCKED]);
        assert_eq!(blocked[0].session.at, LAST_CHANGE * MILLIS_PER_SECOND);
    }

    #[test]
    fn the_latest_commands_are_those_of_the_last_sessions() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let state = &fixture.state;
        let database = open(state).unwrap();
        let ran = |session, at: u64, command: &str, ended| {
            let run = ShellExecutionRecord {
                execution_id: at.to_string(),
                owner: ShellExecutionOwner::default(),
                call_id: at.to_string(),
                command: command.to_owned(),
                command_truncated: false,
                workdir: FOLDER.to_owned(),
                timeout_ms: None,
                created_at_ms: at,
                finished_at_ms: Some(at),
                state: ended,
                started: true,
                reason: None,
                eta: None,
            };
            let retry = RuntimeRetry::new(None, &|| false);
            let saved = database.save_shell_execution_runtime(session, &run, None, &retry);
            assert!(saved.unwrap());
        };
        let sessions = [0, 1, 2, 3, 4, 5].map(|at| {
            store(state, GENERAL, at, |session| {
                call(session, SHELL_TOOL_NAME);
            })
        });
        let [too_old, first, .., last] = sessions;
        for (session, at, command, ended) in [
            (too_old, 9, "make old", ShellExecutionState::Succeeded),
            (first, 8, "git status", ShellExecutionState::Succeeded),
            (last, 7, "make broken", ShellExecutionState::Failed),
            (last, 6, "cargo test", ShellExecutionState::Succeeded),
            (last, 5, "git status", ShellExecutionState::Succeeded),
        ] {
            ran(session, at, command, ended);
        }
        assert_eq!(read(state, GENERAL).commands, ["git status", "cargo test"]);

        let later: Vec<_> = (10..)
            .take(MOST_COMMANDS)
            .map(|at| (at, format!("make {at}")))
            .collect();
        for (at, command) in &later {
            ran(last, *at, command, ShellExecutionState::Succeeded);
        }
        let newest: Vec<_> = later
            .into_iter()
            .rev()
            .map(|(_, command)| command)
            .collect();
        assert_eq!(read(state, GENERAL).commands, newest);
    }
}
