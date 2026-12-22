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
    Read { prefix: Option<Prefix> },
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
    after: Option<SessionId>,
) -> Result<()> {
    let guest = state.clone();
    let owner = binding.clone();
    let next = blocking(move || {
        let Some(db) = SessionDatabase::open_existing_state(&guest).map_err(|_| denied())? else {
            return Ok::<_, LinkError>(None);
        };
        Ok(computer_history::pending(&db, &owner, after)
            .map_err(|_| denied())?
            .into_iter()
            .next())
    })
    .await??;
    write_json(channel, &next, MAX_FRAME).await?;
    let Some(id) = next else { return Ok(()) };
    let Fetch::Read { prefix } = read_json(channel, MAX_FRAME).await? else {
        return Ok(());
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
    after: &mut Option<SessionId>,
) -> Result<bool> {
    let next: Option<SessionId> = read_json(channel, MAX_FRAME).await?;
    if next.is_some() && next <= *after {
        return Err(denied());
    }
    *after = next;
    let Some(id) = next else { return Ok(false) };
    let binding = scope(permit.check(now_ms())?);
    let storage = state.clone();
    let owner = binding.clone();
    let (fetch, previous) = blocking(move || {
        let db = SessionDatabase::open_read_only(&storage).map_err(|_| denied())?;
        if !computer_history::authorized(&db, &owner, id).map_err(|_| denied())? {
            return Ok::<_, LinkError>((Fetch::Skip, None));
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
    if matches!(fetch, Fetch::Skip) {
        return Ok(false);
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
    Ok(result == Apply::Ack)
}

pub(in crate::link::computer) async fn sync_one(
    state: &StateDir,
    permit: &Arc<ComputerPermit>,
    after: &mut Option<SessionId>,
) -> Result<bool> {
    let binding = permit.check(now_ms())?;
    let mut channel = open(
        &permit.connection()?.link,
        binding,
        &Request::History { after: *after },
    )
    .await?;
    match receive(&mut channel, state, permit, after).await {
        Ok(updated) => {
            channel.close().await?;
            Ok(updated)
        }
        Err(error) => {
            let _ = channel.abort(error.close_code());
            Err(error)
        }
    }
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
            Ok(Ok(true)) => changed(),
            Ok(Ok(false)) => (),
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
        Retention, archive, authorize_archive, delete, pending, snapshot,
    };
    use caudra_storage::sessions::{Session, SessionDatabase};
    use serde_json::Value;

    use super::{ComputerPermit, Prefix, now_ms, scope, sync_one};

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
        assert!(!sync_one(&remote, permit, &mut after).await.unwrap());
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
        assert!(!sync_one(&remote, permit, &mut after).await.unwrap());
        assert_eq!(after, Some(id));
        assert!(archive(&reader, &binding, id).unwrap().is_none());
        assert_eq!(pending(&writer, &binding, None).unwrap(), [id]);
        authorize_archive(&reader, &binding, id, Retention::Hub).unwrap();
        let read = || archive(&reader, &binding, id).unwrap().unwrap().snapshot;
        assert!(sync_one(&remote, permit, &mut None).await.unwrap());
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
        assert!(sync_one(&remote, permit, &mut None).await.unwrap());
        assert!(read() == saved);
        session.meta.rewrite_generation += 1;
        session.replace_messages(expand_message(&Message::user(ANSWER.into()), None));
        writer.save(&session, None).unwrap();
        writer.set_pinned(id, true).unwrap();
        assert!(sync_one(&remote, permit, &mut None).await.unwrap());
        assert_eq!(read().items.len(), 1);
        assert!(read().pinned);
        delete(&reader, &binding, id).unwrap();
        writer.set_pinned(id, false).unwrap();
        assert!(!sync_one(&remote, permit, &mut None).await.unwrap());
        assert!(archive(&reader, &binding, id).unwrap().is_none());
    }
}
