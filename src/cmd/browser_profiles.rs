//! `caudra browser profile`: the named browser profiles that the running `caudra serve` keeps.

use std::env;
use std::io::Write;
use std::path::{self, PathBuf};

use caudra_serve::{
    browser_profiles, create_browser_profile, delete_browser_profile,
    set_browser_profile_extensions, set_browser_profile_filter_lists, use_browser_profile,
};
use caudra_storage::StateDir;
use color_eyre::Result;
use color_eyre::eyre::{Context, eyre};

use super::message::local_time;
use crate::cli::{BrowserAction, BrowserProfileAction};

const NO_PROFILES: &str = "No named browser profiles";
const CREATED: &str = "Created browser profile";
const DELETED: &str = "Deleted browser profile";
const USES: &str = "The project now uses browser profile";
const USES_OWN: &str = "The project now uses its own browser profile";
const RUNNING: &str = "running";
const NO_SUCH_PROFILE: &str = "No named browser profile";
const NO_FILTER_LISTS: &str = "The profile has no filter lists";
const NO_EXTENSIONS: &str = "The profile has no extensions";
const SEPARATOR: &str = ", ";

pub(super) fn run(action: BrowserAction, out: &mut impl Write) -> Result<()> {
    let state = StateDir::resolve().context("resolve data directory")?;
    let BrowserAction::Profile { action } = action;
    match action {
        BrowserProfileAction::List { json } => {
            let profiles = browser_profiles(&state)?;
            if profiles.is_empty() && !json {
                writeln!(out, "{NO_PROFILES}")?;
            }
            for profile in &profiles {
                if json {
                    writeln!(out, "{}", serde_json::to_string(profile)?)?;
                    continue;
                }
                let mut parts = vec![
                    profile.name.clone(),
                    format!("created {}", local_time(profile.created_ms)),
                    format!("used by {} projects", profile.projects.len()),
                ];
                if profile.running {
                    parts.push(RUNNING.to_owned());
                }
                writeln!(out, "{}", parts.join(SEPARATOR))?;
            }
        }
        BrowserProfileAction::Create { name } => {
            let created = create_browser_profile(&state, &name)?;
            writeln!(out, "{CREATED} {}", created.name)?;
        }
        BrowserProfileAction::Delete { name } => {
            delete_browser_profile(&state, &name)?;
            writeln!(out, "{DELETED} {name}")?;
        }
        BrowserProfileAction::Use { name, project } => {
            let directory = match project {
                Some(directory) => directory,
                None => env::current_dir().context("read the working directory")?,
            };
            let directory = directory
                .canonicalize()
                .with_context(|| format!("read {}", directory.display()))?;
            use_browser_profile(&state, &directory, name.as_deref())?;
            match name {
                Some(name) => writeln!(out, "{USES} {name}")?,
                None => writeln!(out, "{USES_OWN}")?,
            }
        }
        BrowserProfileAction::Filters { name, add, remove } => {
            let mut lists = browser_profiles(&state)?
                .into_iter()
                .find(|profile| profile.name == name)
                .map(|profile| profile.filter_lists)
                .ok_or_else(|| eyre!("{NO_SUCH_PROFILE} {name}"))?;
            if !add.is_empty() || !remove.is_empty() {
                lists.retain(|list| !remove.contains(list));
                lists.extend(add);
                lists = set_browser_profile_filter_lists(&state, &name, lists)?.filter_lists;
            }
            if lists.is_empty() {
                writeln!(out, "{NO_FILTER_LISTS}")?;
            }
            for list in lists {
                writeln!(out, "{list}")?;
            }
        }
        BrowserProfileAction::Extensions { name, add, remove } => {
            let mut extensions = browser_profiles(&state)?
                .into_iter()
                .find(|profile| profile.name == name)
                .map(|profile| profile.extensions)
                .ok_or_else(|| eyre!("{NO_SUCH_PROFILE} {name}"))?;
            if !add.is_empty() || !remove.is_empty() {
                let absolute = |paths: Vec<PathBuf>| -> Result<Vec<PathBuf>> {
                    paths
                        .iter()
                        .map(|path| {
                            path::absolute(path).with_context(|| format!("read {}", path.display()))
                        })
                        .collect()
                };
                let remove = absolute(remove)?;
                let mut directories: Vec<PathBuf> = extensions
                    .into_iter()
                    .map(|extension| extension.path)
                    .filter(|path| !remove.contains(path))
                    .collect();
                directories.extend(absolute(add)?);
                extensions = set_browser_profile_extensions(&state, &name, directories)?.extensions;
            }
            if extensions.is_empty() {
                writeln!(out, "{NO_EXTENSIONS}")?;
            }
            for extension in extensions {
                let path = extension.path.display();
                match extension.error {
                    Some(error) => writeln!(out, "{path}: {error}")?,
                    None => writeln!(
                        out,
                        "{} {}{SEPARATOR}{path}",
                        extension.name.unwrap_or_default(),
                        extension.version.unwrap_or_default()
                    )?,
                }
            }
        }
    }
    Ok(())
}
