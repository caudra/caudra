//! The hub's agent host: wakes a persistent agent its mail waits for by
//! opening the agent's conversation on the node it is pinned to. It binds
//! the conversation before the node opens it, so a wake retried after a
//! restart resumes it rather than starting another, and it never prompts:
//! the mail reaches the conversation through its inbox once it registers.

use std::sync::{Arc, Weak};

use caudra_agent::peers::hub::{
    AdmissionRefusal, AdmissionRequest, Budgets, MailStore, WakeAdmission, WakeHost, WakeRequest,
    WakeSender,
};
use caudra_agent::peers::mail::MailFuture;
use caudra_link::LinkError;
use caudra_storage::StateDir;
use caudra_storage::agents::{
    AgentDefinition, AgentError, AgentRegistry, ConversationBinding, Lifecycle, Revision,
};
use caudra_storage::id::{AgentId, SessionId, SpaceId};
use caudra_storage::mail::MailQueue;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::{GENERAL, SpaceError, split_scoped};
use futures_lite::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use serde_json::{Value, json};
use tokio::runtime::Handle;

use super::{LinkHub, NodeRecord, blocking, now_ms};
use crate::access::{Action, Requester, Resource, Target, authorize};
use crate::acp_socket::SOCKET_LIMITS;
use crate::node::{AcpClient, Node};

const MAIL_CONTROLLER: &str = "mail:";
const MAX_CONTROLLER_BYTES: usize = 256;
const INITIALIZE: &str = "initialize";
const AGENT_OPEN: &str = "_caudra/agent/open";
const ACP_PROTOCOL_VERSION: u64 = 1;
const INITIALIZE_ID: u64 = 1;
const OPEN_ID: u64 = 2;
const PIPE_CAPACITY: usize = 64 * 1024;
const LINE_END: u8 = b'\n';
pub(crate) const AGENT_GONE: &str = "The agent is not registered as persistent anymore";
pub(crate) const AGENT_RETIRED: &str = "The agent is retired";
pub(crate) const AGENT_PAUSED: &str = "The agent is paused; resuming it wakes it";
pub(crate) const AGENT_DISABLED: &str = "The agent's definition is disabled";
pub(crate) const REVISION_CHANGED: &str = "The agent's definition changed since the wake was asked";
pub(crate) const CONVERSATION_MOVED: &str =
    "The agent's conversation was bound again since the wake was asked";
pub(crate) const NODE_STOPPED: &str =
    "No process of the agent's node is linked; its mail waits until one is";
pub(crate) const NODE_REVOKED: &str = "The agent's node was revoked; its mail stays queued";
pub(crate) const NODE_UNPAIRED: &str = "The agent's node is not paired with this hub";
pub(crate) const NO_AGENT_HOST: &str = "This server's host opens no agent";
pub(crate) const HOST_SILENT: &str = "The agent's host ended without opening its conversation";
pub(crate) const HOST_REFUSED: &str = "The agent's host refused to open it";
const REGISTRY_UNAVAILABLE: &str = "The agent registry could not be read";
const HUB_STOPPED: &str = "The hub is stopping";

/// Wakes agents for the hub's mail router: on `own` when pinned to the hub's
/// own node, else on the one linked process of their node that may open them.
pub(crate) struct AgentWaker {
    links: Weak<LinkHub>,
    own: Arc<dyn Node>,
    runtime: Handle,
}

/// Keeps the mail for the agents of a machine waiting while the machine may
/// hold no session, and says why, so that mail for its other sessions is
/// refused. Whatever else mail has to pass is up to `budgets`.
struct Admission {
    links: Weak<LinkHub>,
    budgets: Budgets,
}

impl WakeAdmission for Admission {
    fn admit(
        &self,
        store: &mut dyn MailStore,
        request: &AdmissionRequest<'_>,
    ) -> Result<(), AdmissionRefusal> {
        self.budgets.admit(store, request)
    }

