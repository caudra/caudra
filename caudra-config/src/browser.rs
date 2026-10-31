//! The built-in browser of `caudra serve`. `[browser] executable` names the Chrome or Chromium it
//! runs instead of the one discovery finds.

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
             desc = "Chrome or Chromium executable the built-in browser of `caudra serve` runs. A full build includes DevTools; `chrome-headless-shell` does not")]
    pub executable: Option<PathBuf>,
}

impl BrowserConfig {
    pub(crate) fn merge(&mut self, overlay: Self) {
        if overlay.executable.is_some() {
            self.executable = overlay.executable;
        }
    }
}
