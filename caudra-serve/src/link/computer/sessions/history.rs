use std::sync::Arc;
use std::time::Duration;

use caudra_link::control::{ComputerBinding, read_json, write_json};
use caudra_link::{Channel, LinkError, Result};
use caudra_storage::StateDir;
use caudra_storage::computer_history::{self, Apply, Binding, Item, MAX_SNAPSHOT_BYTES, Snapshot};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::SessionDatabase;
use futures_lite::io::AsyncWriteExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::time::{sleep, timeout};

use super::{ComputerPermit, EXCHANGE, MAX_FRAME, Request, denied, now_ms, open};
use crate::link::blocking;

const INTERVAL: Duration = Duration::from_secs(10);
const NEXT: Duration = Duration::from_millis(250);
const MAX_TRANSFER: usize = MAX_SNAPSHOT_BYTES + MAX_FRAME;

/// Which session the guest offers: the first unsaved one after another, or one it is asked for.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Pick {
    After(Option<SessionId>),
    Only(SessionId),
}

impl Pick {
    fn allows(self, id: SessionId) -> bool {
        match self {
            Self::After(after) => Some(id) > after,
            Self::Only(only) => id == only,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::link::computer) enum Synced {
    Unchanged,
    Updated,
    /// The computer still holds messages its archive lacks.
    Behind,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Prefix {
    revision: u64,
    generation: u64,
    items: usize,
    digest: [u8; 32],
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Fetch {
    Skip,
    /// The owner deleted the archive, so the session stays inside the computer.
    Forget,
    Read {
        prefix: Option<Prefix>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Transfer {
    append: bool,
    snapshot: Snapshot,
}

pub(in crate::link::computer) fn scope(binding: &ComputerBinding) -> Binding {
    Binding {
        hub: binding.hub,
        host: binding.host,
        computer: binding.computer,
        enrollment: binding.revision,
    }
}

fn digest(items: &[Item]) -> Result<[u8; 32]> {
    Ok(Sha256::digest(serde_json::to_vec(items)?).into())
}

impl Prefix {
    fn new(snapshot: &Snapshot) -> Result<Self> {
        Ok(Self {
            revision: snapshot.revision,
            generation: snapshot.generation,
            items: snapshot.items.len(),
            digest: digest(&snapshot.items)?,
        })
    }

    #[cfg(any(target_os = "linux", test))]
    fn matches(&self, snapshot: &Snapshot) -> Result<bool> {
        Ok(self.generation == snapshot.generation
            && self.revision.checked_add(1) == Some(snapshot.revision)
            && self.items <= snapshot.items.len()
            && self.digest == digest(&snapshot.items[..self.items])?)
    }
}

#[cfg(any(target_os = "linux", test))]
pub(super) async fn send(
    channel: &mut Channel,
    state: StateDir,
    binding: Binding,
    pick: Pick,
) -> Result<()> {
    let guest = state.clone();
    let owner = binding.clone();
    let next = blocking(move || {
        let Some(db) = SessionDatabase::open_existing_state(&guest).map_err(|_| denied())? else {
            return Ok::<_, LinkError>(None);
        };
        match pick {
            Pick::After(after) => computer_history::pending(&db, &owner, after)
                .map(|pending| pending.into_iter().next()),
            Pick::Only(id) => {
                computer_history::is_pending(&db, &owner, id).map(|pending| pending.then_some(id))
            }
        }
        .map_err(|_| denied())
    })
    .await??;
    write_json(channel, &next, MAX_FRAME).await?;
    let Some(id) = next else { return Ok(()) };
    let prefix = match read_json(channel, MAX_FRAME).await? {
        Fetch::Skip => return Ok(()),
        Fetch::Forget => {
            blocking(move || {
                let db = SessionDatabase::open_existing_state(&state)
                    .map_err(|_| denied())?
                    .ok_or_else(denied)?;
                computer_history::withdraw(&db, &binding, id).map_err(|_| denied())
            })
            .await??;
            return write_json(channel, &(), MAX_FRAME).await;
        }
        Fetch::Read { prefix } => prefix,
    };
    let guest = state.clone();
    let owner = binding.clone();
    let transfer = blocking(move || {
        let db = SessionDatabase::open_read_only(&guest).map_err(|_| denied())?;
        let mut snapshot = computer_history::snapshot(&db, &owner, id)
            .map_err(|_| denied())?
            .ok_or_else(denied)?;
        let mut append = false;
        if let Some(prefix) = prefix
            && prefix.matches(&snapshot)?
        {
            snapshot.items.drain(..prefix.items);
            append = true;
        }
        Ok::<_, LinkError>(Transfer { append, snapshot })
    })
    .await??;
    write_json(channel, &transfer, MAX_TRANSFER).await?;
    if read_json::<Apply>(channel, MAX_FRAME).await? == Apply::Ack {
        blocking(move || {
            let db = SessionDatabase::open_existing_state(&state)
                .map_err(|_| denied())?
                .ok_or_else(denied)?;
            computer_history::acknowledge(&db, &binding, &transfer.snapshot).map_err(|_| denied())
        })
        .await??;
    }
    write_json(channel, &(), MAX_FRAME).await
}

async fn receive(
    channel: &mut Channel,
    state: &StateDir,
    permit: &Arc<ComputerPermit>,
    pick: Pick,
    offered: &mut Option<SessionId>,
) -> Result<Synced> {
    let next: Option<SessionId> = read_json(channel, MAX_FRAME).await?;
    if next.is_some_and(|id| !pick.allows(id)) {
        return Err(denied());
    }
    *offered = next;
    let Some(id) = next else {
        return Ok(Synced::Unchanged);
    };
    let binding = scope(permit.check(now_ms())?);
    let storage = state.clone();
    let owner = binding.clone();
    let (fetch, previous) = blocking(move || {
        let db = SessionDatabase::open_read_only(&storage).map_err(|_| denied())?;
        if !computer_history::authorized(&db, &owner, id).map_err(|_| denied())? {
            let deleted = computer_history::deleted(&db, &owner, id).map_err(|_| denied())?;
            let answer = if deleted { Fetch::Forget } else { Fetch::Skip };
            return Ok::<_, LinkError>((answer, None));
        }
        let previous = computer_history::archive(&db, &owner, id)
            .map_err(|_| denied())?
            .map(|archive| archive.snapshot);
        let prefix = previous.as_ref().map(Prefix::new).transpose()?;
        Ok((Fetch::Read { prefix }, previous))
    })
    .await??;
    permit.check(now_ms())?;
    write_json(channel, &fetch, MAX_FRAME).await?;
    match fetch {
        Fetch::Skip => return Ok(Synced::Unchanged),
        Fetch::Forget => {
            read_json::<()>(channel, MAX_FRAME).await?;
            return Ok(Synced::Unchanged);
        }
        Fetch::Read { .. } => (),
    }
    let Transfer {
        append,
        mut snapshot,
    } = read_json(channel, MAX_TRANSFER).await?;
    if snapshot.binding != binding || snapshot.session != id {
        return Err(denied());
    }
    let base = if append {
        let mut prior = previous.ok_or_else(denied)?;
        if prior.generation != snapshot.generation
            || prior.revision.checked_add(1) != Some(snapshot.revision)
        {
            return Err(denied());
        }
        prior.items.append(&mut snapshot.items);
        snapshot.items = prior.items;
        None
    } else {
        Some(previous.map_or(0, |prior| prior.revision))
    };
    let storage = state.clone();
    let active = Arc::clone(permit);
    let result = blocking(move || {
        let mut db = SessionDatabase::open_state(&storage).map_err(|_| denied())?;
        active.check(now_ms())?;
        computer_history::apply(&mut db, &binding, &snapshot, base).map_err(|_| denied())
    })
    .await??;
    write_json(channel, &result, MAX_FRAME).await?;
    read_json::<()>(channel, MAX_FRAME).await?;
    Ok(match result {
        Apply::Ack => Synced::Updated,
        Apply::Deleted => Synced::Unchanged,
        Apply::Resnapshot { .. } => Synced::Behind,
    })
}

async fn exchange(
    state: &StateDir,
    permit: &Arc<ComputerPermit>,
    pick: Pick,
    offered: &mut Option<SessionId>,
) -> Result<Synced> {
    let binding = permit.check(now_ms())?;
    let link = &permit.connection()?.link;
    let mut channel = open(link, binding, &Request::History { pick }).await?;
    match receive(&mut channel, state, permit, pick, offered).await {
        Ok(synced) => {
            channel.close().await?;
            Ok(synced)
        }
        Err(error) => {
            let _ = channel.abort(error.close_code());
            Err(error)
        }
    }
}

/// Archives the first unsaved session past `after`. Once the computer has none at all, every
/// archive of it is complete.
pub(in crate::link::computer) async fn sync_one(
    state: &StateDir,
    permit: &Arc<ComputerPermit>,
    after: &mut Option<SessionId>,
) -> Result<Synced> {
    let _archiving = permit.archiving().await;
    let first = after.is_none();
    let synced = exchange(state, permit, Pick::After(*after), after).await?;
    if !first || after.is_some() {
        return Ok(synced);
    }
    let state = state.clone();
    let binding = scope(permit.binding());
    let completed = blocking(move || {
        let Some(db) = SessionDatabase::open_existing_state(&state).map_err(|_| denied())? else {
            return Ok(false);
        };
        let behind = computer_history::any_incomplete(&db, &binding).map_err(|_| denied())?;
        if behind {
            computer_history::mark_complete(&db, &binding).map_err(|_| denied())?;
        }
        Ok::<_, LinkError>(behind)
    })
    .await??;
    Ok(if completed { Synced::Updated } else { synced })
}

/// Archives what the computer saved of `session` and the hub does not hold yet.
#[cfg(caudra_computers)]
pub(super) async fn sync_session(
    state: &StateDir,
    permit: &Arc<ComputerPermit>,
    session: SessionId,
) -> Result<()> {
    let _archiving = permit.archiving().await;
    let synced = timeout(
        EXCHANGE,
        exchange(state, permit, Pick::Only(session), &mut None),
    )
    .await
    .map_err(|_| LinkError::Timeout)??;
    if synced == Synced::Behind {
        return Err(denied());
    }
    Ok(())
}

pub(in crate::link::computer) async fn replicate(
    state: &StateDir,
    permit: &Arc<ComputerPermit>,
    changed: impl Fn(),
) -> Result<()> {
    let mut after = None;
    loop {
        let result = timeout(EXCHANGE, sync_one(state, permit, &mut after)).await;
        match result {
            Ok(Ok(Synced::Updated)) => changed(),
            Ok(Ok(_)) => (),
            _ => tracing::debug!("computer history sync interrupted"),
        }
        sleep(if after.is_some() && matches!(result, Ok(Ok(_))) {
            NEXT
        } else {
            INTERVAL
        })
        .await;
    }
}

#[cfg(test)]
pub(in crate::link::computer) mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use caudra_providers::{ContentBlock, HistoryItem, Message, Role, expand_message};
    use caudra_storage::StateDir;
    use caudra_storage::computer_history::{
        Retention, archive, authorize_archive, delete, mark_incomplete, pending, retention,
        snapshot,
    };
    use caudra_storage::sessions::{Session, SessionDatabase};
    use serde_json::Value;

    use super::{ComputerPermit, Prefix, Synced, now_ms, scope, sync_one};

    const MODEL: &str = "fixture";
    const DIRECTORY: &str = "/guest/workspace";
    const QUESTION: &str = "question";
    const ANSWER: &str = "answer";
    type TestSession = Session<HistoryItem, Value, Value>;

    pub(in crate::link::computer) async fn exchange(
        permit: &Arc<ComputerPermit>,
        guest: &Path,
        hub: &Path,
    ) {
        let binding = scope(permit.check(now_ms()).unwrap());
        let local = StateDir::from_path(guest.join("sessions"));
        let remote = StateDir::from_path(hub.to_path_buf());
        let mut writer = SessionDatabase::open_state(&local).unwrap();
        let reader = SessionDatabase::open_state(&remote).unwrap();
        let private = TestSession::new(MODEL, DIRECTORY);
        writer
            .create_computer_session(&private, &binding, Retention::GuestOnly)
            .unwrap();
        let mut after = None;
        assert_eq!(
            sync_one(&remote, permit, &mut after).await.unwrap(),
            Synced::Unchanged
        );
        assert!(after.is_none());
        let mut session = TestSession::new(MODEL, DIRECTORY);
        let id = session.id;
        let cursor = writer
            .create_computer_session(&session, &binding, Retention::Hub)
            .unwrap();
        let question = expand_message(&Message::user(QUESTION.into()), None)
            .pop()
            .unwrap();
        let first = question.id;
        session.push_message(question);
        writer.save(&session, Some(&cursor)).unwrap();
        assert_eq!(
            sync_one(&remote, permit, &mut after).await.unwrap(),
            Synced::Unchanged
        );
        assert_eq!(after, Some(id));
        assert!(archive(&reader, &binding, id).unwrap().is_none());
        assert_eq!(pending(&writer, &binding, None).unwrap(), [id]);
        authorize_archive(&reader, &binding, id, Retention::Hub).unwrap();
        let read = || archive(&reader, &binding, id).unwrap().unwrap().snapshot;
        assert_eq!(
            sync_one(&remote, permit, &mut None).await.unwrap(),
            Synced::Updated
        );
        assert_eq!(read().items.len(), 1);
        assert!(reader.session_title(id).unwrap().is_none());
        assert!(pending(&writer, &binding, None).unwrap().is_empty());
        let answer = Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: ANSWER.into(),
            }],
            ..Message::default()
        };
        session.push_message(expand_message(&answer, Some(first)).pop().unwrap());
        writer.save(&session, None).unwrap();
        let saved = snapshot(&writer, &binding, id).unwrap().unwrap();
        let prefix = Prefix::new(&read()).unwrap();
        assert!(prefix.matches(&saved).unwrap());
        assert_eq!(
            sync_one(&remote, permit, &mut None).await.unwrap(),
            Synced::Updated
        );
        assert!(read() == saved);
        session.meta.rewrite_generation += 1;
        session.replace_messages(expand_message(&Message::user(ANSWER.into()), None));
        writer.save(&session, None).unwrap();
        writer.set_pinned(id, true).unwrap();
        assert_eq!(
            sync_one(&remote, permit, &mut None).await.unwrap(),
            Synced::Updated
        );
        assert_eq!(read().items.len(), 1);
        assert!(read().pinned);
        mark_incomplete(&reader, &binding, id).unwrap();
        assert_eq!(
            sync_one(&remote, permit, &mut None).await.unwrap(),
            Synced::Updated
        );
        assert!(!archive(&reader, &binding, id).unwrap().unwrap().incomplete);
        assert_eq!(
            sync_one(&remote, permit, &mut None).await.unwrap(),
            Synced::Unchanged
        );
        delete(&reader, &binding, id).unwrap();
        writer.set_pinned(id, false).unwrap();
        assert_eq!(
            sync_one(&remote, permit, &mut None).await.unwrap(),
            Synced::Unchanged
        );
        assert!(archive(&reader, &binding, id).unwrap().is_none());
        assert!(pending(&writer, &binding, None).unwrap().is_empty());
        assert_eq!(
            retention(&writer, &binding, id).unwrap(),
            Some(Retention::GuestOnly)
        );
    }
}