    fn check_home(
        &self,
        store: &mut dyn MailStore,
        agent: &AgentId,
    ) -> Result<(), AdmissionRefusal> {
        let home = store.agent(agent).map_err(AdmissionRefusal::Store)?;
        match home.and_then(|home| self.blocked(&home.node)) {
            Some(blocked) => Err(AdmissionRefusal::Limit(blocked)),
            None => self.budgets.check_home(store, agent),
        }
    }

    fn blocked(&self, node: &str) -> Option<String> {
        self.links.upgrade()?.blocked(node)
    }

    fn finished(&self, agent: &AgentId, put_off: bool) {
        self.budgets.finished(agent, put_off);
    }
}

/// What the registry says a wake opens, once it rechecked the request.
struct Wake {
    space: SpaceId,
    node: String,
    definition: AgentDefinition,
    alias: Option<String>,
    conversation: Option<ConversationBinding>,
}

impl LinkHub {
    /// Lets the mail router wake persistent agents, opening them on `own`
    /// or a linked node, on `runtime`.
    pub(crate) fn wake_agents(self: &Arc<Self>, own: Arc<dyn Node>, runtime: Handle) {
        let Some(router) = self.mail_router() else {
            return;
        };
        if let Err(error) = self.budgets.spaces() {
            tracing::error!(%error, "the spaces did not open, so agents' mail waits until they do");
        }
        let waker = AgentWaker {
            links: Arc::downgrade(self),
            own,
            runtime,
        };
        let admission = Admission {
            links: Arc::downgrade(self),
            budgets: Budgets::new(self.store.clone()),
        };
        router.set_wake_host(Arc::new(waker), Some(Arc::new(admission)));
    }

    /// The node that opens an agent pinned to `node` in `cwd`, `new` when
    /// its conversation was never opened.
    pub(super) async fn agent_host(
        &self,
        node: &str,
        cwd: &str,
        new: bool,
        own: &Arc<dyn Node>,
    ) -> Result<Arc<dyn Node>, WakeRequest> {
        if node == self.acceptor.identity().node_id().to_string() {
            return Ok(Arc::clone(own));
        }
        let placed = self
            .linked()
            .get(node)
            .filter(|linked| linked.serving().next().is_some())
            .map(|linked| {
                let target = Target {
                    id: node,
                    scopes: &linked.scopes,
                };
                authorize(Requester::Hub, target, Resource::Wake, Action::Change)
                    .map_err(|refusal| refused(refusal.to_string()))?;
                linked
                    .agent_host(cwd, new)
                    .map(|attached| attached.node(&self.auth, self.gate(linked)))
                    .map_err(|refusal| deferred(refusal.to_string()))
            });
        match placed {
            Some(Ok(node)) => {
                node.gate.ready().await.map_err(deferred)?;
                return Ok(Arc::new(node));
            }
            Some(Err(refusal)) => return Err(refusal),
            None => {}
        }
        let record = self
            .paired_record(node)
            .await
            .map_err(|_| deferred(REGISTRY_UNAVAILABLE))?;
        Err(match record {
            Some(record) if record.revoked_at.is_none() => deferred(NODE_STOPPED),
            Some(_) => refused(NODE_REVOKED),
            None => refused(NODE_UNPAIRED),
        })
    }

    /// Whether an agent may be pinned to `node`: this hub's own node, or one
    /// paired with it and not revoked.
    pub(crate) async fn pins_agents_to(&self, node: &str) -> bool {
        node == self.acceptor.identity().node_id().to_string()
            || self
                .paired_record(node)
                .await
                .is_ok_and(|record| record.is_some_and(|record| record.revoked_at.is_none()))
    }

    async fn paired_record(&self, node: &str) -> Result<Option<NodeRecord>, LinkError> {
        let (pairing, wanted) = (Arc::clone(&self.pairing), node.to_owned());
        blocking(move || {
            pairing
                .registry
                .list()
                .map(|records| records.into_iter().find(|record| record.id == wanted))
        })
        .await?
    }
}

