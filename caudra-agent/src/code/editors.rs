//! The editors front ends show files in, which save the person's edits before a `drawing` or
//! `sheet` call of any session reads or writes the file, so the call works on them.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};

use caudra_storage::id::SessionRef;
use caudra_storage::paths::normalize_path;
use futures_lite::future::{self, Boxed};
use smol::Timer;

use crate::tools::{ToolContext, resolve_path};

/// How long a call waits for the editors it asked to save before it goes on without them.
pub const EDITOR_SAVE_WAIT: Duration = Duration::from_secs(2);
static HOSTS: LazyLock<Mutex<Vec<Weak<Saver>>>> = LazyLock::new(Mutex::default);

/// Asks every editor that shows one of the paths a request names to save its edits, answering once
/// each asked settled its save, however it ended.
type Saver = dyn Fn(SaveRequest) -> Boxed<()> + Send + Sync;

/// What a call of `session` asks the editors before it works on a file: to save the files `paths`
/// names, and that the path `named`, as the call names it with no link resolved, leads to the file
/// `file`, so an editor that shows the file by either path knows the call works on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveRequest {
    pub session: SessionRef,
    pub paths: Vec<PathBuf>,
    pub named: PathBuf,
    pub file: PathBuf,
}

/// Keeps a front end's editors reachable, whichever session's call works on their files, for as
/// long as it lives.
pub struct EditorHost {
    _saver: Arc<Saver>,
}

impl EditorHost {
    /// `saver` asks as it is called, before its answer is polled.
    pub fn new(saver: impl Fn(SaveRequest) -> Boxed<()> + Send + Sync + 'static) -> Self {
        let saver: Arc<Saver> = Arc::new(saver);
        let mut hosts = HOSTS.lock().unwrap_or_else(|error| error.into_inner());
        hosts.retain(|host| host.strong_count() > 0);
        hosts.push(Arc::downgrade(&saver));
        Self { _saver: saver }
    }
}

/// Has every front end's editors save the file a call names `raw`, whose canonical
/// path is `file`, and the file `written` when the call writes another, before the call reads or
/// writes them. An editor may show the file by the path the call names or by its canonical one, so
/// it is asked by both.
pub async fn saved_before(ctx: &ToolContext, raw: &str, file: PathBuf, written: Option<PathBuf>) {
    let Some(session) = &ctx.session_id else {
        return;
    };
    let named = resolve_path(raw, &ctx.permissions.project_cwd())
        .map_or_else(|_| file.clone(), |named| normalize_path(Path::new(&named)));
    let mut paths = vec![named.clone(), file.clone()];
    paths.extend(written);
    paths.sort();
    paths.dedup();
    saved(SaveRequest {
        session: session.clone(),
        paths,
        named,
        file,
    })
    .await;
}

/// Has every editor that shows one of the paths `request` names save its edits, whichever session
/// its front end follows, and waits until each did, for [`EDITOR_SAVE_WAIT`] at most from the call,
/// asking included. Returns at once where no front end hosts editors.
pub async fn saved(request: SaveRequest) {
    let deadline = Instant::now() + EDITOR_SAVE_WAIT;
    let savers: Vec<Arc<Saver>> = HOSTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    if savers.is_empty() {
        return;
    }
    let answers: Vec<Boxed<()>> = savers.iter().map(|saver| saver(request.clone())).collect();
    future::or(
        async {
            for answer in answers {
                answer.await;
            }
        },
        async {
            Timer::at(deadline).await;
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use std::thread;

    use test_case::test_case;

    use super::*;

    const ASKED: &str = "the host is asked for the paths the call names";
    const BOUNDED: &str = "an editor that never answers holds the call for the bound only";
    const SLACK: Duration = Duration::from_millis(500);

    fn request(session: SessionRef) -> SaveRequest {
        let file = PathBuf::from("/project/plan.excalidraw");
        SaveRequest {
            session,
            paths: vec![file.clone()],
            named: file.clone(),
            file,
        }
    }

    #[test]
    fn a_call_waits_for_the_answer_of_an_editor_another_session_shows() {
        let (answer, answered) = flume::bounded::<()>(1);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let _host = EditorHost::new(move |request| {
            seen.lock().unwrap().push(request);
            let answered = answered.clone();
            Box::pin(async move {
                let _ = answered.recv_async().await;
            })
        });
        let calling = request(SessionRef::generate());
        smol::block_on(async {
            let mut call = Box::pin(saved(calling.clone()));
            assert!(
                future::poll_once(&mut call).await.is_none(),
                "the call goes on before the editor saved"
            );
            answer.send(()).unwrap();
            call.await;
        });
        assert_eq!(*asked.lock().unwrap(), vec![calling], "{ASKED}");
    }

    #[test_case(Duration::ZERO ; "asked_at_once")]
    #[test_case(Duration::from_secs(1) ; "asked_slowly")]
    fn an_editor_that_never_answers_holds_the_call_for_the_bound_from_the_call(asking: Duration) {
        let _host = EditorHost::new(move |_| {
            thread::sleep(asking);
            Box::pin(future::pending())
        });
        let started = Instant::now();
        smol::block_on(saved(request(SessionRef::generate())));
        let waited = started.elapsed();
        assert!(waited >= EDITOR_SAVE_WAIT, "{BOUNDED}: {waited:?}");
        assert!(waited < EDITOR_SAVE_WAIT + SLACK, "{BOUNDED}: {waited:?}");
    }

    #[test]
    fn a_host_dropped_asks_nobody() {
        drop(EditorHost::new(|_| Box::pin(future::pending())));
        let started = Instant::now();
        smol::block_on(saved(request(SessionRef::generate())));
        assert!(
            started.elapsed() < EDITOR_SAVE_WAIT,
            "a gone front end holds the call"
        );
    }
}
