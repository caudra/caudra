//! Filter lists, as each profile names them: EasyList, EasyPrivacy, any list in Adblock Plus syntax
//! at an http(s) URL, or one in a local file. Downloads go through Caudra's proxy rules into
//! `<state>/browser/filters/lists` and refresh every [`REFRESH_EVERY`]; a list that cannot be
//! downloaded keeps its last copy, so the browser filters offline too. The engine compiled from a
//! set of lists is kept under `engines`, so a later process loads it rather than compiling it
//! again, and once in memory it serves every profile with the same lists.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime};

use adblock::Engine;
use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;
use adblock::sourcemap::FilterRuleDebugInfo;
use caudra_config::browser::FilterList;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::download::{self, DownloadError};
use crate::policy::{DOCUMENT, Paused, RequestPolicy, Verdict};

/// How old a downloaded list may get before it downloads again.
pub const REFRESH_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a list whose download failed waits before the next try.
const RETRY_EVERY: Duration = Duration::from_secs(60 * 60);
/// How long an engine file no build used stays on disk.
const ENGINE_KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// EasyList is about 2 MB; ten times that is no filter list.
const MAX_LIST_BYTES: u64 = 32 << 20;
/// Class names and ids one report of a page's may hold; a page could invent any number.
const MAX_REPORTED_NAMES: usize = 4096;
const LISTS_DIRECTORY: &str = "lists";
const ENGINES_DIRECTORY: &str = "engines";
const LIST_EXTENSION: &str = "txt";
const ENGINE_EXTENSION: &str = "dat";
const PARTIAL_EXTENSION: &str = "partial";
const URL_PREFIX: &str = "url-";
const URL_NAME_BYTES: usize = 8;
pub const FILTERED: &str = "a filter list blocks it";
/// Tells engines that keep each rule's list and line from those kept before they did.
const ENGINE_FORMAT: &[u8] = b"rules-traced";
/// The isolated world the cosmetic script runs in, which the page cannot reach.
pub(crate) const COSMETIC_WORLD: &str = "caudra-filters";
pub(crate) const COSMETIC_BINDING: &str = "__caudraCosmetic";
pub(crate) const COSMETIC_SCRIPT: &str = include_str!("../assets/cosmetic.js");
const HIDE_FUNCTION: &str = "globalThis.__caudraHide";

