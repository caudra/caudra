//! `caudra space`: the tree of spaces from the command line.

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use caudra_agent::memory::visibility::shared_rows;
use caudra_agent::origin_capture::SESSION_VARIABLE;
use caudra_agent::projects::{self, operator};
use caudra_agent::secrets::scope::{move_all_remembered, move_remembered};
use caudra_agent::spaces::unknown_tools;
use caudra_config::global_config_path;
use caudra_config::limits::Level;
use caudra_storage::StateDir;
use caudra_storage::auth::now_millis;
use caudra_storage::chains::day_of;
use caudra_storage::computers::ComputerStore;
use caudra_storage::id::{ComputerId, SpaceId};
use caudra_storage::memory_collections::Collection;
use caudra_storage::secrets::is_remembered_secret;
use caudra_storage::sessions::{PermissionMode, SessionDatabase};
use caudra_storage::spaces::limits::Limits;
use caudra_storage::spaces::{
    ALL_SPACES, Access, Change, GENERAL, ItemKind, NewSpace, PATH_SEPARATOR, Space, SpaceItem,
    SpaceSpend, SpaceTree, Spaces, scoped,
};
use color_eyre::Result;
use color_eyre::eyre::{Context, OptionExt, Report, ensure, eyre};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::message::local_time;
use super::mobile::confirm;
use crate::cli::{OrNone, SpaceAction, SpaceEdit, SpaceItemArgs};

const ACTOR: &str = "cli";
const DATA_DIR: &str = "resolve data directory";
const NO_GLOBAL_CONFIG: &str = "no global config directory";
const ONLY_YOU: &str = "agents cannot change spaces; run this in your own terminal";
const GONE: &str = "this space no longer exists";
const STDIN: &str = "-";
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
    let action = action.unwrap_or(SpaceAction::List);
    ensure!(
        reads(&action) || env::var_os(SESSION_VARIABLE).is_none(),
        ONLY_YOU
    );
    let state = StateDir::resolve().context(DATA_DIR)?;
    let config = global_config_path().ok_or_eyre(NO_GLOBAL_CONFIG)?;
    perform(&state, &config, action, json, &mut io::stdout().lock())
}

fn reads(action: &SpaceAction) -> bool {
    matches!(
        action,
        SpaceAction::List
            | SpaceAction::Show { .. }
            | SpaceAction::History { .. }
            | SpaceAction::Export
    )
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
    let set_paused = |space: &str, paused| {
        let space = tree.find(space)?;
        spaces.update(space, None, ACTOR, |space| space.paused = paused)
    };
    let changed = match action {
        SpaceAction::List => return list(&tree, json, out),
        SpaceAction::History { space } => {
            let space = space.map(|space| tree.find(&space)).transpose()?;
            return history(&spaces, &tree, space, json, out);
        }
        SpaceAction::Export => return Ok(out.write_all(exported(&tree)?.as_bytes())?),
        SpaceAction::Import { file } => {
            import(&spaces, &read_text(&file)?)?;
            return list(&spaces.tree()?, json, out);
        }
        SpaceAction::Show { space } => tree.find(&space)?,
        SpaceAction::New { name, parent, edit } => {
            let parent = parent.map_or(Ok(ALL_SPACES), |parent| tree.find(&parent))?;
            let mut limits = limits_of(&edit)?.unwrap_or_default();
            if let Some(OrNone(budget)) = edit.budget {
                limits.budget = budget;
            }
            let new = NewSpace {
                name,
                parent,
                limits,
                default_mode: edit
                    .mode
                    .map_or(Some(PermissionMode::Yolo), |OrNone(mode)| mode),
            };
            spaces.create(new, ACTOR)?.id
        }
        SpaceAction::Set {
            space,
            name,
            parent,
            edit,
        } => {
            let space = tree.find(&space)?;
            let parent = parent.map(|parent| tree.find(&parent)).transpose()?;
            let limits = limits_of(&edit)?;
            let changed = spaces.update(space, None, ACTOR, |space| {
                if let Some(name) = name {
                    space.name = name;
                }
                if parent.is_some() {
                    space.parent = parent;
                }
                if let Some(limits) = limits {
                    space.limits = limits;
                }
                if let Some(OrNone(budget)) = edit.budget {
                    space.limits.budget = budget;
                }
                if let Some(OrNone(mode)) = edit.mode {
                    space.default_mode = mode;
                }
            })?;
            changed.id
        }
        SpaceAction::Move { item, space } => {
            let space = tree.find(&space)?;
            if item.kind == ItemKind::Project {
                let project = projects::lookup(state, &item.item)?.id;
                operator::move_to_space(state, project, space, ACTOR)?;
            } else if item.kind == ItemKind::Secret {
                move_remembered(state, config, &item_id(state, &database, &item)?, space)?;
            } else {
                let item_id = item_id(state, &database, &item)?;
                spaces.set_home(item.kind, &item_id, space, ACTOR)?;
            }
            space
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
            let item_id = item_id(state, &database, &item)?;
            spaces.share(item.kind, &item_id, space, (!stop).then_some(access), ACTOR)?;
            space
        }
        SpaceAction::Pause { space } => set_paused(&space, true)?.id,
        SpaceAction::Resume { space } => set_paused(&space, false)?.id,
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
            let dropped = spaces.atomically(|spaces| {
                spaces.delete(space, into, ACTOR)?;
                Ok::<_, Report>(move_all_remembered(state, config, space, into)?)
            })?;
            for name in dropped {
                eprintln!(
                    "warning: {} already has its own {name}, so the one of {} was deleted",
                    tree.path(into),
                    tree.path(space)
                );
            }
            into
        }
    };
    show(&spaces, changed, json, out)
}

