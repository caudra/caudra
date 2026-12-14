use std::{env, io, sync::Arc};

use caudra_agent::decisions::{
    endpoint_api_key, resolve_active_decisions, resolve_decision_endpoint, stats_thresholds,
    test_decision_endpoint, use_decision_endpoint,
};
use caudra_agent::named_endpoints::DecisionEndpoints;
use caudra_agent::tools::ToolRegistry;
use caudra_config::decisions::{DecisionEndpoint, DecisionEndpointDef, DecisionsConfig};
use caudra_config::providers::{EndpointTable, ProvidersConfig};
use caudra_providers::copilot_decisions::decision_sign_in;
use caudra_storage::{
    StateDir,
    auth::load_decision_credentials,
    decision_log::{DecisionFilter, DecisionLog},
    decisions::read_active_decision_endpoint,
};
use color_eyre::{
    Result,
    eyre::{Context, bail, eyre},
};
use serde_json::{Value, json};

use super::endpoints::{
    EndpointKey, INVALID_HOST, active_column, endpoint_choice, rename, render_table,
};
use crate::cli::{Cli, DecisionAction};

pub(super) const DECISION_LOGIN_HINT: &str = "run: caudra auth login --decision";
const NONE_ACTIVE: &str =
    "no decision endpoint is active; name one, or run: caudra decisions use NAME";
