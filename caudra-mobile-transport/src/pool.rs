//! The HTTP/3 sessions a dialer's sockets share, one per host and port: a
//! socket takes the open one, or waits on the one dial to it under way,
//! and a session closes once it lingered without sockets, or at once
//! without sockets once it is no longer shared.

use std::collections::HashMap;
use std::io;
use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use caudra_h3::Session;
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared, WeakShared};
use tokio::sync::watch;
use tokio::time;
use tokio_util::sync::CancellationToken;

use crate::socket::Failure;

/// A dial to an origin that the sockets waiting on it share.
pub(crate) type Dial = BoxFuture<'static, Result<Arc<Pooled>, Failure>>;

/// Where a session's sockets go.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Origin {
    host: String,
    port: u16,
}

impl Origin {
    pub(crate) fn new(host: &str, port: u16) -> Self {
        Self {
            host: host.to_ascii_lowercase(),
            port,
        }
    }
}

/// How many sockets hold a session, and whether later ones may take it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Held {
    users: usize,
    shared: bool,
}

/// A session, whether it runs past the relay, and who holds it.
pub(crate) struct Pooled {
    origin: Origin,
    session: Session,
    direct: bool,
    held: watch::Sender<Held>,
}

impl Pooled {
    pub(crate) fn session(&self) -> &Session {
        &self.session
    }

    fn shared(&self) -> bool {
        self.held.borrow().shared
    }

    fn unshare(&self) {
        self.held
            .send_if_modified(|held| mem::replace(&mut held.shared, false));
    }
}

/// One socket's hold on a session.
pub(crate) struct Lease(Arc<Pooled>);

impl Lease {
    fn new(pooled: &Arc<Pooled>) -> Self {
        pooled.held.send_modify(|held| held.users += 1);
        Self(Arc::clone(pooled))
    }

    pub(crate) fn session(&self) -> &Session {
        &self.0.session
    }

    /// Whether the session runs past the relay, to a candidate a punch
    /// preferred.
    pub(crate) fn direct(&self) -> bool {
        self.0.direct
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.held.send_modify(|held| held.users -= 1);
    }
}

/// What a socket to an origin takes: a hold on its open session, or a
/// wait on the dial under way to it.
pub(crate) enum Taken<'pool> {
    Leased(Lease),
    Dialing(Waiting<'pool>),
}

/// One socket's wait on a dial. The dial's entry goes with the last
/// socket that waits on it.
pub(crate) struct Waiting<'pool> {
    pool: &'pool Pool,
    origin: Origin,
    id: u64,
    pub(crate) dial: Shared<Dial>,
    /// Cancelled once the network changed under the dial, whose handshake
    /// cannot move to the new path.
    pub(crate) forgotten: CancellationToken,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut entries = self.pool.entries();
        if let Some(Entry::Dialing { id, waiters, .. }) = entries.origins.get_mut(&self.origin)
            && *id == self.id
        {
            *waiters -= 1;
            if *waiters == 0 {
                entries.origins.remove(&self.origin);
            }
        }
    }
}

enum Entry {
    Open(Arc<Pooled>),
    /// A dial that lasts while a socket waits on it.
    Dialing {
        id: u64,
        dial: WeakShared<Dial>,
        forgotten: CancellationToken,
        /// The sockets waiting on it, counted under the pool's lock.
        waiters: usize,
    },
}

impl Entry {
    /// Keeps later sockets off the session, or calls off the dial, which
    /// then gives way to a new one.
    fn renew(self) {
        match self {
            Self::Open(pooled) => pooled.unshare(),
            Self::Dialing { forgotten, .. } => forgotten.cancel(),
        }
    }
}

#[derive(Default)]
struct Entries {
    origins: HashMap<Origin, Entry>,
    dials: u64,
    /// How many times the endpoint moved to a new socket.
    moves: u64,
}

impl Entries {
    fn dialing(&self, origin: &Origin, id: u64) -> bool {
        matches!(
            self.origins.get(origin),
            Some(Entry::Dialing { id: dialing, .. }) if *dialing == id
        )
    }
}

