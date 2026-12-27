//! What `--bare` and `caudra batch` share: starting up without tools, plugins or a session, and
//! reading the flags that shape an answer, which the full agent's `--print` takes too.

use std::env;
use std::fs;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use color_eyre::Result;
use color_eyre::eyre::{Context as _, bail, eyre};
use serde::Serialize;
use serde_json::Value;

use caudra_agent::memory::compactor::Ledger;
use caudra_agent::structured::{
    self, Answer, Caller, Effort, Report, Request, Schema, Target, complete, parse_effort,
};
use caudra_agent::{AgentEvent, CancelToken, EventSender};
use caudra_config::spaces::SpaceContext;
use caudra_config::{Config, ModelPolicy};
use caudra_providers::{CacheKey, Message, Model, ThinkingConfig, Timeouts};
use caudra_storage::StateDir;
use caudra_storage::sessions::{InstanceHold, StoredMode, hold_instance};
use caudra_storage::thinking::{EFFORT_NONE, StoredThinking};
use caudra_storage::usage_ledger::LedgerPurpose;

use super::message::local_time;
use super::restart::Finish;
use super::tui::{resolve_prompt, working_space};
use super::{ConfigFlags, layer_settings, resolve_config};
use crate::cli::Cli;
use crate::print::{NO_PROMPT, OutputFormat, load_images};
use crate::setup::{self, LoggingGuard};

const INLINE_SCHEMA_START: char = '{';
const THINKING_ENABLED: &str = "enabled";
const THINKING_DISABLED: &str = "disabled";
const THINKING_CONFLICT: &str = "--effort sets how much the model thinks, so --thinking can only be adaptive or enabled beside it";
const SYSTEM_SEPARATOR: &str = "\n\n";
const BARE_LANE: &str = "bare";
const RESULT_TYPE: &str = "result";
const SUBTYPE_SUCCESS: &str = "success";
const SUBTYPE_ERROR: &str = "error";

/// What a run without an agent holds for as long as it sends requests.
pub(super) struct Context {
    pub config: Config,
    pub storage: StateDir,
    pub ledger: Ledger,
    /// Whose limits hold for every request, and which pays for it.
    pub space: SpaceContext,
    pub policy: Arc<ModelPolicy>,
    pub timeouts: Timeouts,
    /// How much a model thinks when a request does not say.
    pub effort: Effort,
    _instance: InstanceHold,
    _logging: LoggingGuard,
}

impl Context {
    pub fn start(cli: &Cli, mode: &'static str) -> Result<Self> {
        let cwd = env::current_dir().context("resolve project directory")?;
        let storage = StateDir::resolve().context("resolve data directory")?;
        let instance = hold_instance(&storage).context("register this Caudra as running")?;
        caudra_providers::model_registry::load_from_storage(&storage)
            .context("load model purpose bindings")?;
        let settings = layer_settings(&cli.startup, &cwd, |_| Ok(None))?;
        let mut config = resolve_config(settings, &ConfigFlags::of(cli), &[], &cwd)?;
        let logging = setup::init_logging(&config.storage);
        setup::init_telemetry(&config.telemetry);
        setup::install_panic_log_hook();
        setup::report_startup(mode, None, &cwd);
        let space = working_space(cli, &storage, None, &cwd)?;
        config.provider.model_policy = config.provider.model_policy.within(&space);
        Ok(Self {
            ledger: Ledger {
                state: storage.clone(),
                cwd: cwd.to_string_lossy().into_owned(),
            },
            space,
            policy: Arc::new(config.provider.model_policy.clone()),
            timeouts: Timeouts {
                connect: config.provider.connect_timeout,
                stream: config.provider.stream_timeout,
            },
            effort: Effort::Nearest(configured_thinking(config.always_thinking.as_ref())),
            config,
            storage,
            _instance: instance,
            _logging: logging,
        })
    }

    /// The model `-m` names, or the one a session would open on.
    pub fn default_model(&self, explicit: Option<&str>) -> Result<Model> {
        setup::resolve_model(
            explicit,
            &self.config.provider,
            &self.storage,
            StoredMode::Build,
        )
    }
}

fn configured_thinking(always: Option<&StoredThinking>) -> ThinkingConfig {
    always
        .cloned()
        .map(ThinkingConfig::from)
        .unwrap_or_default()
}

/// A `--json-schema` value: a file, or the schema itself when it opens with a brace.
pub(super) fn load_schema(source: &str) -> Result<Arc<Schema>> {
    let text = match source.trim_start().starts_with(INLINE_SCHEMA_START) {
        true => source.to_owned(),
        false => fs::read_to_string(source)
            .wrap_err_with(|| format!("read the --json-schema file {source}"))?,
    };
    let value = serde_json::from_str(&text).context("--json-schema is not JSON")?;
    Schema::compile(value)
        .map(Arc::new)
        .map_err(|error| eyre!("--json-schema: {error}"))
}

