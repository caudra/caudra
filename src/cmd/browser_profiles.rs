//! `caudra browser profile`: the named browser profiles that the running `caudra serve` keeps.

use std::env;
use std::io::Write;

use caudra_serve::{
    browser_profiles, create_browser_profile, delete_browser_profile, use_browser_profile,
};
use caudra_storage::StateDir;
use color_eyre::Result;
use color_eyre::eyre::Context;

use super::message::local_time;
use crate::cli::{BrowserAction, BrowserProfileAction};

const NO_PROFILES: &str = "No named browser profiles";
const CREATED: &str = "Created browser profile";
const DELETED: &str = "Deleted browser profile";
const USES: &str = "The project now uses browser profile";
const USES_OWN: &str = "The project now uses its own browser profile";
const RUNNING: &str = "running";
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
    }
    Ok(())
}
