//! `caudra space`: the tree of spaces from the command line.

use std::env;
use std::io::{self, Write};
use std::path::Path;

use caudra_agent::origin_capture::SESSION_VARIABLE;
use caudra_agent::projects;
use caudra_agent::secrets::scope::move_remembered;
use caudra_agent::spaces::owner::{self, Edit, SpaceChange};
use caudra_config::global_config_path;
use caudra_storage::StateDir;
use caudra_storage::computers::ComputerStore;
use caudra_storage::id::{AgentId, ComputerId, SpaceId};
use caudra_storage::sessions::{PermissionMode, SessionDatabase};
use caudra_storage::spaces::limits::Limits;
use caudra_storage::spaces::{
    ALL_SPACES, Access, ItemKind, NewSpace, PATH_SEPARATOR, Space, SpaceItem, SpaceSpend,
    SpaceTree, Spaces, scoped,
};
use color_eyre::Result;
use color_eyre::eyre::{Context, OptionExt, ensure, eyre};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::limits;
use super::message::local_time;
use super::mobile::confirm;
use crate::cli::{OrNone, SpaceAction, SpaceEdit, SpaceItemArgs};

const ACTOR: &str = "cli";
const DATA_DIR: &str = "resolve data directory";
const NO_GLOBAL_CONFIG: &str = "no global config directory";
const ONLY_YOU: &str = "agents cannot change spaces; run this in your own terminal";
const GONE: &str = "this space no longer exists";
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
    let make = |edit| -> Result<Option<SpaceId>> {
        let written = owner::edit(state, config, tree.revision(), edit, ACTOR, true)?;
        for warning in written.warnings {
            eprintln!("warning: {warning}");
        }
        Ok(written.space)
    };
    let set_paused = |space: &str, paused| {
        let change = SpaceChange {
            paused: Some(paused),
            ..SpaceChange::default()
        };
        let space = tree.find(space)?;
        make(Edit::Change { space, change })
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
            make(Edit::Change { space, change })?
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
    show(&spaces, shown.ok_or_eyre(GONE)?, json, out)
}

/// What the tree calls the thing `named`. A topic or a secret goes by its name
/// in General or by `SPACE/NAME`.
fn item_key(state: &StateDir, tree: &SpaceTree, named: &SpaceItemArgs) -> Result<String> {
    Ok(match named.kind {
        ItemKind::Project => projects::lookup(state, &named.item)?.id.to_string(),
        ItemKind::Agent => named.item.parse::<AgentId>()?.to_string(),
        ItemKind::Computer => match named.item.parse::<ComputerId>() {
            Ok(computer) => computer.to_string(),
            Err(_) => ComputerStore::open(state)?
                .get(&named.item)?
                .ok_or_else(|| eyre!("there is no computer {}", named.item))?
                .id
                .to_string(),
        },
        ItemKind::Topic | ItemKind::Secret => match named.item.rsplit_once(PATH_SEPARATOR) {
            Some((space, name)) => scoped(tree.find(space)?, name),
            None => named.item.clone(),
        },
        _ => named.item.clone(),
    })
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

/// What a `space` with a budget spent in the current period of it.
fn spent(spaces: &Spaces<'_>, tree: &SpaceTree, space: &Space) -> Result<Option<SpaceSpend>> {
    if space.limits.budget.is_none() {
        return Ok(None);
    }
    Ok(Some(owner::spent(spaces, tree, space.id)?.amount))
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
    use std::fs;

    use caudra_config::config_file::CONFIG_FILE;
    use caudra_storage::computers::ComputerRecord;
    use caudra_storage::secrets::{load_remembered_secret, save_remembered_secret};
    use caudra_storage::spaces::GENERAL;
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
        assert!(cleared.ends_with(")\nmode: yolo\n"), "{cleared}");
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
