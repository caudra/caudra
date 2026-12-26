use std::io::{self, Write};
use std::path::Path;

use caudra_agent::projects::{self, FolderStatus, MARKER_PATH, ProjectList, ProjectStatus};
use caudra_lua::PluginHost;
use caudra_storage::StateDir;
use caudra_storage::paths::canonicalize_clean;
use caudra_storage::project_registry::{BindingState, ProjectEdit};
use color_eyre::Result;
use color_eyre::eyre::{Context, ensure};
use serde::Serialize;
use serde_json::json;

use super::{load_config, mobile::confirm};
use crate::cli::{Cli, ProjectAction};

const DATA_DIR: &str = "resolve data directory";
const NOT_DIR: &str = "not a directory";
const NONE: &str = "none";
const ROOT: &str = ".";
const SYNCED: &str = "synced";
const LOCAL_ONLY: &str = "local-only";
const EMPTY: &str = "No projects registered.";
const UNRESOLVED: &str = "Folders waiting for a project:";
const UNDO: &str = "Use `caudra project bind` to bind this folder again.";
const SAME_PROJECT: &str = "both selectors name the same project";

pub(super) fn run(action: Option<ProjectAction>, path: &Path, json: bool, cli: &Cli) -> Result<()> {
    let cwd = canonicalize_clean(path);
    ensure!(cwd.is_dir(), "{NOT_DIR}: {}", cwd.display());
    let state = StateDir::resolve().context(DATA_DIR)?;
    let out = &mut io::stdout().lock();
    match action.unwrap_or(ProjectAction::Show) {
        ProjectAction::Show => {
            let config = load_config(&PluginHost::disabled(), cli, &cwd)?;
            let status = projects::show(&state, &cwd, &config.agent.projects)?;
            if json {
                print_json(out, &status)
            } else {
                print_status(out, &status)
            }
        }
        ProjectAction::List => {
            let list = projects::list(&state)?;
            if json {
                print_json(out, &list)
            } else {
                print_list(out, &list)
            }
        }
        ProjectAction::Bind {
            project,
            marker,
            force,
        } => {
            let matched = projects::bind_named(&state, &cwd, &project, marker.then_some(force))?;
            let id = matched.project;
            let root = bound_root(&state, &cwd)?;
            if json {
                print_json(
                    out,
                    &json!({"project": id, "path": cwd, "root": root, "confirmed": matched.confirmed, "marker": marker.then_some(MARKER_PATH)}),
                )
            } else {
                writeln!(out, "Bound {root} to {id} (confirmed).")?;
                if marker {
                    writeln!(out, "Checkout marker: {MARKER_PATH}")?;
                }
                Ok(())
            }
        }
        ProjectAction::Unbind => {
            projects::unbind(&state, &cwd)?;
            let root = bound_root(&state, &cwd)?;
            if json {
                print_json(
                    out,
                    &json!({"state": BindingState::Refused, "path": cwd, "root": root, "undo": UNDO}),
                )
            } else {
                Ok(writeln!(out, "Refused all projects for {root}. {UNDO}")?)
            }
        }
        ProjectAction::Rename { name, description } => {
            let record = projects::rename(
                &state,
                &cwd,
                ProjectEdit {
                    name: name.as_deref(),
                    description: description.as_deref(),
                },
            )?;
            if json {
                print_json(
                    out,
                    &json!({"id": record.id, "name": record.name, "description": record.description, "revision": record.revision}),
                )
            } else {
                Ok(writeln!(
                    out,
                    "Updated {}: {}\nDescription: {}",
                    record.id, record.name, record.description
                )?)
            }
        }
        ProjectAction::Merge { from, into, yes } => {
            let from = projects::lookup(&state, &from)?;
            let into = projects::lookup(&state, &into)?;
            ensure!(from.id != into.id, "{SAME_PROJECT}: {}", from.id);
            let question = format!(
                "Merge {} ({}) into {} ({})?",
                from.name, from.id, into.name, into.id
            );
            let confirmed = confirm(yes, &question)?;
            if confirmed {
                projects::merge(&state, from.id, into.id)?;
            }
            if json {
                print_json(
                    out,
                    &json!({"from": from.id, "into": into.id, "merged": confirmed}),
                )
            } else if confirmed {
                Ok(writeln!(
                    out,
                    "{} is now an alias of {}.",
                    from.id, into.id
                )?)
            } else {
                Ok(())
            }
        }
    }
}

