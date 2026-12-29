//! `caudra browser`: the running browsers and the named browser profiles of the server of this
//! machine, which keeps them while it runs.

use std::path::{Path, PathBuf};
use std::time::Duration;

use caudra_browser::BrowserError;
use caudra_browser::profile;
use caudra_browser::wire::{
    AssignProfile, BrowserStatus, CookieImport, CookieReport, CreateProfile, ProfileView,
    RunningBrowser, SetExtensions, SetFilterLists,
};
use caudra_config::browser::FilterList;
use caudra_storage::StateDir;
use http::Method;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::form_urlencoded;

use super::profiles::{
    PROFILE_COOKIES_PATH, PROFILE_COOKIES_PREVIEW_PATH, PROFILE_EXTENSIONS_PATH,
    PROFILE_FILTERS_PATH, PROFILE_PATH, PROFILES_PATH, PROJECT_COOKIES_PATH,
    PROJECT_COOKIES_PREVIEW_PATH, PROJECT_PROFILE_PATH,
};
use super::{PROJECT_PARAMETER, RUNNING_ONE_PATH, RUNNING_PATH};
use crate::ServeError;
use crate::client::Client;
use crate::link::local_hub;
use crate::node::SELF_PREFIX;
use crate::projects::project_id;

const PROFILE_COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
/// Long enough for the user to answer a key store's prompt and for the profile's browser to start.
const COOKIE_COMMAND_TIMEOUT: Duration = Duration::from_secs(180);
const NAME_PARAMETER: &str = "{name}";
const ERROR_FIELD: &str = "error";
pub const PROFILES_NEED_SERVE: &str = "No Caudra server is running for this state directory, and it keeps the browser profiles. Start one with caudra serve";

