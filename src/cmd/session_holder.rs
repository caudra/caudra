mod handoff;
mod live;
mod placement;
mod runtime;
mod services;
mod transport;
mod wire;

use std::collections::HashSet;
use std::fs::{self, File, TryLockError};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::ErrorKind;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};
use std::{process, thread};

use caudra_acp::{ActivityChange, FinishDelete};
use caudra_serve::{
    Holders as Busy, HostAction, HostRequest, IdleClose, NativeJoin, NativeServing, StatusFeed,
};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{
    OpenSession, SessionDatabase, migration_lock_pids, session_holder, try_serve_lock,
};
use caudra_storage::{StateDir, atomic_write_permissions};
use color_eyre::Result;
use color_eyre::eyre::{OptionExt, WrapErr, bail, ensure};
use futures_lite::future;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use smol::Async;
use smol::io::{AsyncReadExt, copy};
use uuid::Uuid;

use super::held_terminals::{self, Stop};
use super::restart::{binary_runs, invoked_binary};
use super::serve::told_to;
use placement::Intent;
use wire::{Request, Status, ask};

pub(super) use placement::connect;
pub(super) use runtime::run;

const MAX_ACTIVITY: usize = 8 * 1024 * 1024;
const LEASE_TIMEOUT: Duration = Duration::from_secs(2);
const STOPPED: &str = "Session host stopped. Start the host to continue.";
const LOST: &str = "Session host unavailable. Check its process and use Start host to recover.";
const CHANGING: &str = "Another session host operation is in progress";
pub(super) const MIGRATION_OFFER: &str = "Database migration required.";
const REOPEN: &str = "reopen-after-migration";
const DRAIN_WAIT: Duration = Duration::from_secs(5);
const LOCK_RETRY: Duration = Duration::from_millis(50);
const EXIT_GRACE: Duration = Duration::from_millis(500);

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum State {
    Running,
    Sleeping,
    Stopped,
}

#[derive(Serialize, Deserialize)]
struct Record {
    session: SessionId,
    generation: String,
    state: State,
    cwd: Option<PathBuf>,
}

impl Record {
    fn path(dir: &Path, id: SessionId) -> PathBuf {
        dir.join(format!("{id}.json"))
    }

    fn write(&self, dir: &Path) -> Result<()> {
        Ok(atomic_write_permissions(
            &Self::path(dir, self.session),
            &serde_json::to_vec(self)?,
            0o600,
        )?)
    }

    fn read(dir: &Path, id: SessionId) -> Result<Option<Self>> {
        let bytes = match fs::read(Self::path(dir, id)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let record: Self = serde_json::from_slice(&bytes)?;
        ensure!(
            record.session == id
                && Uuid::parse_str(&record.generation)?.to_string() == record.generation,
            "Invalid session host record"
        );
        Ok(Some(record))
    }

    fn all(dir: &Path) -> Result<Vec<Self>> {
        let mut records = Vec::new();
        if !dir.try_exists()? {
            return Ok(records);
        }
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "json")
                && let Some(id) = path.file_stem().and_then(|s| s.to_str())
                && let Ok(id) = id.parse()
                && let Some(record) = Self::read(dir, id)?
            {
                records.push(record);
            }
        }
        Ok(records)
    }

    fn request(&self, dir: &Path, request: Request) -> Result<(Status, UnixStream)> {
        let (status, stream) = ask(dir, &self.generation, request)?;
        ensure!(
            status.session == Some(self.session),
            "Session host identity changed"
        );
        Ok((status, stream))
    }

    fn describe(&self, dir: &Path) -> Value {
        match self.request(dir, Request::Status) {
            Ok((status, _)) => {
                json!({"session":self.session,"state":self.state,"busy":status.busy,"build":status.build,"version":status.version,"pid":status.pid,"generation":self.generation})
            }
            Err(_) => json!({"session":self.session,"state":"unavailable","busy":false}),
        }
    }

    fn stop(&self, dir: &Path, force: bool) -> Result<()> {
        self.request(
            dir,
            Request::Stop {
                force,
                sleep: false,
            },
        )?;
        Ok(())
    }
}

fn lock_file(dir: &Path, name: &str) -> Result<File> {
    Ok(File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(name))?)
}

