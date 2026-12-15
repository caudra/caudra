//! Files a terminal's programs ask its pages to open: the requests the
//! server reads from the terminal's output (see
//! [`caudra_terminal_host::open_file`]), where each file is for the page,
//! and which of the terminal's pages opens it.

use std::collections::HashMap;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::response::{IntoResponse, Response};
use caudra_config::LinkService;
use caudra_files::fs::watch::Reach;
use caudra_storage::checkout;
use caudra_terminal_host::open_file::{OpenFile, PREFIX};
use http::StatusCode;
use memchr::memmem;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinError;

use super::acks::Notice;
use super::{Terminal, TerminalId, Terminals, lock};
use crate::link::spawn_blocking;
use crate::node::NodeState;
use crate::projects::{Projects, path_id};

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
const DEL: u8 = 0x7f;
const C0_END: u8 = 0x20;
const STRING_END: u8 = b'\\';
/// The longest request read, past its prefix: a long path in base64, the
/// token and the rest. A longer one is dropped.
const MAX_BODY: usize = 8 * 1024;
/// Requests read from a terminal that the server has not resolved yet,
/// before it drops more.
pub(super) const QUEUED_ASKS: usize = 8;
/// Opens a terminal's sockets may fall behind by before they miss some.
const QUEUED_OPENS: usize = 8;
/// Roots of files outside every listed worktree that terminals opened, kept
/// for the tabs that show them, the oldest forgotten first.
const MAX_OPENED_ROOTS: usize = 64;
pub(crate) const NO_FILE: &str = "No such file";
pub(crate) const NOT_A_FILE: &str = "Not a file";
const IN_A_COMPUTER: &str = "The editor cannot open files inside a computer";
pub(crate) const TERMINALS_OFF: &str =
    "Terminals are off on this machine, so it opens no file outside its projects";

/// Reads a terminal's output for requests that carry its token, and hands
/// each to the server to resolve.
pub(super) struct Scanner {
    token: String,
    asks: mpsc::Sender<OpenFile>,
    /// The output a request may go on past: an unfinished one, or what may
    /// be the start of its prefix.
    pending: Vec<u8>,
}

enum End {
    /// The body is this long, and the output goes on after its terminator.
    Finished {
        len: usize,
        after: usize,
    },
    /// Not a request: the output goes on from here.
    Abandoned(usize),
    Unfinished,
}

impl Scanner {
    pub(super) fn new(token: String, asks: mpsc::Sender<OpenFile>) -> Self {
        Self {
            token,
            asks,
            pending: Vec::new(),
        }
    }

    pub(super) fn feed(&mut self, output: &[u8]) {
        if self.pending.is_empty() {
            self.scan(output);
        } else {
            let mut joined = mem::take(&mut self.pending);
            joined.extend_from_slice(output);
            self.scan(&joined);
        }
    }

    fn scan(&mut self, mut output: &[u8]) {
        while let Some(start) = memmem::find(output, PREFIX) {
            let body = &output[start + PREFIX.len()..];
            match end(body) {
                End::Finished { len, after } => {
                    self.found(&body[..len]);
                    output = &body[after..];
                }
                End::Abandoned(at) => output = &body[at..],
                End::Unfinished => {
                    self.pending = output[start..].to_vec();
                    return;
                }
            }
        }
        let kept = (1..PREFIX.len())
            .rev()
            .find(|&len| output.ends_with(&PREFIX[..len]))
            .unwrap_or(0);
        self.pending = output[output.len() - kept..].to_vec();
    }

    fn found(&self, body: &[u8]) {
        let Some(open) = OpenFile::parse(body).filter(|open| open.token == self.token) else {
            tracing::debug!("ignored a request to open a file without the terminal's token");
            return;
        };
        if self.asks.try_send(open).is_err() {
            tracing::debug!("dropped a request to open a file while the server resolved others");
        }
    }
}

