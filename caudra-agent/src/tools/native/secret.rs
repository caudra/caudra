//! `request_secret`: ask the user for a token through a private card, and hand it to the
//! session's local shell commands as an environment variable.
//!
//! The value travels once, over the in-memory answer channel, straight into the session's vault.
//! The result the model reads is built here and names the variable alone, so the value never
//! reaches a tool result, the transcript or a log.

use std::borrow::Cow;
use std::path::Path;
use std::time::{Duration, Instant};

use caudra_config::global_config_path;
use caudra_storage::spaces::{GENERAL, scoped, split_scoped};
use futures_lite::FutureExt;
use serde::Deserialize;
use serde_json::{Value, json};
use smol::Timer;
use tracing::warn;

use crate::lent_env::{
    HubLayer, LentEntry, LentStatus, LentVariables, OwnSource, Withheld, lent_changed,
};
use crate::secrets::scope::{self, ForeignEntry};
use crate::secrets::{SecretError, SecretScope, SecretValue, SessionSecrets, check_name};
use crate::shell_environment::lent_rows;
use crate::tools::registry::{
    ExecFuture, HeaderFuture, HeaderResult, ParseError, Tool, ToolExecResult, ToolFailure,
    ToolInvocation,
};
use crate::tools::schema::{ParamKind, ParamSchema, Property, to_json_schema, validate};
use crate::tools::{DescriptionContext, REQUEST_SECRET_TOOL_NAME, ToolAudience, ToolContext};
use crate::types::{AnswerKind, AskedQuestion, QUESTION_DECLINED_REPLY, QuestionEvent, ToolOutput};

pub const DESCRIPTION: &str = "Ask the user for a secret, such as an API token, key or password, on a private card. The value never enters the chat. This session's shell commands receive it as the environment variable `name`.

Usage notes:
- Call this yourself as soon as a command needs a credential the environment lacks. Never ask for one in chat, and never explain how to provide it instead.
- `name` is the variable the command reads, such as CLOUDFLARE_API_TOKEN or GH_TOKEN.
- `reason` says what the secret is for and where the user gets it.
- Reference the secret as `$NAME` in commands. Never print, echo or log it.
- The user may save it for this session only or for later ones too, or decline.";

/// Injected into the `tool_usage` prompt slot whenever this tool is offered.
pub const TOOL_USAGE: &str = "- When a command needs a token, API key or password, call **request_secret** yourself. Never ask for it in chat, and never explain how to provide it instead.";

pub const NO_VAULT: &str =
    "request_secret needs a session to keep the secret in, and this run has none";
pub const NO_UI: &str =
    "request_secret needs an interactive front end to show its card, and this session has none";
pub const CANCELLED: &str = "cancelled";
const REMEMBER: &str = "Remember for all sessions";
const NO_CONFIG_DIR: &str = "no global config directory";
const NAME_FIELD: &str = "name";
const LABEL_FIELD: &str = "label";
const REASON_FIELD: &str = "reason";
const PLACEHOLDER_FIELD: &str = "placeholder";
/// Keys the reply the card sends down the answer channel.
const REPLY_KEY: &str = "request_secret";
const VALUE_KEY: &str = "value";
const ENTRY_KEY: &str = "entry";
const DIGEST_KEY: &str = "digest";
const KEEP_SESSION: &str = "session";
const KEEP_ALL_SESSIONS: &str = "all_sessions";
const KEEP_ON_HUB: &str = "hub";
/// How long a reply that kept the value on the hub waits for the hub's lease of it.
const HUB_LEASE_WAIT: Duration = Duration::from_secs(30);

static NAME_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "The environment variable shell commands read the secret from, such as CLOUDFLARE_API_TOKEN",
};
static LABEL_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Card title naming the secret, such as Cloudflare API token (2-6 words)",
};
static REASON_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "What the secret is for and where the user gets it",
};
static PLACEHOLDER_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Hint shown in the empty field, such as the token's usual prefix",
};
static PROPERTIES: &[Property] = &[
    (NAME_FIELD, &NAME_PARAM, true, &[]),
    (LABEL_FIELD, &LABEL_PARAM, true, &[]),
    (REASON_FIELD, &REASON_PARAM, true, &[]),
    (PLACEHOLDER_FIELD, &PLACEHOLDER_PARAM, false, &[]),
];
static SCHEMA: ParamSchema = ParamSchema::Object {
    properties: PROPERTIES,
    description: "",
    reject_unknown: false,
};

pub struct RequestSecretTool;

impl Tool for RequestSecretTool {
    fn name(&self) -> &str {
        REQUEST_SECRET_TOOL_NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(DESCRIPTION)
    }

    fn schema(&self) -> Value {
        to_json_schema(&SCHEMA)
    }

