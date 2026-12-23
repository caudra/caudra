use std::mem::take;
use std::sync::Arc;
use std::time::Duration;

use caudra_link::control::{ComputerBinding, read_json, write_json};
use caudra_link::{Channel, LinkError, Result};
use caudra_storage::StateDir;
use caudra_storage::computer_history::{
    self, Apply, Binding, Item, MAX_HISTORY_BYTES, MAX_HISTORY_TEXT, MAX_ITEMS, MAX_TEXT, Snapshot,
};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::SessionDatabase;
use futures_lite::io::AsyncWriteExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::time::{sleep, timeout};

use super::{ComputerPermit, MAX_FRAME, Request, denied, now_ms, open};
use crate::link::blocking;

const INTERVAL: Duration = Duration::from_secs(10);
const NEXT: Duration = Duration::from_millis(250);
/// How long one session may take to arrive, the longest one over a slow link included.
pub(super) const TRANSFER: Duration = Duration::from_secs(120);
const PAGE_ITEMS: usize = 1024;
/// A page of short messages, or one of the longest text, once JSON escapes each of its bytes.
const MAX_PAGE_FRAME: usize = 6 * MAX_TEXT + PAGE_ITEMS * MAX_FRAME;
const MAX_SUMMARY_FRAME: usize = 64 * 1024;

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

/// The messages the hub holds, which the computer need not send again.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Prefix {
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
    /// How many of the messages the hub holds stay.
    kept: usize,
    /// How many messages follow, in pages.
    sent: usize,
    /// The session without its messages.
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
            items: snapshot.items.len(),
            digest: digest(&snapshot.items)?,
        })
    }

    #[cfg(any(target_os = "linux", test))]
    fn matches(&self, items: &[Item]) -> Result<bool> {
        Ok(items
            .get(..self.items)
            .map(digest)
            .transpose()?
            .is_some_and(|digest| digest == self.digest))
    }
}

/// How many of `items` go in the next page: at least one, and no more text than the longest one
/// may hold.
pub(super) fn page(items: &[Item]) -> usize {
    let mut text = 0;
    let fitting = items.iter().take(PAGE_ITEMS).take_while(|item| {
        text += item.content.text().len();
        text <= MAX_TEXT
    });
    fitting.count().max(1).min(items.len())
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
    let (transfer, items) = blocking(move || {
        let db = SessionDatabase::open_read_only(&guest).map_err(|_| denied())?;
        let mut snapshot = computer_history::snapshot(&db, &owner, id)
            .map_err(|_| denied())?
            .ok_or_else(denied)?;
        let mut items = take(&mut snapshot.items);
        let kept = match prefix {
            Some(prefix) if prefix.matches(&items)? => prefix.items,
            _ => 0,
        };
        items.drain(..kept);
        let sent = items.len();
        let transfer = Transfer {
            kept,
            sent,
            snapshot,
        };
        Ok::<_, LinkError>((transfer, items))
    })
    .await??;
    write_json(channel, &transfer, MAX_SUMMARY_FRAME).await?;
    let mut rest = items.as_slice();
    while !rest.is_empty() {
        let (next, after) = rest.split_at(page(rest));
        write_json(channel, &next, MAX_PAGE_FRAME).await?;
        rest = after;
    }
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
        kept,
        sent,
        mut snapshot,
    } = read_json(channel, MAX_SUMMARY_FRAME).await?;
    let (base, mut items) = previous.map_or((0, Vec::new()), |prior| (prior.revision, prior.items));
    let total = kept.checked_add(sent).ok_or_else(denied)?;
    if snapshot.binding != binding
        || snapshot.session != id
        || !snapshot.items.is_empty()
        || (kept != 0 && kept != items.len())
        || total > MAX_ITEMS
    {
        return Err(denied());
    }
    items.truncate(kept);
    let (mut text, mut size) = (0, 0);
    while items.len() < total {
        let mut next: Vec<Item> = read_json(channel, MAX_PAGE_FRAME).await?;
        for item in &next {
            text += item.content.text().len();
            size += item.size().map_err(|_| denied())?;
        }
        if next.is_empty()
            || next.len() > total - items.len()
            || text > MAX_HISTORY_TEXT
            || size > MAX_HISTORY_BYTES
        {
            return Err(denied());
        }
        items.append(&mut next);
    }
    snapshot.items = items;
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
        TRANSFER,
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
        let result = timeout(TRANSFER, sync_one(state, permit, &mut after)).await;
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

    use super::{ComputerPermit, PAGE_ITEMS, Prefix, Synced, now_ms, scope, sync_one};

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
        assert!(prefix.matches(&saved.items).unwrap());
        assert_eq!(
            sync_one(&remote, permit, &mut None).await.unwrap(),
            Synced::Updated
        );
        assert!(read() == saved);
        assert!(!prefix.matches(&saved.items[1..]).unwrap());
        for _ in 0..=PAGE_ITEMS {
            session.push_message(expand_message(&answer, Some(first)).pop().unwrap());
        }
        writer.save(&session, None).unwrap();
        writer.set_pinned(id, true).unwrap();
        writer.set_pinned(id, false).unwrap();
        assert_eq!(
            sync_one(&remote, permit, &mut None).await.unwrap(),
            Synced::Updated
        );
        assert!(read() == snapshot(&writer, &binding, id).unwrap().unwrap());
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

#[cfg(test)]
mod recorded {
    use super::{Apply, Fetch, Item, Transfer};
    use crate::link::computer::samples::assert_recorded;

    #[test]
    fn transfers_stay_as_recorded() {
        assert_recorded::<Fetch>("history::Fetch");
        assert_recorded::<Transfer>("history::Transfer");
        assert_recorded::<Vec<Item>>("history::Page");
        assert_recorded::<Apply>("history::Apply");
    }
}