/// What the tree calls the thing `named`.
fn item_id(state: &StateDir, database: &SessionDatabase, named: &SpaceItemArgs) -> Result<String> {
    Ok(match named.kind {
        ItemKind::Project => projects::lookup(state, &named.item)?.id.to_string(),
        ItemKind::Memory => {
            let collection = Collection::new(&named.item)?;
            let (known, _) = shared_rows(state)?;
            ensure!(
                known.iter().any(|row| row.scope == collection.scope()),
                "there is no memory collection {collection}"
            );
            collection.to_string()
        }
        ItemKind::App => {
            ensure!(
                database.app_installation(&named.item)?.is_some(),
                "there is no app {}",
                named.item
            );
            named.item.clone()
        }
        ItemKind::Secret => {
            let (space, name) = match named.item.rsplit_once(PATH_SEPARATOR) {
                Some((space, name)) => (database.spaces().tree()?.find(space)?, name),
                None => (GENERAL, named.item.as_str()),
            };
            let key = scoped(space, name);
            ensure!(
                is_remembered_secret(state, &key),
                "there is no saved secret {}",
                named.item
            );
            key
        }
        ItemKind::Computer => match named.item.parse::<ComputerId>() {
            Ok(computer) => computer.to_string(),
            Err(_) => ComputerStore::open(state)?
                .get(&named.item)?
                .ok_or_else(|| eyre!("there is no computer {}", named.item))?
                .id
                .to_string(),
        },
        ItemKind::BrowserProfile => {
            let profiles = database.browser_profiles()?;
            ensure!(
                profiles.iter().any(|profile| profile.name == named.item),
                "there is no browser profile {}",
                named.item
            );
            named.item.clone()
        }
        ItemKind::Agent | ItemKind::Topic => named.item.clone(),
    })
}

fn limits_of(edit: &SpaceEdit) -> Result<Option<Limits>> {
    let Some(file) = &edit.limits else {
        return Ok(None);
    };
    let limits = toml::from_str(&read_text(file)?)?;
    check(&limits)?;
    Ok(Some(limits))
}

/// Refuses limits no agent could be held to, and warns about tools that do not
/// exist.
fn check(limits: &Limits) -> Result<()> {
    Level::check(limits)?;
    for tool in unknown_tools(limits) {
        eprintln!(
            "warning: Caudra has no tool named {tool:?}; naming it does nothing unless a plugin adds it"
        );
    }
    Ok(())
}

fn read_text(file: &Path) -> Result<String> {
    if file == Path::new(STDIN) {
        return Ok(io::read_to_string(io::stdin())?);
    }
    fs::read_to_string(file).with_context(|| format!("read {}", file.display()))
}

