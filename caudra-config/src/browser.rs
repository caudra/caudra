//! The built-in browser of `caudra serve`. `[browser] executable` names the Chrome or Chromium it
//! runs instead of the one discovery finds, `allow_unsandboxed` lets it run where Chromium's
//! sandbox cannot, `driver` picks who drives `browser.run`, `filter_lists` are the lists a new
//! profile blocks requests with, `extensions` the unpacked extensions it loads, `user_agent` what
//! it tells sites it is, and `webgl` what renders WebGL.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use caudra_config_macro::ConfigSection;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::{ConfigError, ConfigField, ConfigValue, FieldScope, WebUserAgent};

pub const BROWSER_TABLE: &str = "browser";
pub const EASYLIST: &str = "easylist";
pub const EASYPRIVACY: &str = "easyprivacy";
const EASYLIST_URL: &str = "https://easylist.to/easylist/easylist.txt";
const EASYPRIVACY_URL: &str = "https://easylist.to/easylist/easyprivacy.txt";
const DEFAULT_FILTER_LISTS: [FilterList; 2] = [FilterList::EasyList, FilterList::EasyPrivacy];
const HTTP: &str = "http";
const HTTPS: &str = "https";
pub const FILTER_LIST_INVALID: &str =
    "is no filter list: name easylist or easyprivacy, an http(s) URL, or an absolute file path";

/// A filter list the built-in browser blocks requests and hides elements with.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum FilterList {
    EasyList,
    EasyPrivacy,
    /// Downloaded and refreshed like a preset.
    Url(Url),
    /// Read from this machine on each build, never downloaded.
    File(PathBuf),
}