/// The folder a choice made in `cwd` holds for, which is the whole repository.
fn bound_root(state: &StateDir, cwd: &Path) -> Result<String> {
    let binding = projects::status(state, cwd)?;
    Ok(binding.map_or_else(|| cwd.display().to_string(), |binding| binding.root))
}

pub(super) fn print_json(out: &mut impl Write, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer(&mut *out, value)?;
    Ok(writeln!(out)?)
}

fn print_candidates(out: &mut impl Write, folder: &FolderStatus) -> Result<()> {
    for candidate in &folder.candidates {
        writeln!(out, "  candidate: {} ({})", candidate.id, candidate.name)?;
    }
    Ok(())
}

fn print_status(out: &mut impl Write, status: &ProjectStatus) -> Result<()> {
    match &status.project {
        Some(project) => writeln!(out, "project: {} ({})", project.id, project.name)?,
        None => writeln!(out, "project: {NONE}")?,
    }
    let folder = &status.folder;
    let by = folder.decided_by.map_or(NONE, |by| by.as_str());
    let subpath = if status.subpath.is_root() {
        ROOT
    } else {
        status.subpath.as_str()
    };
    writeln!(
        out,
        "state: {}\ndecided_by: {by}\nconfirmed: {}\nsubpath: {subpath}\nlocal id: {}\nroot: {}",
        folder.state, status.confirmed, folder.local_id, folder.root
    )?;
    print_candidates(out, folder)
}

fn print_list(out: &mut impl Write, list: &ProjectList) -> Result<()> {
    if list.projects.is_empty() {
        writeln!(out, "{EMPTY}")?;
    }
    for entry in &list.projects {
        let sync = if entry.synced { SYNCED } else { LOCAL_ONLY };
        writeln!(
            out,
            "{} ({})  {}  {sync}",
            entry.project.id, entry.project.name, entry.kind
        )?;
        for folder in &entry.folders {
            writeln!(
                out,
                "  {} ({})  {}",
                folder.root, folder.local_id, folder.state
            )?;
        }
    }
    if !list.unresolved.is_empty() {
        writeln!(out, "{UNRESOLVED}")?;
    }
    for folder in &list.unresolved {
        writeln!(
            out,
            "{} ({})  {}",
            folder.root, folder.local_id, folder.state
        )?;
        print_candidates(out, folder)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use caudra_agent::projects::{FolderStatus, NamedProject, ProjectStatus};
    use caudra_storage::project_identity::{ProjectId, Subpath};
    use caudra_storage::project_registry::{BindingState, DecidedBy};
    use test_case::test_case;

    use super::{ROOT, print_status};

    const NAME: &str = "candidate project";
    const NESTED: &str = "src/";

    #[test_case(Subpath::root(), ROOT ; "root")]
    #[test_case(NESTED.parse().unwrap(), NESTED ; "nested")]
    fn project_status_prints_candidate_name_and_subpath(subpath: Subpath, shown: &str) {
        let id = ProjectId::generate();
        let status = ProjectStatus {
            folder: FolderStatus {
                local_id: NAME.into(),
                root: ROOT.into(),
                state: BindingState::Suggested,
                decided_by: Some(DecidedBy::Auto),
                candidates: vec![NamedProject {
                    id,
                    name: NAME.into(),
                }],
            },
            project: None,
            confirmed: false,
            subpath,
        };
        let mut out = Vec::new();
        print_status(&mut out, &status).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(&format!("candidate: {id} ({NAME})")));
        assert!(text.contains(&format!("subpath: {shown}\n")));
    }
}
