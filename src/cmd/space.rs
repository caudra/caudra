//! `caudra space`: the tree of spaces from the command line.

use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;

use caudra_agent::projects;
use caudra_agent::secrets::scope::move_remembered;
use caudra_agent::spaces::changes_files;
use caudra_agent::spaces::owner::{self, Edit, Item, OwnerError, SpaceChange, Written, words};
use caudra_agent::tools::SHELL_TOOL_NAME;
use caudra_config::global_config_path;
use caudra_config::limits::{Allowance, LimitPart};
use caudra_config::spaces::SpaceView;
use caudra_serve::has_linked_machine;
use caudra_storage::StateDir;
use caudra_storage::id::SpaceId;
use caudra_storage::sessions::{PermissionMode, SessionDatabase};
use caudra_storage::spaces::limits::{BLOCKED, Limits, READ_ONLY_COMMANDS};
use caudra_storage::spaces::{
    ALL_SPACES, Access, ItemKind, NewSpace, PATH_SEPARATOR, SpaceError, SpaceTree, Spaces,
};
use color_eyre::Result;
use color_eyre::eyre::{Context, OptionExt, bail, ensure, eyre};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::limits;
use super::message::local_time;
use super::mobile::confirm;
use super::project::print_json;
use crate::cli::{OrNone, SpaceAction, SpaceEdit, SpaceItemArgs};

const ACTOR: &str = "cli";
const DATA_DIR: &str = "resolve data directory";
const NO_GLOBAL_CONFIG: &str = "no global config directory";
const GONE: &str = "this space no longer exists";
const SHELL_GETS_AROUND: &str =
    "An agent with shell on this machine runs as you and can get around a space.";
const READ_ONLY_GETS_AROUND: &str = "Caudra checks each command before it runs, but does not sandbox it. Agents here can also change files on this machine, so they can still get around this limit.";
const READ_ONLY_IN_PROJECTS: &str = "Caudra checks each command before it runs, but does not sandbox it. Agents here can also change files in the projects of this space, such as a script that you run later.";
const FEWER_MACHINES: &str = "Once you have a second space, a limit or a pause, this hub opens sessions only on linked machines that it manages and that run a Caudra with spaces. The sessions it has open on other linked machines end, and its agents can no longer use the computers there.";
const CONTINUE: &str = "Continue?";
/// Starts the alias of an agent where people write it.
const ALIAS_SIGN: char = '@';
const INDENT: &str = "  ";
const HISTORY_LIMIT: usize = 50;
const FILE_VERSION: u32 = 1;

/// The spaces as `caudra space export` prints them. Ids, and what each space
/// holds, are left out because they differ between machines.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SpacesFile {
    version: u32,
    #[serde(rename = "space", default)]
    spaces: Vec<SpaceEntry>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SpaceEntry {
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Limits::is_empty")]
    limits: Limits,
}

pub(super) fn run(action: Option<SpaceAction>, json: bool) -> Result<()> {
    let state = StateDir::resolve().context(DATA_DIR)?;
    let config = global_config_path().ok_or_eyre(NO_GLOBAL_CONFIG)?;
    let action = action.unwrap_or(SpaceAction::List);
    perform(&state, &config, action, json, &mut io::stdout().lock())
}

/// Whether `action` is the first to add a space, a limit or a pause.
fn starts_spaces(tree: &SpaceTree, action: &SpaceAction) -> bool {
    let starts = match action {
        SpaceAction::New { .. }
        | SpaceAction::Block { .. }
        | SpaceAction::Pause { .. }
        | SpaceAction::Import { .. } => true,
        SpaceAction::Set { edit, .. } => {
            matches!(edit.limits, Some(OrNone(Some(_))))
                || matches!(edit.budget, Some(OrNone(Some(_))))
        }
        SpaceAction::List
        | SpaceAction::Show { .. }
        | SpaceAction::Move { .. }
        | SpaceAction::Allow { .. }
        | SpaceAction::Share { .. }
        | SpaceAction::Resume { .. }
        | SpaceAction::Delete { .. }
        | SpaceAction::History { .. }
        | SpaceAction::Export => false,
    };
    starts && !tree.is_used()
}

