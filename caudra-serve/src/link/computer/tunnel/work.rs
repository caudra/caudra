use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use caudra_link::control::{ComputerBinding, Message, read_json, write_json};
use caudra_link::identity::random_id;
use caudra_link::{Channel, ChannelKind, CloseCode, Link, LinkError, OpenHeader, Result};
use caudra_storage::computers::ComputerNode;
use futures_lite::io::{AsyncReadExt, AsyncWriteExt};
use serde::{Deserialize, Serialize};
use tokio::time::timeout;
use tokio_util::sync::{CancellationToken, DropGuard};

use super::{ComputerService, EXCHANGE, LinkHub, MAX_FRAME, denied};

const WORK_LIMIT: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Work {
    tunnel: u32,
    binding: ComputerBinding,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Held,
    Finish,
    Released,
}

#[derive(Clone)]
struct Active {
    binding: ComputerBinding,
    node: ComputerNode,
    ended: CancellationToken,
}

#[derive(Default)]
pub(super) struct Tunnels(Mutex<HashMap<u32, Active>>);

impl Tunnels {
    pub(super) fn track(
        &self,
        id: u32,
        binding: &ComputerBinding,
        node: &ComputerNode,
    ) -> Result<DropGuard> {
        let mut active = self.0.lock().map_err(|_| denied())?;
        active.retain(|_, entry| !entry.ended.is_cancelled());
        if active.contains_key(&id) {
            return Err(denied());
        }
        let ended = CancellationToken::new();
        active.insert(
            id,
            Active {
                binding: binding.clone(),
                node: node.clone(),
                ended: ended.clone(),
            },
        );
        Ok(ended.drop_guard())
    }

    fn for_work(&self, work: &Work) -> Result<Active> {
        self.0
            .lock()
            .map_err(|_| denied())?
            .get(&work.tunnel)
            .filter(|entry| entry.binding == work.binding && !entry.ended.is_cancelled())
            .cloned()
            .ok_or_else(denied)
    }
}

async fn expect(channel: &mut Channel, phase: Phase) -> Result<()> {
    if read_json::<Phase>(channel, MAX_FRAME).await? != phase {
        return Err(denied());
    }
    Ok(())
}

impl Tunnels {
    pub(super) async fn work(
        &self,
        service: &ComputerService,
        channel: &mut Channel,
    ) -> Result<()> {
        let work: Work = timeout(EXCHANGE, read_json(channel, MAX_FRAME))
            .await
            .map_err(|_| LinkError::Timeout)??;
        let active = self.for_work(&work)?;
        let computers = service.computers().await.map_err(|_| denied())?;
        tokio::select! {
            biased;
            () = active.ended.cancelled() => Err(denied()),
            result = timeout(WORK_LIMIT, async {
                computers.run_node_work(&active.node, active.binding.boot, async {
                    write_json(channel, &Phase::Held, MAX_FRAME).await?;
                    expect(channel, Phase::Finish).await
                }).await.map_err(|_| denied())??;
                write_json(channel, &Phase::Released, MAX_FRAME).await
            }) => result.map_err(|_| LinkError::Timeout)?,
        }
    }
}

struct Cancel<'a> {
    link: &'a Link,
    id: Option<u32>,
}

impl Drop for Cancel<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            let _ = self.link.control().send(Message::ChannelClosed {
                channel: id.to_string(),
                code: CloseCode::Revoked,
            });
        }
    }
}

impl LinkHub {
    pub(in crate::link::computer) async fn linked_work<T>(
        &self,
        binding: &ComputerBinding,
        link: &Link,
        tunnel: u32,
        task: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let current = || {
            if !self.forwarding_link(binding.host)?.0.same_link(link) {
                return Err(denied());
            }
            Ok(())
        };
        current()?;
        let header = OpenHeader::new(
            ChannelKind::ComputerWork,
            random_id()?.to_string(),
            binding.hub.to_string(),
        );
        let mut channel = timeout(EXCHANGE, link.open(header))
            .await
            .map_err(|_| LinkError::Timeout)??;
        let mut cancel = Cancel {
            link,
            id: Some(channel.id()),
        };
        let request = Work {
            tunnel,
            binding: binding.clone(),
        };
        timeout(EXCHANGE, async {
            write_json(&mut channel, &request, MAX_FRAME).await?;
            expect(&mut channel, Phase::Held).await
        })
        .await
        .map_err(|_| LinkError::Timeout)??;
        current()?;
        let mut byte = [0];
        let result = tokio::select! {
            biased;
            _ = channel.read(&mut byte) => return Err(denied()),
            result = task => result,
        };
        timeout(EXCHANGE, async {
            write_json(&mut channel, &Phase::Finish, MAX_FRAME).await?;
            expect(&mut channel, Phase::Released).await
        })
        .await
        .map_err(|_| LinkError::Timeout)??;
        cancel.id = None;
        channel.close().await?;
        current()?;
        result
    }
}
