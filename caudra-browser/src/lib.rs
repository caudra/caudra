//! The built-in browser of `caudra serve`: one headless Chromium per profile over a CDP pipe, its
//! tabs, which project each belongs to and who controls them, the viewers that stream them, Chrome's own DevTools, the
//! operations the agent drives the same tabs with, the filter lists and policies that decide
//! what their pages load, and the unpacked extensions a profile runs.

pub mod agent;
mod cdp;
pub mod codrive;
pub mod cookies;
pub mod devtools;
pub mod discover;
pub mod dom;
pub mod download;
pub mod extensions;
mod fetch;
pub mod filters;
pub mod hold;
mod launch;
pub mod marks;
pub mod observe;
mod origin;
pub mod perform;
pub mod policy;
pub mod ports;
pub mod prerender;
pub mod profile;
pub mod render;
pub mod sandbox;
pub mod screenshot;
pub mod supervisor;
pub mod tabs;
pub mod viewer;
pub mod wire;

pub use cdp::CdpError;
pub use discover::{Flavor, Found, NotFound};
pub use profile::Profile;
pub use sandbox::{Sandbox, SandboxBlocker};
pub use supervisor::{Launch, Supervisor};
pub use tabs::Browser;

/// The end of the refusal a session gets on a tab the user holds for another session or for none.
pub const USER_CONTROLS: &str = "use another tab";
/// The end of the refusal the session waiting for a tab the user holds gets.
pub const USER_HOLDS: &str = "Caudra wakes you when they hand it back, so end your turn now";
const HELD_LEAD: &str = "the user took over tab ";
const HELD_TAB_END: &str = "; ";
pub const NO_TAB_OPEN: &str = "no tab is open; open one with browser.open(url)";
pub const NAVIGATED: &str = "the page navigated while it was being captured";

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BrowserError {
    #[error(transparent)]
    Cdp(#[from] CdpError),
    #[error(transparent)]
    NotFound(#[from] NotFound),
    #[error(transparent)]
    Sandbox(#[from] SandboxBlocker),
    #[error("could not start the browser: {0}")]
    Launch(String),
    #[error("no tab {0}; browser.status() lists the open tabs")]
    NoTab(String),
    #[error("{NO_TAB_OPEN}")]
    NoTabOpen,
    #[error("the user is using tab {0}; {USER_CONTROLS}")]
    UserControls(String),
    #[error("{HELD_LEAD}{0}{HELD_TAB_END}{USER_HOLDS}")]
    UserHolds(String),
    #[error("{NAVIGATED}")]
    Navigated,
    #[error("{0}")]
    Refused(String),
    #[error("another Caudra process uses browser profile {0}; try again once its browser stops")]
    ProfileBusy(String),
    #[error("browser profile {0} was deleted")]
    ProfileGone(String),
    /// An exception the page threw, in its own words: untrusted.
    #[error("the page threw: {0}")]
    Page(String),
}

/// The tab a [`BrowserError::UserHolds`] refusal names, read back from its message.
pub fn held_tab(message: &str) -> Option<&str> {
    let (_, rest) = message.split_once(HELD_LEAD)?;
    let (tab, end) = rest.split_once(HELD_TAB_END)?;
    end.starts_with(USER_HOLDS).then_some(tab)
}