fn perform(
    state: &StateDir,
    config: &Path,
    action: SpaceAction,
    json: bool,
    out: &mut impl Write,
) -> Result<()> {
    let database = SessionDatabase::open_state(state)?;
    let spaces = database.spaces();
    let tree = spaces.tree()?;
    if starts_spaces(&tree, &action) && has_linked_machine(state)? {
        eprintln!("{FEWER_MACHINES}");
        if !confirm(!io::stdin().is_terminal(), CONTINUE)? {
            return Ok(());
        }
    }
    let make = |edit| -> Result<Written> {
        let written = owner::edit(state, config, tree.revision(), edit, ACTOR, true)?;
        for warning in &written.warnings {
            eprintln!("warning: {warning}");
        }
        Ok(written)
    };
    let set_paused = |space: &str, paused| {
        let change = SpaceChange {
            paused: Some(paused),
            ..SpaceChange::default()
        };
        let space = tree.find(space)?;
        make(Edit::Change { space, change }).map(|written| written.space)
    };
    let shown = match action {
        SpaceAction::List => return list(&tree, json, out),
        SpaceAction::History { space } => {
            let space = space.map(|space| tree.find(&space)).transpose()?;
            return history(state, &spaces, space, json, out);
        }
        SpaceAction::Export => return Ok(out.write_all(exported(&tree)?.as_bytes())?),
        SpaceAction::Import { file } => {
            import(&spaces, &limits::read_text(&file)?)?;
            return list(&spaces.tree()?, json, out);
        }
        SpaceAction::Show { space } => Some(tree.find(&space)?),
        SpaceAction::New { name, parent, edit } => {
            let parent = parent.map_or(Ok(ALL_SPACES), |parent| tree.find(&parent))?;
            let mut limits = read_limits(&edit)?.unwrap_or_default();
            if let Some(OrNone(budget)) = edit.budget {
                limits.budget = budget;
            }
            make(Edit::Create {
                name,
                parent,
                limits,
                default_mode: edit
                    .mode
                    .map_or(Some(PermissionMode::Yolo), |OrNone(mode)| mode),
                projects: Vec::new(),
                preferences: false,
            })?
            .space
        }
        SpaceAction::Set {
            space,
            name,
            parent,
            edit,
        } => {
            let space = tree.find(&space)?;
            let parent = parent.map(|parent| tree.find(&parent)).transpose()?;
            let mut limits = read_limits(&edit)?;
            if let Some(OrNone(budget)) = edit.budget {
                let held = &tree.get(space).ok_or_eyre(GONE)?.limits;
                limits.get_or_insert_with(|| held.clone()).budget = budget;
            }
            let change = SpaceChange {
                name,
                parent,
                limits,
                default_mode: edit.mode.map(|OrNone(mode)| mode),
                paused: None,
            };
            make(Edit::Change { space, change })?.space
        }
        SpaceAction::Allow { space, part, item } => {
            let space = tree.find(&space)?;
            let what = match (LimitPart::from_path(&part), &item) {
                (Some(part), Some(item)) => Allowance::Item {
                    part,
                    item: item.clone(),
                },
                (None, None) if part == READ_ONLY_COMMANDS => Allowance::ReadOnlyCommands,
                (None, Some(item)) if part == BLOCKED => {
                    let blocked = &tree.get(space).ok_or_eyre(GONE)?.limits.blocked;
                    let call = blocked.iter().find(|call| call.to_string() == *item);
                    Allowance::Call(call.cloned().ok_or_else(|| {
                        eyre!("{} has no blocked call {item:?}", tree.path(space))
                    })?)
                }
                (_, None) => bail!("name what to allow in {part}"),
                (None, Some(item)) => bail!("{part} takes no item, so leave out {item:?}"),
            };
            let written = make(Edit::Allow { space, what })?;
            if written.change.is_none() {
                eprintln!("note: {} allowed this already", tree.path(space));
            }
            let others = written.removed.iter();
            for entry in others.filter(|entry| Some(*entry) != item.as_ref()) {
                eprintln!(
                    "note: this removed the entry {entry}, so everything it blocked is allowed now"
                );
            }
            Some(space)
        }
        SpaceAction::Block { space, part, item } => {
            let space = tree.find(&space)?;
            let written = make(Edit::Block { space, part, item })?;
            if written.change.is_none() {
                eprintln!("note: {} blocked this already", tree.path(space));
            }
            Some(space)
        }
        SpaceAction::Move { item, space } => {
            let space = tree.find(&space)?;
            let key = item_key(state, &tree, &item)?;
            match item.kind {
                ItemKind::Secret => move_remembered(state, config, &key, space)?,
                ItemKind::Topic => spaces.move_named(item.kind, &key, space, ACTOR)?,
                kind => {
                    make(Edit::Hold {
                        space,
                        items: vec![(kind, key)],
                        access: Some(Access::Home),
                    })?;
                }
            }
            if item.kind == ItemKind::App {
                eprintln!(
                    "note: triggers and webhooks of {} now run in {} and use the secrets saved there",
                    item.item,
                    tree.path(space)
                );
            }
            Some(space)
        }
        SpaceAction::Share {
            item,
            space,
            read,
            write,
            stop,
        } => {
            let space = tree.find(&space)?;
            let access = if read || (item.kind == ItemKind::Memory && !write) {
                Access::Read
            } else {
                Access::Use
            };
            let key = item_key(state, &tree, &item)?;
            make(Edit::Hold {
                space,
                items: vec![(item.kind, key)],
                access: (!stop).then_some(access),
            })?
            .space
        }
        SpaceAction::Pause { space } => set_paused(&space, true)?,
        SpaceAction::Resume { space } => set_paused(&space, false)?,
        SpaceAction::Delete { space, into, yes } => {
            let (space, into) = (tree.find(&space)?, tree.find(&into)?);
            let question = format!(
                "Delete {} and move what it holds to {}?",
                tree.path(space),
                tree.path(into)
            );
            if !confirm(yes, &question)? {
                return Ok(());
            }
            make(Edit::Delete { space, into })?;
            Some(into)
        }
    };
    show(state, &spaces, shown.ok_or_eyre(GONE)?, json, out)
}

/// What the tree calls the thing `named`: by that key, by `SPACE/NAME`, or by a
/// name that no other thing of its kind has.
fn item_key(state: &StateDir, tree: &SpaceTree, named: &SpaceItemArgs) -> Result<String> {
    let SpaceItemArgs { kind, item } = named;
    if *kind == ItemKind::Project {
        return Ok(projects::lookup(state, item)?.id.to_string());
    }
    let mut known = owner::items(state)?;
    known.retain(|known| known.kind == *kind);
    if known.iter().any(|known| known.item == *item) {
        return Ok(item.clone());
    }
    let name = item.strip_prefix(ALIAS_SIGN).unwrap_or(item);
    let (space, name) = match name.rsplit_once(PATH_SEPARATOR) {
        Some((space, name)) => (Some(tree.find(space)?), name),
        None => (None, name),
    };
    known.retain(|known| known.name == name && space.is_none_or(|space| known.home == space));
    match known.as_slice() {
        // The edit knows the ids of computers on other machines.
        [] if *kind == ItemKind::Computer => Ok(item.clone()),
        [] => Err(OwnerError::Unknown {
            kind: *kind,
            item: item.clone(),
        }
        .into()),
        [only] => Ok(only.item.clone()),
        several => {
            let keys: Vec<_> = several.iter().map(|known| tree.name(&known.item)).collect();
            bail!(
                "more than one {} is named {name:?}; name one by its path or id: {}",
                words(*kind),
                keys.join(", ")
            )
        }
    }
}

