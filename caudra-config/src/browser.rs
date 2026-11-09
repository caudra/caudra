//! The built-in browser of `caudra serve`. `[browser] executable` names the Chrome or Chromium it
//! runs instead of the one discovery finds, and `allow_unsandboxed` lets it run where Chromium's
//! sandbox cannot.

use std::path::PathBuf;

use caudra_config_macro::ConfigSection;
use serde::{Deserialize, Serialize};

use crate::{ConfigError, ConfigField, ConfigValue};

pub const BROWSER_TABLE: &str = "browser";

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
}

impl BrowserConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        if overlay.executable.is_some() {
            self.executable = overlay.executable;
        }
        self.allow_unsandboxed |= overlay.allow_unsandboxed;
    }
}
