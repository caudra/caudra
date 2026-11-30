//! The editors a front end shows a session's files in, which save the person's edits before a
//! `drawing` or `sheet` call reads or writes the file, so the call works on them.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;

use caudra_storage::id::SessionId;
use caudra_storage::paths::normalize_path;
use futures_lite::future::{self, Boxed};
use smol::Timer;

use crate::tools::{ToolContext, resolve_path};

/// How long a call waits for the editors it asked to save before it goes on without them.
pub const EDITOR_SAVE_WAIT: Duration = Duration::from_secs(2);
static HOSTS: LazyLock<Mutex<Vec<Host>>> = LazyLock::new(Mutex::default);

/// Asks every editor that shows one of the paths a request names to save its edits, answering once
/// each asked settled its save, however it ended.
type Saver = dyn Fn(SaveRequest) -> Boxed<()> + Send + Sync;

/// What a call asks a session's editors before it works on a file: to save the files `paths` names,
/// and that the path `named`, as the call names it with no link resolved, leads to the file `file`,
/// so an editor that shows the file by either path knows the call works on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveRequest {
    pub paths: Vec<PathBuf>,
    pub named: PathBuf,
    pub file: PathBuf,
}

struct Host {
    session: SessionId,
    saver: Weak<Saver>,
}

/// Keeps a session's editors reachable for its front end's lifetime.
pub struct EditorHost {
    _saver: Arc<Saver>,
}

impl EditorHost {
    /// `saver` asks as it is called, before its answer is polled.
    pub fn new(
        session: SessionId,
        saver: impl Fn(SaveRequest) -> Boxed<()> + Send + Sync + 'static,
    ) -> Self {
        let saver: Arc<Saver> = Arc::new(saver);
        let mut hosts = HOSTS.lock().unwrap_or_else(|error| error.into_inner());
        hosts.retain(|host| host.saver.strong_count() > 0);
        hosts.push(Host {
            session,
            saver: Arc::downgrade(&saver),
        });
        Self { _saver: saver }
    }
}

/// Has the editors of the session `ctx` serves save the file a call names `raw`, whose canonical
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
    saved(session.id(), SaveRequest { paths, named, file }).await;
}

/// Has every editor of `session` that shows one of the paths `request` names save its edits, and
/// waits until each did, or for [`EDITOR_SAVE_WAIT`] at most. Returns at once where no front end
/// hosts editors.
pub async fn saved(session: SessionId, request: SaveRequest) {
    let savers: Vec<Arc<Saver>> = HOSTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter(|host| host.session == session)
        .filter_map(|host| host.saver.upgrade())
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
            Timer::after(EDITOR_SAVE_WAIT).await;
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use super::*;

    const ASKED: &str = "the host is asked for the paths the call names";
    const BOUNDED: &str = "an editor that never answers holds the call for the bound only";

    fn request() -> SaveRequest {
        let file = PathBuf::from("/project/plan.excalidraw");
        SaveRequest {
            paths: vec![file.clone()],
            named: file.clone(),
            file,
        }
    }

    #[test]
    fn a_call_waits_for_the_editors_answer() {
        let session = SessionId::generate();
        let (answer, answered) = flume::bounded::<()>(1);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let _host = EditorHost::new(session, move |request| {
            seen.lock().unwrap().push(request);
            let answered = answered.clone();
            Box::pin(async move {
                let _ = answered.recv_async().await;
            })
        });
        smol::block_on(async {
            let mut call = Box::pin(saved(session, request()));
            assert!(
                future::poll_once(&mut call).await.is_none(),
                "the call goes on before the editor saved"
            );
            answer.send(()).unwrap();
            call.await;
        });
        assert_eq!(*asked.lock().unwrap(), vec![request()], "{ASKED}");
    }

    #[test]
    fn an_editor_that_never_answers_holds_the_call_for_the_bound() {
        let session = SessionId::generate();
        let _host = EditorHost::new(session, |_| Box::pin(future::pending()));
        let started = Instant::now();
        smol::block_on(saved(session, request()));
        let waited = started.elapsed();
        assert!(waited >= EDITOR_SAVE_WAIT, "{BOUNDED}: {waited:?}");
        assert!(waited < EDITOR_SAVE_WAIT * 2, "{BOUNDED}: {waited:?}");
    }

    #[test]
    fn a_session_without_editors_asks_nobody() {
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&asked);
        let _host = EditorHost::new(SessionId::generate(), move |_| {
            counted.fetch_add(1, Ordering::Relaxed);
            Box::pin(future::pending())
        });
        let started = Instant::now();
        smol::block_on(saved(SessionId::generate(), request()));
        assert_eq!(
            asked.load(Ordering::Relaxed),
            0,
            "another session's editors are asked"
        );
        assert!(
            started.elapsed() < EDITOR_SAVE_WAIT,
            "a session without editors waits"
        );
    }

    #[test]
    fn a_host_dropped_asks_nobody() {
        let session = SessionId::generate();
        drop(EditorHost::new(session, |_| Box::pin(future::pending())));
        let started = Instant::now();
        smol::block_on(saved(session, request()));
        assert!(
            started.elapsed() < EDITOR_SAVE_WAIT,
            "a gone front end holds the call"
        );
    }
}