/// Where a request's body ends: at BEL or ST, as any other control ends the
/// sequence without one, and within [`MAX_BODY`].
fn end(body: &[u8]) -> End {
    let window = &body[..body.len().min(MAX_BODY + 1)];
    let Some(at) = window.iter().position(|&byte| byte < C0_END || byte == DEL) else {
        return if body.len() > MAX_BODY {
            End::Abandoned(window.len())
        } else {
            End::Unfinished
        };
    };
    match (body[at], body.get(at + 1)) {
        (BEL, _) => End::Finished {
            len: at,
            after: at + 1,
        },
        (ESC, Some(&STRING_END)) => End::Finished {
            len: at,
            after: at + 2,
        },
        (ESC, None) => End::Unfinished,
        _ => End::Abandoned(at),
    }
}

/// A file as the page opens it: in a worktree, by its id, at a path
/// relative to the worktree's root.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct OpenTarget {
    pub worktree: String,
    pub root: String,
    pub branch: Option<String>,
    /// Outside every listed worktree, so served only while the node serves
    /// terminals.
    pub loose: bool,
    pub path: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

/// Why a file a program asked for does not open.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct OpenRefused {
    pub path: String,
    pub reason: String,
}

impl OpenRefused {
    fn new(path: &Path, reason: impl ToString) -> Self {
        Self {
            path: path.to_string_lossy().into_owned(),
            reason: reason.to_string(),
        }
    }
}

/// Where `file` is for the page: in the listed worktree that holds it most
/// closely, else, while the node `serves_terminals`, in the checkout or the
/// directory it is in, which `terminals` remembers. Blocks.
pub(crate) fn resolve(
    projects: &Projects,
    terminals: &Terminals,
    serves_terminals: bool,
    file: &Path,
    line: Option<u32>,
    column: Option<u32>,
) -> Result<OpenTarget, OpenRefused> {
    let resolved = file
        .canonicalize()
        .map_err(|_| OpenRefused::new(file, NO_FILE))?;
    if !resolved.is_file() {
        return Err(OpenRefused::new(file, NOT_A_FILE));
    }
    let listed = projects
        .list()
        .map_err(|error| OpenRefused::new(file, error.message()))?
        .into_iter()
        .flat_map(|project| project.worktrees.unwrap_or_default())
        .filter_map(|worktree| {
            let root = worktree
                .root
                .canonicalize()
                .unwrap_or_else(|_| worktree.root.clone());
            resolved.starts_with(&root).then_some((root, worktree))
        })
        .max_by_key(|(root, _)| root.components().count());
    let (worktree, root, branch, loose) = match listed {
        Some((root, worktree)) => (worktree.id, root, worktree.branch, false),
        None if serves_terminals => {
            let directory = resolved.parent().unwrap_or(&resolved);
            let (root, branch, reach) = match checkout::discover(directory) {
                Some(checkout) => (checkout.root, checkout.branch, Reach::Tree),
                None => (directory.to_path_buf(), None, Reach::Top),
            };
            (terminals.remember_root(&root, reach), root, branch, true)
        }
        None => return Err(OpenRefused::new(file, TERMINALS_OFF)),
    };
    let path = resolved
        .strip_prefix(&root)
        .unwrap_or(&resolved)
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    Ok(OpenTarget {
        worktree,
        root: root.to_string_lossy().into_owned(),
        branch,
        loose,
        path,
        line,
        column,
    })
}

impl Terminals {
    /// Keeps `root` of a file a terminal opened outside every listed
    /// worktree, with how much of it a watch covers, and answers the id the
    /// page opens it by.
    pub(super) fn remember_root(&self, root: &Path, reach: Reach) -> String {
        let id = path_id(root);
        let mut opened = lock(&self.opened_roots);
        opened.retain(|(kept, ..)| *kept != id);
        if opened.len() == MAX_OPENED_ROOTS {
            opened.pop_front();
        }
        opened.push_back((id.clone(), root.to_path_buf(), reach));
        id
    }

    /// The root a terminal opened a file in, by the id it answered.
    pub(crate) fn opened_root(&self, id: &str) -> Option<PathBuf> {
        lock(&self.opened_roots)
            .iter()
            .find(|(kept, ..)| kept == id)
            .map(|(_, root, _)| root.clone())
    }

    /// How much of the root a terminal opened a file in a watch covers: its
    /// own entries alone when it is no checkout, as its tree is never shown.
    pub(crate) fn opened_reach(&self, id: &str) -> Option<Reach> {
        lock(&self.opened_roots)
            .iter()
            .find(|(kept, ..)| kept == id)
            .map(|&(.., reach)| reach)
    }
}