/// The time now, which tests set.
pub type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;
/// Downloads a list's text, which tests answer from fixtures.
pub type Fetch = Arc<dyn Fn(&str) -> Result<Vec<u8>, FilterError> + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum FilterError {
    #[error(transparent)]
    Download(#[from] DownloadError),
    #[error("the list is larger than {MAX_LIST_BYTES} bytes")]
    TooLarge,
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The engine compiled from a set of filter lists, which blocks requests and hides elements.
pub struct FilterEngine {
    engine: Engine,
    /// When the lists it holds were read, which a local list changed since makes it due.
    built: SystemTime,
    /// The lists it holds, in the order the engine numbers them.
    sources: Vec<String>,
}

impl FilterEngine {
    /// Why `rule` blocks: its list and line, as much of them as the engine kept. A rule the
    /// engine fused with others keeps its line but not its list, which only a single list names.
    fn blamed(&self, rule: Option<&FilterRuleDebugInfo>) -> String {
        let list = match rule.and_then(|rule| rule.source_location.as_ref()) {
            Some(location) => self.sources.get(location.source_index as usize),
            None => match self.sources.as_slice() {
                [only] => Some(only),
                _ => None,
            },
        };
        match (list, rule.and_then(|rule| rule.raw_line.as_ref())) {
            (Some(list), Some(line)) => format!("{list}: {line}"),
            (Some(list), None) => list.clone(),
            (None, Some(line)) => line.clone(),
            (None, None) => FILTERED.to_owned(),
        }
    }

    /// The selectors to hide in the frame that sent `report`, and whether to keep watching its
    /// new class names and ids.
    fn hidden(&self, report: &CosmeticReport) -> (Vec<String>, bool) {
        let resources = self.engine.url_cosmetic_resources(&report.url);
        let mut selectors: Vec<String> = match report.first {
            true => resources.hide_selectors.iter().cloned().collect(),
            false => Vec::new(),
        };
        if !resources.generichide {
            selectors.extend(self.engine.hidden_class_id_selectors(
                report.classes.iter().take(MAX_REPORTED_NAMES),
                report.ids.iter().take(MAX_REPORTED_NAMES),
                &resources.exceptions,
            ));
        }
        (selectors, !resources.generichide)
    }
}

impl RequestPolicy for FilterEngine {
    /// Never the document a tab navigates to, which the user or the agent asked for.
    fn decide(&self, request: &Paused<'_>) -> Verdict {
        if request.navigation {
            return Verdict::Allow;
        }
        let Ok(checked) = Request::new(
            request.url,
            request.page,
            request_type(request.resource),
            request.method,
        ) else {
            return Verdict::Allow;
        };
        let checked = self.engine.check_network_request(&checked);
        match checked.should_block() {
            true => Verdict::Block(self.blamed(checked.filter.as_ref()).into()),
            false => Verdict::Allow,
        }
    }
}

/// The filter engine's name for Chromium's resource type. A document that is no navigation is a
/// subframe's.
fn request_type(resource: &str) -> &'static str {
    match resource {
        DOCUMENT => "sub_frame",
        "Stylesheet" => "stylesheet",
        "Image" => "image",
        "Media" => "media",
        "Font" => "font",
        "Script" => "script",
        "XHR" | "Fetch" | "EventSource" => "xmlhttprequest",
        "Ping" => "ping",
        "CSPViolationReport" => "csp_report",
        "WebSocket" => "websocket",
        _ => "other",
    }
}

/// What the cosmetic script tells of a frame: its URL, and the class names and ids it has not
/// told of before.
#[derive(Deserialize)]
struct CosmeticReport {
    url: String,
    /// The frame's first report since its document loaded.
    first: bool,
    classes: Vec<String>,
    ids: Vec<String>,
}

/// The expression that answers the cosmetic script's report `payload` in its world: the selectors
/// to hide, or with no `engine` that it should stop watching. `None` for nothing to say.
pub(crate) fn cosmetic_answer(engine: Option<&FilterEngine>, payload: &str) -> Option<String> {
    let Some(engine) = engine else {
        return Some(format!("{HIDE_FUNCTION}(null, false)"));
    };
    let report: CosmeticReport = serde_json::from_str(payload).ok()?;
    let (selectors, watch) = engine.hidden(&report);
    if selectors.is_empty() && !report.first {
        return None;
    }
    let selectors = serde_json::to_string(&selectors).ok()?;
    Some(format!("{HIDE_FUNCTION}({selectors}, {watch})"))
}

/// The lists downloaded so far and the engines compiled from them, under `<state>/browser/filters`.
pub struct FilterLists {
    lists: PathBuf,
    engines: PathBuf,
    clock: Clock,
    fetch: Fetch,
    /// The engines in use, by the key of their lists' texts.
    built: Mutex<HashMap<String, Weak<FilterEngine>>>,
    /// When each list's download last failed.
    failed: Mutex<HashMap<FilterList, SystemTime>>,
    /// Held while a build runs, so two never download the same list at once.
    building: Mutex<()>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl FilterLists {
    pub fn new(root: &Path) -> Self {
        Self::with(root, Arc::new(SystemTime::now), Arc::new(fetch))
    }

    pub fn with(root: &Path, clock: Clock, fetch: Fetch) -> Self {
        Self {
            lists: root.join(LISTS_DIRECTORY),
            engines: root.join(ENGINES_DIRECTORY),
            clock,
            fetch,
            built: Mutex::default(),
            failed: Mutex::default(),
            building: Mutex::default(),
        }
    }

    /// The engine of `lists`, after downloading each that is missing or due, or `None` when
    /// there is no list or none could be read. Blocks: run it off the async runtime.
    pub fn engine(&self, lists: &[FilterList]) -> Option<Arc<FilterEngine>> {
        let _building = locked(&self.building);
        let built = (self.clock)();
        let texts: Vec<(&FilterList, String)> = lists
            .iter()
            .filter_map(|list| Some((list, self.text(list)?)))
            .collect();
        if texts.is_empty() {
            return None;
        }
        let key = engine_key(&texts);
        if let Some(engine) = locked(&self.built).get(&key).and_then(Weak::upgrade) {
            return Some(engine);
        }
        let sources = texts.iter().map(|(list, _)| list.to_string()).collect();
        let engine = Arc::new(FilterEngine {
            engine: self.load_or_compile(&key, texts),
            built,
            sources,
        });
        let mut cached = locked(&self.built);
        cached.retain(|_, engine| engine.strong_count() > 0);
        cached.insert(key, Arc::downgrade(&engine));
        Some(engine)
    }

    /// Whether the engine of `lists`, `engine` when there is one, should be built again: a list
    /// is due to download, or a local one changed since.
    pub fn due(&self, lists: &[FilterList], engine: Option<&FilterEngine>) -> bool {
        lists.iter().any(|list| match list {
            FilterList::File(path) => modified(path)
                .is_some_and(|changed| engine.is_none_or(|engine| changed > engine.built)),
            downloaded => self.stale(downloaded) && self.may_try(downloaded),
        })
    }

    /// When `list` was last downloaded, or last changed for a local one.
    pub fn updated(&self, list: &FilterList) -> Option<SystemTime> {
        match list {
            FilterList::File(path) => modified(path),
            downloaded => modified(&self.cached(downloaded)),
        }
    }

    fn cached(&self, list: &FilterList) -> PathBuf {
        let name = match list {
            FilterList::Url(url) => {
                let digest = Sha256::digest(url.as_str().as_bytes());
                format!("{URL_PREFIX}{}", hex(&digest[..URL_NAME_BYTES]))
            }
            preset => preset.to_string(),
        };
        self.lists.join(name).with_extension(LIST_EXTENSION)
    }

    fn stale(&self, list: &FilterList) -> bool {
        self.updated(list).is_none_or(|updated| {
            (self.clock)()
                .duration_since(updated)
                .is_ok_and(|age| age >= REFRESH_EVERY)
        })
    }

    fn may_try(&self, list: &FilterList) -> bool {
        locked(&self.failed).get(list).is_none_or(|failed| {
            (self.clock)()
                .duration_since(*failed)
                .is_ok_and(|since| since >= RETRY_EVERY)
        })
    }

    /// `list`'s text: a local list as it is now, a downloaded one fresh or, when its download
    /// fails, as last downloaded.
    fn text(&self, list: &FilterList) -> Option<String> {
        let path = match list {
            FilterList::File(path) => path.clone(),
            downloaded => {
                self.refresh(downloaded);
                self.cached(downloaded)
            }
        };
        read_list(&path)
            .inspect_err(|error| tracing::warn!(%error, %list, "could not read a filter list"))
            .ok()
    }

    /// Downloads `list` again when it is due and its last failure is long enough ago.
    fn refresh(&self, list: &FilterList) {
        let Some(source) = list.source() else {
            return;
        };
        if !self.stale(list) || !self.may_try(list) {
            return;
        }
        match (self.fetch)(source).and_then(|body| self.store(&self.cached(list), &body)) {
            Ok(()) => {
                locked(&self.failed).remove(list);
                tracing::info!(%list, "downloaded a filter list");
            }
            Err(error) => {
                tracing::warn!(%error, %list, "could not download a filter list");
                locked(&self.failed).insert(list.clone(), (self.clock)());
            }
        }
    }

    /// Writes a downloaded list in place, dated now.
    fn store(&self, path: &Path, body: &[u8]) -> Result<(), FilterError> {
        fs::create_dir_all(&self.lists)?;
        let partial = path.with_extension(PARTIAL_EXTENSION);
        fs::write(&partial, body)?;
        File::options()
            .write(true)
            .open(&partial)?
            .set_modified((self.clock)())?;
        fs::rename(&partial, path)?;
        Ok(())
    }

    /// The engine kept under `key`, else one compiled from `texts`, which is kept from then on.
    fn load_or_compile(&self, key: &str, texts: Vec<(&FilterList, String)>) -> Engine {
        let path = self.engines.join(key).with_extension(ENGINE_EXTENSION);
        if let Ok(bytes) = fs::read(&path) {
            let mut engine = Engine::default();
            match engine.deserialize(&bytes) {
                Ok(()) => {
                    self.touch(&path);
                    return engine;
                }
                Err(error) => tracing::warn!(?error, "compiling a filter engine that did not load"),
            }
        }
        let mut set = FilterSet::new(true);
        for (_, text) in texts {
            set.add_filter_list(text, ParseOptions::default());
        }
        let engine = Engine::new_with_filter_set(set);
        if let Err(error) = self.keep(&path, &engine.serialize()) {
            tracing::warn!(%error, "could not keep a compiled filter engine");
        }
        engine
    }

    /// Writes `serialized` to `path` and removes the engines no build used for [`ENGINE_KEEP`].
    fn keep(&self, path: &Path, serialized: &[u8]) -> io::Result<()> {
        fs::create_dir_all(&self.engines)?;
        let partial = path.with_extension(PARTIAL_EXTENSION);
        fs::write(&partial, serialized)?;
        fs::rename(&partial, path)?;
        self.touch(path);
        let now = (self.clock)();
        for entry in fs::read_dir(&self.engines)?.flatten() {
            let unused = modified(&entry.path()).is_some_and(|used| {
                now.duration_since(used)
                    .is_ok_and(|unused| unused >= ENGINE_KEEP)
            });
            if unused {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(())
    }

    /// Dates the engine at `path` as used now.
    fn touch(&self, path: &Path) {
        let touched = File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified((self.clock)()));
        if let Err(error) = touched {
            tracing::debug!(%error, "could not date a filter engine as used");
        }
    }
}

/// What tells one set of lists' texts from another: each list and its text's digest, in order.
fn engine_key(texts: &[(&FilterList, String)]) -> String {
    let mut key = Sha256::new();
    key.update(ENGINE_FORMAT);
    for (list, text) in texts {
        key.update(list.to_string().as_bytes());
        key.update([0]);
        key.update(Sha256::digest(text.as_bytes()));
    }
    hex(&key.finalize())
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
}

fn read_list(path: &Path) -> Result<String, FilterError> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_LIST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_LIST_BYTES {
        return Err(FilterError::TooLarge);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Downloads the list at `url` through the proxy Caudra picks for it.
fn fetch(url: &str) -> Result<Vec<u8>, FilterError> {
    let body = download::bounded_get(url, MAX_LIST_BYTES + 1)?;
    if body.len() as u64 > MAX_LIST_BYTES {
        return Err(FilterError::TooLarge);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime};

    use caudra_config::browser::FilterList;
    use tempfile::TempDir;
    use test_case::test_case;
    use url::Url;

    use super::{
        Clock, ENGINE_EXTENSION, ENGINES_DIRECTORY, Fetch, FilterError, FilterLists, REFRESH_EVERY,
        RETRY_EVERY, cosmetic_answer,
    };
    use crate::policy::{DOCUMENT, Paused, RequestPolicy, Verdict};

    const BANNER_RULE: &str = "/ads/banner.js";
    const TRACKER_RULE: &str = "||tracker.example^$third-party";
    const PROMO_RULE: &str = "/promo/";
    const LIST: &str = "! Title: Caudra fixture
/ads/banner.js
||tracker.example^$third-party
@@/ads/allowed.js
##.ad-box
news.example##.sponsored
";
    const OTHER_LIST: &str = "/promo/\n";
    const PAGE: &str = "https://news.example/today";
    const BANNER: &str = "https://news.example/ads/banner.js";
    const ALLOWED: &str = "https://news.example/ads/allowed.js";
    const TRACKER: &str = "https://tracker.example/pixel.gif";
    const TRACKER_PAGE: &str = "https://tracker.example/";
    const PROMO: &str = "https://news.example/promo/x.png";
    const ARTICLE: &str = "https://news.example/article.js";
    const LIST_URL: &str = "https://lists.example/fixture.txt";
    const OFFLINE: &str = "offline";
    const HIDE_NULL: &str = "globalThis.__caudraHide(null, false)";

    /// A clock the test moves, and a download that counts its calls and fails while `offline`.
    struct Fixture {
        state: TempDir,
        now: Arc<Mutex<SystemTime>>,
        fetched: Arc<AtomicUsize>,
        offline: Arc<AtomicBool>,
        body: Arc<Mutex<&'static str>>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                state: TempDir::new().unwrap(),
                now: Arc::new(Mutex::new(SystemTime::now())),
                fetched: Arc::default(),
                offline: Arc::default(),
                body: Arc::new(Mutex::new(LIST)),
            }
        }

        fn lists(&self) -> FilterLists {
            let now = Arc::clone(&self.now);
            let clock: Clock = Arc::new(move || *now.lock().unwrap());
            let (fetched, offline, body) = (
                Arc::clone(&self.fetched),
                Arc::clone(&self.offline),
                Arc::clone(&self.body),
            );
            let fetch: Fetch = Arc::new(move |_| {
                fetched.fetch_add(1, Ordering::Relaxed);
                match offline.load(Ordering::Relaxed) {
                    true => Err(FilterError::Io(io::Error::other(OFFLINE))),
                    false => Ok(body.lock().unwrap().as_bytes().to_vec()),
                }
            });
            FilterLists::with(self.state.path(), clock, fetch)
        }

        fn advance(&self, by: Duration) {
            *self.now.lock().unwrap() += by;
        }

        fn fetched(&self) -> usize {
            self.fetched.load(Ordering::Relaxed)
        }
    }

    fn url_list() -> FilterList {
        FilterList::Url(Url::parse(LIST_URL).unwrap())
    }

    fn request<'a>(url: &'a str, page: &'a str, resource: &'a str) -> Paused<'a> {
        Paused {
            url,
            method: "GET",
            resource,
            page,
            navigation: false,
        }
    }

    /// The verdict of `rule` in the list at [`LIST_URL`].
    fn blocked_by(rule: &str) -> Verdict {
        Verdict::Block(format!("{LIST_URL}: {rule}").into())
    }

    #[test_case(BANNER, PAGE, "Script", Some(BANNER_RULE) ; "listed_script")]
    #[test_case(ALLOWED, PAGE, "Script", None ; "excepted_script")]
    #[test_case(ARTICLE, PAGE, "Script", None ; "unlisted_script")]
    #[test_case(TRACKER, PAGE, "Image", Some(TRACKER_RULE) ; "third_party_tracker")]
    #[test_case(TRACKER, TRACKER_PAGE, "Image", None ; "first_party_tracker")]
    #[test_case(BANNER, PAGE, DOCUMENT, Some(BANNER_RULE) ; "listed_subframe")]
    fn the_lists_decide_what_a_page_loads(
        url: &str,
        page: &str,
        resource: &str,
        rule: Option<&str>,
    ) {
        let fixture = Fixture::new();
        let engine = fixture.lists().engine(&[url_list()]).unwrap();

        let verdict = engine.decide(&request(url, page, resource));

        assert_eq!(verdict, rule.map_or(Verdict::Allow, blocked_by));
    }

    #[test]
    fn of_several_lists_a_block_names_the_rule_and_the_list_the_engine_kept() {
        let fixture = Fixture::new();
        let local = fixture.state.path().join("mine.txt");
        fs::write(&local, OTHER_LIST).unwrap();
        let engine = fixture
            .lists()
            .engine(&[url_list(), FilterList::File(local)])
            .unwrap();

        assert_eq!(
            engine.decide(&request(TRACKER, PAGE, "Image")),
            blocked_by(TRACKER_RULE)
        );
        assert_eq!(
            engine.decide(&request(PROMO, PAGE, "Image")),
            Verdict::Block(PROMO_RULE.into())
        );
    }

    #[test]
    fn the_document_a_tab_navigates_to_is_never_blocked() {
        let fixture = Fixture::new();
        let engine = fixture.lists().engine(&[url_list()]).unwrap();
        let navigation = Paused {
            navigation: true,
            ..request(BANNER, PAGE, DOCUMENT)
        };

        assert_eq!(engine.decide(&navigation), Verdict::Allow);
    }

    #[test]
    fn a_list_downloads_once_a_day_and_keeps_its_copy_while_offline() {
        let fixture = Fixture::new();
        let lists = fixture.lists();

        lists.engine(&[url_list()]).unwrap();
        lists.engine(&[url_list()]).unwrap();
        assert_eq!(fixture.fetched(), 1);

        fixture.advance(REFRESH_EVERY);
        fixture.offline.store(true, Ordering::Relaxed);
        let engine = lists.engine(&[url_list()]).unwrap();
        assert_eq!(fixture.fetched(), 2);
        assert_eq!(
            engine.decide(&request(BANNER, PAGE, "Script")),
            blocked_by(BANNER_RULE)
        );
        assert!(!lists.due(&[url_list()], Some(&engine)));

        lists.engine(&[url_list()]).unwrap();
        assert_eq!(fixture.fetched(), 2);

        fixture.advance(RETRY_EVERY);
        fixture.offline.store(false, Ordering::Relaxed);
        *fixture.body.lock().unwrap() = OTHER_LIST;
        assert!(lists.due(&[url_list()], Some(&engine)));
        let refreshed = lists.engine(&[url_list()]).unwrap();
        assert_eq!(fixture.fetched(), 3);
        assert_eq!(
            refreshed.decide(&request(PROMO, PAGE, "Image")),
            blocked_by(PROMO_RULE)
        );
        assert_eq!(
            refreshed.decide(&request(BANNER, PAGE, "Script")),
            Verdict::Allow
        );
        assert!(!lists.due(&[url_list()], Some(&refreshed)));
    }

    #[test]
    fn a_later_process_starts_offline_from_the_kept_list_and_engine() {
        let fixture = Fixture::new();
        fixture.lists().engine(&[url_list()]).unwrap();
        fixture.offline.store(true, Ordering::Relaxed);
        fixture.advance(REFRESH_EVERY);

        let engine = fixture.lists().engine(&[url_list()]).unwrap();

        assert_eq!(
            engine.decide(&request(BANNER, PAGE, "Script")),
            blocked_by(BANNER_RULE)
        );
        let kept: Vec<_> = fs::read_dir(fixture.state.path().join(ENGINES_DIRECTORY))
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|ext| ext == ENGINE_EXTENSION)
            })
            .collect();
        assert_eq!(kept.len(), 1);
    }

    #[test]
    fn profiles_with_the_same_lists_share_one_engine() {
        let fixture = Fixture::new();
        let lists = fixture.lists();
        let local = FilterList::File(fixture.state.path().join("mine.txt"));
        fs::write(fixture.state.path().join("mine.txt"), OTHER_LIST).unwrap();

        let first = lists.engine(&[url_list()]).unwrap();
        let other = lists.engine(&[url_list(), local]).unwrap();

        assert!(!Arc::ptr_eq(&first, &other));
        assert!(Arc::ptr_eq(&first, &lists.engine(&[url_list()]).unwrap()));
    }

    #[test]
    fn a_local_list_is_never_downloaded_and_is_due_once_it_changes() {
        let fixture = Fixture::new();
        let path = fixture.state.path().join("mine.txt");
        let now = *fixture.now.lock().unwrap();
        let tick = Duration::from_secs(1);
        let dated = |text: &str, modified: SystemTime| {
            fs::write(&path, text).unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
        };
        dated(LIST, now - tick);
        let lists = fixture.lists();
        let local = [FilterList::File(path.clone())];

        let engine = lists.engine(&local).unwrap();
        assert_eq!(fixture.fetched(), 0);
        assert!(!lists.due(&local, Some(&engine)));

        dated(OTHER_LIST, now + tick);
        assert!(lists.due(&local, Some(&engine)));
    }

    #[test]
    fn no_list_read_makes_no_engine() {
        let fixture = Fixture::new();
        fixture.offline.store(true, Ordering::Relaxed);
        let missing = FilterList::File(fixture.state.path().join("missing.txt"));

        assert!(fixture.lists().engine(&[]).is_none());
        assert!(fixture.lists().engine(&[url_list(), missing]).is_none());
    }

    #[test]
    fn the_cosmetic_answer_hides_the_hosts_and_the_pages_own_selectors() {
        let fixture = Fixture::new();
        let engine = fixture.lists().engine(&[url_list()]).unwrap();
        let report = |first: bool, classes: &[&str]| {
            serde_json::json!({ "url": PAGE, "first": first, "classes": classes, "ids": [] })
                .to_string()
        };

        let first = cosmetic_answer(Some(&engine), &report(true, &["ad-box", "story"])).unwrap();
        let later = cosmetic_answer(Some(&engine), &report(false, &["ad-box"])).unwrap();

        assert!(
            first.contains(".sponsored") && first.contains(".ad-box"),
            "{first}"
        );
        assert!(first.ends_with(", true)"), "{first}");
        assert!(
            !later.contains(".sponsored") && later.contains(".ad-box"),
            "{later}"
        );
        assert_eq!(
            cosmetic_answer(Some(&engine), &report(false, &["story"])),
            None
        );
        assert_eq!(
            cosmetic_answer(None, &report(true, &["ad-box"])).as_deref(),
            Some(HIDE_NULL)
        );
    }
}