impl WakeHost for AgentWaker {
    fn wake<'a>(
        &'a self,
        agent: &'a AgentId,
        revision: &'a Revision,
        conversation: Option<&'a ConversationBinding>,
        sender: &'a WakeSender,
    ) -> MailFuture<'a, WakeRequest> {
        let Some(links) = self.links.upgrade() else {
            return Box::pin(async { deferred(HUB_STOPPED) });
        };
        let asked = Asked {
            agent: *agent,
            revision: revision.revision,
            generation: conversation.map(|binding| binding.generation),
            controller: controller(&sender.route),
        };
        // Spawned, so an open the router stops waiting for still settles.
        let woken = self
            .runtime
            .spawn(wake(links, Arc::clone(&self.own), asked));
        Box::pin(async move { woken.await.unwrap_or_else(|_| deferred(HUB_STOPPED)) })
    }

    fn reaches(&self, node: &str) -> bool {
        self.links.upgrade().is_some_and(|links| {
            node == links.acceptor.identity().node_id().to_string()
                || links
                    .linked()
                    .get(node)
                    .is_some_and(|linked| linked.serving().next().is_some())
        })
    }
}

/// What the router asked to wake, as it read the registry.
struct Asked {
    agent: AgentId,
    revision: u32,
    generation: Option<u64>,
    controller: String,
}

async fn wake(links: Arc<LinkHub>, own: Arc<dyn Node>, asked: Asked) -> WakeRequest {
    let woken = async {
        let store = links.store.clone();
        let (agent, revision, generation) = (asked.agent, asked.revision, asked.generation);
        let wake = registry(move || recheck(&store, &agent, revision, generation)).await?;
        let host = links
            .agent_host(
                &wake.node,
                &wake.definition.cwd,
                wake.conversation.is_none(),
                &own,
            )
            .await?;
        let store = links.store.clone();
        let current = wake.conversation.clone();
        let bound = registry(move || bind(&store, &agent, current.as_ref())).await?;
        let mut request = json!({
            "agentId": agent.to_string(),
            "conversationId": bound.session.to_string(),
            "generation": bound.generation,
            "alias": wake.alias,
            "revision": {
                "cwd": wake.definition.cwd,
                "model": wake.definition.model,
                "profile": wake.definition.profile,
                "mode": wake.definition.mode,
                "inboundPolicy": wake.definition.inbound_policy,
                "permissionCeiling": wake.definition.permission_ceiling,
            },
        });
        if wake.space != GENERAL {
            request["space"] = json!(wake.space);
        }
        if !wake.definition.limits.is_empty() {
            request["revision"]["limits"] = json!(wake.definition.limits);
        }
        open(host.as_ref(), asked.controller, request).await?;
        if wake.node == links.acceptor.identity().node_id().to_string() {
            let store = links.store.clone();
            let settled = blocking(move || settle(&store, &wake.node, &bound, wake.space)).await;
            if let Ok(Err(error)) = settled {
                tracing::warn!(%agent, %error, "an agent may be in another space than its conversation");
            }
        }
        Ok(())
    };
    match woken.await {
        Ok(()) => WakeRequest::Started,
        Err(refusal) => {
            tracing::debug!(agent = %asked.agent, ?refusal, "an agent did not wake");
            refusal
        }
    }
}

/// The registry's answer to `work`, run off the runtime.
async fn registry<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, WakeRequest> + Send + 'static,
) -> Result<T, WakeRequest> {
    blocking(work)
        .await
        .unwrap_or_else(|_| Err(deferred(REGISTRY_UNAVAILABLE)))
}

/// What waking `agent` opens, unless its lifecycle, revision or conversation
/// changed since the router read them.
fn recheck(
    store: &StateDir,
    agent: &AgentId,
    revision: u32,
    generation: Option<u64>,
) -> Result<Wake, WakeRequest> {
    let registry = AgentRegistry::open(store).map_err(unavailable)?;
    let found = registry
        .agent(agent)
        .map_err(unavailable)?
        .filter(|found| found.persistent)
        .ok_or_else(|| refused(AGENT_GONE))?;
    match found.lifecycle {
        Lifecycle::Active => {}
        Lifecycle::Paused => return Err(refused(AGENT_PAUSED)),
        Lifecycle::Retired => return Err(refused(AGENT_RETIRED)),
    }
    let current = registry
        .current(agent)
        .map_err(unavailable)?
        .ok_or_else(|| refused(AGENT_GONE))?;
    if current.revision != revision {
        return Err(deferred(REVISION_CHANGED));
    }
    if !current.definition.enabled {
        return Err(refused(AGENT_DISABLED));
    }
    let conversation = registry.conversation(agent).map_err(unavailable)?;
    if conversation.as_ref().map(|binding| binding.generation) != generation {
        return Err(deferred(CONVERSATION_MOVED));
    }
    let alias = registry
        .alias_of(agent)
        .map_err(unavailable)?
        .map(|binding| split_scoped(&binding.alias).1.to_owned());
    Ok(Wake {
        space: registry.home(agent).map_err(unavailable)?,
        node: found.node,
        definition: current.definition,
        alias,
        conversation,
    })
}

