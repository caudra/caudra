//! The built-in browser of `caudra serve`: one headless Chromium per profile over a CDP pipe, its
//! tabs, which project each belongs to and who controls them, the viewers that stream them, Chrome's own DevTools, the
//! operations the agent drives the same tabs with, the filter lists and policies that decide
//! what their pages load, and the unpacked extensions a profile runs.

pub mod agent;
pub mod approval;
pub mod busy;
pub mod capture;
mod cdp;
mod child;
pub mod codrive;
pub mod cookies;
pub mod deck_export;
pub mod devtools;
pub mod discover;
pub mod dom;
pub mod download;
pub mod emulation;
pub mod extensions;
mod fetch;
pub mod filters;
pub mod frames;
pub mod hold;
mod identity;
pub mod ladder;
mod launch;
pub mod marks;
mod memory;
pub mod names;
pub mod network;
pub mod observe;
mod origin;
mod page_cursor;
pub mod perform;
pub mod performance;
pub mod policy;
pub mod ports;
pub mod prerender;
pub mod profile;
pub mod render;
pub mod routes;
pub mod sandbox;
pub mod screenshot;
mod shown;
pub mod supervisor;
pub mod tabs;
pub mod upload;
pub mod viewer;
mod webgl;
pub mod wire;

pub use cdp::CdpError;
pub use discover::{Flavor, Found, NotFound};
pub use names::TabNames;
pub use profile::Profile;
pub use sandbox::{Sandbox, SandboxBlocker};
pub use supervisor::{Launch, Supervisor};
pub use tabs::Browser;
pub use webgl::{Webgl, WebglMode};

/// The end of the refusal a session gets on a tab the user holds for another session or for none.
pub const USER_CONTROLS: &str = "use another tab";
/// The end of the refusal a caller with no session gets on a tab the user controls.
pub const ASK_THE_USER: &str = "ask the user to hand it back before you use it";
/// The end of the refusal the session waiting for a tab the user holds gets.
pub const USER_HOLDS: &str = "Caudra wakes you when they hand it back, so end your turn now";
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
    #[error("the user is using tab {0}; {ASK_THE_USER}")]
    UserUses(String),
    #[error("the user took over tab {}; {USER_HOLDS}", .0.tab)]
    UserHolds(hold::Held),
    #[error("{NAVIGATED}")]
    Navigated,
    #[error("{0}")]
    Refused(String),
    #[error("browser profile {profile} is in use by another Caudra process{}; try again once its browser stops", holder_note(*.holder))]
    ProfileBusy {
        profile: String,
        holder: Option<u32>,
    },
    #[error("browser profile {0} was deleted")]
    ProfileGone(String),
    /// An exception the page threw, in its own words: untrusted.
    #[error("the page threw: {0}")]
    Page(String),
    #[error("{}", deck_export::EXPORT_BUSY)]
    ExportBusy,
    #[error(transparent)]
    Busy(#[from] busy::Busy),
}

fn holder_note(holder: Option<u32>) -> String {
    holder
        .map(|pid| format!(" (last recorded PID {pid})"))
        .unwrap_or_default()
}