#[derive(Default)]
pub(crate) struct Pool(Mutex<Entries>);

impl Pool {
    fn entries(&self) -> MutexGuard<'_, Entries> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A hold on the open session to `origin`, else a wait on the dial
    /// under way to it, else on the one `dial` starts, given its id, for
    /// later sockets to share too.
    pub(crate) fn take(&self, origin: &Origin, dial: impl FnOnce(u64) -> Dial) -> Taken<'_> {
        let mut entries = self.entries();
        let waiting = |id, dial, forgotten| {
            Taken::Dialing(Waiting {
                pool: self,
                origin: origin.clone(),
                id,
                dial,
                forgotten,
            })
        };
        match entries.origins.get_mut(origin) {
            Some(Entry::Open(pooled)) if pooled.session.is_open() => {
                return Taken::Leased(Lease::new(pooled));
            }
            Some(Entry::Dialing {
                id,
                dial,
                forgotten,
                waiters,
            }) => {
                if let Some(dial) = dial.upgrade() {
                    *waiters += 1;
                    return waiting(*id, dial, forgotten.clone());
                }
            }
            Some(Entry::Open(_)) | None => {}
        }
        entries.dials += 1;
        let id = entries.dials;
        let shared = dial(id).shared();
        let forgotten = CancellationToken::new();
        if let Some(weak) = shared.downgrade() {
            let replaced = entries.origins.insert(
                origin.clone(),
                Entry::Dialing {
                    id,
                    dial: weak,
                    forgotten: forgotten.clone(),
                    waiters: 1,
                },
            );
            if let Some(Entry::Open(pooled)) = replaced {
                pooled.unshare();
            }
        }
        waiting(id, shared, forgotten)
    }

    /// The session dial `id` to `origin` started, `direct` past the relay,
    /// shared with later sockets unless the dial was forgotten first. It
    /// closes once it went `linger` without a hold while shared, or at once
    /// without one once not.
    pub(crate) fn open(
        self: &Arc<Self>,
        origin: Origin,
        id: u64,
        (session, direct): (Session, bool),
        linger: Duration,
    ) -> Arc<Pooled> {
        let mut entries = self.entries();
        let shared = entries.dialing(&origin, id);
        let pooled = Arc::new(Pooled {
            origin: origin.clone(),
            session,
            direct,
            held: watch::Sender::new(Held { users: 0, shared }),
        });
        if shared {
            entries
                .origins
                .insert(origin, Entry::Open(Arc::clone(&pooled)));
        }
        tokio::spawn(tend(Arc::downgrade(self), Arc::clone(&pooled), linger));
        pooled
    }

    /// The open session sockets to `origin` share.
    #[cfg(test)]
    pub(crate) fn shared(&self, origin: &Origin) -> Option<Arc<Pooled>> {
        match self.entries().origins.get(origin) {
            Some(Entry::Open(pooled)) => Some(Arc::clone(pooled)),
            Some(Entry::Dialing { .. }) | None => None,
        }
    }

    /// Whether a dial to `origin` is under way for later sockets to share.
    #[cfg(test)]
    fn is_dialing(&self, origin: &Origin) -> bool {
        matches!(
            self.entries().origins.get(origin),
            Some(Entry::Dialing { .. })
        )
    }

    /// Forgets dial `id` to `origin`, which failed.
    pub(crate) fn failed(&self, origin: &Origin, id: u64) {
        let mut entries = self.entries();
        if entries.dialing(origin, id) {
            entries.origins.remove(origin);
        }
    }

    /// A hold on `pooled`, the session a dial gave, while it is shared.
    pub(crate) fn hold(&self, pooled: &Arc<Pooled>) -> Option<Lease> {
        let _entries = self.entries();
        (pooled.shared() && pooled.session.is_open()).then(|| Lease::new(pooled))
    }

    /// Keeps later sockets off the session `lease` holds.
    pub(crate) fn forget(&self, lease: &Lease) {
        unshare(&mut self.entries(), &lease.0);
    }

    /// Runs `rebind`, and once it moved the endpoint to a new socket, keeps
    /// later sockets off every session there is and calls off every dial,
    /// whose handshake cannot move. No socket takes a session or a dial in
    /// between, and one that fails leaves them all.
    pub(crate) fn moved(&self, rebind: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let mut entries = self.entries();
        rebind()?;
        entries.moves += 1;
        for (_, entry) in entries.origins.drain() {
            entry.renew();
        }
        Ok(())
    }

    /// How many times [`Self::moved`] moved the endpoint.
    pub(crate) fn moves(&self) -> u64 {
        self.entries().moves
    }

    /// Makes `session`, dialed past the relay, the one later sockets to
    /// `origin` share, in place of the session or dial there, which then
    /// takes no later socket, unless the endpoint moved since `moves`, when
    /// it closes `session`. `chosen` runs first under the same lock, so no
    /// socket takes the session before it ran. It closes once it went
    /// `linger` without a hold. Whether it took `session`.
    pub(crate) fn adopt(
        self: &Arc<Self>,
        origin: Origin,
        session: Session,
        moves: u64,
        linger: Duration,
        chosen: impl FnOnce(),
    ) -> bool {
        let mut entries = self.entries();
        if entries.moves != moves {
            session.close();
            return false;
        }
        chosen();
        let pooled = Arc::new(Pooled {
            origin: origin.clone(),
            session,
            direct: true,
            held: watch::Sender::new(Held {
                users: 0,
                shared: true,
            }),
        });
        if let Some(replaced) = entries
            .origins
            .insert(origin, Entry::Open(Arc::clone(&pooled)))
        {
            replaced.renew();
        }
        tokio::spawn(tend(Arc::downgrade(self), pooled, linger));
        true
    }

    /// Keeps later sockets to `origin` off its session, and calls off the
    /// dial under way to it, so the next socket there dials anew.
    pub(crate) fn renew(&self, origin: &Origin) {
        if let Some(entry) = self.entries().origins.remove(origin) {
            entry.renew();
        }
    }

    /// Whether `pooled` has no holds, and takes no more if so. Holds are
    /// taken under the same lock, so none can come between the two.
    fn retire(&self, pooled: &Arc<Pooled>) -> bool {
        let mut entries = self.entries();
        if pooled.held.borrow().users > 0 {
            return false;
        }
        unshare(&mut entries, pooled);
        true
    }
}

