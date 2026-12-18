//! The front ends that open a tab when the agent asks, each for the session it shows: an app's UI
//! for `apps.open`, a computer's terminal or desktop for `computer.open`. Also the address of the running
//! `caudra serve` page that shows an app.

use std::sync::{Arc, LazyLock, Mutex, Weak};

use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::serve_record::{read_serve_record, serve_record_path};
use serde::Deserialize;
use sysinfo::{Pid, ProcessesToUpdate, System};

/// Where a `caudra serve` page shows an app's UI, under the server's address.
const APP_PAGE: &str = "/app/";

/// What the agent asks a front end to show in a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opening<'a> {
    /// The UI of app `name`.
    App(&'a str),
    /// Terminal `terminal`, which runs in computer `computer` of linked machine `node`, the
    /// server's own when `None`.
    Terminal {
        computer: &'a str,
        terminal: u64,
        node: Option<&'a str>,
    },
    /// The desktop of computer `computer` of linked machine `node`, the server's own when `None`.
    Desktop {
        computer: &'a str,
        node: Option<&'a str>,
    },
}

/// Asks the front end to open a tab, and answers how many clients it asked.
type Opener = dyn Fn(Opening<'_>) -> usize + Send + Sync;
static HOSTS: LazyLock<Mutex<Vec<Host>>> = LazyLock::new(Mutex::default);

struct Host {
    session: SessionId,
    opener: Weak<Opener>,
}

/// Keeps a session's front end reachable by `apps.open` and `computer.open` for as long as it
/// lives.
pub struct AppTabHost {
    _opener: Arc<Opener>,
}

impl AppTabHost {
    pub fn new(
        session: SessionId,
        open: impl Fn(Opening<'_>) -> usize + Send + Sync + 'static,
    ) -> Self {
        let opener: Arc<Opener> = Arc::new(open);
        let mut hosts = HOSTS.lock().unwrap_or_else(|error| error.into_inner());
        hosts.retain(|host| host.opener.strong_count() > 0);
        hosts.push(Host {
            session,
            opener: Arc::downgrade(&opener),
        });
        Self { _opener: opener }
    }
}

/// Asks every front end that shows `session` to open `opening`, and answers how many clients it
/// asked.
pub fn open(session: SessionId, opening: Opening<'_>) -> usize {
    let openers: Vec<Arc<Opener>> = HOSTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter(|host| host.session == session)
        .filter_map(|host| host.opener.upgrade())
        .collect();
    openers.iter().map(|opener| opener(opening)).sum()
}

/// The fields of `serve.json` an app's address needs. The record also holds the server's
/// secret, which this never reads.
#[derive(Deserialize)]
struct ServeRecord {
    pid: u32,
    url: String,
}

/// The address of the page that shows app `name` on the `caudra serve` of `state_dir`, while one
/// runs. Blocks.
pub fn page_url(state_dir: &StateDir, name: &str) -> Option<String> {
    let record = read_serve_record::<ServeRecord>(&serve_record_path(state_dir))
        .inspect_err(|error| tracing::debug!(%error, "could not read the serve record"))
        .ok()??;
    let pid = Pid::from_u32(record.pid);
    let mut system = System::new()
        .inspect_err(|error| tracing::debug!(%error, "could not inspect processes"))
        .ok()?;
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid)?;
    Some(format!(
        "{}{APP_PAGE}{name}",
        record.url.trim_end_matches('/')
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::process;
    use std::sync::{Arc, Mutex};

    use caudra_storage::StateDir;
    use caudra_storage::id::SessionId;
    use caudra_storage::serve_record::serve_record_path;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{APP_PAGE, AppTabHost, Opening, open, page_url};

    const APP: &str = "tracker";
    const OTHER_APP: &str = "notes";
    const COMPUTER: &str = "box";
    const TERMINAL: u64 = 7;
    const URL: &str = "http://127.0.0.1:22838";
    /// A pid no process holds on any system this runs on.
    const GONE_PID: u32 = u32::MAX - 1;
    #[cfg(unix)]
    const PRIVATE: u32 = 0o600;

    #[test_case(Opening::App(APP) ; "an_app")]
    #[test_case(Opening::Terminal { computer: COMPUTER, terminal: TERMINAL, node: None } ; "a_terminal")]
    #[test_case(Opening::Desktop { computer: COMPUTER, node: None } ; "a_desktop")]
    fn opens_in_the_front_ends_of_the_calling_session_only(opening: Opening<'static>) {
        let (shown, other) = (SessionId::generate(), SessionId::generate());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let heard = Arc::clone(&asked);
        let _shown = AppTabHost::new(shown, move |opened| {
            heard.lock().unwrap().push(format!("{opened:?}"));
            2
        });
        let _other = AppTabHost::new(other, |_| 1);
        assert_eq!(
            open(shown, opening),
            2,
            "each client the session's front end asked counts"
        );
        assert_eq!(*asked.lock().unwrap(), vec![format!("{opening:?}")]);
    }

    #[test]
    fn a_front_end_gone_opens_nothing() {
        let shown = SessionId::generate();
        drop(AppTabHost::new(shown, |_| 1));
        assert_eq!(open(shown, Opening::App(OTHER_APP)), 0);
    }

    fn state_with_record(record: Option<Value>) -> (TempDir, StateDir) {
        let root = TempDir::new().unwrap();
        let state = StateDir::from_path(root.path().to_path_buf());
        if let Some(record) = record {
            let path = serve_record_path(&state);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, record.to_string()).unwrap();
            #[cfg(unix)]
            fs::set_permissions(&path, fs::Permissions::from_mode(PRIVATE)).unwrap();
        }
        (root, state)
    }

    #[test]
    fn a_running_server_shows_the_app_at_its_page() {
        let record = json!({ "pid": process::id(), "version": "0", "url": URL, "secret": "s" });
        let (_root, state) = state_with_record(Some(record));
        assert_eq!(page_url(&state, APP), Some(format!("{URL}{APP_PAGE}{APP}")));
    }

    #[test_case(None ; "no_server")]
    #[test_case(Some(json!({ "pid": GONE_PID, "url": URL })) ; "a_server_whose_process_ended")]
    fn gives_no_address_without_a_running_server(record: Option<Value>) {
        let (_root, state) = state_with_record(record);
        assert_eq!(page_url(&state, APP), None);
    }
}