/// Why a profile command did nothing.
#[derive(Debug, thiserror::Error)]
pub enum BrowserProfileError {
    #[error("{PROFILES_NEED_SERVE}")]
    NotServing,
    #[error("{} is in no project", .0.display())]
    NotAProject(PathBuf),
    #[error(transparent)]
    Name(#[from] BrowserError),
    /// The server refused, for the reason it gave.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Serve(ServeError),
}

impl From<ServeError> for BrowserProfileError {
    fn from(error: ServeError) -> Self {
        let said = match &error {
            ServeError::Refused { said, .. } => serde_json::from_str::<Value>(said)
                .ok()
                .and_then(|said| said[ERROR_FIELD].as_str().map(str::to_owned)),
            _ => None,
        };
        said.map_or(Self::Serve(error), Self::Refused)
    }
}

/// The browsers the server of `state_dir` runs, by profile name.
pub fn running_browsers(state_dir: &StateDir) -> Result<Vec<RunningBrowser>, BrowserProfileError> {
    ask(state_dir, Method::GET, RUNNING_PATH, None::<&()>)
}

/// Stops the browser that runs with profile `profile`, with every tab in it.
pub fn stop_browser(state_dir: &StateDir, profile: &str) -> Result<(), BrowserProfileError> {
    let encoded: String = form_urlencoded::byte_serialize(profile.as_bytes()).collect();
    remove(state_dir, RUNNING_ONE_PATH, &encoded)
}

/// The named profiles of the server of `state_dir`.
pub fn browser_profiles(state_dir: &StateDir) -> Result<Vec<ProfileView>, BrowserProfileError> {
    ask(state_dir, Method::GET, PROFILES_PATH, None::<&()>)
}

pub fn create_browser_profile(
    state_dir: &StateDir,
    name: &str,
) -> Result<ProfileView, BrowserProfileError> {
    let request = CreateProfile {
        name: name.to_owned(),
        space: None,
    };
    ask(state_dir, Method::POST, PROFILES_PATH, Some(&request))
}

pub fn delete_browser_profile(state_dir: &StateDir, name: &str) -> Result<(), BrowserProfileError> {
    profile::check_name(name)?;
    remove(state_dir, PROFILE_PATH, name)
}

/// Makes named profile `name` filter with `filter_lists`, in that order.
pub fn set_browser_profile_filter_lists(
    state_dir: &StateDir,
    name: &str,
    filter_lists: Vec<FilterList>,
) -> Result<ProfileView, BrowserProfileError> {
    profile::check_name(name)?;
    ask(
        state_dir,
        Method::PUT,
        &PROFILE_FILTERS_PATH.replace(NAME_PARAMETER, name),
        Some(&SetFilterLists { filter_lists }),
    )
}

/// Makes named profile `name` load the unpacked extensions in `extensions`, starting its running
/// browser again.
pub fn set_browser_profile_extensions(
    state_dir: &StateDir,
    name: &str,
    extensions: Vec<PathBuf>,
) -> Result<ProfileView, BrowserProfileError> {
    profile::check_name(name)?;
    ask(
        state_dir,
        Method::PUT,
        &PROFILE_EXTENSIONS_PATH.replace(NAME_PARAMETER, name),
        Some(&SetExtensions { extensions }),
    )
}

/// The profile a cookie import from the command line writes to.
#[derive(Debug, Clone, Copy)]
pub enum CookieProfile<'a> {
    Named(&'a str),
    /// The profile the project this directory is in uses.
    Project(&'a Path),
}

/// What importing the cookies `request` names into `profile` would bring in, per domain.
pub fn preview_browser_cookies(
    state_dir: &StateDir,
    profile: CookieProfile<'_>,
    request: &CookieImport,
) -> Result<CookieReport, BrowserProfileError> {
    let path = cookies_path(
        profile,
        PROFILE_COOKIES_PREVIEW_PATH,
        PROJECT_COOKIES_PREVIEW_PATH,
    )?;
    ask_within(
        state_dir,
        Method::POST,
        &path,
        Some(request),
        COOKIE_COMMAND_TIMEOUT,
    )
}

/// Imports the cookies `request` names into `profile`, and what it imported per domain.
pub fn import_browser_cookies(
    state_dir: &StateDir,
    profile: CookieProfile<'_>,
    request: &CookieImport,
) -> Result<CookieReport, BrowserProfileError> {
    let path = cookies_path(profile, PROFILE_COOKIES_PATH, PROJECT_COOKIES_PATH)?;
    ask_within(
        state_dir,
        Method::POST,
        &path,
        Some(request),
        COOKIE_COMMAND_TIMEOUT,
    )
}

fn cookies_path(
    profile: CookieProfile<'_>,
    named: &str,
    project: &str,
) -> Result<String, BrowserProfileError> {
    match profile {
        CookieProfile::Named(name) => {
            profile::check_name(name)?;
            Ok(named.replace(NAME_PARAMETER, name))
        }
        CookieProfile::Project(directory) => {
            let id = project_id(directory)
                .ok_or_else(|| BrowserProfileError::NotAProject(directory.to_owned()))?;
            Ok(project.replace(PROJECT_PARAMETER, &id))
        }
    }
}

/// Makes the project `directory` is in use named profile `profile`, or its own with `None`.
pub fn use_browser_profile(
    state_dir: &StateDir,
    directory: &Path,
    profile: Option<&str>,
) -> Result<BrowserStatus, BrowserProfileError> {
    let project = project_id(directory)
        .ok_or_else(|| BrowserProfileError::NotAProject(directory.to_owned()))?;
    let request = AssignProfile {
        profile: profile.map(str::to_owned),
    };
    ask(
        state_dir,
        Method::PUT,
        &PROJECT_PROFILE_PATH.replace(PROJECT_PARAMETER, &project),
        Some(&request),
    )
}

/// Deletes what `route` names `name`.
fn remove(state_dir: &StateDir, route: &str, name: &str) -> Result<(), BrowserProfileError> {
    let record = local_hub(state_dir)?.ok_or(BrowserProfileError::NotServing)?;
    let path = format!("{SELF_PREFIX}{}", route.replace(NAME_PARAMETER, name));
    Ok(Client::new()?.send_empty(&record, Method::DELETE, &path, PROFILE_COMMAND_TIMEOUT)?)
}

fn ask<T: DeserializeOwned, B: Serialize>(
    state_dir: &StateDir,
    method: Method,
    path: &str,
    body: Option<&B>,
) -> Result<T, BrowserProfileError> {
    ask_within(state_dir, method, path, body, PROFILE_COMMAND_TIMEOUT)
}

fn ask_within<T: DeserializeOwned, B: Serialize>(
    state_dir: &StateDir,
    method: Method,
    path: &str,
    body: Option<&B>,
    timeout: Duration,
) -> Result<T, BrowserProfileError> {
    let record = local_hub(state_dir)?.ok_or(BrowserProfileError::NotServing)?;
    Ok(Client::new()?.json(
        &record,
        method,
        &format!("{SELF_PREFIX}{path}"),
        body,
        timeout,
    )?)
}