/// What `--effort`, `--thinking` and `--max-thinking-tokens` ask for together.
fn asked_thinking(cli: &Cli) -> Result<Option<ThinkingConfig>> {
    let effort = cli
        .effort
        .as_deref()
        .map(parse_effort)
        .transpose()
        .map_err(|error| eyre!("--effort: {error}"))?;
    let thinking = cli.thinking.as_deref().map(parse_thinking).transpose()?;
    Ok(match (thinking, effort) {
        (None, None) => cli.max_thinking_tokens.map(|tokens| match tokens {
            0 => ThinkingConfig::Off,
            tokens => ThinkingConfig::Budget(tokens),
        }),
        (None | Some(ThinkingConfig::Adaptive), Some(effort)) => Some(effort),
        (Some(thinking), None) => Some(thinking),
        (Some(_), Some(_)) => bail!(THINKING_CONFLICT),
    })
}

fn parse_thinking(text: &str) -> Result<ThinkingConfig> {
    match text {
        THINKING_ENABLED => Ok(ThinkingConfig::Adaptive),
        THINKING_DISABLED | EFFORT_NONE => Ok(ThinkingConfig::Off),
        setting => StoredThinking::parse_setting(setting)
            .map(ThinkingConfig::from)
            .map_err(|error| eyre!("--thinking: {error}")),
    }
}

/// How much `model` thinks in a full agent run. What the flags ask for wins over
/// `always_thinking`, and moves to the nearest setting the model has.
pub(super) fn agent_thinking(
    cli: &Cli,
    always: Option<&StoredThinking>,
    model: &Model,
) -> Result<ThinkingConfig> {
    let Some(asked) = asked_thinking(cli)? else {
        return Ok(configured_thinking(always));
    };
    if let Err(refusal) = structured::check_effort(&asked, model) {
        eprintln!("warning: {refusal}. Using {}", asked.resolve(model));
    }
    Ok(asked)
}

/// What a line on stderr says about an account that moved or ran out, or `None` for any other
/// event.
pub(super) fn account_notice(event: &AgentEvent) -> Option<String> {
    match event {
        AgentEvent::ProviderAccountRouted {
            provider_account,
            switch: Some(switch),
        } => Some(format!(
            "Switched {} account {} → {}",
            provider_account.provider, switch.from, provider_account.name
        )),
        AgentEvent::ProviderAccountExhausted(spent) => {
            let until = spent
                .until_ms
                .map_or_else(|| "it refills".to_owned(), local_time);
            Some(format!(
                "{} account {} is spent; waiting until {until}",
                spent.provider, spent.provider_account
            ))
        }
        _ => None,
    }
}

/// The JSON `--bare` prints, a subset of `--print`'s with Caudra's own fields.
#[derive(Serialize)]
struct BareResult {
    #[serde(rename = "type")]
    result_type: &'static str,
    subtype: &'static str,
    is_error: bool,
    duration_ms: u128,
    num_turns: u32,
    model: String,
    #[serde(flatten)]
    report: Report,
}

/// One request that holds the caller's system prompt and prompt and nothing else.
pub(super) fn run_bare(mut cli: Cli) -> Result<Finish> {
    let schema = cli.json_schema.as_deref().map(load_schema).transpose()?;
    let asked = asked_thinking(&cli)?;
    let prompt = resolve_prompt(cli.prompt.take())?.ok_or_else(|| eyre!(NO_PROMPT))?;
    let images = load_images(&cli.images)?;
    let context = Context::start(&cli, setup::MODE_BARE)?;
    let spec = context.default_model(cli.model.as_deref())?.spec();
    let target = smol::block_on(Target::load(&spec, &context.policy, context.timeouts))
        .map_err(|error| eyre!(error))?;
    let request = Request {
        system: [cli.system_prompt, cli.append_system_prompt]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(SYSTEM_SEPARATOR),
        messages: vec![Message::user_with_images(prompt, images)],
        schema,
        effort: asked.map_or(context.effort.clone(), Effort::Exact),
        ..Request::default()
    };
    request
        .check(&target, &context.space)
        .map_err(|refusal| eyre!(refusal))?;
    if cli.dry_run {
        let wire = request
            .wire(&target, &context.space)
            .map_err(|error| eyre!(error.user_message()))?;
        println!("{}", serde_json::to_string_pretty(&wire.body)?);
        return Ok(ExitCode::SUCCESS.into());
    }

    let started = Instant::now();
    let answered = smol::block_on(send(&target, &request, &context));
    let has_schema = request.schema.is_some();
    let (error, report) = match answered {
        Ok(answer) => (
            answer.shortfall(),
            Report::of(answer, has_schema, cli.include_reasoning),
        ),
        Err(error) => {
            let error = error.user_message();
            let report = Report {
                result: error.clone(),
                structured_output: has_schema.then_some(Value::Null),
                ..Report::default()
            };
            (Some(error), report)
        }
    };
    let answered = report.stop_reason.is_some() || error.is_none();
    if let Some(error) = &error {
        eprintln!("error: {error}");
    }
    let is_error = error.is_some();
    match cli.output_format {
        OutputFormat::Text if answered => print!("{}", report.result),
        OutputFormat::Text => {}
        OutputFormat::Json | OutputFormat::StreamJson => println!(
            "{}",
            serde_json::to_string(&BareResult {
                result_type: RESULT_TYPE,
                subtype: if is_error {
                    SUBTYPE_ERROR
                } else {
                    SUBTYPE_SUCCESS
                },
                is_error,
                duration_ms: started.elapsed().as_millis(),
                num_turns: 1,
                model: spec,
                report,
            })?
        ),
    }
    Ok(match is_error {
        true => ExitCode::FAILURE,
        false => ExitCode::SUCCESS,
    }
    .into())
}

