use std::{
    future::Future,
    path::Path,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

use flume::{Receiver, Sender};
use smol::{Timer as AsyncTimer, future};
use workcell_code_intel::{
    DiagnosticReport, FileView, GraphProvider, OverlayOwner, PositionEncoding, ProviderError,
    QueryContext, Request, Router, Snapshot, SnapshotSource, Timer, query,
};

use crate::{
    error::IntelError,
    model::{Ack, Answer, DiagnosticsState, Freshness, Sequenced, Status},
    paths::{normal, relative_to},
    worker::{Command, Shared},
};

/// How long the router gives the graph provider before it falls back or gives up.
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(10);
const GRAPH_PRIORITY: i32 = 0;

pub(crate) struct Root {
    pub(crate) shared: Arc<Shared>,
    pub(crate) commands: Sender<Command>,
}

/// One project root's index. Cheap to clone; the hub keeps the root indexed while any handle
/// lives.
#[derive(Clone)]
pub struct RootHandle {
    root: Arc<Root>,
}

/// The snapshot one query was answered from.
struct Served(Arc<Snapshot>);

impl SnapshotSource for Served {
    fn snapshot(
        &self,
        _context: &QueryContext,
    ) -> Pin<Box<dyn Future<Output = Option<Arc<Snapshot>>> + Send + 'static>> {
        Box::pin(future::ready(Some(Arc::clone(&self.0))))
    }
}

fn timer() -> Timer {
    Arc::new(|duration| {
        Box::pin(async move {
            AsyncTimer::after(duration).await;
        })
    })
}

/// `work`'s output, or [`IntelError::Timeout`] once `deadline` passes.
async fn before<T>(
    deadline: Instant,
    work: impl Future<Output = Result<T, IntelError>>,
) -> Result<T, IntelError> {
    future::or(work, async {
        AsyncTimer::at(deadline).await;
        Err(IntelError::Timeout)
    })
    .await
}

async fn receive<T>(receiver: Receiver<T>, deadline: Instant) -> Result<T, IntelError> {
    before(deadline, async {
        receiver.recv_async().await.map_err(|_| IntelError::Stopped)
    })
    .await
}

fn key(path: &str) -> Result<String, IntelError> {
    normal(Path::new(path)).ok_or_else(|| IntelError::Path {
        path: path.to_owned(),
    })
}

impl RootHandle {
    pub(crate) const fn new(root: Arc<Root>) -> Self {
        Self { root }
    }