/// Resolves each request `asks` hands over for the terminal, and has its
/// pages open the file, until the terminal or the server stops.
pub(super) async fn serve(
    state: Arc<NodeState>,
    terminal: Weak<Terminal>,
    mut asks: mpsc::Receiver<OpenFile>,
) {
    loop {
        let ask = tokio::select! {
            () = state.stop.cancelled() => return,
            ask = asks.recv() => match ask {
                Some(ask) => ask,
                None => return,
            },
        };
        let Some(terminal) = terminal.upgrade() else {
            return;
        };
        match resolve_on(&state, PathBuf::from(ask.path), ask.line, ask.column).await {
            Ok(notice) => terminal.opens.send(notice),
            Err(error) => tracing::warn!(%error, "a request to open a file failed"),
        }
    }
}

/// The notice that opens `file` or says why it does not, from [`resolve`]
/// on the node's projects and terminals, off the async runtime.
async fn resolve_on(
    state: &Arc<NodeState>,
    file: PathBuf,
    line: Option<u32>,
    column: Option<u32>,
) -> Result<Notice, JoinError> {
    let state = Arc::clone(state);
    spawn_blocking(move || {
        match resolve(
            &state.projects,
            &state.terminals,
            state.serves(LinkService::Terminal),
            &file,
            line,
            column,
        ) {
            Ok(target) => Notice::Open(target),
            Err(refused) => Notice::OpenRefused(refused),
        }
    })
    .await
}

/// A file path a page found in a terminal's output, and the directory the
/// terminal last said it was in.
#[derive(Deserialize)]
pub(crate) struct ClickedFile {
    path: String,
    line: Option<u32>,
    column: Option<u32>,
    cwd: Option<PathBuf>,
}

/// The notice that opens the file a page clicked in terminal `id`'s output,
/// or says why it does not open: its path against the directory the page
/// says the terminal is in, else the one it started in.
pub(crate) async fn open_clicked(
    State(state): State<Arc<NodeState>>,
    AxumPath(id): AxumPath<TerminalId>,
    Json(clicked): Json<ClickedFile>,
) -> Response {
    let terminal = match state.terminals.get(id) {
        Ok(terminal) => terminal,
        Err(refusal) => return refusal.into_response(),
    };
    if terminal.computer.is_some() {
        let refused = OpenRefused::new(Path::new(&clicked.path), IN_A_COMPUTER);
        return Json(Notice::OpenRefused(refused)).into_response();
    }
    let directory = clicked
        .cwd
        .filter(|cwd| cwd.is_absolute())
        .unwrap_or_else(|| terminal.cwd.clone());
    let file = directory.join(clicked.path);
    match resolve_on(&state, file, clicked.line, clicked.column).await {
        Ok(notice) => Json(notice).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response(),
    }
}

/// Which of a terminal's pages open what its programs ask for: the one that
/// typed into it last while it has a socket open, else every one.
pub(super) struct Opens {
    sent: broadcast::Sender<Arc<Opened>>,
    pages: Mutex<Pages>,
}

#[derive(Default)]
struct Pages {
    typist: Option<String>,
    /// Open sockets by the page that holds them.
    live: HashMap<String, usize>,
}

pub(super) struct Opened {
    /// The page that opens it, `None` for every page.
    client: Option<String>,
    notice: Notice,
}

impl Opens {
    pub(super) fn new() -> Self {
        Self {
            sent: broadcast::Sender::new(QUEUED_OPENS),
            pages: Mutex::default(),
        }
    }

    /// The opens told from now on that page `client`'s socket shows, which
    /// counts as open until the feed drops.
    pub(super) fn attach(self: &Arc<Self>, client: &str) -> OpenFeed {
        *lock(&self.pages).live.entry(client.to_owned()).or_default() += 1;
        OpenFeed {
            opens: Arc::clone(self),
            client: client.to_owned(),
            heard: self.sent.subscribe(),
        }
    }