/// Sends `request`, saying on stderr why it takes longer than it should.
async fn send(
    target: &Target,
    request: &Request,
    context: &Context,
) -> Result<Answer, caudra_providers::AgentError> {
    let (events, seen) = flume::unbounded();
    let progress = EventSender::new(events, 0);
    let notices = smol::spawn(async move {
        while let Ok(envelope) = seen.recv_async().await {
            if let Some(notice) = account_notice(&envelope.event) {
                eprintln!("{notice}");
            } else if let AgentEvent::Retry {
                message, delay_ms, ..
            } = &envelope.event
            {
                eprintln!("{message}; retrying in {} s", delay_ms.div_ceil(1000));
            }
        }
    });
    let answered = complete(
        target,
        request,
        Caller {
            cache_key: &CacheKey::structured(BARE_LANE),
            purpose: LedgerPurpose::Structured,
            space: &context.space,
            ledger: Some(&context.ledger),
            progress: Some(&progress),
            cancel: &CancelToken::none(),
        },
    )
    .await;
    drop(progress);
    notices.await;
    answered
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const HIGH: &str = "high";
    const SCHEMA: &str = r#"{"type":"object"}"#;

    fn asked(flags: &[&str]) -> Result<Option<ThinkingConfig>> {
        let args = ["caudra", "--print"].iter().chain(flags);
        asked_thinking(&Cli::parse_validated(args.map(OsString::from)).unwrap())
    }

    #[test_case(&[], None ; "nothing")]
    #[test_case(&["--effort", "high"], Some(ThinkingConfig::Effort(HIGH.into())) ; "effort")]
    #[test_case(&["--effort", "none"], Some(ThinkingConfig::Off) ; "effort_none")]
    #[test_case(&["--thinking", "high"], Some(ThinkingConfig::Effort(HIGH.into())) ; "level")]
    #[test_case(&["--thinking", "8000"], Some(ThinkingConfig::Budget(8000)) ; "budget")]
    #[test_case(&["--thinking", "enabled"], Some(ThinkingConfig::Adaptive) ; "enabled")]
    #[test_case(&["--thinking", "disabled"], Some(ThinkingConfig::Off) ; "disabled")]
    #[test_case(&["--thinking", "adaptive", "--effort", "high"], Some(ThinkingConfig::Effort(HIGH.into())) ; "adaptive_with_effort")]
    #[test_case(&["--max-thinking-tokens", "8000"], Some(ThinkingConfig::Budget(8000)) ; "sdk_budget")]
    #[test_case(&["--max-thinking-tokens", "0"], Some(ThinkingConfig::Off) ; "sdk_zero_is_off")]
    #[test_case(&["--max-thinking-tokens", "8000", "--effort", "high"], Some(ThinkingConfig::Effort(HIGH.into())) ; "effort_wins_over_the_sdk_budget")]
    fn thinking_flags_combine(flags: &[&str], expected: Option<ThinkingConfig>) {
        assert_eq!(asked(flags).unwrap(), expected);
    }

    #[test_case(&["--thinking", "disabled", "--effort", "high"] ; "off_with_effort")]
    #[test_case(&["--thinking", "8000", "--effort", "high"] ; "budget_with_effort")]
    fn thinking_flags_that_contradict_are_refused(flags: &[&str]) {
        assert_eq!(asked(flags).unwrap_err().to_string(), THINKING_CONFLICT);
    }

    #[test]
    fn a_schema_is_read_from_a_file_or_inline() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("schema.json");
        fs::write(&path, SCHEMA).unwrap();
        for source in [SCHEMA, path.to_str().unwrap()] {
            assert_eq!(
                load_schema(source).unwrap().controls().schema,
                Some(json!({ "type": "object" }))
            );
        }
    }

    #[test_case("{" ; "not_json")]
    #[test_case(r#"{"type":"array"}"# ; "no_object_root")]
    #[test_case("no-such-schema.json" ; "no_such_file")]
    fn a_bad_schema_is_refused(source: &str) {
        assert!(load_schema(source).is_err());
    }
}