impl FilterList {
    /// Where the list downloads from, `None` for a local file.
    pub fn source(&self) -> Option<&str> {
        match self {
            Self::EasyList => Some(EASYLIST_URL),
            Self::EasyPrivacy => Some(EASYPRIVACY_URL),
            Self::Url(url) => Some(url.as_str()),
            Self::File(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` {FILTER_LIST_INVALID}")]
pub struct FilterListError(pub String);

impl FromStr for FilterList {
    type Err = FilterListError;

    fn from_str(list: &str) -> Result<Self, Self::Err> {
        let invalid = || FilterListError(list.to_owned());
        match list {
            EASYLIST => return Ok(Self::EasyList),
            EASYPRIVACY => return Ok(Self::EasyPrivacy),
            _ => {}
        }
        if Path::new(list).is_absolute() {
            return Ok(Self::File(PathBuf::from(list)));
        }
        let url = Url::parse(list).map_err(|_| invalid())?;
        match url.scheme() {
            HTTP | HTTPS if url.host().is_some() => Ok(Self::Url(url)),
            _ => Err(invalid()),
        }
    }
}

impl TryFrom<String> for FilterList {
    type Error = FilterListError;

    fn try_from(list: String) -> Result<Self, Self::Error> {
        list.parse()
    }
}

impl From<FilterList> for String {
    fn from(list: FilterList) -> Self {
        list.to_string()
    }
}

impl fmt::Display for FilterList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EasyList => f.write_str(EASYLIST),
            Self::EasyPrivacy => f.write_str(EASYPRIVACY),
            Self::Url(url) => f.write_str(url.as_str()),
            Self::File(path) => write!(f, "{}", path.display()),
        }
    }
}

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

/// What renders WebGL in the built-in browser.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserWebgl {
    /// The GPU, and nothing where Chromium cannot use one.
    #[default]
    Auto,
    /// SwiftShader on the CPU, which Chromium does not consider safe for untrusted pages.
    Software,
    Off,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq, ConfigSection)]
#[serde(default, deny_unknown_fields)]
#[config(section = "browser", scope = "global")]
pub struct BrowserConfig {
    #[config(default = None, ty = "string", default_varies = "the first Chrome, Chromium, Edge or Brave found on this machine, then Chrome for Testing in Caudra's cache, then Playwright's",
             desc = "Chrome or Chromium executable the built-in browser of `caudra serve` runs. A full build includes DevTools, and `chrome-headless-shell` does not")]
    pub executable: Option<PathBuf>,
    #[config(
        default = false,
        desc = "Start the built-in browser without Chromium's sandbox when the sandbox cannot run here: as root, or where AppArmor or a container forbids unprivileged user namespaces. A page that exploits the browser then runs with the server user's rights"
    )]
    pub allow_unsandboxed: bool,
    #[serde(default)]
    #[config(
        default = Some(BrowserDriver::Auto),
        ty = "string",
        default_doc = "auto",
        desc = "Who drives `browser.run` and `browser.step` when the call names no `driver`: `decisions` has the decision engine pick each action, `agent` hands the page back to the calling agent, and `auto` uses the engine while a decision endpoint is active",
        choices = ["auto", "decisions", "agent"]
    )]
    pub driver: Option<BrowserDriver>,
    #[serde(default)]
    #[config(
        default = Some(DEFAULT_FILTER_LISTS.to_vec()),
        ty = "string[]",
        default_doc = "[\"easylist\", \"easyprivacy\"]",
        secret,
        desc = "Filter lists that block ads and trackers in each project's own browser profile and in each new named profile. Each entry is `easylist`, `easyprivacy`, the http(s) URL of a list in Adblock Plus syntax, or the absolute path of one on this machine. `[]` blocks nothing. Downloaded lists refresh every 24 hours. Filters never block the page a tab navigates to, only what the page loads. A named profile keeps the lists it was made with until `caudra browser profile filters` changes them"
    )]
    pub filter_lists: Option<Vec<FilterList>>,
    #[config(
        default = Vec::new(),
        ty = "string[]",
        default_doc = "[]",
        desc = "Unpacked Manifest V3 extensions that each project's own browser profile and each new named profile load. Each entry is the absolute path of a directory that holds `manifest.json`. An extension can read and change every page its profile opens, but not incognito tabs. Extensions need a full build, not `chrome-headless-shell`, and on Windows Chromium or Chrome for Testing. A named profile keeps the extensions it was made with until `caudra browser profile extensions` changes them"
    )]
    pub extensions: Vec<PathBuf>,
    #[serde(default)]
    #[config(
        default = Some(WebUserAgent::Auto),
        ty = "string",
        default_doc = "auto",
        desc = "The `User-Agent` the built-in browser sends and shows to pages, in every tab and in the pages `webfetch` loads in it. `auto` sends the browser's own with `HeadlessChrome` changed to `Chrome`, and client hints that match. Caudra sends any other value as written, without client hints. `[web] user_agent` sets what `webfetch` sends by itself"
    )]
    pub user_agent: Option<WebUserAgent>,
    #[serde(default)]
    #[config(
        default = Some(BrowserWebgl::Auto),
        ty = "string",
        default_doc = "auto",
        desc = "What renders WebGL in the built-in browser. `auto` uses the GPU, and pages get no WebGL where Chromium cannot use one. `software` allows Chromium's CPU renderer, SwiftShader, which is slow and which Chromium advises against for pages you do not trust. `off` disables WebGL and leaves the GPU alone",
        choices = ["auto", "software", "off"]
    )]
    pub webgl: Option<BrowserWebgl>,
}

impl BrowserConfig {
    pub(crate) fn from_file(mut file: Self) -> Self {
        file.driver.get_or_insert_default();
        file.filter_lists
            .get_or_insert_with(|| DEFAULT_FILTER_LISTS.to_vec());
        file.user_agent.get_or_insert_default();
        file.webgl.get_or_insert_default();
        file
    }

    pub(crate) fn merge(&mut self, overlay: Self) {
        if overlay.executable.is_some() {
            self.executable = overlay.executable;
        }
        self.allow_unsandboxed |= overlay.allow_unsandboxed;
        self.driver = overlay.driver.or(self.driver);
        self.filter_lists = overlay.filter_lists.or(self.filter_lists.take());
        if !overlay.extensions.is_empty() {
            self.extensions = overlay.extensions;
        }
        self.user_agent = overlay.user_agent.or(self.user_agent.take());
        self.webgl = overlay.webgl.or(self.webgl);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use test_case::test_case;
    use url::Url;

    use super::{
        BrowserConfig, BrowserDriver, BrowserWebgl, FILTER_LIST_INVALID, FilterList,
        FilterListError,
    };
    use crate::WebUserAgent;
    use crate::web::NOT_HEADER_TEXT;

    const LIST_URL: &str = "https://lists.example/ads.txt";
    const CUSTOM_AGENT: &str = "Agent/1.0 (+x)";
    #[cfg(unix)]
    const LIST_FILE: &str = "/etc/caudra/ads.txt";
    #[cfg(windows)]
    const LIST_FILE: &str = r"C:\caudra\ads.txt";

    #[test_case("easylist", Ok(FilterList::EasyList) ; "easylist")]
    #[test_case("easyprivacy", Ok(FilterList::EasyPrivacy) ; "easyprivacy")]
    #[test_case(LIST_URL, Ok(FilterList::Url(Url::parse(LIST_URL).unwrap())) ; "url")]
    #[test_case(LIST_FILE, Ok(FilterList::File(PathBuf::from(LIST_FILE))) ; "absolute_file")]
    #[test_case("ads.txt", Err(()) ; "relative_file")]
    #[test_case("ftp://lists.example/ads.txt", Err(()) ; "other_scheme")]
    #[test_case("EasyList", Err(()) ; "preset_case")]
    fn a_filter_list_is_a_preset_an_http_url_or_an_absolute_file(
        list: &str,
        expected: Result<FilterList, ()>,
    ) {
        let parsed = list.parse::<FilterList>();
        assert_eq!(
            parsed,
            expected.map_err(|()| FilterListError(list.to_owned()))
        );
        if let Ok(parsed) = parsed {
            assert_eq!(parsed.to_string(), list);
        }
    }

    #[test]
    fn a_config_naming_no_filter_list_is_refused() {
        let refused = toml::from_str::<BrowserConfig>("filter_lists = [\"ads.txt\"]").unwrap_err();

        assert!(refused.message().contains(FILTER_LIST_INVALID), "{refused}");
    }

    #[test]
    fn a_config_reads_its_filter_lists_in_order() {
        let config: BrowserConfig =
            toml::from_str(&format!("filter_lists = [\"easyprivacy\", \"{LIST_URL}\"]")).unwrap();

        assert_eq!(
            config.filter_lists,
            Some(vec![
                FilterList::EasyPrivacy,
                FilterList::Url(Url::parse(LIST_URL).unwrap())
            ])
        );
    }

    #[test_case("", Some(vec![FilterList::EasyList, FilterList::EasyPrivacy]) ; "unnamed_blocks_ads_and_trackers")]
    #[test_case("filter_lists = []", Some(Vec::new()) ; "empty_blocks_nothing")]
    fn a_file_without_filter_lists_gets_easylist_and_easyprivacy(
        table: &str,
        expected: Option<Vec<FilterList>>,
    ) {
        let config = BrowserConfig::from_file(toml::from_str(table).unwrap());

        assert_eq!(config.filter_lists, expected);
    }

    #[test_case("filter_lists = []", Some(Vec::new()) ; "named_empty_wins")]
    #[test_case("", Some(vec![FilterList::EasyPrivacy]) ; "unnamed_keeps_the_earlier")]
    fn a_later_layer_sets_the_filter_lists_only_when_it_names_them(
        overlay: &str,
        expected: Option<Vec<FilterList>>,
    ) {
        let mut config: BrowserConfig = toml::from_str("filter_lists = [\"easyprivacy\"]").unwrap();

        config.merge(toml::from_str(overlay).unwrap());

        assert_eq!(config.filter_lists, expected);
    }

    #[test_case("driver = \"auto\"", Some(BrowserDriver::Auto) ; "named_default_wins")]
    #[test_case("", Some(BrowserDriver::Decisions) ; "unnamed_keeps_the_earlier")]
    fn a_later_layer_sets_the_driver_only_when_it_names_one(
        overlay: &str,
        expected: Option<BrowserDriver>,
    ) {
        let mut config: BrowserConfig = toml::from_str("driver = \"decisions\"").unwrap();

        config.merge(toml::from_str(overlay).unwrap());

        assert_eq!(config.driver, expected);
    }

    #[test_case("", BrowserWebgl::Auto ; "unnamed_uses_the_gpu")]
    #[test_case("webgl = \"software\"", BrowserWebgl::Software ; "software")]
    #[test_case("webgl = \"off\"", BrowserWebgl::Off ; "off")]
    fn a_file_says_what_renders_webgl(table: &str, expected: BrowserWebgl) {
        let config = BrowserConfig::from_file(toml::from_str(table).unwrap());

        assert_eq!(config.webgl, Some(expected));
    }

    #[test_case("webgl = \"auto\"", BrowserWebgl::Auto ; "named_default_wins")]
    #[test_case("", BrowserWebgl::Off ; "unnamed_keeps_the_earlier")]
    fn a_later_layer_sets_webgl_only_when_it_names_it(overlay: &str, expected: BrowserWebgl) {
        let mut config: BrowserConfig = toml::from_str("webgl = \"off\"").unwrap();

        config.merge(toml::from_str(overlay).unwrap());

        assert_eq!(config.webgl, Some(expected));
    }

    #[test_case("user_agent = \"auto\"", Some(WebUserAgent::Auto) ; "auto")]
    #[test_case("user_agent = \" Agent/1.0 (+x) \"", Some(WebUserAgent::Custom(CUSTOM_AGENT.to_owned())) ; "custom_trimmed")]
    #[test_case("", None ; "unnamed")]
    fn a_config_reads_its_user_agent(table: &str, expected: Option<WebUserAgent>) {
        let config: BrowserConfig = toml::from_str(table).unwrap();

        assert_eq!(config.user_agent, expected);
    }

    #[test]
    fn a_user_agent_no_header_can_carry_is_refused() {
        let refused = toml::from_str::<BrowserConfig>("user_agent = \"Agent\\n/1.0\"").unwrap_err();

        assert!(refused.message().contains(NOT_HEADER_TEXT), "{refused}");
    }

    #[test_case("user_agent = \"auto\"", Some(WebUserAgent::Auto) ; "named_wins")]
    #[test_case("", Some(WebUserAgent::Custom(CUSTOM_AGENT.to_owned())) ; "unnamed_keeps_the_earlier")]
    fn a_later_layer_sets_the_user_agent_only_when_it_names_one(
        overlay: &str,
        expected: Option<WebUserAgent>,
    ) {
        let mut config: BrowserConfig =
            toml::from_str(&format!("user_agent = \"{CUSTOM_AGENT}\"")).unwrap();

        config.merge(toml::from_str(overlay).unwrap());

        assert_eq!(config.user_agent, expected);
    }

    #[test]
    fn a_table_naming_no_driver_leaves_it_to_earlier_layers() {
        let config: BrowserConfig = toml::from_str("").unwrap();

        assert_eq!(config.driver, None);
        assert_eq!(BrowserConfig::default().driver, Some(BrowserDriver::Auto));
    }
}
