use std::collections::HashMap;
use std::pin::pin;
use std::sync::Mutex;
use std::time::Duration;

use caudra_link::control::{ComputerBinding, Message, read_json, write_json};
use caudra_link::identity::random_id;
use caudra_link::{Channel, ChannelKind, CloseCode, Link, LinkError, OpenHeader, Result};
use caudra_storage::computers::ComputerNode;
use futures_lite::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, interval_at, timeout};
use tokio_util::sync::{CancellationToken, DropGuard};

use super::{ComputerService, EXCHANGE, LinkHub, MAX_FRAME, denied};

/// How long work goes on without a renewal, so a hub that vanished cannot hold a computer.
const WORK_LIMIT: Duration = Duration::from_secs(60);
const RENEW: Duration = Duration::from_secs(20);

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
    Renew,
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

async fn told(channel: &mut (impl AsyncWrite + Unpin), phase: Phase) -> Result<()> {
    timeout(EXCHANGE, write_json(channel, &phase, MAX_FRAME))
        .await
        .map_err(|_| LinkError::Timeout)?
}

async fn renewed(channel: &mut (impl AsyncRead + Unpin)) -> Result<()> {
    loop {
        match timeout(WORK_LIMIT, read_json(channel, MAX_FRAME))
            .await
            .map_err(|_| LinkError::Timeout)??
        {
            Phase::Renew => {}
            Phase::Finish => return Ok(()),
            Phase::Held | Phase::Released => return Err(denied()),
        }
    }
}

/// Runs `task` while the host holds the computer for it, and renews that hold.
async fn renewing<T>(
    channel: &mut (impl AsyncRead + AsyncWrite + Unpin),
    task: impl Future<Output = Result<T>>,
) -> Result<Result<T>> {
    let mut task = pin!(task);
    let mut due = interval_at(Instant::now() + RENEW, RENEW);
    let mut byte = [0];
    loop {
        tokio::select! {
            biased;
            _ = channel.read(&mut byte) => return Err(denied()),
            result = &mut task => return Ok(result),
            _ = due.tick() => told(channel, Phase::Renew).await?,
        }
    }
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
            result = async {
                computers.run_node_work(&active.node, active.binding.boot, async {
                    told(channel, Phase::Held).await?;
                    renewed(channel).await
                }).await.map_err(|_| denied())??;
                told(channel, Phase::Released).await
            } => result,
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
        let result = renewing(&mut channel, task).await?;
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

#[cfg(test)]
mod tests {
    use std::future::pending;

    use caudra_link::{LinkError, PIPE_CAPACITY, Result};
    use test_case::test_case;
    use tokio::io::duplex;
    use tokio::time::sleep;
    use tokio_util::compat::TokioAsyncReadCompatExt;

    use super::{Phase, WORK_LIMIT, renewed, renewing, told};

    #[tokio::test(start_paused = true)]
    async fn renewals_hold_a_computer_past_one_limit() {
        let (hub, host) = duplex(PIPE_CAPACITY);
        let (mut hub, mut host) = (hub.compat(), host.compat());
        let work = async {
            let task = async {
                sleep(WORK_LIMIT * 5).await;
                Ok(())
            };
            renewing(&mut hub, task).await.unwrap().unwrap();
            told(&mut hub, Phase::Finish).await
        };
        let (held, finished) = tokio::join!(renewed(&mut host), work);
        held.unwrap();
        finished.unwrap();
    }

    #[test_case(Some(Phase::Released); "wrong_phase")]
    #[test_case(None; "silent_hub")]
    #[tokio::test(start_paused = true)]
    async fn a_hub_that_stops_renewing_loses_the_computer(told_instead: Option<Phase>) {
        let (hub, host) = duplex(PIPE_CAPACITY);
        let (mut hub, mut host) = (hub.compat(), host.compat());
        let silent = told_instead.is_none();
        if let Some(phase) = told_instead {
            told(&mut hub, phase).await.unwrap();
        }
        let error = renewed(&mut host).await.unwrap_err();
        assert_eq!(matches!(error, LinkError::Timeout), silent);
    }

    #[tokio::test]
    async fn work_ends_with_the_host() {
        let (hub, host) = duplex(PIPE_CAPACITY);
        drop(host);
        let work = renewing(&mut hub.compat(), pending::<Result<()>>()).await;
        assert!(work.is_err());
    }
}

#[cfg(test)]
mod recorded {
    use super::{Phase, Work};
    use crate::link::computer::samples::assert_recorded;

    #[test]
    fn work_stays_as_recorded() {
        assert_recorded::<Work>("work::Work");
        assert_recorded::<Phase>("work::Phase");
    }
}
