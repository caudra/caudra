use std::{future::Future, path::Path, sync::Arc, time::Instant};

use flume::{Receiver, Sender};
use smol::{Timer, future};
use workcell_code_intel::{
    DiagnosticReport, FileView, OverlayOwner, PositionEncoding, ProviderError, Request, Snapshot,
    View, answer, answer_file, query,
};

use crate::{
    error::IntelError,
    model::{Ack, Answer, DiagnosticsState, Freshness, IndexState, Sequenced, Status},
    paths::{normal, relative_to},
    worker::{Command, Shared},
};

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

/// `work`'s output, or [`IntelError::Timeout`] once `deadline` passes.
async fn before<T>(
    deadline: Instant,
    work: impl Future<Output = Result<T, IntelError>>,
) -> Result<T, IntelError> {
    future::or(work, async {
        Timer::at(deadline).await;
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

    /// The snapshot of the files on disk, and whether it lags the index. With [`Freshness::Wait`]
    /// it waits until `deadline` for the crawl and the rebuild to finish.
    pub async fn snapshot(
        &self,
        owner: Option<&OverlayOwner>,
        freshness: Freshness,
        deadline: Instant,
    ) -> Result<(Option<Arc<Snapshot>>, bool), IntelError> {
        let (view, stale) = self.view(owner, freshness, deadline).await?;
        Ok((view.map(|view| Arc::clone(view.disk())), stale))
    }

    /// What `owner` sees: the disk snapshot under its open overlays, and whether the disk part
    /// lags the index. With [`Freshness::Wait`] it waits until `deadline` for the crawl and the
    /// rebuild to finish; a root that failed answers at once.
    pub async fn view(
        &self,
        owner: Option<&OverlayOwner>,
        freshness: Freshness,
        deadline: Instant,
    ) -> Result<(Option<View>, bool), IntelError> {
        let owner = owner.cloned();
        let wait = freshness == Freshness::Wait;
        let reply = self
            .ask(deadline, |reply| Command::View { owner, wait, reply })
            .await?;
        let fresh = match reply.fresh {
            Some(fresh) => receive(fresh, deadline).await.ok(),
            None => None,
        };
        let stale = reply.stale && fresh.is_none();
        let Some(disk) = fresh.or(reply.last) else {
            return Ok((None, stale));
        };
        let generation = if stale {
            disk.generation()
        } else {
            disk.generation().max(reply.generation)
        };
        Ok((Some(View::new(disk, reply.overlays, generation)), stale))
    }

    /// Answers a query from `request.context.owner`'s view, off the caller's executor.
    pub async fn query(
        &self,
        request: Request,
        freshness: Freshness,
        deadline: Instant,
    ) -> Result<Answer, IntelError> {
        let (view, stale) = self
            .view(request.context.owner.as_ref(), freshness, deadline)
            .await?;
        let Some(view) = view else {
            return self.before_first_snapshot(request, stale, deadline).await;
        };
        let generation = view.generation();
        let coverage = view.disk().coverage();
        let revision = request
            .query
            .path()
            .and_then(|path| view.overlay(path))
            .and_then(|overlay| overlay.revision);
        let response = before(deadline, async {
            Ok(smol::unblock(move || answer(&view, &request)).await)
        })
        .await?;
        Ok(Answer {
            response,
            generation,
            revision,
            stale,
            coverage,
        })
    }

    /// A query about one file reads that file as the index holds it, which is current, reading it
    /// from disk first when the crawl has not reached it yet; any other is not ready until the
    /// first snapshot.
    async fn before_first_snapshot(
        &self,
        request: Request,
        stale: bool,
        deadline: Instant,
    ) -> Result<Answer, IntelError> {
        let owner = request.context.owner.as_ref();
        let file = match request.query.path() {
            Some(path) => match self.file_view(path, owner, deadline).await? {
                None if self.status().state == IndexState::Indexing => {
                    self.refresh([path], deadline).await?;
                    self.file_view(path, owner, deadline).await?
                }
                file => file,
            },
            None => None,
        };
        let response = file
            .as_ref()
            .and_then(|file| answer_file(file, None, &request))
            .ok_or(ProviderError::NotReady);
        Ok(Answer {
            stale: stale && response.is_err(),
            response,
            generation: 0,
            revision: file.and_then(|file| file.revision),
            coverage: self.status().coverage,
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