    fn audience(&self) -> ToolAudience {
        ToolAudience::MAIN | ToolAudience::GENERAL_SUB
    }

    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        Ok(Box::new(SecretRequest::parse(input)?))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretRequest {
    pub name: String,
    pub label: String,
    pub reason: String,
    pub placeholder: Option<String>,
}

impl SecretRequest {
    /// Refuses a name a shell command cannot receive before any card goes up.
    pub fn parse(input: &Value) -> Result<Self, ParseError> {
        let input = validate(&SCHEMA, input.clone())?;
        let field = |key: &str| {
            input
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default()
                .to_owned()
        };
        let name = field(NAME_FIELD);
        check_name(&name).map_err(|error| ParseError::custom(error.to_string()))?;
        let placeholder = Some(field(PLACEHOLDER_FIELD)).filter(|text| !text.is_empty());
        Ok(Self {
            name,
            label: field(LABEL_FIELD),
            reason: field(REASON_FIELD),
            placeholder,
        })
    }

    /// The card, which says when the value replaces the one `name` holds now, and which `space`
    /// remembers it.
    pub fn question(&self, replaces: bool, space: Option<String>) -> AskedQuestion {
        AskedQuestion {
            question: self.reason.clone(),
            header: self.label.clone(),
            answer: AnswerKind::Secret {
                name: self.name.clone(),
                placeholder: self.placeholder.clone(),
                replaces,
                space,
            },
            ..AskedQuestion::default()
        }
    }
}

/// The space a remembered secret of this context stays in, once there is more than one.
pub fn remembering_space(ctx: &ToolContext) -> Option<String> {
    let view = ctx.space.shown();
    view.tree().distinct_name(view.space()).map(str::to_owned)
}

/// What the choice to remember a secret says.
pub fn remember_label(space: Option<&str>) -> String {
    match space {
        Some(space) => format!("{REMEMBER} in {space}"),
        None => REMEMBER.to_owned(),
    }
}

/// The session's vault, when this context's shell commands can receive a secret from it.
pub fn local_vault(ctx: &ToolContext) -> Result<&SessionSecrets, &'static str> {
    ctx.secrets.as_ref().ok_or(NO_VAULT)
}

/// What the card sends back. It crosses the answer channel once, and the tool moves the value
/// into the vault at once.
#[derive(Debug)]
pub enum SecretReply {
    Save {
        value: SecretValue,
        scope: SecretScope,
    },
    /// The user saved the value on the managing hub as entry `entry`, whose digest is `digest`
    /// once saved, lent to this machine, so the value arrives by lease and never over the answer
    /// channel.
    Hub {
        entry: String,
        digest: String,
    },
    Decline,
}

#[derive(Deserialize)]
#[serde(tag = "request_secret", rename_all = "snake_case")]
enum WireReply {
    Session { value: String },
    AllSessions { value: String },
    Hub { entry: String, digest: String },
}

impl SecretReply {
    pub fn encode(&self) -> String {
        match self {
            Self::Save { value, scope } => {
                let keep = match scope {
                    SecretScope::Session => KEEP_SESSION,
                    SecretScope::Remembered => KEEP_ALL_SESSIONS,
                };
                json!({ REPLY_KEY: keep, VALUE_KEY: value.expose() }).to_string()
            }
            Self::Hub { entry, digest } => {
                json!({ REPLY_KEY: KEEP_ON_HUB, ENTRY_KEY: entry, DIGEST_KEY: digest }).to_string()
            }
            Self::Decline => QUESTION_DECLINED_REPLY.to_owned(),
        }
    }

    /// Anything but a save, a dismissal included, declines.
    pub fn decode(raw: &str) -> Self {
        match serde_json::from_str::<WireReply>(raw) {
            Ok(WireReply::Session { value }) => Self::Save {
                value: SecretValue::new(value),
                scope: SecretScope::Session,
            },
            Ok(WireReply::AllSessions { value }) => Self::Save {
                value: SecretValue::new(value),
                scope: SecretScope::Remembered,
            },
            Ok(WireReply::Hub { entry, digest }) => Self::Hub { entry, digest },
            Err(_) => Self::Decline,
        }
    }
}