fn print_json(out: &mut impl Write, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    Ok(writeln!(out)?)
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

/// What `space` and the ones inside it spent in the period its own budget
/// covers now.
fn spent(spaces: &Spaces<'_>, tree: &SpaceTree, space: &Space) -> Result<Option<SpaceSpend>> {
    let Some(budget) = &space.limits.budget else {
        return Ok(None);
    };
    let period = budget.per.around(day_of(now_millis()));
    Ok(Some(spaces.spend(&tree.within(space.id), period.start)?))
}

fn show(spaces: &Spaces<'_>, id: SpaceId, json: bool, out: &mut impl Write) -> Result<()> {
    let tree = spaces.tree()?;
    let levels = tree.chain(id).ok_or_eyre(GONE)?;
    let space = levels.last().ok_or_eyre(GONE)?;
    let items: Vec<SpaceItem> = tree.items().filter(|item| item.space == id).collect();
    if json {
        let levels = levels
            .iter()
            .map(|level| {
                Ok(json!({
                    "id": level.id,
                    "path": tree.path(level.id),
                    "limits": level.limits,
                    "spent": spent(spaces, &tree, level)?,
                }))
            })
            .collect::<Result<Vec<_>>>()?;
        let shown =
            json!({"space": space, "path": tree.path(id), "levels": levels, "items": items});
        return print_json(out, &shown);
    }
    writeln!(out, "{} ({id})", tree.path(id))?;
    if space.paused {
        writeln!(out, "paused")?;
    }
    if let Some(mode) = &space.default_mode {
        writeln!(out, "mode: {}", mode.as_str())?;
    }
    for level in &levels {
        let from = if level.id == id {
            String::new()
        } else {
            format!(" (from {})", tree.path(level.id))
        };
        for (part, says) in level.limits.parts() {
            writeln!(out, "{part}: {says}{from}")?;
        }
        if let Some(spent) = spent(spaces, &tree, level)? {
            writeln!(out, "spent: {spent}{from}")?;
        }
    }
    for item in items {
        writeln!(out, "{} {} ({})", item.kind, item.item, item.access)?;
    }
    Ok(())
}

fn history(
    spaces: &Spaces<'_>,
    tree: &SpaceTree,
    space: Option<SpaceId>,
    json: bool,
    out: &mut impl Write,
) -> Result<()> {
    let changes = spaces.history(space, HISTORY_LIMIT)?;
    if json {
        return print_json(out, &changes);
    }
    for change in changes {
        writeln!(
            out,
            "{}  {}  {}  {}",
            change.revision,
            local_time(change.at_ms),
            change.actor,
            described(&change.change, tree)
        )?;
    }
    Ok(())
}

fn described(change: &Change, tree: &SpaceTree) -> String {
    match change {
        Change::Space {
            before: Some(before),
            after: Some(after),
            ..
        } => {
            let changes = [
                (before.name != after.name).then(|| format!("renamed to {}", after.name)),
                (before.parent != after.parent).then(|| {
                    let parent = after.parent.unwrap_or(ALL_SPACES);
                    format!("moved into {}", tree.path(parent))
                }),
                (before.default_mode != after.default_mode).then(|| "mode changed".to_owned()),
                (before.limits != after.limits).then(|| "limits changed".to_owned()),
                (before.paused != after.paused).then(|| {
                    let now = if after.paused { "paused" } else { "resumed" };
                    now.to_owned()
                }),
            ];
            let changes: Vec<String> = changes.into_iter().flatten().collect();
            format!("{} {}", before.name, changes.join(", "))
        }
        Change::Space {
            before: Some(before),
            after: None,
            ..
        } => format!("{} deleted", before.name),
        Change::Space { after, .. } => {
            let name = after.as_ref().map_or("", |space| space.name.as_str());
            format!("{name} created")
        }
        Change::Item {
            kind, item, after, ..
        } => {
            let (home, shares): (Vec<&SpaceItem>, Vec<&SpaceItem>) =
                after.iter().partition(|held| held.access == Access::Home);
            let home = home.first().map_or(GENERAL, |held| held.space);
            let mut described = format!("{kind} {item} belongs to {}", tree.path(home));
            for share in shares {
                let with = tree.path(share.space);
                described.push_str(&format!(", shared with {with} ({})", share.access));
            }
            described
        }
        Change::Sessions { sessions, after } => {
            format!("{} sessions moved to {}", sessions.len(), tree.path(*after))
        }
        Change::Hub { hub, managing } => {
            let manages = if *managing { "now" } else { "no longer" };
            format!("the hub {hub} {manages} manages this machine")
        }
    }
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
            check(&limits).with_context(|| path.clone())?;
            let tree = spaces.tree()?;
            if let Some(id) = tree.at(&path) {
                spaces.update(id, None, ACTOR, |space| {
                    space.default_mode = mode;
                    space.limits = limits;
                })?;
                continue;
            }
            let (parent, name) = match path.rsplit_once(PATH_SEPARATOR) {
                Some((parent, name)) => (tree.find(parent)?, name),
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
    use caudra_config::config_file::CONFIG_FILE;
    use caudra_storage::computers::ComputerRecord;
    use caudra_storage::secrets::{load_remembered_secret, save_remembered_secret};
    use clap::Parser;
    use color_eyre::eyre::bail;
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::*;
    use crate::cli::{Cli, Command};

    const OUTER: &str = "Caudra";
    const INNER: &str = "Release";
    const APP: &str = "builds";
    const COLLECTION: &str = "default";
    const SECRET: &str = "GH_TOKEN";
    const VALUE: &str = "secret-canary-4711";
    const OTHER_VALUE: &str = "secret-canary-0815";
    const COMPUTER: &str = "build-box";
    const COMPUTER_ID: &str = "pc_01h455vb4pex5vsknk084sn02q";
    const PROFILE: &str = "work";
    const UNKNOWN: &str = "beacons";
    const GENERAL_NAME: &str = "General";
    const LIMITS: &str = "effort = \"high\"\n[tools]\nexcept = [\"shell\"]\n";

    /// The space `Caudra` with two limits and `Release` inside it with one,
    /// next to General, which has an app, a saved secret, a computer and a
    /// browser profile.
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
            .create_browser_profile(PROFILE, 0, &[], &[])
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
             spent: $0.00, 0 tokens (from Caudra)\n"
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
        assert!(cleared.ends_with("tools: all except shell\neffort: at most high\n"));
        assert!(!cleared.contains("mode"));
    }

    #[test_case(&["pause", INNER], "paused\n" ; "pause")]
    #[test_case(&["move", "app", APP, INNER], "app builds (home)\n" ; "move_an_item")]
    #[test_case(&["share", "app", APP, INNER], "app builds (use)\n" ; "share")]
    #[test_case(&["share", "app", APP, INNER, "--read"], "app builds (read)\n" ; "share_to_read")]
    #[test_case(&["share", "secret", SECRET, INNER], "secret GH_TOKEN (use)\n" ; "share_a_secret")]
    #[test_case(&["move", "memory", COLLECTION, INNER], "memory default (home)\n" ; "move_a_collection")]
    #[test_case(&["share", "memory", COLLECTION, INNER], "memory default (read)\n" ; "share_a_collection")]
    #[test_case(&["share", "memory", COLLECTION, INNER, "--use"], "memory default (use)\n" ; "share_a_collection_to_change")]
    #[test_case(&["move", "computer", COMPUTER, INNER], "computer pc_01h455vb4pex5vsknk084sn02q (home)\n" ; "move_a_computer_by_name")]
    #[test_case(&["share", "computer", COMPUTER_ID, INNER], "computer pc_01h455vb4pex5vsknk084sn02q (use)\n" ; "share_a_computer_by_id")]
    #[test_case(&["move", "browser_profile", PROFILE, INNER], "browser_profile work (home)\n" ; "move_a_browser_profile")]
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
    #[test_case("share", "browser_profile", UNKNOWN ; "shared_browser_profile")]
    #[test_case("share", "secret", "Caudra/GH_TOKEN" ; "shared_secret_of_another_space")]
    fn an_unknown_item_is_refused(action: &str, kind: &str, item: &str) {
        let (_directory, state) = nested();
        let before = ran(&state, &["show", INNER]).unwrap();
        let refused = ran(&state, &[action, kind, item, INNER]).unwrap_err();
        assert!(refused.to_string().contains(item), "{refused}");
        assert_eq!(ran(&state, &["show", INNER]).unwrap(), before);
    }

    #[test]
    fn a_secret_moves_between_spaces_by_its_path() {
        let (_directory, state) = nested();
        ran(&state, &["move", "secret", SECRET, INNER]).unwrap();
        assert_eq!(remembered(&state, GENERAL_NAME), None);
        assert_eq!(remembered(&state, INNER).as_deref(), Some(VALUE));

        ran(
            &state,
            &["move", "secret", "Caudra/Release/GH_TOKEN", GENERAL_NAME],
        )
        .unwrap();
        assert_eq!(remembered(&state, INNER), None);
        assert_eq!(remembered(&state, GENERAL_NAME).as_deref(), Some(VALUE));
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

    #[test]
    fn a_file_that_cannot_be_imported_whole_changes_nothing() {
        let (directory, state) = nested();
        let before = ran(&state, &["export"]).unwrap();
        let file = directory.path().join("spaces.toml");
        let broken = "version = 1\n[[space]]\npath = \"New\"\n[[space]]\npath = \"Gone/Inner\"\n";
        fs::write(&file, broken).unwrap();
        assert!(ran(&state, &["import", file.to_str().unwrap()]).is_err());
        assert_eq!(ran(&state, &["export"]).unwrap(), before);
    }
}