    /// The canonical root directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.root.shared.root
    }

    /// `path`'s key in this root, root-relative with forward slashes, or `None` when it lies
    /// outside. A relative `path` is taken as root-relative already.
    #[must_use]
    pub fn key(&self, path: &Path) -> Option<String> {
        relative_to(self.path(), path)
    }

    #[must_use]
    pub fn status(&self) -> Status {
        (**self.root.shared.status.load()).clone()
    }

    /// The last snapshot of the files on disk, without waiting for a crawl or a rebuild. It can lag
    /// the latest change by the debounce.
    #[must_use]
    pub fn snapshot_if_warm(&self) -> Option<Arc<Snapshot>> {
        self.root.shared.published.load_full()
    }

    /// Events for the disk and for `owner`'s overlays, starting with the current status. Holds at
    /// most `capacity` undelivered events; past that the subscriber gets [`crate::Event::Resync`].
    #[must_use]
    pub fn subscribe(
        &self,
        owner: Option<OverlayOwner>,
        encoding: PositionEncoding,
        capacity: usize,
    ) -> Receiver<Sequenced> {
        let (sender, events) = flume::bounded(capacity);
        let _ = self.root.commands.send(Command::Subscribe {
            owner,
            encoding,
            sender,
        });
        events
    }

    /// Rereads `paths` from disk now, as after a write, and answers the index generation that
    /// holds them. Absolute paths outside the root are left alone. The refresh still applies when
    /// the deadline passes first.
    pub async fn refresh(
        &self,
        paths: impl IntoIterator<Item = impl AsRef<Path>>,
        deadline: Instant,
    ) -> Result<u64, IntelError> {
        let paths = paths
            .into_iter()
            .filter_map(|path| relative_to(self.path(), path.as_ref()))
            .collect();
        self.ask(deadline, |reply| Command::Refresh { paths, reply })
            .await
    }

    /// `path` as `owner` sees it, from the index as it stands.
    pub async fn file_view(
        &self,
        path: &str,
        owner: Option<&OverlayOwner>,
        deadline: Instant,
    ) -> Result<Option<FileView>, IntelError> {
        let path = key(path)?;
        let owner = owner.cloned();
        self.ask(deadline, |reply| Command::File { path, owner, reply })
            .await
    }

    pub async fn diagnostics(
        &self,
        path: &str,
        owner: Option<&OverlayOwner>,
        encoding: PositionEncoding,
        deadline: Instant,
    ) -> Result<Option<DiagnosticReport>, IntelError> {
        let view = self.file_view(path, owner, deadline).await?;
        Ok(view.map(|view| query::diagnostics(&view, encoding)))
    }

    /// Every diagnostic a subscriber for `owner` holds, for a fresh subscriber or after
    /// [`crate::Event::Resync`].
    pub async fn diagnostics_state(
        &self,
        owner: Option<&OverlayOwner>,
        encoding: PositionEncoding,
        deadline: Instant,
    ) -> Result<DiagnosticsState, IntelError> {
        let owner = owner.cloned();
        self.ask(deadline, |reply| Command::Diagnostics {
            owner,
            encoding,
            reply,
        })
        .await
    }

    /// A snapshot of `owner`'s view, and whether it lags the index. With [`Freshness::Wait`] it
    /// waits until `deadline` for the crawl and the rebuild to finish.
    pub async fn snapshot(
        &self,
        owner: Option<&OverlayOwner>,
        freshness: Freshness,
        deadline: Instant,
    ) -> Result<(Option<Arc<Snapshot>>, bool), IntelError> {
        let owner = owner.cloned();
        let wait = freshness == Freshness::Wait;
        let reply = self
            .ask(deadline, |reply| Command::Snapshot { owner, wait, reply })
            .await?;
        Ok(match reply.fresh {
            None => (reply.last, false),
            Some(fresh) if wait => match receive(fresh, deadline).await {
                Ok(snapshot) => (Some(snapshot), false),
                Err(_) => (reply.last, true),
            },
            Some(_) => (reply.last, true),
        })
    }

    /// Answers a query from a snapshot of `request.context.owner`'s view. The answer is computed
    /// off the caller's executor, since ranking a large tree takes seconds the first time.
    pub async fn query(
        &self,
        request: Request,
        freshness: Freshness,
        deadline: Instant,
    ) -> Result<Answer, IntelError> {
        let (snapshot, stale) = self
            .snapshot(request.context.owner.as_ref(), freshness, deadline)
            .await?;
        let Some(snapshot) = snapshot else {
            return Ok(Answer {
                response: Err(ProviderError::NotReady),
                generation: 0,
                stale,
                coverage: self.status().coverage,
            });
        };
        let generation = snapshot.generation();
        let coverage = snapshot.coverage();
        let response = smol::unblock(move || {
            let mut router = Router::new(PROVIDER_TIMEOUT, timer());
            router.add(
                GRAPH_PRIORITY,
                Arc::new(GraphProvider::new(Arc::new(Served(snapshot)))),
            );
            future::block_on(router.query(request))
        })
        .await;
        Ok(Answer {
            response,
            generation,
            stale,
            coverage,
        })
    }

    /// Opens or replaces `owner`'s overlay on `path`.
    pub async fn open(
        &self,
        owner: &OverlayOwner,
        path: &str,
        text: String,
        revision: u64,
        deadline: Instant,
    ) -> Result<Ack, IntelError> {
        let path = key(path)?;
        let owner = owner.clone();
        self.ask(deadline, |reply| Command::Open {
            owner,
            path,
            text,
            revision,
            reply,
        })
        .await?
        .map_err(IntelError::from)
    }

    /// Replaces the whole text of an open overlay; `revision` must rise.
    pub async fn change(
        &self,
        owner: &OverlayOwner,
        path: &str,
        text: String,
        revision: u64,
        deadline: Instant,
    ) -> Result<Ack, IntelError> {
        let path = key(path)?;
        let owner = owner.clone();
        self.ask(deadline, |reply| Command::Change {
            owner,
            path,
            text,
            revision,
            reply,
        })
        .await?
        .map_err(IntelError::from)
    }

    pub async fn close(
        &self,
        owner: &OverlayOwner,
        path: &str,
        deadline: Instant,
    ) -> Result<bool, IntelError> {
        let path = key(path)?;
        let owner = owner.clone();
        self.ask(deadline, |reply| Command::Close { owner, path, reply })
            .await
    }

    /// Drops every overlay `owner` holds, as when its connection ends. Does not wait.
    pub fn close_owner(&self, owner: &OverlayOwner) {
        let _ = self.root.commands.send(Command::CloseOwner {
            owner: owner.clone(),
        });
    }

    async fn ask<T>(
        &self,
        deadline: Instant,
        command: impl FnOnce(Sender<T>) -> Command,
    ) -> Result<T, IntelError> {
        let (reply, answer) = flume::bounded(1);
        self.root
            .commands
            .send(command(reply))
            .map_err(|_| IntelError::Stopped)?;
        receive(answer, deadline).await
    }
}