/// Moves the user's reply where it belongs and words what the model reads. A save goes to the
/// vault through [`settle`]; a hub reply waits for the hub's lease of its entry as saved, and
/// says when `ctx`'s own value of `name` wins over it.
pub async fn take_reply(
    ctx: &ToolContext,
    secrets: &SessionSecrets,
    name: &str,
    reply: SecretReply,
) -> Result<String, SecretError> {
    let space = ctx.space.current()?.space();
    let SecretReply::Hub { entry, digest } = reply else {
        let config = global_config_path();
        return settle(secrets, config.as_deref(), &scoped(space, name), reply);
    };
    if space != GENERAL {
        return Ok(kept_from_space(name));
    }
    let lease = await_lease(&entry, &digest, HUB_LEASE_WAIT, || HubLayer::current().lent).await;
    let own = lease.as_ref().ok().and_then(|held| {
        lent_rows(&ctx.shell_env(), Some(secrets), &HubLayer::current())
            .into_iter()
            .find(|row| row.entry.id == held.id)
            .and_then(|row| match row.status {
                LentStatus::Overridden(source) => Some(source),
                _ => None,
            })
    });
    Ok(from_hub(name, lease, own))
}

/// Why a hub reply's entry gives shell commands no value.
#[derive(Debug, PartialEq, Eq)]
enum LeaseMiss {
    Refused(String),
    /// The entry was neither held nor refused when the wait ended.
    NotArrived,
}

/// Waits until `lent` holds entry `entry` at `digest`, the value the user just saved, or the hub
/// refuses that, waking on each [`notify_lent_changed`](crate::lent_env::notify_lent_changed), for
/// `wait` at most. A value or refusal of the entry before the save does not count.
async fn await_lease(
    entry: &str,
    digest: &str,
    wait: Duration,
    lent: impl Fn() -> LentVariables,
) -> Result<LentEntry, LeaseMiss> {
    let deadline = Instant::now() + wait;
    loop {
        let changed = lent_changed();
        let LentVariables { held, withheld, .. } = lent();
        if let Some(variable) = held
            .into_iter()
            .find(|variable| variable.entry.id == entry && variable.digest == digest)
        {
            return Ok(variable.entry);
        }
        let refusal = withheld
            .into_iter()
            .find(|variable| variable.entry.id == entry && variable.digest == digest)
            .and_then(|variable| match variable.reason {
                Withheld::Refused(reason) => Some(reason),
                Withheld::Unavailable => None,
            });
        if let Some(reason) = refusal {
            return Err(LeaseMiss::Refused(reason));
        }
        if Instant::now() >= deadline {
            return Err(LeaseMiss::NotArrived);
        }
        changed
            .or(async {
                Timer::at(deadline).await;
            })
            .await;
    }
}

fn from_hub(name: &str, lease: Result<LentEntry, LeaseMiss>, own: Option<OwnSource>) -> String {
    match lease {
        Ok(entry) if entry.name != name => format!(
            "The hub entry the user chose lends ${}, not ${name}. ${name} is not set.",
            entry.name
        ),
        Ok(_) if let Some(source) = own => format!(
            "{} This machine's own {} still wins over it until the user removes it.",
            lent_by_hub(name),
            own_words(source, name)
        ),
        Ok(_) => lent_by_hub(name),
        Err(LeaseMiss::Refused(reason)) => {
            format!("The user saved ${name} on the hub, but the hub refused to lend it: {reason}")
        }
        Err(LeaseMiss::NotArrived) => format!(
            "The user saved ${name} on the hub, but its lease did not reach this machine within {} \
             seconds. Shell commands receive ${name} once it arrives.",
            HUB_LEASE_WAIT.as_secs()
        ),
    }
}

fn own_words(source: OwnSource, name: &str) -> String {
    match source {
        OwnSource::Secret => format!("secret ${name}"),
        OwnSource::Set => format!("[agent.shell_env] set value of ${name}"),
        OwnSource::Forwarded => format!("${name}, which [agent.shell_env] pass forwards,"),
    }
}

fn lent_by_hub(name: &str) -> String {
    format!(
        "${name} is saved on the hub and lent to this machine's shell commands. Use it as ${name} \
         and never print it."
    )
}

fn kept_from_space(name: &str) -> String {
    format!(
        "The user saved ${name} on the hub, but the hub lends only to sessions in the General \
         space, so ${name} is not set here."
    )
}

/// Moves the user's reply into `secrets` and words what the model reads. `key` is the secret's
/// [`scoped`] name. Saving it for later sessions too writes the file of its space, and in General
/// `config`; where that cannot happen the secret stays saved for this session.
fn settle(
    secrets: &SessionSecrets,
    config: Option<&Path>,
    key: &str,
    reply: SecretReply,
) -> Result<String, SecretError> {
    let (_, name) = split_scoped(key);
    let SecretReply::Save { value, scope } = reply else {
        return Ok(declined(name));
    };
    secrets.set(name, value)?;
    if scope == SecretScope::Session {
        return Ok(saved(name));
    }
    let Some(config) = config else {
        return Ok(not_remembered(name, NO_CONFIG_DIR));
    };
    match scope::remember(secrets, config, key, ForeignEntry::Refuse) {
        Ok(()) => Ok(remembered(name)),
        Err(SecretError::ForeignEntry(_)) => Ok(format!(
            "{} It is saved for this session only, because [agent.shell_env] already sets {name}. \
             The user can move it in /secrets.",
            saved(name)
        )),
        Err(error) => {
            warn!(name, %error, "a secret was not saved for later sessions");
            Ok(not_remembered(name, &error.to_string()))
        }
    }
}