    pub(super) fn typed(&self, client: &str) {
        let mut pages = lock(&self.pages);
        if pages.typist.as_deref() != Some(client) {
            pages.typist = Some(client.to_owned());
        }
    }

    fn send(&self, notice: Notice) {
        let client = {
            let pages = lock(&self.pages);
            pages
                .typist
                .clone()
                .filter(|typist| pages.live.contains_key(typist))
        };
        if self.sent.send(Arc::new(Opened { client, notice })).is_err() {
            tracing::debug!("no page shows the terminal that asked to open a file");
        }
    }
}

/// One socket's view of its terminal's opens.
pub(super) struct OpenFeed {
    opens: Arc<Opens>,
    client: String,
    heard: broadcast::Receiver<Arc<Opened>>,
}

impl OpenFeed {
    fn shows(&self, opened: &Opened) -> bool {
        opened
            .client
            .as_ref()
            .is_none_or(|client| *client == self.client)
    }

    /// The next open told that this socket shows, if one came.
    pub(super) fn try_next(&mut self) -> Option<Notice> {
        loop {
            match self.heard.try_recv() {
                Ok(opened) if self.shows(&opened) => return Some(opened.notice.clone()),
                Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) => {}
                Err(_) => return None,
            }
        }
    }

    /// Waits for the next open this socket shows, forever once the
    /// terminal is gone.
    pub(super) async fn next(&mut self) -> Notice {
        loop {
            match self.heard.recv().await {
                Ok(opened) if self.shows(&opened) => return opened.notice.clone(),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
            }
        }
    }
}