/// Binds `agent` to the conversation it had, or to a new one, under the
/// next generation, which fences every instance opened under an older one.
fn bind(
    store: &StateDir,
    agent: &AgentId,
    current: Option<&ConversationBinding>,
) -> Result<ConversationBinding, WakeRequest> {
    let session = current.map_or_else(SessionId::generate, |binding| binding.session);
    AgentRegistry::open(store)
        .and_then(|mut registry| {
            registry.bind_conversation(
                agent,
                &session,
                current.map(|binding| binding.generation),
                now_ms(),
            )
        })
        .map_err(|error| match error {
            AgentError::StaleGeneration { .. } => deferred(CONVERSATION_MOVED),
            error => unavailable(error),
        })
}

/// Moves the agent of the conversation `opened`, on the hub's own `node`, to
/// where that is: `space`, or the space it moved to since. An owner can move an
/// agent alone until it holds its conversation, as it does from here on. A
/// linked node tells the hub the spaces of its conversations.
pub(super) fn settle(
    store: &StateDir,
    node: &str,
    opened: &ConversationBinding,
    space: SpaceId,
) -> Result<(), SpaceError> {
    MailQueue::open(store)?.hold(&opened.agent, opened.session)?;
    let database = SessionDatabase::open_state(store)?;
    database.spaces().atomically(|spaces| {
        let space = spaces.session_space(opened.session)?.unwrap_or(space);
        spaces.follow_sessions(node, &[(opened.session, space)].into())
    })
}

/// Asks `node`'s host, as the agent host held by `controller`, to open the
/// conversation `request` names, and closes the connection once it answers.
async fn open(node: &dyn Node, controller: String, request: Value) -> Result<(), WakeRequest> {
    let (input, mut to_host) = piper::pipe(PIPE_CAPACITY);
    let (from_host, output) = piper::pipe(PIPE_CAPACITY);
    let client = AcpClient {
        input: Box::new(BufReader::new(input)),
        output: Box::new(output),
        max_line: SOCKET_LIMITS.max_frame_bytes,
        controller,
        on_behalf_of: None,
        session: None,
    };
    if !node.connect_agent(client) {
        return Err(refused(NO_AGENT_HOST));
    }
    let mut from_host = BufReader::new(from_host);
    let initialize = json!({ "protocolVersion": ACP_PROTOCOL_VERSION, "clientCapabilities": {} });
    call(
        &mut to_host,
        &mut from_host,
        INITIALIZE_ID,
        INITIALIZE,
        initialize,
    )
    .await?;
    call(&mut to_host, &mut from_host, OPEN_ID, AGENT_OPEN, request).await
}

/// Sends request `id` and reads past every other frame to its answer.
async fn call(
    to_host: &mut piper::Writer,
    from_host: &mut BufReader<piper::Reader>,
    id: u64,
    method: &str,
    params: Value,
) -> Result<(), WakeRequest> {
    let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    to_host
        .write_all(format!("{request}\n").as_bytes())
        .await
        .map_err(|_| unanswered(HOST_SILENT))?;
    let longest = u64::try_from(SOCKET_LIMITS.max_frame_bytes).map_or(u64::MAX, |bytes| bytes + 1);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = (&mut *from_host)
            .take(longest)
            .read_until(LINE_END, &mut line)
            .await
            .map_err(|_| unanswered(HOST_SILENT))?;
        if read == 0 || line.last() != Some(&LINE_END) {
            return Err(unanswered(HOST_SILENT));
        }
        let Ok(frame) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if frame.get("method").is_some() || frame["id"] != id {
            continue;
        }
        let error = &frame["error"];
        let Some(message) = error["message"].as_str() else {
            return Ok(());
        };
        return Err(refused(match error["data"].as_str() {
            Some(why) => format!("{HOST_REFUSED}: {message}: {why}"),
            None => format!("{HOST_REFUSED}: {message}"),
        }));
    }
}