fn owner_lock(dir: &Path, session: SessionId) -> Result<Option<File>> {
    let file = lock_file(dir, &format!("{session}.owner"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

fn operation_file(dir: &Path, session: SessionId) -> Result<File> {
    lock_file(dir, &format!("{session}.lock"))
}

fn operation(dir: &Path, session: SessionId) -> Result<File> {
    let file = operation_file(dir, session)?;
    file.try_lock().wrap_err(CHANGING)?;
    Ok(file)
}

fn tree_lock(dir: &Path, path: &Path) -> Result<File> {
    let mut hash = DefaultHasher::new();
    path.hash(&mut hash);
    lock_file(dir, &format!("tree-{:x}.lock", hash.finish()))
}

pub(super) struct Removal {
    _lock: File,
    dir: PathBuf,
}

impl Removal {
    pub(super) fn release(&self, sessions: &[SessionId]) -> Result<Vec<SessionId>, IdleClose> {
        let mut local = Vec::new();
        let mut hosted = Vec::new();
        let mut busy = Busy::default();
        for id in sessions {
            let record = Record::read(&self.dir, *id).map_err(|_| IdleClose::Stopping)?;
            if let Some(record) = record.filter(|record| record.state == State::Running) {
                match record.request(&self.dir, Request::Status) {
                    Ok((status, _)) if !status.busy => hosted.push(record),
                    Ok(_) => busy.working.push(*id),
                    Err(_) => busy.stopping.push(*id),
                }
            } else {
                local.push(*id);
            }
        }
        if !busy.working.is_empty() || !busy.stopping.is_empty() {
            return Err(IdleClose::Busy(busy));
        }
        for record in hosted {
            let _guard = operation(&self.dir, record.session).map_err(|_| IdleClose::Stopping)?;
            if record
                .request(
                    &self.dir,
                    Request::Stop {
                        force: false,
                        sleep: true,
                    },
                )
                .is_err()
            {
                busy.working.push(record.session);
                return Err(IdleClose::Busy(busy));
            }
        }
        Ok(local)
    }
}

#[derive(Clone)]
pub(super) struct Holders {
    dir: PathBuf,
    storage: StateDir,
    enabled: bool,
    feed: StatusFeed,
    watching: Arc<Mutex<HashSet<String>>>,
    draining: Arc<RwLock<bool>>,
}

impl Holders {
    fn admission(&self) -> Result<RwLockReadGuard<'_, bool>> {
        let guard = self
            .draining
            .try_read()
            .map_err(|_| color_eyre::eyre::eyre!(CHANGING))?;
        ensure!(!*guard, "Serve is restarting for a database migration");
        Ok(guard)
    }
    pub(super) fn claim(&self, root: &Path) -> Result<Removal> {
        let lock = tree_lock(
            &self.dir,
            &root.canonicalize().unwrap_or_else(|_| root.to_owned()),
        )?;
        lock.try_lock()?;
        Ok(Removal {
            _lock: lock,
            dir: self.dir.clone(),
        })
    }
    pub(super) fn adopt(
        storage: &StateDir,
        enabled: bool,
        feed: StatusFeed,
    ) -> Result<Option<Self>> {
        let dir = transport::dir(storage);
        if !enabled && !dir.try_exists()? {
            return Ok(None);
        }
        transport::setup(&dir)?;
        let _ = transport::build();
        let holders = Self {
            dir,
            storage: storage.clone(),
            enabled,
            feed,
            watching: Arc::default(),
            draining: Arc::default(),
        };
        if holders.dir.join(REOPEN).try_exists()? {
            drop(SessionDatabase::open(storage)?);
            holders.reopen()?;
        }
        for record in Record::all(&holders.dir)? {
            if record.state == State::Running {
                holders.follow(record.generation);
            }
        }
        holders.take_handoffs()?;
        Ok(Some(holders))
    }

    fn follow(&self, generation: String) {
        let watching = self.watching.clone();
        if !watching
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(generation.clone())
        {
            return;
        }
        let feed = self.feed.clone();
        let dir = self.dir.clone();
        smol::spawn(async move {
            let target = generation.clone();
            let self_dir = dir.clone();
            let connection = smol::unblock(move || ask(&dir, &target, Request::Watch)).await;
            if let Ok((status, stream)) = connection {
                let mut session = status.session;
                let _ = activity(stream, &feed, &mut session).await;
                if let Some(session) = session
                    && Record::read(&self_dir, session)
                        .ok()
                        .flatten()
                        .is_some_and(|record| record.generation == generation)
                {
                    feed.ended(session);
                }
            }
            watching
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&generation);
        })
        .detach();
    }

    pub(super) fn open(&self) -> Result<Vec<OpenSession>> {
        Ok(Record::all(&self.dir)?
            .into_iter()
            .filter(|r| r.state == State::Running)
            .map(|r| OpenSession {
                id: r.session,
                cwd: r.cwd,
            })
            .collect())
    }

    fn channel(
        &self,
        session: Option<SessionId>,
        intent: Intent,
        max_line: usize,
        controller: Option<String>,
    ) -> Result<Option<UnixStream>> {
        let _admission = self.admission()?;
        let request = Request::Chat {
            max_line,
            controller,
        };
        let generation = match session {
            Some(id) if intent == Intent::Observe => Record::read(&self.dir, id)?
                .filter(|record| record.state == State::Running)
                .map(|record| record.generation),
            Some(id) => self.resume(id, intent)?,
            None if self.enabled => Some(transport::launch(&self.dir)?),
            None => None,
        };
        let Some(generation) = generation else {
            return Ok(None);
        };
        let (status, stream) = ask(&self.dir, &generation, request).wrap_err(LOST)?;
        ensure!(session == status.session, "Wrong session host");
        self.follow(generation);
        Ok(Some(stream))
    }

    fn prepare_delete(&self, session: SessionId) -> Result<FinishDelete> {
        let _admission = self.admission()?;
        let guard = operation(&self.dir, session)?;
        let record = Record::read(&self.dir, session)?;
        if let Some(record) = &record
            && record.state == State::Running
        {
            record.request(&self.dir, Request::Status)?;
            record.stop(&self.dir, true)?;
        }
        let path = Record::path(&self.dir, session);
        Ok(Box::new(move || {
            let _guard = guard;
            if record.is_some() {
                fs::remove_file(path).map_err(|error| error.to_string())?;
            }
            Ok(())
        }))
    }

    fn resume(&self, session: SessionId, intent: Intent) -> Result<Option<String>> {
        let guard = operation_file(&self.dir, session)?;
        guard.lock()?;
        if let Some(record) = Record::read(&self.dir, session)? {
            return match record.state {
                State::Stopped if intent == Intent::Recover => bail!(STOPPED),
                State::Running => Ok(Some(record.generation)),
                State::Sleeping | State::Stopped => self.start(session).map(Some),
            };
        }
        if !self.enabled || session_holder(&self.storage, session, LEASE_TIMEOUT)?.is_some() {
            return Ok(None);
        }
        if SessionDatabase::open_read_only_briefly(&self.storage, LEASE_TIMEOUT)?
            .local_session_cwd(session)?
            .is_none()
        {
            return Ok(None);
        }
        self.start(session).map(Some)
    }

    fn start(&self, session: SessionId) -> Result<String> {
        self.load(session, None)
    }

    fn load(&self, session: SessionId, standby: Option<String>) -> Result<String> {
        ensure!(
            owner_lock(&self.dir, session)?.is_some(),
            "A host still owns this session"
        );
        ensure!(
            session_holder(&self.storage, session, LEASE_TIMEOUT)?.is_none(),
            "Another process holds this session"
        );
        let generation = match standby {
            Some(generation) => generation,
            None => transport::launch(&self.dir)?,
        };
        let (status, _) = ask(&self.dir, &generation, Request::Load(session))?;
        ensure!(
            status.session == Some(session),
            "Host did not open the saved session"
        );
        self.follow(generation.clone());
        Ok(generation)
    }

    pub(super) fn native(
        &self,
        session: SessionId,
        controller: &str,
        read_only: bool,
    ) -> Option<NativeJoin> {
        let record = Record::read(&self.dir, session).ok()??;
        let dir = self.dir.clone();
        let controller = controller.to_owned();
        Some(Box::pin(async move {
            let (_, stream) = smol::unblock(move || {
                record.request(
                    &dir,
                    Request::Native {
                        session,
                        controller,
                        read_only,
                    },
                )
            })
            .await
            .map_err(|error| error.to_string())?;
            let serving: NativeServing = Box::new(move |input, mut output| {
                Box::pin(async move {
                    if let Ok(stream) = Async::new(stream) {
                        let _ = future::or(copy(input, &stream), copy(&stream, &mut output)).await;
                    }
                })
            });
            Ok(serving)
        }))
    }

    pub(super) fn controls(&self, request: Option<HostRequest>) -> Result<Value, String> {
        let _admission = self.admission().map_err(|error| error.to_string())?;
        manage(&self.dir, Some(self), request).map_err(|error| error.to_string())
    }

    fn reopen(&self) -> Result<()> {
        let path = self.dir.join(REOPEN);
        let targets: Vec<(SessionId, String)> = serde_json::from_slice(&fs::read(&path)?)?;
        for (id, generation) in targets {
            let _guard = operation(&self.dir, id)?;
            if let Some(record) = Record::read(&self.dir, id)?
                && record.generation == generation
                && record.state == State::Sleeping
                && let Err(error) = self.start(id)
            {
                eprintln!(
                    "Could not reopen {id}: {error:#}. Retry with `caudra serve sessions start {id}`."
                );
            }
        }
        fs::remove_file(path)?;
        Ok(())
    }
}

pub(super) fn prepare_migration(
    storage: &StateDir,
    hosts: Option<&Holders>,
    consent: bool,
) -> Result<()> {
    let mut draining = hosts
        .map(|hosts| {
            hosts
                .draining
                .try_write()
                .map_err(|_| color_eyre::eyre::eyre!(CHANGING))
        })
        .transpose()?;
    ensure!(
        !draining.as_deref().copied().unwrap_or(false),
        "Serve is already restarting"
    );
    let mut targets = Vec::new();
    let mut blockers = Vec::new();
    let mut managed = HashSet::new();
    if let Some(hosts) = hosts {
        for record in Record::all(&hosts.dir)? {
            if record.state != State::Running || owner_lock(&hosts.dir, record.session)?.is_some() {
                continue;
            }
            let id = record.session;
            let (status, _) = record
                .request(&hosts.dir, Request::Status)
                .wrap_err_with(|| format!("Cannot check session host {id}"))?;
            managed.insert(status.pid);
            if status.busy {
                blockers.push(format!("busy session {id} (PID {})", status.pid));
            }
            targets.push(record);
        }
    }
    for pid in remaining_locks(storage, &managed, EXIT_GRACE)? {
        blockers.push(format!("database lock held by PID {pid}"));
    }
    ensure!(
        blockers.is_empty(),
        "Cannot migrate the session database: {}. Finish the work or close these processes first.",
        blockers.join(", ")
    );
    let Some(hosts) = hosts else { return Ok(()) };
    if !targets.is_empty() {
        ensure!(
            consent,
            "{MIGRATION_OFFER} Save and stop {} idle session host(s) and reopen them after the upgrade. To confirm, run `caudra serve restart --migrate`.",
            targets.len()
        );
        let ids: Vec<_> = targets.iter().map(|r| (r.session, &r.generation)).collect();
        atomic_write_permissions(&hosts.dir.join(REOPEN), &serde_json::to_vec(&ids)?, 0o600)?;
        if let Err(error) = drain(hosts, &targets) {
            hosts.reopen()?;
            return Err(error);
        }
    }
    if let Some(gate) = &mut draining {
        **gate = true;
    }
    Ok(())
}

fn remaining_locks(
    storage: &StateDir,
    allowed: &HashSet<u32>,
    grace: Duration,
) -> Result<Vec<u32>> {
    let deadline = Instant::now() + grace;
    loop {
        match migration_lock_pids(storage) {
            Ok(mut pids) => {
                pids.retain(|pid| *pid != process::id() && !allowed.contains(pid));
                if pids.is_empty() || Instant::now() >= deadline {
                    return Ok(pids);
                }
            }
            Err(error) if Instant::now() >= deadline => return Err(error.into()),
            Err(_) => {}
        }
        thread::sleep(LOCK_RETRY);
    }
}

fn drain(hosts: &Holders, targets: &[Record]) -> Result<()> {
    for record in targets {
        let _guard = operation(&hosts.dir, record.session)?;
        record
            .request(
                &hosts.dir,
                Request::Stop {
                    force: false,
                    sleep: true,
                },
            )
            .wrap_err_with(|| format!("Cannot stop session {} for migration", record.session))?;
    }
    let pids = remaining_locks(&hosts.storage, &HashSet::new(), DRAIN_WAIT)?;
    ensure!(
        pids.is_empty(),
        "Cannot migrate the session database. These PIDs still hold it: {pids:?}"
    );
    Ok(())
}

async fn activity(
    stream: UnixStream,
    feed: &StatusFeed,
    session: &mut Option<SessionId>,
) -> Result<()> {
    let sink = told_to(feed);
    let mut stream = Async::new(stream)?;
    loop {
        let mut size = [0; 4];
        stream.read_exact(&mut size).await?;
        let size = u32::from_be_bytes(size) as usize;
        ensure!(size <= MAX_ACTIVITY, "Session activity too large");
        let mut message = vec![0; size];
        stream.read_exact(&mut message).await?;
        let change = serde_json::from_slice(&message)?;
        if let ActivityChange::Doing(activity) = &change {
            *session = Some(activity.session.parse()?);
        }
        sink(change);
    }
}

pub(super) fn offline(storage: &StateDir, request: Option<HostRequest>) -> Result<Value, String> {
    let dir = transport::dir(storage);
    if dir.exists() {
        transport::setup(&dir).map_err(|error| error.to_string())?;
    }
    manage(&dir, None, request).map_err(|error| error.to_string())
}

fn manage(dir: &Path, holders: Option<&Holders>, request: Option<HostRequest>) -> Result<Value> {
    let Some(request) = request else {
        let hosts: Vec<_> = Record::all(dir)?
            .iter()
            .filter(|record| record.state == State::Running)
            .map(|record| record.describe(dir))
            .collect();
        return Ok(
            json!({"enabled":holders.is_some_and(|h| h.enabled),"build":transport::build(),"hosts":hosts}),
        );
    };
    let targets = match (request.session, request.idle) {
        (Some(id), false) => vec![(id, None)],
        (None, true) if !matches!(request.action, HostAction::Start) => Record::all(dir)?
            .into_iter()
            .filter(|r| r.state == State::Running)
            .map(|r| (r.session, Some(r.generation)))
            .collect(),
        _ => bail!("Choose one session or all idle hosts"),
    };
    if !matches!(request.action, HostAction::Stop) {
        ensure!(holders.is_some(), "Start Caudra Serve first");
        binary_runs(&invoked_binary().ok_or_eyre("Cannot find the Caudra executable")?)
            .map_err(color_eyre::Report::msg)?;
    }
    let mut results = Vec::new();
    for (session, expected) in targets {
        let result = change(dir, holders, session, &request, expected.as_deref());
        results.push(match result {
            Ok(()) => json!({"session":session}),
            Err(error) => json!({"session":session,"error":format!("{error:#}")}),
        });
    }
    Ok(json!({"results":results}))
}

fn change(
    dir: &Path,
    holders: Option<&Holders>,
    id: SessionId,
    request: &HostRequest,
    expected: Option<&str>,
) -> Result<()> {
    let action = request.action;
    let _guard = operation(dir, id)?;
    let record = Record::read(dir, id)?;
    let mut standby = None;
    if !matches!(action, HostAction::Start) {
        let mut record = record.ok_or_eyre("No session host")?;
        ensure!(
            expected.is_none_or(|value| record.generation == value),
            "Session host changed"
        );
        if record.state == State::Running {
            if matches!(action, HostAction::Restart) {
                let (status, _) = record.request(dir, Request::Status)?;
                ensure!(request.force || !status.busy, "Session is busy");
                let generation = transport::launch(dir)?;
                let (ready, _) = ask(dir, &generation, Request::Status)?;
                ensure!(
                    ready.session.is_none(),
                    "Replacement session host is already in use"
                );
                standby = Some(generation);
            }
            record.stop(dir, request.force)?;
        } else if matches!(action, HostAction::Stop) {
            record.state = State::Stopped;
            record.write(dir)?;
        } else {
            bail!("Session host is not running");
        }
    }
    if !matches!(action, HostAction::Stop) {
        let holders = holders.ok_or_eyre("Start Caudra Serve first")?;
        holders
            .load(id, standby)
            .wrap_err("Could not load the saved session. Use Start host to retry.")?;
    }
    Ok(())
}

pub(super) fn settle(storage: &StateDir, stop: Stop) {
    if !stop.deliberate() {
        return;
    }
    let dir = transport::dir(storage);
    let Ok(records) = Record::all(&dir) else {
        return;
    };
    let running: Vec<_> = records
        .iter()
        .filter(|r| r.state == State::Running)
        .filter_map(|record| {
            record
                .request(&dir, Request::Status)
                .ok()
                .map(|(status, _)| (record, status.busy))
        })
        .collect();
    if running.is_empty() {
        return;
    }
    let busy = running.iter().filter(|(_, busy)| *busy).count();
    if held_terminals::keep(&format!(
        "Keep {} session hosts running? ({busy} busy, stopping interrupts their work) [Y/n] ",
        running.len()
    )) {
        return;
    }
    let Ok(Some(_lock)) = try_serve_lock(storage) else {
        return;
    };
    for (record, _) in running {
        if let Err(error) = record.stop(&dir, true) {
            tracing::warn!(%error,session=%record.session,"Could not stop the session host");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::transport::new_generation;
    use caudra_serve::{HostAction, HostRequest};
    use caudra_storage::id::SessionId;
    use tempfile::tempdir;

    use super::{Record, State, change, manage, operation, owner_lock};

    fn stop(session: SessionId) -> HostRequest {
        HostRequest {
            action: HostAction::Stop,
            session: Some(session),
            idle: false,
            force: false,
        }
    }

    #[test]
    fn listing_omits_inactive_hosts_but_keeps_unreachable_ones() {
        let dir = tempdir().unwrap();
        let running = SessionId::generate();
        for (session, state) in [
            (SessionId::generate(), State::Sleeping),
            (SessionId::generate(), State::Stopped),
            (running, State::Running),
        ] {
            Record {
                session,
                generation: new_generation(),
                state,
                cwd: None,
            }
            .write(dir.path())
            .unwrap();
        }
        let listed = manage(dir.path(), None, None).unwrap();
        let hosts = listed["hosts"].as_array().unwrap();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0]["session"], running.to_string());
        assert_eq!(hosts[0]["state"], "unavailable");
    }

    #[test]
    fn stopping_a_sleeping_host_survives_reload_without_starting_it() {
        let dir = tempdir().unwrap();
        let session = SessionId::generate();
        let record = Record {
            session,
            generation: new_generation(),
            state: State::Sleeping,
            cwd: None,
        };
        record.write(dir.path()).unwrap();
        let result = manage(dir.path(), None, Some(stop(session))).unwrap();
        assert!(result["results"][0]["error"].is_null());
        assert!(matches!(
            Record::read(dir.path(), session).unwrap().unwrap().state,
            State::Stopped
        ));
    }

    #[test]
    fn stale_bulk_operations_do_not_stop_the_replacement() {
        let dir = tempdir().unwrap();
        let session = SessionId::generate();
        let record = Record {
            session,
            generation: new_generation(),
            state: State::Sleeping,
            cwd: None,
        };
        record.write(dir.path()).unwrap();
        let stale = new_generation();
        assert!(change(dir.path(), None, session, &stop(session), Some(&stale)).is_err());
        assert!(matches!(
            Record::read(dir.path(), session).unwrap().unwrap().state,
            State::Sleeping
        ));
    }

    #[test]
    fn client_operations_and_owner_lifetime_have_independent_locks() {
        let dir = tempdir().unwrap();
        let id = SessionId::generate();
        let client = operation(dir.path(), id).unwrap();
        let owner = owner_lock(dir.path(), id).unwrap().unwrap();
        assert!(operation(dir.path(), id).is_err());
        drop(client);
        assert!(operation(dir.path(), id).is_ok());
        assert!(owner_lock(dir.path(), id).unwrap().is_none());
        drop(owner);
        assert!(owner_lock(dir.path(), id).unwrap().is_some());
    }
}