/// The limits in the file that `edit` names, which only [`owner::edit`] checks.
fn read_limits(edit: &SpaceEdit) -> Result<Option<Limits>> {
    let Some(OrNone(file)) = &edit.limits else {
        return Ok(None);
    };
    Ok(Some(match file {
        Some(file) => limits::parse(&limits::read_text(file)?)?,
        None => Limits::default(),
    }))
}

fn list(tree: &SpaceTree, json: bool, out: &mut impl Write) -> Result<()> {
    if json {
        return print_json(out, tree);
    }
    for (depth, space) in tree.outline() {
        let mut notes: Vec<&str> = Vec::new();
        notes.extend(space.paused.then_some("paused"));
        notes.extend(space.default_mode.as_ref().map(PermissionMode::as_str));
        let parts = space.limits.parts();
        notes.extend(parts.iter().map(|(part, _)| *part));
        notes.dedup();
        let indent = INDENT.repeat(depth);
        if notes.is_empty() {
            writeln!(out, "{indent}{}", space.name)?;
        } else {
            writeln!(out, "{indent}{}  ({})", space.name, notes.join(", "))?;
        }
    }
    Ok(())
}

fn show(
    state: &StateDir,
    spaces: &Spaces<'_>,
    id: SpaceId,
    json: bool,
    out: &mut impl Write,
) -> Result<()> {
    let items = owner::items(state)?;
    let tree = Arc::new(spaces.tree()?);
    let levels = tree.chain(id).ok_or_eyre(GONE)?;
    let space = levels.last().ok_or_eyre(GONE)?;
    let view = SpaceView::of(id, Arc::clone(&tree))?;
    let shell = view.limits().allows(LimitPart::Tool, SHELL_TOOL_NAME);
    let held = items
        .iter()
        .filter_map(|item| Some((item, item.access(id)?, shown_name(&tree, item))));
    if json {
        let levels = levels
            .iter()
            .map(|level| {
                let spent = level.limits.budget.is_some();
                let spent = spent.then(|| owner::spent(spaces, &tree, level.id));
                Ok(json!({
                    "id": level.id,
                    "path": tree.path(level.id),
                    "limits": level.limits,
                    "paused": level.paused,
                    "spent": spent.transpose()?,
                }))
            })
            .collect::<Result<Vec<_>>>()?;
        let items: Vec<_> = held
            .map(|(item, access, name)| {
                json!({
                    "kind": item.kind,
                    "item": item.item,
                    "name": name,
                    "space": id,
                    "access": access,
                })
            })
            .collect();
        let shown = json!({
            "space": space,
            "path": tree.path(id),
            "levels": levels,
            "items": items,
            "spent": owner::spent(spaces, &tree, id)?,
            "shell": shell,
        });
        return print_json(out, &shown);
    }
    let from = |level: SpaceId| match level == id {
        true => String::new(),
        false => format!(" (from {})", tree.path(level)),
    };
    writeln!(out, "{} ({id})", tree.path(id))?;
    for level in levels.iter().filter(|level| level.paused) {
        writeln!(out, "paused{}", from(level.id))?;
    }
    if let Some(mode) = &space.default_mode {
        writeln!(out, "mode: {}", mode.as_str())?;
    }
    for level in &levels {
        let from = from(level.id);
        for (part, says) in level.limits.parts() {
            writeln!(out, "{part}: {says}{from}")?;
        }
        let budget = level.limits.budget.as_ref();
        if budget.is_some() || level.id == id {
            let spent = owner::spent(spaces, &tree, level.id)?.of(budget);
            writeln!(out, "spent: {spent}{from}")?;
        }
    }
    for (item, access, name) in held {
        writeln!(out, "{} {name} ({access})", item.kind)?;
    }
    if shell && tree.is_used() {
        let limits = view.limits();
        let warning = match limits.read_only_commands() {
            None => Some(SHELL_GETS_AROUND),
            Some(_) if !changes_files(limits) => None,
            Some(_) if limits.changes_only_in_projects().is_some() => Some(READ_ONLY_IN_PROJECTS),
            Some(_) => Some(READ_ONLY_GETS_AROUND),
        };
        if let Some(warning) = warning {
            writeln!(out, "{warning}")?;
        }
    }
    Ok(())
}

/// The name of `item` that [`item_key`] finds it by.
fn shown_name(tree: &SpaceTree, item: &Item) -> String {
    if item.kind.is_named_per_space() {
        return tree.name(&item.item);
    }
    item.label().to_owned()
}

fn history(
    state: &StateDir,
    spaces: &Spaces<'_>,
    space: Option<SpaceId>,
    json: bool,
    out: &mut impl Write,
) -> Result<()> {
    if json {
        return print_json(out, &spaces.history(space, None, HISTORY_LIMIT)?);
    }
    for change in owner::history(state, space, None)?.changes {
        let (number, time) = (change.change, local_time(change.at_ms));
        for line in change.lines {
            writeln!(out, "{number}  {time}  {}  {line}", change.actor)?;
        }
    }
    Ok(())
}