pub fn replaces_note(name: &str) -> String {
    format!("Saving replaces the value ${name} holds now.")
}

pub fn kept_note(name: &str) -> String {
    format!("The value stays out of the chat. This session's shell commands receive it as ${name}.")
}

pub fn saved(name: &str) -> String {
    format!(
        "${name} is set for this session's shell commands. Use it as ${name} and never print it."
    )
}

fn remembered(name: &str) -> String {
    format!(
        "${name} is set for this session's shell commands and saved for later sessions. Use it \
         as ${name} and never print it."
    )
}

fn not_remembered(name: &str, why: &str) -> String {
    format!(
        "{} It is saved for this session only, because saving it for later sessions failed: {why}",
        saved(name)
    )
}

fn declined(name: &str) -> String {
    format!("The user declined to provide ${name}.")
}

impl ToolInvocation for SecretRequest {
    fn start_header(&self, _root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(format!("${}", self.name)))
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            let secrets = match local_vault(ctx) {
                Ok(secrets) => secrets,
                Err(refusal) => return refused(ToolFailure::Other, refusal),
            };
            let Some(replies) = ctx.answers.as_ref() else {
                return refused(ToolFailure::Other, NO_UI);
            };
            let replies = replies
                .ask(
                    &ctx.event_tx,
                    QuestionEvent {
                        questions: vec![
                            self.question(secrets.contains(&self.name), remembering_space(ctx)),
                        ],
                        call_id: ctx.tool_use_id.clone(),
                        ..QuestionEvent::default()
                    },
                )
                .await;
            let Ok(Ok(raw)) = ctx.cancel.race(replies.recv_async()).await else {
                return refused(ToolFailure::Cancelled, CANCELLED);
            };
            drop(replies);
            let taken = ctx
                .cancel
                .race(take_reply(
                    ctx,
                    secrets,
                    &self.name,
                    SecretReply::decode(&raw),
                ))
                .await;
            let Ok(taken) = taken else {
                return refused(ToolFailure::Cancelled, CANCELLED);
            };
            match taken {
                Ok(text) => ToolExecResult::from(Ok(ToolOutput::Plain(text.into()))),
                Err(error) => ToolExecResult::failed(ToolFailure::InvalidInput, error.to_string()),
            }
        })
    }
}