fn unshare(entries: &mut Entries, pooled: &Arc<Pooled>) {
    pooled.unshare();
    if matches!(
        entries.origins.get(&pooled.origin),
        Some(Entry::Open(shared)) if Arc::ptr_eq(shared, pooled)
    ) {
        entries.origins.remove(&pooled.origin);
    }
}

/// Closes `pooled` once it is unused, and leaves it once its connection
/// ended.
async fn tend(pool: Weak<Pool>, pooled: Arc<Pooled>, linger: Duration) {
    let mut held = pooled.held.subscribe();
    loop {
        tokio::select! {
            _ = pooled.session.connection().closed() => break,
            () = unused(&mut held, linger) => {
                if retired(&pool, &pooled) {
                    break;
                }
            }
        }
    }
    if let Some(pool) = pool.upgrade() {
        unshare(&mut pool.entries(), &pooled);
    }
    pooled.session.close();
}

/// Whether `pooled`, once found unused, still has no holds, and so takes
/// no more: a socket may have taken it in between, and it may have stopped
/// being shared since, which keeps it from later sockets alone. Without
/// the pool, no socket takes it.
pub(crate) fn retired(pool: &Weak<Pool>, pooled: &Arc<Pooled>) -> bool {
    match pool.upgrade() {
        Some(pool) => pool.retire(pooled),
        None => pooled.held.borrow().users == 0,
    }
}