#[expect(
    clippy::disallowed_methods,
    reason = "writes a new file, which holds no comments to keep"
)]
fn exported(tree: &SpaceTree) -> Result<String> {
    let spaces = tree
        .outline()
        .into_iter()
        .map(|(_, space)| SpaceEntry {
            path: tree.path(space.id),
            mode: space.default_mode.clone(),
            limits: space.limits.clone(),
        })
        .collect();
    Ok(toml::to_string(&SpacesFile {
        version: FILE_VERSION,
        spaces,
    })?)
}

/// Gives every space of `text` the mode and limits it names there, creating
/// the ones that do not exist, in one transaction.
fn import(spaces: &Spaces<'_>, text: &str) -> Result<()> {
    let file: SpacesFile = toml::from_str(text)?;
    ensure!(
        file.version == FILE_VERSION,
        "this file has version {}, and this Caudra reads version {FILE_VERSION}",
        file.version
    );
    let mut entries = file.spaces;
    entries.sort_by_key(|entry| entry.path.matches(PATH_SEPARATOR).count());
    spaces.atomically(|spaces| {
        for SpaceEntry { path, mode, limits } in entries {
            limits::check(&limits).with_context(|| path.clone())?;
            let tree = spaces.tree()?;
            if let Some(id) = tree.at(&path) {
                spaces.update(id, None, ACTOR, |space| {
                    space.default_mode = mode;
                    space.limits = limits;
                })?;
                continue;
            }
            let (parent, name) = match path.rsplit_once(PATH_SEPARATOR) {
                Some((parent, name)) => match tree.at(parent) {
                    Some(parent) => (parent, name),
                    None => bail!(SpaceError::Unknown(parent.to_owned())),
                },
                None => (ALL_SPACES, path.as_str()),
            };
            let new = NewSpace {
                name: name.to_owned(),
                parent,
                limits,
                default_mode: mode,
            };
            spaces.create(new, ACTOR)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use caudra_agent::permissions::SpaceBlock;
    use caudra_config::config_file::CONFIG_FILE;
    use caudra_config::limits::{Blocked, Refusal};
    use caudra_storage::agents::{AgentDefinition, AgentRegistry, NewAgent};
    use caudra_storage::computers::{ComputerRecord, ComputerStore};
    use caudra_storage::id::AgentId;
    use caudra_storage::messages::{MessageLog, Retention};
    use caudra_storage::project_registry::{LOCAL_NODE, ProjectKind};
    use caudra_storage::secrets::{load_remembered_secret, save_remembered_secret};
    use caudra_storage::spaces::{GENERAL, SpaceSpend, scoped};
    use clap::Parser;
    use serde_json::{Value, from_value};
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::*;
    use crate::cli::{Cli, Command};

    const OUTER: &str = "Caudra";
    const INNER: &str = "Release";
    const INNER_PATH: &str = "Caudra/Release";
    const APP: &str = "builds";
    const COLLECTION: &str = "default";
    const SECRET: &str = "GH_TOKEN";
    const VALUE: &str = "secret-canary-4711";
    const OTHER_VALUE: &str = "secret-canary-0815";
    const COMPUTER: &str = "build-box";
    const COMPUTER_ID: &str = "pc_01h455vb4pex5vsknk084sn02q";
    const PROFILE: &str = "work";
    const PROJECT: &str = "api";
    const AGENT: &str = "deployer";
    const TOPIC: &str = "ci.failed";
    const UNKNOWN: &str = "beacons";
    const ITEM: &str = "example.com";
    const GENERAL_NAME: &str = "General";
    const LIMITS: &str = "effort = \"high\"\n[tools]\nexcept = [\"shell\"]\n";

    /// The space `Caudra` with two limits and `Release` inside it with one,
    /// next to General, which has one thing of every kind.
    fn nested() -> (TempDir, StateDir) {
        let directory = tempdir().unwrap();
        let state = StateDir::from_path(directory.path().join("state"));
        fs::create_dir(state.path()).unwrap();
        let limits = directory.path().join("limits.toml");
        fs::write(&limits, LIMITS).unwrap();
        let limits = limits.to_str().unwrap();
        ran(
            &state,
            &["new", OUTER, "--limits", limits, "--budget", "20/day"],
        )
        .unwrap();
        let inner = ["new", INNER, "--in", OUTER, "--mode", "ask"];
        ran(&state, &inner).unwrap();
        let database = SessionDatabase::open_state(&state).unwrap();
        database.install_app(APP).unwrap();
        database
            .create_browser_profile(PROFILE, 0, &[], &[], GENERAL)
            .unwrap();
        let computer = ComputerRecord {
            id: COMPUTER_ID.parse().unwrap(),
            name: COMPUTER.to_owned(),
            backend: String::new(),
            image_ref: String::new(),
            image_digest: None,
            project: None,
            created_by: ACTOR.to_owned(),
            created_ms: 0,
            used_ms: 0,
            desktop_port: None,
            settings: String::new(),
        };
        let mut computers = ComputerStore::open(&state).unwrap();
        computers.insert(&computer, GENERAL).unwrap();
        save_remembered_secret(&state, SECRET, VALUE).unwrap();
        let projects = database.project_registry();
        projects
            .create(PROJECT, ProjectKind::Folder, LOCAL_NODE, false)
            .unwrap();
        let retention = Retention {
            days: 1,
            max_messages: 1,
        };
        let mut log = MessageLog::open(&state, &retention, 0).unwrap();
        log.save_topic(TOPIC, "", false, 0, 0).unwrap();
        let agent = NewAgent {
            id: AgentId::generate(),
            node: LOCAL_NODE.to_owned(),
            origin_hub: LOCAL_NODE.to_owned(),
            generated: false,
            created_ms: 0,
        };
        let definition: AgentDefinition = from_value(json!({
            "cwd": "/",
            "mode": "build",
            "inbound_policy": "ask",
            "permission_ceiling": "ask",
            "enabled": true,
            "wake": {"max_concurrent": 1, "per_hour": 1},
        }))
        .unwrap();
        let mut agents = AgentRegistry::open(&state).unwrap();
        agents
            .create(GENERAL, &agent, Some(AGENT), &definition, 0)
            .unwrap();
        (directory, state)
    }

    /// The value of `SECRET` that `space` remembers.
    fn remembered(state: &StateDir, space: &str) -> Option<String> {
        load_remembered_secret(state, &key(state, space)).unwrap()
    }

    fn key(state: &StateDir, space: &str) -> String {
        let tree = SessionDatabase::open_state(state).unwrap().spaces().tree();
        scoped(tree.unwrap().find(space).unwrap(), SECRET)
    }

    /// What `caudra space` with `args` prints.
    fn ran(state: &StateDir, args: &[&str]) -> Result<String> {
        let cli = Cli::try_parse_from(["caudra", "space"].iter().chain(args))?;
        let Some(Command::Space { json, action }) = cli.command else {
            bail!("another command")
        };
        let config = state.path().with_file_name(CONFIG_FILE);
        let action = action.unwrap_or(SpaceAction::List);
        let mut out = Vec::new();
        perform(state, &config, action, json, &mut out)?;
        Ok(String::from_utf8(out)?)
    }

    /// Runs `command`, which starts with `caudra space`, as a shell reads it.
    fn pasted(state: &StateDir, command: &str) {
        let words = shell_words::split(command).unwrap();
        let args: Vec<_> = words[2..].iter().map(String::as_str).collect();
        ran(state, &args).unwrap();
    }

    fn shown_json(state: &StateDir, space: &str) -> Value {
        serde_json::from_str(&ran(state, &["show", space, "--json"]).unwrap()).unwrap()
    }

    #[test]
    fn a_space_shows_its_limits_and_the_ones_above_it() {
        let (_directory, state) = nested();
        let shown = ran(&state, &["show", INNER]).unwrap();
        let (title, limits) = shown.split_once('\n').unwrap();
        assert!(title.starts_with("Caudra/Release (spc_"), "{title}");
        assert_eq!(
            limits,
            "mode: ask\n\
             tools: all except shell (from Caudra)\n\
             effort: at most high (from Caudra)\n\
             budget: $20 a day (from Caudra)\n\
             spent: $0.00 of $20 today (from Caudra)\n\
             spent: $0.00 this month\n"
        );
        assert_eq!(
            ran(&state, &[]).unwrap(),
            "All spaces\n  General\n  Caudra  (yolo, tools, effort, budget)\n    Release  (ask)\n"
        );
    }

    #[test]
    fn an_edit_changes_only_what_it_names() {
        let (_directory, state) = nested();
        let renamed = ran(&state, &["set", OUTER, "--name", "Client"]).unwrap();
        assert!(renamed.contains("mode: yolo\ntools: all except shell"));
        let cleared = ["set", "Client", "--mode", "none", "--budget", "none"];
        let cleared = ran(&state, &cleared).unwrap();
        let limits = "tools: all except shell\neffort: at most high\nspent: $0.00 this month\n";
        assert!(cleared.ends_with(limits), "{cleared}");
        assert!(!cleared.contains("mode"));
    }

    #[test_case(&["new", OUTER], true ; "a_space")]
    #[test_case(&["import", "-"], true ; "a_file")]
    #[test_case(&["block", GENERAL_NAME, "tools", SHELL_TOOL_NAME], true ; "a_blocked_tool")]
    #[test_case(&["set", GENERAL_NAME, "--budget", "20/day"], true ; "a_budget")]
    #[test_case(&["set", GENERAL_NAME, "--limits", "-"], true ; "limits")]
    #[test_case(&["set", GENERAL_NAME, "--limits", "none", "--budget", "none"], false ; "no_limits")]
    #[test_case(&["set", GENERAL_NAME, "--mode", "ask"], false ; "a_mode")]
    #[test_case(&["pause", GENERAL_NAME], true ; "a_pause")]
    #[test_case(&["resume", GENERAL_NAME], false ; "a_resume")]
    fn only_the_first_space_limit_or_pause_starts_spaces(args: &[&str], starts: bool) {
        let cli = Cli::try_parse_from(["caudra", "space"].iter().chain(args)).unwrap();
        let Some(Command::Space { action, .. }) = cli.command else {
            panic!("another command")
        };
        let action = action.unwrap();
        let directory = tempdir().unwrap();
        let unused = StateDir::from_path(directory.path().to_path_buf());
        let (_directory, used) = nested();
        let tree = |state| SessionDatabase::open_state(state).unwrap().spaces().tree();

        assert_eq!(starts_spaces(&tree(&unused).unwrap(), &action), starts);
        assert!(!starts_spaces(&tree(&used).unwrap(), &action));
    }

    #[test]
    fn a_space_loses_its_limits_to_none_but_not_to_an_empty_file() {
        let (directory, state) = nested();
        let empty = directory.path().join("empty.toml");
        fs::write(&empty, "").unwrap();
        let before = ran(&state, &["show", OUTER]).unwrap();

        let refused = ran(&state, &["set", OUTER, "--limits", empty.to_str().unwrap()]);
        let kept = ran(&state, &["show", OUTER]).unwrap();
        let cleared = ran(&state, &["set", OUTER, "--limits", "none"]).unwrap();

        assert_eq!(refused.unwrap_err().to_string(), limits::NO_LIMITS);
        assert_eq!(kept, before);
        assert!(cleared.contains(")\nmode: yolo\nspent: $0.00"), "{cleared}");
    }

    #[test_case(&["pause", INNER], "paused\n" ; "pause")]
    #[test_case(&["share", "app", APP, INNER], "app builds (use)\n" ; "share")]
    #[test_case(&["share", "app", APP, INNER, "--read"], "app builds (read)\n" ; "share_to_read")]
    #[test_case(&["share", "secret", SECRET, INNER], "secret GH_TOKEN (use)\n" ; "share_a_secret")]
    #[test_case(&["share", "memory", COLLECTION, INNER], "memory default (read)\n" ; "share_a_collection")]
    #[test_case(&["share", "memory", COLLECTION, INNER, "--use"], "memory default (use)\n" ; "share_a_collection_to_change")]
    #[test_case(&["share", "computer", COMPUTER_ID, INNER], "computer build-box (use)\n" ; "share_a_computer_by_id")]
    #[test_case(&["share", "agent", "@deployer", INNER], "agent deployer (use)\n" ; "share_an_agent_by_its_alias")]
    #[test_case(&["share", "agent", "General/deployer", INNER], "agent deployer (use)\n" ; "share_an_agent_by_its_path")]
    #[test_case(&["share", "agent", "@General/deployer", INNER], "agent deployer (use)\n" ; "share_an_agent_by_its_alias_and_path")]
    fn a_change_shows_the_space_it_changed(args: &[&str], expected: &str) {
        let (_directory, state) = nested();
        let before = ran(&state, &["show", INNER]).unwrap();
        let after = ran(&state, args).unwrap();
        assert!(!before.contains(expected));
        assert!(after.contains(expected), "{after}");
    }

    #[test_case("move", "memory", UNKNOWN ; "moved_collection")]
    #[test_case("share", "memory", UNKNOWN ; "shared_collection")]
    #[test_case("move", "app", UNKNOWN ; "moved_app")]
    #[test_case("share", "app", UNKNOWN ; "shared_app")]
    #[test_case("move", "secret", UNKNOWN ; "moved_secret")]
    #[test_case("move", "computer", UNKNOWN ; "moved_computer")]
    #[test_case("move", "topic", UNKNOWN ; "moved_topic")]
    #[test_case("share", "agent", UNKNOWN ; "shared_agent")]
    #[test_case("share", "browser_profile", UNKNOWN ; "shared_browser_profile")]
    #[test_case("share", "secret", "Caudra/GH_TOKEN" ; "shared_secret_of_another_space")]
    fn an_unknown_item_is_refused(action: &str, kind: &str, item: &str) {
        let (_directory, state) = nested();
        let before = ran(&state, &["show", INNER]).unwrap();
        let refused = ran(&state, &[action, kind, item, INNER]).unwrap_err();
        assert!(refused.to_string().contains(item), "{refused}");
        assert_eq!(ran(&state, &["show", INNER]).unwrap(), before);
    }

    /// What `space` has of its own, by kind, as `caudra space show` prints it.
    fn homes(state: &StateDir, space: &str) -> BTreeMap<String, String> {
        let shown = ran(state, &["show", space]).unwrap();
        let home = |line: &str| {
            let (kind, name) = line.strip_suffix(" (home)")?.split_once(' ')?;
            Some((kind.to_owned(), name.to_owned()))
        };
        shown.lines().filter_map(home).collect()
    }

    #[test]
    fn what_show_prints_can_be_moved() {
        let (_directory, state) = nested();
        let held = homes(&state, GENERAL_NAME);
        let kinds = [
            "agent",
            "app",
            "browser_profile",
            "computer",
            "memory",
            "project",
            "secret",
            "topic",
        ];
        assert!(held.keys().eq(kinds), "{held:?}");

        for (kind, name) in &held {
            ran(&state, &["move", kind, name, INNER]).unwrap();
        }
        let moved = homes(&state, INNER);
        assert!(moved.keys().eq(kinds), "{moved:?}");
        assert_eq!(moved["topic"], "Caudra/Release/ci.failed");
        assert_eq!(remembered(&state, GENERAL_NAME), None);
        assert_eq!(remembered(&state, INNER).as_deref(), Some(VALUE));

        for (kind, name) in &moved {
            ran(&state, &["move", kind, name, GENERAL_NAME]).unwrap();
        }
        assert_eq!(homes(&state, GENERAL_NAME), held);
        assert_eq!(homes(&state, INNER), BTreeMap::new());
        assert_eq!(remembered(&state, GENERAL_NAME).as_deref(), Some(VALUE));
    }

    #[test]
    fn a_name_two_things_have_lists_both() {
        let (_directory, state) = nested();
        ran(&state, &["move", "secret", SECRET, INNER]).unwrap();
        save_remembered_secret(&state, &key(&state, OUTER), OTHER_VALUE).unwrap();
        let refused = ran(&state, &["share", "secret", SECRET, GENERAL_NAME]);
        assert_eq!(
            refused.unwrap_err().to_string(),
            "more than one secret is named \"GH_TOKEN\"; name one by its path or id: Caudra/GH_TOKEN, Caudra/Release/GH_TOKEN"
        );
    }

    #[test]
    fn show_says_which_space_pauses_it() {
        let (_directory, state) = nested();
        ran(&state, &["pause", OUTER]).unwrap();
        let shown = ran(&state, &["show", INNER]).unwrap();
        assert!(
            shown.contains(")\npaused (from Caudra)\nmode: ask\n"),
            "{shown}"
        );
        let json = shown_json(&state, INNER);
        let paused: Vec<_> = json["levels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|level| &level["paused"])
            .collect();
        assert_eq!(paused, [false, true, false]);
    }

    #[test]
    fn show_says_what_a_space_without_a_budget_spent() {
        let (_directory, state) = nested();
        let database = SessionDatabase::open_state(&state).unwrap();
        let spaces = database.spaces();
        let inner = spaces.tree().unwrap().find(INNER).unwrap();
        spaces.charge(inner, SpaceSpend::new(3.1, 120)).unwrap();
        let shown = ran(&state, &["show", INNER]).unwrap();
        assert!(
            shown.contains("\nspent: $3.10 of $20 today (from Caudra)\nspent: $3.10 this month\n"),
            "{shown}"
        );
        let json = shown_json(&state, INNER);
        assert_eq!(
            json["spent"],
            json!({"usd": 3.1, "tokens": 120, "per": "month"})
        );
        assert_eq!(json["levels"][1]["spent"]["per"], "day");
        assert_eq!(json["levels"][2]["spent"], Value::Null);
    }

    #[test_case(GENERAL_NAME, true ; "in_a_space_that_allows_it")]
    #[test_case(OUTER, false ; "in_a_space_that_blocks_it")]
    #[test_case(INNER, false ; "inside_one_that_blocks_it")]
    fn show_warns_that_a_shell_gets_around_a_space(space: &str, warns: bool) {
        let (_directory, state) = nested();
        let shown = ran(&state, &["show", space]).unwrap();
        assert_eq!(
            shown.ends_with(&format!("{SHELL_GETS_AROUND}\n")),
            warns,
            "{shown}"
        );
    }

    /// Limits that hold `value` under the name `part`, such as `models.chat`.
    fn limited(part: &str, value: Value) -> Limits {
        let nested = part
            .rsplit('.')
            .fold(value, |held, name| json!({name: held}));
        from_value(nested).unwrap()
    }

    #[test_case(json!({}), Some(SHELL_GETS_AROUND) ; "with_every_command")]
    #[test_case(json!({"read_only_commands": true}), Some(READ_ONLY_GETS_AROUND) ; "with_commands_that_read_beside_other_tools")]
    #[test_case(json!({"read_only_commands": true, "changes_only_in_projects": true}), Some(READ_ONLY_IN_PROJECTS) ; "with_commands_that_read_beside_changes_in_projects")]
    #[test_case(json!({"read_only_commands": true, "tools": {"only": ["shell"]}}), None ; "with_commands_that_read_alone")]
    fn show_warns_of_what_gets_around_the_limits(limits: Value, warning: Option<&str>) {
        let (_directory, state) = nested();
        let database = SessionDatabase::open_state(&state).unwrap();
        let limits = from_value(limits).unwrap();
        let spaces = database.spaces();
        spaces.changed(GENERAL, |space| space.limits = limits);
        let shown = ran(&state, &["show", GENERAL_NAME]).unwrap();
        let warnings = [
            SHELL_GETS_AROUND,
            READ_ONLY_GETS_AROUND,
            READ_ONLY_IN_PROJECTS,
        ];
        let printed = shown.lines().filter(|line| warnings.contains(line));
        assert_eq!(printed.collect::<Vec<_>>(), Vec::from_iter(warning));
    }

    #[test]
    fn the_command_after_a_refused_read_allows_only_commands_that_read() {
        let (_directory, state) = nested();
        let database = SessionDatabase::open_state(&state).unwrap();
        let tree = Arc::new(database.spaces().tree().unwrap());
        let view = SpaceView::of(tree.find(OUTER).unwrap(), tree).unwrap();
        let blocked = view.limits().check(LimitPart::Tool, SHELL_TOOL_NAME);
        let refused = Blocked {
            reads: true,
            ..blocked.unwrap_err()
        };

        pasted(&state, &owner::allow_command(&refused.into()).unwrap());

        let limits = &shown_json(&state, OUTER)["space"]["limits"];
        assert_eq!(limits["tools"], Value::Null);
        assert_eq!(limits[READ_ONLY_COMMANDS], true);
    }

    #[test_case("except", ITEM ; "an_item_it_leaves_out")]
    #[test_case("only", "example.org" ; "an_item_it_does_not_list")]
    fn the_command_a_refusal_names_lifts_it(list: &str, named: &str) {
        let (_directory, state) = nested();
        ran(&state, &["new", INNER]).unwrap();
        let database = SessionDatabase::open_state(&state).unwrap();
        let spaces = database.spaces();
        let id = spaces.tree().unwrap().at(INNER_PATH).unwrap();
        let refusal = |part: Option<LimitPart>| {
            let view = SpaceView::of(id, Arc::new(spaces.tree().unwrap())).unwrap();
            match part {
                Some(part) => view.limits().check(part, ITEM).err().map(Refusal::from),
                None => {
                    let level = view.limits().levels().last().unwrap();
                    let call = level.limits().blocked.first()?.clone();
                    let by = level.owner().clone();
                    Some(Refusal::BlockedCall { call, by })
                }
            }
        };
        for part in LimitPart::ALL.map(Some).into_iter().chain([None]) {
            let limits = match part {
                Some(part) => limited(part.path(), json!({list: [named]})),
                None => limited(BLOCKED, json!([{"tool": "shell", "scope": "git push *"}])),
            };
            spaces.changed(id, |space| space.limits = limits);
            let command = owner::allow_command(&refusal(part).unwrap()).unwrap();
            pasted(&state, &command);
            assert_eq!(refusal(part), None, "{command}");
        }
    }

    #[test_case("file_read" ; "of_caudra")]
    #[test_case("mcp:my server.list issues" ; "of_a_server_with_blanks")]
    fn the_command_after_no_blocks_the_tool(tool: &str) {
        let (_directory, state) = nested();
        let database = SessionDatabase::open_state(&state).unwrap();
        let spaces = database.spaces();
        let space = spaces.tree().unwrap().at(INNER_PATH).unwrap();
        let allows = || {
            let view = SpaceView::of(space, Arc::new(spaces.tree().unwrap())).unwrap();
            view.limits().allows(LimitPart::Tool, tool)
        };
        assert!(allows());

        let offered = SpaceBlock {
            space,
            path: INNER_PATH.to_owned(),
            tool: tool.to_owned(),
        };
        let command = owner::block_command(&offered).unwrap();
        pasted(&state, &command);

        assert!(!allows(), "{command}");
    }

    #[test_case(&[BLOCKED, "shell git push"], "Caudra/Release has no blocked call \"shell git push\"" ; "a_call_that_is_not_blocked")]
    #[test_case(&[BLOCKED], "name what to allow in blocked" ; "no_call")]
    #[test_case(&["tools"], "name what to allow in tools" ; "no_tool")]
    #[test_case(&[READ_ONLY_COMMANDS, "ls"], "read_only_commands takes no item, so leave out \"ls\"" ; "a_command_that_reads")]
    fn a_space_refuses_to_allow(what: &[&str], reason: &str) {
        let (_directory, state) = nested();
        let refused = ran(&state, &[&["allow", INNER], what].concat());
        assert_eq!(refused.unwrap_err().to_string(), reason);
    }

    #[test]
    fn a_deleted_space_leaves_what_it_held_to_another() {
        let (_directory, state) = nested();
        ran(&state, &["move", "app", APP, INNER]).unwrap();
        let taken = ran(&state, &["delete", INNER, "--into", OUTER, "--yes"]).unwrap();
        assert!(taken.contains("app builds (home)"));
        assert!(ran(&state, &["show", INNER]).is_err());
        let history = ran(&state, &["history"]).unwrap();
        assert!(history.lines().next().unwrap().ends_with("Release deleted"));
    }

    #[test_case(None, VALUE ; "to_a_space_without_that_name")]
    #[test_case(Some(OTHER_VALUE), OTHER_VALUE ; "to_a_space_with_its_own_value")]
    fn a_deleted_space_leaves_its_secrets_to_another(own: Option<&str>, expected: &str) {
        let (_directory, state) = nested();
        ran(&state, &["move", "secret", SECRET, INNER]).unwrap();
        if let Some(own) = own {
            save_remembered_secret(&state, &key(&state, OUTER), own).unwrap();
        }
        let deleted = key(&state, INNER);
        ran(&state, &["delete", INNER, "--into", OUTER, "--yes"]).unwrap();
        assert_eq!(remembered(&state, OUTER).as_deref(), Some(expected));
        assert_eq!(load_remembered_secret(&state, &deleted).unwrap(), None);
    }

    #[test]
    fn the_next_deletion_finishes_one_that_stopped_before_its_secrets_moved() {
        let (_directory, state) = nested();
        ran(&state, &["move", "secret", SECRET, INNER]).unwrap();
        let database = SessionDatabase::open_state(&state).unwrap();
        let spaces = database.spaces();
        let tree = spaces.tree().unwrap();
        let [inner, outer] = [INNER, OUTER].map(|space| tree.find(space).unwrap());
        spaces.delete(inner, outer, ACTOR).unwrap();
        assert_eq!(remembered(&state, OUTER), None);

        ran(&state, &["new", INNER]).unwrap();
        ran(&state, &["delete", INNER, "--into", GENERAL_NAME, "--yes"]).unwrap();
        assert_eq!(remembered(&state, OUTER).as_deref(), Some(VALUE));
        assert_eq!(remembered(&state, GENERAL_NAME), None);
    }

    #[test]
    fn an_export_makes_the_same_spaces_on_another_machine() {
        let (directory, state) = nested();
        let exported = ran(&state, &["export"]).unwrap();
        let file = directory.path().join("spaces.toml");
        fs::write(&file, &exported).unwrap();
        let import = ["import", file.to_str().unwrap()];
        let other = StateDir::from_path(directory.path().join("other"));
        fs::create_dir(other.path()).unwrap();
        ran(&other, &import).unwrap();
        assert_eq!(ran(&other, &["export"]).unwrap(), exported);
        let history = ran(&other, &["history"]).unwrap();
        ran(&other, &import).unwrap();
        assert_eq!(ran(&other, &["history"]).unwrap(), history);
    }

    #[test_case("Gone" ; "that_does_not_exist")]
    #[test_case(INNER ; "that_lies_in_another_space")]
    fn a_file_that_names_a_missing_parent_changes_nothing(missing: &str) {
        let (directory, state) = nested();
        let before = ran(&state, &["export"]).unwrap();
        let file = directory.path().join("spaces.toml");
        let paths = ["New".to_owned(), format!("{missing}/Beta")];
        let entries = paths.map(|path| format!("[[space]]\npath = \"{path}\"\n"));
        fs::write(&file, format!("version = 1\n{}", entries.concat())).unwrap();
        assert!(ran(&state, &["import", file.to_str().unwrap()]).is_err());
        assert_eq!(ran(&state, &["export"]).unwrap(), before);
    }
}