fn refused(failure: ToolFailure, message: &'static str) -> ToolExecResult {
    ToolExecResult::from(Ok(ToolOutput::Plain(message.into()))).with_failure(failure)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use caudra_config::PermissionsConfig;
    use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION};
    use caudra_config::shell_env::GlobalShellEnvFile;
    use caudra_config::spaces::SpaceContext;
    use caudra_storage::StateDir;
    use caudra_storage::id::{SessionId, SpaceId};
    use caudra_storage::secrets::is_remembered_secret;
    use flume::Receiver;
    use futures_lite::future;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::AgentEvent;
    use crate::autopilot::{ScriptedProvider, Step, engaged_handle};
    use crate::cancel::CancelToken;
    use crate::lent_env::tests::{PROD_DIGEST, PROD_ID, PROD_LABEL, entry};
    use crate::lent_env::{LentVariable, WithheldVariable, notify_lent_changed};
    use crate::permissions::PermissionManager;
    use crate::secrets::SecretVaults;
    use crate::secrets::scope::remembered_reference;
    use crate::spaces::tests::space;
    use crate::tools::test_support::stub_ctx_with_permissions;
    use crate::types::QUESTION_DISMISSED_REPLY;
    use crate::{AgentMode, Envelope, EventSender};

    const NAME: &str = "CLOUDFLARE_API_TOKEN";
    const LABEL: &str = "Cloudflare API token";
    const REASON: &str = "wrangler deploys with it; create one at dash.cloudflare.com";
    const PLACEHOLDER: &str = "cf-…";
    const CANARY: &str = "secret-canary-4711";
    const FOREIGN: &str = "configured-elsewhere";
    const CWD: &str = "/tmp";
    const TOOL_USE_ID: &str = "toolu_secret";
    const PARENT_CALL: &str = "toolu_task";
    const ANSWER_YES: &str = r#"{"action":"answer","reason":"looks fine","answers":[["Yes"]]}"#;
    const LEAKED: &str = "the secret's value must never reach a result, an event or a card";
    const HUB: &str = "hub";
    const OTHER_NAME: &str = "GH_TOKEN";
    const REFUSAL: &str = "not_leasable";
    const REPLACED_DIGEST: &str = "replaced-digest";
    const SPACE: &str = "Client";
    /// Long enough that only the change, never the bound, ends a wait.
    const LONG_WAIT: Duration = Duration::from_secs(3600);

    struct Asked {
        _temp: TempDir,
        state: StateDir,
        ctx: ToolContext,
        events: Receiver<Envelope>,
        replies: Arc<crate::AnswerBroker>,
    }

    impl Asked {
        fn new() -> Self {
            Self::with_autopilot(false)
        }

        fn with_autopilot(engaged: bool) -> Self {
            let temp = TempDir::new().unwrap();
            let state = StateDir::from_path(temp.path().to_path_buf());
            let permissions = Arc::new(PermissionManager::new_nonpersistent(
                PermissionsConfig::default(),
                PathBuf::from(CWD),
                Arc::default(),
            ));
            if engaged {
                permissions.set_autopilot(Some(engaged_handle(ScriptedProvider::new(vec![
                    Step::Answer(ANSWER_YES),
                ]))));
            }
            let mut ctx = stub_ctx_with_permissions(&AgentMode::Build, permissions);
            let (raw_tx, events) = flume::unbounded();
            ctx.event_tx = EventSender::new(raw_tx, 0);
            let replies = Arc::default();
            ctx.answers = Some(Arc::clone(&replies));
            ctx.secrets = Some(SecretVaults::for_session(&state, SessionId::generate()));
            ctx.tool_use_id = Some(TOOL_USE_ID.into());
            ctx.root_tool_use_id = Some(TOOL_USE_ID.into());
            ctx.local_root_tool_use_id = Some(TOOL_USE_ID.into());
            Self {
                _temp: temp,
                state,
                ctx,
                events,
                replies,
            }
        }

        fn secrets(&self) -> &SessionSecrets {
            self.ctx.secrets.as_ref().unwrap()
        }

        /// Moves the session to a new space.
        fn leave_general(&mut self) -> SpaceId {
            let space = space(&self.state, SPACE);
            self.ctx.space = SpaceContext::enter(&self.state, None, space).unwrap();
            space
        }

        fn injected(&self) -> Option<String> {
            self.secrets()
                .overlay(self.ctx.space.shown().space())
                .into_iter()
                .find(|(name, _)| name == NAME)
                .map(|(_, value)| value.into_string().unwrap())
        }

        /// Asks, and answers the card with `reply` once it is up, or cancels the call without one.
        fn ask(&mut self, reply: Option<SecretReply>) -> (ToolExecResult, QuestionEvent) {
            let (cancel, token) = CancelToken::new();
            self.ctx.cancel = token;
            let Self {
                ctx,
                events,
                replies,
                ..
            } = &*self;
            let answer = async move {
                let event = loop {
                    if let AgentEvent::Question(event) = events.recv_async().await.unwrap().event {
                        break *event;
                    }
                };
                let held = match reply {
                    Some(reply) => {
                        assert!(replies.answer(&event.request_id, reply.encode()));
                        Some(cancel)
                    }
                    None => {
                        cancel.cancel();
                        None
                    }
                };
                (event, held)
            };
            let (result, (event, _held)) =
                smol::block_on(future::zip(request().execute(ctx), answer));
            (result, event)
        }

        fn asked_nothing(&self) -> bool {
            !self
                .events
                .drain()
                .any(|envelope| matches!(envelope.event, AgentEvent::Question(_)))
        }
    }

    fn input() -> Value {
        json!({
            NAME_FIELD: NAME,
            LABEL_FIELD: LABEL,
            REASON_FIELD: REASON,
            PLACEHOLDER_FIELD: PLACEHOLDER,
        })
    }

    fn request() -> Box<SecretRequest> {
        Box::new(SecretRequest::parse(&input()).unwrap())
    }

    fn save(scope: SecretScope) -> SecretReply {
        SecretReply::Save {
            value: SecretValue::new(CANARY.to_owned()),
            scope,
        }
    }

    fn text(result: &ToolExecResult) -> String {
        result.output.as_ref().unwrap().as_text().to_string()
    }

    fn assert_no_canary(result: &ToolExecResult, event: &QuestionEvent) {
        let output = serde_json::to_string(result.output.as_ref().unwrap()).unwrap();
        let card = serde_json::to_string(event).unwrap();
        assert!(!output.contains(CANARY), "{LEAKED}: {output}");
        assert!(!card.contains(CANARY), "{LEAKED}: {card}");
        assert!(result.model_output.is_none(), "{LEAKED}");
    }

    /// A global `caudra.toml` at the current version, with `NAME` set to `set` if given.
    fn config(dir: &Path, set: Option<&str>) -> PathBuf {
        let path = dir.join(CONFIG_FILE);
        let mut text = format!("version = {CONFIG_VERSION}\n");
        if let Some(value) = set {
            text.push_str(&format!(
                "\n[agent.shell_env]\nset = {{ {NAME} = \"{value}\" }}\n"
            ));
        }
        fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn a_saved_secret_reaches_the_shell_and_only_its_name_reaches_the_model() {
        let mut asked = Asked::new();

        let (result, event) = asked.ask(Some(save(SecretScope::Session)));

        assert!(!result.is_error);
        assert_eq!(text(&result), saved(NAME));
        assert_eq!(asked.injected().as_deref(), Some(CANARY));
        assert_no_canary(&result, &event);
        let [question] = event.questions.as_slice() else {
            panic!("the card asks one question");
        };
        assert_eq!(question.header, LABEL);
        assert_eq!(question.question, REASON);
        assert_eq!(
            question.answer,
            AnswerKind::Secret {
                name: NAME.into(),
                placeholder: Some(PLACEHOLDER.into()),
                replaces: false,
                space: None,
            }
        );
        assert_eq!(event.call_id.as_deref(), Some(TOOL_USE_ID));
    }

    #[test]
    fn the_card_says_when_it_replaces_a_live_secret() {
        let mut asked = Asked::new();
        asked
            .secrets()
            .set(NAME, SecretValue::new(FOREIGN.to_owned()))
            .unwrap();

        let (_, event) = asked.ask(Some(save(SecretScope::Session)));

        assert!(matches!(
            event.questions[0].answer,
            AnswerKind::Secret { replaces: true, .. }
        ));
        assert_eq!(asked.injected().as_deref(), Some(CANARY));
    }

    #[test]
    fn the_card_names_the_space_that_remembers_once_there_is_another() {
        let mut asked = Asked::new();
        asked.leave_general();

        let (_, event) = asked.ask(Some(SecretReply::Decline));

        assert!(matches!(
            &event.questions[0].answer,
            AnswerKind::Secret { space: Some(space), .. } if space == SPACE
        ));
    }

    #[test_case(Some(SecretReply::Decline), None, declined(NAME) ; "declined")]
    #[test_case(None, Some(ToolFailure::Cancelled), CANCELLED.to_owned() ; "cancelled")]
    fn an_unsaved_card_leaves_the_vault_empty(
        reply: Option<SecretReply>,
        failure: Option<ToolFailure>,
        expected: String,
    ) {
        let mut asked = Asked::new();

        let (result, _) = asked.ask(reply);

        assert_eq!(result.failure, failure);
        assert_eq!(text(&result), expected);
        assert!(asked.secrets().listing().is_empty());
    }

    #[test_case("1TOKEN" ; "not_a_variable")]
    #[test_case("PATH" ; "allowlisted")]
    #[test_case("BASH_ENV" ; "bash_startup")]
    fn a_name_a_shell_cannot_receive_is_refused_before_any_card(name: &str) {
        let refused = SecretRequest::parse(&json!({
            NAME_FIELD: name,
            LABEL_FIELD: LABEL,
            REASON_FIELD: REASON,
        }))
        .unwrap_err();

        let expected = check_name(name).unwrap_err().to_string();
        assert!(refused.to_string().contains(&expected), "{refused}");
    }

    enum Gap {
        NoFrontEnd,
        NoSession,
    }

    #[test_case(Gap::NoFrontEnd, NO_UI ; "headless")]
    #[test_case(Gap::NoSession, NO_VAULT ; "no_session")]
    fn a_card_without_a_front_end_or_a_vault_is_refused_unasked(gap: Gap, expected: &str) {
        let mut asked = Asked::new();
        match gap {
            Gap::NoFrontEnd => asked.ctx.answers = None,
            Gap::NoSession => asked.ctx.secrets = None,
        }

        let result = smol::block_on(request().execute(&asked.ctx));

        assert_eq!(result.failure, Some(ToolFailure::Other));
        assert_eq!(text(&result), expected);
        assert!(asked.asked_nothing());
    }

    #[test]
    fn autopilot_never_claims_the_card() {
        let mut asked = Asked::with_autopilot(true);
        let autopilot = asked.ctx.permissions.autopilot().unwrap();

        let (result, _) = asked.ask(Some(save(SecretScope::Session)));

        assert_eq!(text(&result), saved(NAME));
        assert!(!autopilot.question_claimed(TOOL_USE_ID));
        assert!(autopilot.recent_decisions().is_empty());
        assert!(
            !asked
                .events
                .drain()
                .any(|envelope| matches!(envelope.event, AgentEvent::Autopilot(_)))
        );
    }

    #[test]
    fn a_subagent_saves_into_the_vault_its_parent_reads() {
        let mut asked = Asked::new();
        let root = SessionId::generate();
        asked.ctx.secrets = Some(SecretVaults::for_session(&asked.state, root));
        asked.ctx.audience = ToolAudience::GENERAL_SUB;
        asked.ctx.root_tool_use_id = Some(PARENT_CALL.into());

        let (result, _) = asked.ask(Some(save(SecretScope::Session)));

        assert_eq!(text(&result), saved(NAME));
        assert!(SecretVaults::for_session(&asked.state, root).contains(NAME));
    }

    #[test]
    fn remember_writes_the_global_set_entry() {
        let asked = Asked::new();
        let config = config(asked._temp.path(), None);

        let answer = settle(
            asked.secrets(),
            Some(&config),
            NAME,
            save(SecretScope::Remembered),
        )
        .unwrap();

        assert_eq!(answer, remembered(NAME));
        assert!(!answer.contains(CANARY), "{LEAKED}");
        let set = GlobalShellEnvFile::load(&config).unwrap().set().clone();
        assert_eq!(
            set.get(NAME),
            Some(&remembered_reference(&asked.state, NAME).unwrap())
        );
        assert_eq!(asked.injected().as_deref(), Some(CANARY));
    }

    #[test]
    fn remember_over_a_foreign_entry_saves_for_this_session_only() {
        let asked = Asked::new();
        let config = config(asked._temp.path(), Some(FOREIGN));

        let answer = settle(
            asked.secrets(),
            Some(&config),
            NAME,
            save(SecretScope::Remembered),
        )
        .unwrap();

        assert!(answer.starts_with(&saved(NAME)), "{answer}");
        assert!(answer.contains("/secrets"), "{answer}");
        assert_eq!(
            GlobalShellEnvFile::load(&config).unwrap().set().get(NAME),
            Some(&FOREIGN.to_owned())
        );
        assert!(asked.secrets().contains(NAME));
    }

    #[test]
    fn a_secret_for_later_sessions_is_saved_in_the_space_of_this_one() {
        let mut asked = Asked::new();
        let space = asked.leave_general();

        let (result, _) = asked.ask(Some(save(SecretScope::Remembered)));

        assert_eq!(text(&result), remembered(NAME));
        assert!(is_remembered_secret(&asked.state, &scoped(space, NAME)));
        assert!(!is_remembered_secret(&asked.state, NAME));
    }

    #[test]
    fn a_value_kept_on_the_hub_reaches_no_other_space() {
        let mut asked = Asked::new();
        asked.leave_general();

        let (result, _) = asked.ask(Some(SecretReply::Hub {
            entry: PROD_ID.to_owned(),
            digest: PROD_DIGEST.to_owned(),
        }));

        assert_eq!(text(&result), kept_from_space(NAME));
    }

    #[test_case(save(SecretScope::Session) ; "session")]
    #[test_case(save(SecretScope::Remembered) ; "all_sessions")]
    fn a_reply_round_trips_the_answer_channel(reply: SecretReply) {
        let decoded = SecretReply::decode(&reply.encode());

        let (
            SecretReply::Save { value, scope },
            SecretReply::Save {
                scope: expected, ..
            },
        ) = (decoded, reply)
        else {
            panic!("a save decodes as a save");
        };
        assert_eq!(value.expose(), CANARY);
        assert_eq!(scope, expected);
    }

    #[test]
    fn a_hub_reply_round_trips_without_a_value() {
        let encoded = SecretReply::Hub {
            entry: PROD_ID.to_owned(),
            digest: PROD_DIGEST.to_owned(),
        }
        .encode();

        assert_eq!(
            serde_json::from_str::<Value>(&encoded).unwrap(),
            json!({ REPLY_KEY: KEEP_ON_HUB, ENTRY_KEY: PROD_ID, DIGEST_KEY: PROD_DIGEST })
        );
        assert!(matches!(
            SecretReply::decode(&encoded),
            SecretReply::Hub { entry, digest } if entry == PROD_ID && digest == PROD_DIGEST
        ));
    }

    fn lent(held: Vec<LentVariable>, withheld: Vec<WithheldVariable>) -> LentVariables {
        LentVariables {
            hub: HUB.to_owned(),
            held,
            withheld,
        }
    }

    fn withheld(reason: Withheld) -> WithheldVariable {
        WithheldVariable {
            entry: entry(NAME, PROD_ID, PROD_LABEL),
            reason,
            digest: PROD_DIGEST.to_owned(),
        }
    }

    fn lease_on(name: &str) -> LentVariable {
        LentVariable {
            entry: entry(name, PROD_ID, PROD_LABEL),
            value: SecretValue::new(CANARY.to_owned()),
            digest: PROD_DIGEST.to_owned(),
        }
    }

    fn replaced(mut variable: LentVariable) -> LentVariable {
        variable.digest = REPLACED_DIGEST.to_owned();
        variable
    }

    /// Waits on `before` until the lent layer changes to `after` and says so.
    fn awaited(before: LentVariables, after: LentVariables) -> Result<LentEntry, LeaseMiss> {
        let state = Mutex::new(before);
        let lease = await_lease(PROD_ID, PROD_DIGEST, LONG_WAIT, || {
            state.lock().unwrap().clone()
        });
        let change = async {
            *state.lock().unwrap() = after;
            notify_lent_changed();
        };
        smol::block_on(future::zip(lease, change)).0
    }

    #[test_case(lent(Vec::new(), Vec::new()) ; "not_listed_yet")]
    #[test_case(lent(Vec::new(), vec![withheld(Withheld::Unavailable)]) ; "listed_unavailable")]
    fn a_hub_reply_settles_when_the_lease_arrives(before: LentVariables) {
        let lease = awaited(before, lent(vec![lease_on(NAME)], Vec::new()));

        assert_eq!(lease, Ok(entry(NAME, PROD_ID, PROD_LABEL)));
    }

    #[test]
    fn a_hub_reply_settles_when_the_hub_refuses_the_entry() {
        let lease = awaited(
            lent(Vec::new(), vec![withheld(Withheld::Unavailable)]),
            lent(
                Vec::new(),
                vec![withheld(Withheld::Refused(REFUSAL.to_owned()))],
            ),
        );

        assert_eq!(lease, Err(LeaseMiss::Refused(REFUSAL.to_owned())));
    }

    #[test]
    fn a_replaced_entry_settles_only_once_its_new_value_arrives() {
        let state = Mutex::new(lent(vec![lease_on(NAME)], Vec::new()));
        let replaced_lease = lent(vec![replaced(lease_on(NAME))], Vec::new());
        let lease = await_lease(PROD_ID, REPLACED_DIGEST, LONG_WAIT, || {
            state.lock().unwrap().clone()
        });
        let change = async {
            *state.lock().unwrap() = replaced_lease;
            notify_lent_changed();
        };

        let (lease, ()) = smol::block_on(future::zip(lease, change));

        assert_eq!(lease, Ok(entry(NAME, PROD_ID, PROD_LABEL)));
        assert!(
            smol::block_on(await_lease(
                PROD_ID,
                REPLACED_DIGEST,
                Duration::ZERO,
                || { lent(vec![lease_on(NAME)], Vec::new()) }
            ))
            .is_err()
        );
    }

    #[test]
    fn a_hub_reply_whose_lease_never_comes_gives_up_at_the_bound() {
        let unavailable = lent(Vec::new(), vec![withheld(Withheld::Unavailable)]);

        let lease = smol::block_on(await_lease(PROD_ID, PROD_DIGEST, Duration::ZERO, || {
            unavailable.clone()
        }));

        assert_eq!(lease, Err(LeaseMiss::NotArrived));
    }

    #[test]
    fn the_model_reads_the_hub_outcome_by_name_alone() {
        let held = Ok(entry(NAME, PROD_ID, PROD_LABEL));
        let refused = Err(LeaseMiss::Refused(REFUSAL.to_owned()));
        let other = Ok(entry(OTHER_NAME, PROD_ID, PROD_LABEL));

        assert_eq!(from_hub(NAME, held, None), lent_by_hub(NAME));
        assert!(from_hub(NAME, refused, None).ends_with(REFUSAL));
        assert!(from_hub(NAME, other, None).contains(OTHER_NAME));
        assert!(from_hub(NAME, Err(LeaseMiss::NotArrived), None).contains(NAME));
    }

    #[test_case(OwnSource::Secret ; "secret")]
    #[test_case(OwnSource::Set ; "set")]
    #[test_case(OwnSource::Forwarded ; "forwarded")]
    fn the_model_hears_when_the_machines_own_value_wins(source: OwnSource) {
        let held = Ok(entry(NAME, PROD_ID, PROD_LABEL));

        let shadowed = from_hub(NAME, held, Some(source));

        assert!(shadowed.starts_with(&lent_by_hub(NAME)), "{shadowed}");
        assert!(
            shadowed.ends_with(&format!(
                "{} still wins over it until the user removes it.",
                own_words(source, NAME)
            )),
            "{shadowed}"
        );
    }

    #[test_case(QUESTION_DISMISSED_REPLY ; "a_dismissal")]
    #[test_case("[[\"Yes\"]]" ; "a_question_answer")]
    fn anything_but_a_save_declines(raw: &str) {
        assert!(matches!(SecretReply::decode(raw), SecretReply::Decline));
    }
}