const LIST_HEADINGS: [&str; 6] = ["NAME", "PROTOCOL", "MODEL", "HOST", "KEY", "ACTIVE"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DecisionRow {
    pub name: String,
    pub protocol: &'static str,
    pub model: String,
    pub host: String,
    pub key: EndpointKey,
    pub active: bool,
}

pub(super) fn run(action: DecisionAction, cli: &Cli) -> Result<()> {
    if cli.ephemeral {
        bail!("decision commands require local persistent storage");
    }
    match action {
        DecisionAction::Status => {
            let storage = read_only_storage()?;
            let decisions =
                resolve_active_decisions(&configuration(cli)?, &storage, ProvidersConfig::load)
                    .context("resolve the active decision endpoint")?;
            println!("{}", serde_json::to_string_pretty(&status(&decisions))?);
        }
        DecisionAction::List => {
            let rows = decision_rows(&read_only_storage()?, &ProvidersConfig::load())?;
            print!("{}", render_list(&rows));
        }
        DecisionAction::Use { name } => {
            let storage = StateDir::resolve().context("resolve state directory")?;
            let name = endpoint_choice(&name);
            match use_decision_endpoint(&storage, name.as_deref())? {
                Some(endpoint) => println!(
                    "Active decision endpoint: {} ({} · {}). New sessions screen with it.",
                    endpoint.name,
                    endpoint.protocol.as_str(),
                    endpoint.model
                ),
                None => println!("Decisions off."),
            }
        }
        DecisionAction::Test { name } => {
            let storage = read_only_storage()?;
            let endpoint = tested_endpoint(&storage, name.as_deref())?;
            println!(
                "Testing decision endpoint {} ({} · {})...",
                endpoint.name,
                endpoint.protocol.as_str(),
                endpoint.model
            );
            let api_key = endpoint_api_key(&endpoint, &storage)?;
            let probe = smol::block_on(test_decision_endpoint(
                &endpoint,
                api_key.as_ref().map(|key| key.value.as_str()),
            ))
            .with_context(|| format!("decision endpoint '{}' failed its test", endpoint.name))?;
            println!(
                "OK: {} answered in {} ms and rated a true sentence {:.2} likely to be true.",
                endpoint.model,
                probe.latency.as_millis(),
                probe.probability
            );
        }
        DecisionAction::Rename { from, to } => {
            let storage = StateDir::resolve().context("resolve state directory")?;
            rename::<DecisionEndpoints>(&storage, &from, &to)?;
        }
        DecisionAction::Stats { feature } => {
            let config = configuration(cli)?;
            let filter = DecisionFilter {
                feature: feature.as_deref(),
                ..Default::default()
            };
            let stats = DecisionLog::open_read_only(&read_only_storage()?)
                .context("open existing decision log")?
                .map(|log| {
                    log.stats(&filter, |feature| {
                        stats_thresholds(&config.thresholds, feature)
                    })
                })
                .transpose()?
                .unwrap_or_default();
            println!("{}", serde_json::to_string_pretty(&stats)?);
        }
        DecisionAction::Export { feature } => {
            if let Some(log) = DecisionLog::open_read_only(&read_only_storage()?)
                .context("open existing decision log")?
            {
                log.export_jsonl(io::stdout().lock(), feature.as_deref())?;
            }
        }
        DecisionAction::Purge { yes } => {
            if !yes {
                bail!("deleting the decision log requires --yes");
            }
            if let Some(log) = DecisionLog::open_existing(&read_only_storage()?)
                .context("open existing decision log")?
            {
                log.purge()?;
            }
            println!("Decision log purged.");
        }
    }
    Ok(())
}

fn read_only_storage() -> Result<StateDir> {
    StateDir::resolve_without_create().context("resolve decision log directory")
}

fn configuration(cli: &Cli) -> Result<DecisionsConfig> {
    let host = super::cli_plugin_host(cli, Arc::clone(ToolRegistry::global_arc()))?;
    let cwd = env::current_dir().context("resolve working directory")?;
    Ok(super::load_config(&host, cli, &cwd)?.decisions)
}

/// `name`'s endpoint, else the active one.
fn tested_endpoint(storage: &StateDir, name: Option<&str>) -> Result<DecisionEndpoint> {
    let name = match name {
        Some(name) => name.trim().to_ascii_lowercase(),
        None => read_active_decision_endpoint(storage).ok_or_else(|| eyre!(NONE_ACTIVE))?,
    };
    resolve_decision_endpoint(&ProvidersConfig::load(), &name)?
        .ok_or_else(|| eyre!("no decision endpoint named '{name}'; {DECISION_LOGIN_HINT}"))
}

/// Where `name`'s key comes from, or for a Copilot endpoint, the account
/// it signs in with.
pub(super) fn decision_key(
    storage: &StateDir,
    name: &str,
    def: &DecisionEndpointDef,
) -> Result<EndpointKey> {
    if def.signs_in() {
        return Ok(def
            .resolve(name)
            .ok()
            .and_then(|endpoint| decision_sign_in(&endpoint.base_url).ok())
            .map_or(EndpointKey::Missing, |sign_in| {
                EndpointKey::SignIn(sign_in.account)
            }));
    }
    let stored = load_decision_credentials(storage, name)
        .with_context(|| format!("load the key for decision endpoint '{name}'"))?;
    Ok(EndpointKey::of(stored, def.api_key_env.as_deref()))
}

/// Every configured endpoint. One that does not resolve still lists, with
/// its host shown as invalid, so `decisions use` can name the problem.
pub(super) fn decision_rows(
    storage: &StateDir,
    providers: &ProvidersConfig,
) -> Result<Vec<DecisionRow>> {
    let active = read_active_decision_endpoint(storage);
    providers
        .decisions
        .iter()
        .map(|(name, def)| {
            let host = def.resolve(name).ok().map_or_else(
                || INVALID_HOST.to_owned(),
                |endpoint| endpoint.base_url.authority().to_owned(),
            );
            Ok(DecisionRow {
                name: name.clone(),
                protocol: def.protocol.as_str(),
                model: def
                    .model
                    .clone()
                    .unwrap_or_else(|| def.protocol.default_model().into()),
                host,
                key: decision_key(storage, name, def)?,
                active: active.as_deref() == Some(name),
            })
        })
        .collect()
}

fn render_list(rows: &[DecisionRow]) -> String {
    if rows.is_empty() {
        return format!("No decision endpoints configured; {DECISION_LOGIN_HINT}\n");
    }
    let cells: Vec<[String; 6]> = rows
        .iter()
        .map(|row| {
            [
                row.name.clone(),
                row.protocol.to_owned(),
                row.model.clone(),
                row.host.clone(),
                row.key.column(),
                active_column(row.active),
            ]
        })
        .collect();
    render_table(LIST_HEADINGS, &cells)
}

fn status(decisions: &DecisionsConfig) -> Value {
    let endpoint = decisions.endpoint.as_ref();
    json!({
        "configured": endpoint.is_some(),
        "endpoint": endpoint.map(|endpoint| &endpoint.name),
        "endpoint_origin": endpoint.map(|endpoint| endpoint.base_url.origin().ascii_serialization()),
        "protocol": endpoint.map(|endpoint| endpoint.protocol.as_str()),
        "model": endpoint.map(|endpoint| &endpoint.model),
        "timeout_ms": decisions.timeout_ms,
        "rerank_timeout_ms": decisions.rerank_timeout_ms,
        "browser_timeout_ms": decisions.browser_timeout_ms,
        "logging": decisions.log,
        "retention_days": decisions.log_retention_days,
        "features": decisions.features,
        "reachability": "not_probed",
    })
}

#[cfg(test)]
mod tests {
    use caudra_config::decisions::{
        DECISION_PRESETS, DecisionEndpoint, DecisionEndpointDef, DecisionProtocol, DecisionsConfig,
    };
    use caudra_storage::auth::save_decision_credentials;
    use caudra_storage::decisions::persist_active_decision_endpoint;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const NAME: &str = "tunnel";
    const BASE_URL: &str = "https://private-user:private-password@example.com/private-path?private-query#private-fragment";
    const ORIGIN: &str = "https://example.com";
    const NOT_PROBED: &str = "not_probed";
    const TUNNEL_BASE_URL: &str = "http://100.64.0.2:8080/v1";
    const TUNNEL_HOST: &str = "100.64.0.2:8080";
    const TUNNEL_MODEL: &str = "decision-1";
    const STORED_KEY: &str = "stored-decision-key";
    const UNSET_VARIABLE: &str = "TEST_CAUDRA_DECISION_LIST_UNSET_KEY";
    const EXPECTED_LIST: &str = "\
NAME      PROTOCOL  MODEL              HOST                               KEY    ACTIVE
google    google    gemini-decision-1  generativelanguage.googleapis.com  none
openai    openai    gpt-6-luna         api.openai.com                     none
tunnel    openai    decision-1         100.64.0.2:8080                    saved  active
typesafe  typesafe  jev-latest         (invalid)                          none
";

    fn providers() -> ProvidersConfig {
        let mut providers = ProvidersConfig::default();
        for preset in DECISION_PRESETS
            .iter()
            .filter(|preset| preset.protocol != DecisionProtocol::Copilot)
        {
            let mut def = preset.def();
            def.api_key_env = Some(UNSET_VARIABLE.into());
            providers.decisions.insert(preset.name.into(), def);
        }
        providers
            .decisions
            .get_mut(DECISION_PRESETS[0].name)
            .unwrap()
            .base_url = TUNNEL_BASE_URL.into();
        providers.decisions.insert(
            NAME.into(),
            DecisionEndpointDef {
                protocol: DecisionProtocol::OpenAI,
                base_url: TUNNEL_BASE_URL.into(),
                model: Some(TUNNEL_MODEL.into()),
                api_key_env: None,
                api_key: None,
                allow_http: Some(true),
                images: None,
                usage_provider: None,
            },
        );
        providers
    }

    #[test]
    fn list_renders_every_endpoint_with_its_key_and_active_marker() {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        save_decision_credentials(&dir, NAME, STORED_KEY).unwrap();
        persist_active_decision_endpoint(&dir, Some(NAME)).unwrap();

        let rows = decision_rows(&dir, &providers()).unwrap();

        assert_eq!(
            rows.iter().find(|row| row.name == NAME).unwrap().host,
            TUNNEL_HOST
        );
        assert_eq!(render_list(&rows), EXPECTED_LIST);
    }

    #[test]
    fn list_without_endpoints_points_at_login() {
        assert!(render_list(&[]).contains(DECISION_LOGIN_HINT));
    }

    #[test]
    fn status_without_an_endpoint_is_off() {
        let config = DecisionsConfig::default();

        let result = status(&config);

        assert_eq!(result["timeout_ms"], config.timeout_ms);
        assert_eq!(result["rerank_timeout_ms"], config.rerank_timeout_ms);
        assert_eq!(result["configured"], false);
        assert!(result["endpoint"].is_null());
        assert!(result["endpoint_origin"].is_null());
        assert!(result["protocol"].is_null());
        assert_eq!(result["reachability"], NOT_PROBED);
    }

    #[test_case(DecisionProtocol::TypeSafe, "typesafe"; "typesafe")]
    #[test_case(DecisionProtocol::OpenAI, "openai"; "openai")]
    fn status_exposes_only_the_endpoint_origin(protocol: DecisionProtocol, expected: &str) {
        let config = DecisionsConfig::default().with_endpoint(Some(DecisionEndpoint::new(
            NAME,
            protocol,
            BASE_URL.parse().unwrap(),
        )));

        let result = status(&config);

        assert_eq!(result["configured"], true);
        assert_eq!(result["endpoint"], NAME);
        assert_eq!(result["protocol"], expected);
        assert_eq!(result["endpoint_origin"], ORIGIN);
        assert!(!result.to_string().contains("private-"));
        assert_eq!(result["reachability"], NOT_PROBED);
    }
}