/// Resolves once `held` shows no holds: at once if no longer shared, else
/// once that lasted `linger` past its last change, however quickly a hold
/// came and went.
async fn unused(held: &mut watch::Receiver<Held>, linger: Duration) {
    loop {
        let Held { users, shared } = held.borrow_and_update().clone();
        let changed = held.changed();
        let unchanged = match (users, shared) {
            (0, false) => return,
            (0, true) => time::timeout(linger, changed).await.is_err(),
            _ => changed.await.is_err(),
        };
        if unchanged {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future;
    use std::io;
    use std::time::Duration;

    use futures_util::FutureExt;
    use tokio::sync::watch;
    use tokio::time::{self, Instant};

    use super::{Dial, Held, Origin, Pool, Taken, Waiting, unused};

    const LINGER: Duration = Duration::from_secs(10);
    const HOST: &str = "localhost";
    const PORT: u16 = 443;
    const NO_SOCKET: &str = "no socket";

    fn held(users: usize) -> Held {
        Held {
            users,
            shared: true,
        }
    }

    fn never() -> Dial {
        future::pending().boxed()
    }

    /// A wait on the dial to `origin`, and whether it started one.
    fn wait<'pool>(pool: &'pool Pool, origin: &Origin) -> (Waiting<'pool>, bool) {
        let mut dialed = false;
        let taken = pool.take(origin, |_| {
            dialed = true;
            never()
        });
        match taken {
            Taken::Dialing(waiting) => (waiting, dialed),
            Taken::Leased(_) => panic!("no session is open"),
        }
    }

    #[test]
    fn a_dial_its_last_socket_stopped_waiting_on_is_forgotten() {
        let pool = Pool::default();
        let origin = Origin::new(HOST, PORT);
        let (waiting, _) = wait(&pool, &origin);

        drop(waiting);

        assert!(!pool.is_dialing(&origin));
    }

    #[test]
    fn a_dial_outlives_a_socket_that_stopped_waiting_while_another_waits() {
        let pool = Pool::default();
        let origin = Origin::new(HOST, PORT);
        let (first, _) = wait(&pool, &origin);
        let (_second, _) = wait(&pool, &origin);

        drop(first);

        let (_third, dialed) = wait(&pool, &origin);
        assert!(!dialed);
    }

    /// Sockets that stop waiting at once each still hold the dial as the
    /// other leaves, which `_held` stands in for: the last to leave still
    /// forgets the dial.
    #[test]
    fn a_dial_its_sockets_stopped_waiting_on_at_once_is_forgotten() {
        let pool = Pool::default();
        let origin = Origin::new(HOST, PORT);
        let (first, _) = wait(&pool, &origin);
        let (second, _) = wait(&pool, &origin);
        let _held = first.dial.clone();

        drop(first);
        drop(second);

        assert!(!pool.is_dialing(&origin));
    }

    #[test]
    fn a_move_that_failed_leaves_the_dials_and_one_that_moved_calls_them_off() {
        let pool = Pool::default();
        let origin = Origin::new(HOST, PORT);
        let (waiting, _) = wait(&pool, &origin);

        let failed = pool.moved(|| Err(io::Error::other(NO_SOCKET)));

        assert_eq!(failed.unwrap_err().to_string(), NO_SOCKET);
        assert!(!waiting.forgotten.is_cancelled());
        assert!(pool.is_dialing(&origin));

        pool.moved(|| Ok(())).unwrap();

        assert!(waiting.forgotten.is_cancelled());
        assert!(!pool.is_dialing(&origin));
    }

    /// A hold taken and given back before the linger was looked at still
    /// leaves a whole linger from when it was given back.
    #[tokio::test(start_paused = true)]
    async fn a_session_lingers_from_its_last_release() {
        let (holds, mut watched) = watch::channel(held(0));
        let lingering = tokio::spawn(async move {
            unused(&mut watched, LINGER).await;
            Instant::now()
        });
        time::sleep(LINGER / 2).await;

        holds.send_replace(held(1));
        holds.send_replace(held(0));
        let released = Instant::now();

        assert!(lingering.await.unwrap() - released >= LINGER);
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_no_longer_shared_goes_once_unheld() {
        let (holds, mut watched) = watch::channel(held(1));
        let lingering = tokio::spawn(async move {
            unused(&mut watched, LINGER).await;
            Instant::now()
        });
        time::sleep(LINGER / 2).await;

        holds.send_replace(Held {
            users: 0,
            shared: false,
        });
        let released = Instant::now();

        assert_eq!(lingering.await.unwrap(), released);
    }
}