/// The controller the agent host names for mail from `route`: `mail:` and
/// as much of the route as fits the host's limit.
fn controller(route: &str) -> String {
    let mut controller = format!("{MAIL_CONTROLLER}{route}");
    let mut end = MAX_CONTROLLER_BYTES.min(controller.len());
    while !controller.is_char_boundary(end) {
        end -= 1;
    }
    controller.truncate(end);
    controller
}

fn deferred(reason: impl Into<String>) -> WakeRequest {
    WakeRequest::Deferred {
        reason: reason.into(),
    }
}

/// The host may have opened the agent before it went silent.
fn unanswered(reason: impl Into<String>) -> WakeRequest {
    WakeRequest::Unanswered {
        reason: reason.into(),
    }
}

fn refused(reason: impl Into<String>) -> WakeRequest {
    WakeRequest::Refused {
        reason: reason.into(),
    }
}

fn unavailable(error: AgentError) -> WakeRequest {
    tracing::warn!(%error, "the agent registry did not answer a wake");
    deferred(REGISTRY_UNAVAILABLE)
}

#[cfg(test)]
mod tests {
    use futures_lite::future::block_on;
    use futures_lite::io::{AsyncWriteExt, BufReader};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        AGENT_OPEN, HOST_REFUSED, HOST_SILENT, MAX_CONTROLLER_BYTES, OPEN_ID, PIPE_CAPACITY,
        WakeRequest, call, controller, refused,
    };

    const INVALID: &str = "Invalid params";
    const NO_MODEL: &str = "The space allows no model";
    const CUT_SHORT: &str = r#"{"id":2,"res"#;

    /// What a wake makes of a host that writes `answer` and ends.
    fn answered(answer: &str) -> Result<(), WakeRequest> {
        let (_requests, mut to_host) = piper::pipe(PIPE_CAPACITY);
        let (from_host, mut host) = piper::pipe(PIPE_CAPACITY);
        block_on(async {
            host.write_all(answer.as_bytes()).await.unwrap();
            drop(host);
            let mut from_host = BufReader::new(from_host);
            call(&mut to_host, &mut from_host, OPEN_ID, AGENT_OPEN, json!({})).await
        })
    }

    #[test_case(Value::Null, INVALID; "alone")]
    #[test_case(json!({"model": null}), INVALID; "beside_an_object")]
    #[test_case(json!(NO_MODEL), &format!("{INVALID}: {NO_MODEL}"); "with_its_reason")]
    fn a_refused_wake_says_what_the_host_answered(data: Value, said: &str) {
        let error = json!({"message": INVALID, "data": data});
        let answer = format!("{}\n", json!({"id": OPEN_ID, "error": error}));

        let refusal = refused(format!("{HOST_REFUSED}: {said}"));
        assert_eq!(answered(&answer), Err(refusal));
    }

    #[test_case(""; "before_it_answered")]
    #[test_case(CUT_SHORT; "within_its_answer")]
    fn a_host_that_went_silent_may_have_opened_the_agent(answer: &str) {
        let unanswered = WakeRequest::Unanswered {
            reason: HOST_SILENT.into(),
        };
        assert_eq!(answered(answer), Err(unanswered));
    }

    #[test_case("deployer", "mail:deployer"; "short_route")]
    #[test_case(&"é".repeat(200), &format!("mail:{}", "é".repeat(125)); "cut_on_a_char_boundary")]
    fn the_controller_names_the_sender_within_the_hosts_limit(route: &str, expected: &str) {
        let named = controller(route);
        assert_eq!(named, expected);
        assert!(named.len() <= MAX_CONTROLLER_BYTES);
    }
}
