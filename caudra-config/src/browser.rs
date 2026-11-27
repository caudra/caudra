//! The built-in browser of `caudra serve`. `[browser] executable` names the Chrome or Chromium it
//! runs instead of the one discovery finds, `allow_unsandboxed` lets it run where Chromium's
//! sandbox cannot, and `driver` picks who drives `browser.run`.

use std::path::PathBuf;

use caudra_config_macro::ConfigSection;
use serde::{Deserialize, Serialize};

use crate::{ConfigError, ConfigField, ConfigValue};

pub const BROWSER_TABLE: &str = "browser";

/// Who picks each step of `browser.run` and `browser.step`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserDriver {
    /// The decision engine when an endpoint is active, else the calling agent.
    #[default]
    Auto,
    Decisions,
    Agent,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq, ConfigSection)]
#[serde(default, deny_unknown_fields)]
#[config(section = "browser")]
pub struct BrowserConfig {
    #[config(default = None, ty = "string", default_varies = "the first Chrome, Chromium, Edge or Brave found on this machine, then Chrome for Testing in Caudra's cache, then Playwright's",
             desc = "Chrome or Chromium executable the built-in browser of `caudra serve` runs. A full build includes DevTools, and `chrome-headless-shell` does not")]
    pub executable: Option<PathBuf>,
    #[config(
        default = false,
        desc = "Start the built-in browser without Chromium's sandbox when the sandbox cannot run here: as root, or where AppArmor or a container forbids unprivileged user namespaces. A page that exploits the browser then runs with the server user's rights"
    )]
    pub allow_unsandboxed: bool,
    #[config(
        default = BrowserDriver::Auto,
        ty = "string",
        default_doc = "auto",
        desc = "Who drives `browser.run` and `browser.step` when the call names no `driver`: `decisions` has the decision engine pick each action, `agent` hands the page back to the calling agent, and `auto` uses the engine while a decision endpoint is active",
        choices = ["auto", "decisions", "agent"]
    )]
    pub driver: BrowserDriver,
}

impl BrowserConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        if overlay.executable.is_some() {
            self.executable = overlay.executable;
        }
        self.allow_unsandboxed |= overlay.allow_unsandboxed;
        if overlay.driver != BrowserDriver::default() {
            self.driver = overlay.driver;
        }
    }
}