impl Drop for OpenFeed {
    fn drop(&mut self) {
        let mut pages = lock(&self.opens.pages);
        if let Some(count) = pages.live.get_mut(&self.client) {
            *count -= 1;
            if *count == 0 {
                pages.live.remove(&self.client);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use caudra_storage::StateDir;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::test_server::projects_of;

    const TOKEN: &str = "terminal-token";
    const PATH: &str = "/work/src/lib.rs";
    const TYPIST: &str = "page-typed";
    const OTHER: &str = "page-other";
    const REPOSITORY: &str = "repository";
    const ELSEWHERE: &str = "elsewhere";
    const STATE: &str = "state";
    const SOURCE: &str = "src";
    const FILE: &str = "lib.rs";
    const NESTED: &str = "nested";
    const BRANCH: &str = "main";
    const NESTED_BRANCH: &str = "feature";
    const NO_CONFIG: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

    fn request(token: &str) -> OpenFile {
        OpenFile {
            token: token.to_owned(),
            path: PATH.to_owned(),
            line: Some(3),
            column: None,
        }
    }

    fn scanner() -> (Scanner, mpsc::Receiver<OpenFile>) {
        let (asks, asked) = mpsc::channel(QUEUED_ASKS);
        (Scanner::new(TOKEN.to_owned(), asks), asked)
    }

    fn drained(asked: &mut mpsc::Receiver<OpenFile>) -> Vec<OpenFile> {
        let mut found = Vec::new();
        while let Ok(open) = asked.try_recv() {
            found.push(open);
        }
        found
    }

    fn output(sequence: &str) -> Vec<u8> {
        [b"before ".as_slice(), sequence.as_bytes(), b" after"].concat()
    }

    #[test_case("\u{1b}\\" ; "string_terminator")]
    #[test_case("\u{7}" ; "bell")]
    fn a_request_with_the_token_is_found_whatever_ends_it(terminator: &str) {
        let (mut scanner, mut asked) = scanner();
        let sequence = request(TOKEN).sequence();
        let sequence = sequence.replace("\u{1b}\\", terminator);

        scanner.feed(&output(&sequence));

        assert_eq!(drained(&mut asked), [request(TOKEN)]);
    }

    #[test]
    fn a_request_split_anywhere_is_found_once() {
        let whole = output(&request(TOKEN).sequence());
        for split in 0..=whole.len() {
            let (mut scanner, mut asked) = scanner();

            scanner.feed(&whole[..split]);
            scanner.feed(&whole[split..]);

            assert_eq!(drained(&mut asked), [request(TOKEN)], "split at {split}");
        }
    }

    #[test]
    fn a_request_fed_a_byte_at_a_time_is_found() {
        let (mut scanner, mut asked) = scanner();

        for byte in output(&request(TOKEN).sequence()) {
            scanner.feed(&[byte]);
        }

        assert_eq!(drained(&mut asked), [request(TOKEN)]);
    }

    #[test_case("another-token" ; "wrong_token")]
    #[test_case("" ; "no_token")]
    fn a_request_without_the_token_is_ignored(token: &str) {
        let (mut scanner, mut asked) = scanner();

        scanner.feed(&output(&request(token).sequence()));

        assert!(drained(&mut asked).is_empty());
    }

    #[test]
    fn an_oversized_request_is_dropped_and_one_after_it_found() {
        let (mut scanner, mut asked) = scanner();
        let oversized = [PREFIX, &vec![b'a'; MAX_BODY + 1], b"\x07"].concat();

        scanner.feed(&oversized);
        scanner.feed(&output(&request(TOKEN).sequence()));

        assert_eq!(drained(&mut asked), [request(TOKEN)]);
        assert!(scanner.pending.is_empty());
    }

    #[test_case(b"\x1b]0;title\x07" ; "title")]
    #[test_case(b"\x1b]7520;other:token=terminal-token\x07" ; "other_command")]
    #[test_case(b"\x1b]7520;open:token=terminal-token:path=L2E=\x1b[31m" ; "interrupted")]
    fn other_sequences_are_ignored(sequence: &[u8]) {
        let (mut scanner, mut asked) = scanner();

        scanner.feed(sequence);
        scanner.feed(b"plain output");

        assert!(drained(&mut asked).is_empty());
        assert!(scanner.pending.is_empty());
    }

    fn opened(client: Option<&str>) -> Arc<Opened> {
        Arc::new(Opened {
            client: client.map(str::to_owned),
            notice: Notice::OpenRefused(OpenRefused::new(Path::new(PATH), NO_FILE)),
        })
    }

    #[test_case(Some(TYPIST), Some(TYPIST) ; "the_typist_while_it_is_open")]
    #[test_case(None, None ; "everyone_when_nobody_typed")]
    fn an_open_goes_to(typist: Option<&str>, expected: Option<&str>) {
        let opens = Arc::new(Opens::new());
        let _typist = opens.attach(TYPIST);
        let _other = opens.attach(OTHER);
        if let Some(typist) = typist {
            opens.typed(typist);
        }
        let mut heard = opens.sent.subscribe();

        opens.send(opened(None).notice.clone());

        assert_eq!(
            heard
                .try_recv()
                .ok()
                .and_then(|opened| opened.client.clone())
                .as_deref(),
            expected
        );
    }

    #[test]
    fn an_open_goes_to_everyone_once_the_typist_closed_its_sockets() {
        let opens = Arc::new(Opens::new());
        opens.typed(TYPIST);
        drop(opens.attach(TYPIST));
        let mut other = opens.attach(OTHER);

        opens.send(opened(None).notice.clone());

        assert!(other.try_next().is_some());
    }

    #[test]
    fn a_socket_shows_only_opens_for_its_page_or_everyone() {
        let opens = Arc::new(Opens::new());
        let mut other = opens.attach(OTHER);
        let mut typist = opens.attach(TYPIST);
        opens.typed(TYPIST);

        opens.send(opened(None).notice.clone());

        assert!(typist.try_next().is_some());
        assert!(other.try_next().is_none());
    }

    #[test]
    fn a_socket_that_connects_later_gets_no_earlier_open() {
        let opens = Arc::new(Opens::new());
        let _first = opens.attach(OTHER);
        opens.send(opened(None).notice.clone());

        let mut later = opens.attach(TYPIST);

        assert!(later.try_next().is_none());
    }

    #[test]
    fn a_remembered_root_is_found_by_its_id_until_forgotten() {
        let terminals = Terminals::default();
        let first = terminals.remember_root(Path::new("/first"), Reach::Tree);
        for index in 0..MAX_OPENED_ROOTS {
            terminals.remember_root(&PathBuf::from(format!("/other/{index}")), Reach::Tree);
        }
        let kept = terminals.remember_root(Path::new("/kept"), Reach::Tree);

        assert_eq!(terminals.opened_root(&first), None);
        assert_eq!(terminals.opened_root(&kept), Some(PathBuf::from("/kept")));
    }

    /// A git repository with `src/lib.rs`, a linked worktree inside it with
    /// the same file, and a state directory, all canonical.
    struct Places {
        _dir: TempDir,
        repository: PathBuf,
        nested: PathBuf,
        elsewhere: PathBuf,
        projects: Projects,
        terminals: Terminals,
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", NO_CONFIG)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    impl Places {
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let base = dir.path().canonicalize().unwrap();
            let repository = base.join(REPOSITORY);
            let elsewhere = base.join(ELSEWHERE);
            for directory in [repository.join(SOURCE), elsewhere.clone()] {
                fs::create_dir_all(directory).unwrap();
            }
            fs::write(repository.join(SOURCE).join(FILE), "").unwrap();
            fs::write(elsewhere.join(FILE), "").unwrap();
            git(&repository, &["init", "-q", "-b", BRANCH]);
            git(&repository, &["add", "."]);
            git(
                &repository,
                &[
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "commit",
                    "-qm",
                    "initial",
                ],
            );
            git(
                &repository,
                &["worktree", "add", "-q", "-b", NESTED_BRANCH, NESTED],
            );
            let state_dir = StateDir::from_path(base.join(STATE));
            Self {
                nested: repository.join(NESTED),
                repository,
                elsewhere,
                projects: projects_of(&state_dir),
                terminals: Terminals::default(),
                _dir: dir,
            }
        }

        fn resolve(&self, file: &Path, serves_terminals: bool) -> Result<OpenTarget, OpenRefused> {
            resolve(
                &self.projects,
                &self.terminals,
                serves_terminals,
                file,
                Some(3),
                Some(7),
            )
        }
    }

    #[test]
    fn a_file_opens_in_the_listed_worktree_that_holds_it_most_closely() {
        let places = Places::new();
        places.projects.add(&places.repository).unwrap();
        let file = places.nested.join(SOURCE).join(FILE);

        let target = places.resolve(&file, false).unwrap();

        assert_eq!(
            target,
            OpenTarget {
                worktree: path_id(&places.nested),
                root: places.nested.to_string_lossy().into_owned(),
                branch: Some(NESTED_BRANCH.to_owned()),
                loose: false,
                path: format!("{SOURCE}/{FILE}"),
                line: Some(3),
                column: Some(7),
            }
        );
    }

    #[test_case(true ; "in_a_checkout")]
    #[test_case(false ; "in_a_plain_directory")]
    fn a_file_outside_every_project_opens_where_it_is_while_terminals_are_on(checkout: bool) {
        let places = Places::new();
        let (root, file, branch, reach) = if checkout {
            let file = places.repository.join(SOURCE).join(FILE);
            (
                places.repository.clone(),
                file,
                Some(BRANCH.to_owned()),
                Reach::Tree,
            )
        } else {
            (
                places.elsewhere.clone(),
                places.elsewhere.join(FILE),
                None,
                Reach::Top,
            )
        };

        let target = places.resolve(&file, true).unwrap();

        assert!(target.loose);
        assert_eq!(target.branch, branch);
        assert_eq!(target.root, root.to_string_lossy());
        assert_eq!(places.terminals.opened_root(&target.worktree), Some(root));
        assert_eq!(places.terminals.opened_reach(&target.worktree), Some(reach));
    }

    #[test_case(Path::new("missing.rs"), NO_FILE ; "missing")]
    #[test_case(Path::new(""), NOT_A_FILE ; "directory")]
    fn what_is_no_file_is_refused(name: &Path, reason: &str) {
        let places = Places::new();

        let refused = places
            .resolve(&places.elsewhere.join(name), true)
            .unwrap_err();

        assert_eq!(refused.reason, reason);
    }

    #[test]
    fn a_file_outside_every_project_is_refused_while_terminals_are_off() {
        let places = Places::new();

        let refused = places
            .resolve(&places.elsewhere.join(FILE), false)
            .unwrap_err();

        assert_eq!(refused.reason, TERMINALS_OFF);
        assert!(lock(&places.terminals.opened_roots).is_empty());
    }
}
