//! Joins the shared `[decisions]` settings with the endpoint the user made
//! active, read from `providers.toml` and the `decisions.active` state row.

use caudra_config::atomic_file::Locking;
use caudra_config::decisions::{
    DecisionEndpoint, DecisionEndpointDef, DecisionProtocol, DecisionsConfig,
};
use caudra_config::named_endpoint::ApiKey;
use caudra_config::providers::ProvidersConfig;
use caudra_storage::StateDir;
use caudra_storage::active_endpoint::EndpointSelection;
use caudra_storage::auth::load_decision_credentials;
use tracing::warn;

use super::DecisionsError;
use crate::named_endpoints::{self, DecisionEndpoints, EndpointClass, KeyInput, Removed, Saved};

/// What [`save_decision_endpoint`] did, for the caller to report and, when
/// `active`, to rebuild the running engine from `endpoint`.
pub type SavedDecisionEndpoint = Saved<DecisionEndpoint>;

pub type RemovedDecisionEndpoint = Removed;

/// `name`'s endpoint from `providers.toml`, or `None` when it has no table.
/// A table that does not validate is an error, so a typo never reads as off.
pub fn resolve_decision_endpoint(
    providers: &ProvidersConfig,
    name: &str,
) -> Result<Option<DecisionEndpoint>, DecisionsError> {
    Ok(providers
        .decisions
        .get(name)
        .map(|def| def.resolve(name))
        .transpose()?)
}

/// `config` with the active endpoint injected: the node's own of that name,
/// or the one the hub it was chosen from lends now with its key, never the
/// other. `providers` is only read when an endpoint is active. An active
/// endpoint that is not used now turns decisions off with a warning
/// naming it and why.
pub fn resolve_active_decisions(
    config: &DecisionsConfig,
    state_dir: &StateDir,
    providers: impl FnOnce() -> ProvidersConfig,
) -> Result<DecisionsConfig, DecisionsError> {
    named_endpoints::finish_stopped_rename(state_dir);
    let endpoint = match DecisionEndpoints::ACTIVE.selection(state_dir) {
        Some(EndpointSelection::Own(name)) => {
            let providers = providers();
            let own = match resolve_decision_endpoint(&providers, &name)? {
                None => named_endpoints::renaming_to::<DecisionEndpoints>(state_dir, &name)
                    .map(|to| resolve_decision_endpoint(&providers, &to))
                    .transpose()?
                    .flatten(),
                own => own,
            };
            if own.is_none() {
                warn!(endpoint = %name, "active decision endpoint is not in providers.toml; decisions are off");
            }
            own
        }
        Some(EndpointSelection::Hub { hub, name }) => {
            let defined_here = providers().decisions.contains_key(&name);
            named_endpoints::hub_selection::<DecisionEndpoints>(&hub, &name, defined_here)
                .inspect_err(|lapse| warn!(endpoint = %name, %hub, ?lapse, "the hub's active decision endpoint is not used now; decisions are off"))
                .ok()
        }
        None => None,
    };
    Ok(config.clone().with_endpoint(endpoint))
}

/// The key `endpoint` sends: for one the hub lends, its lease alone; for a
/// Copilot one, the Copilot sign-in; else the saved key, else the global
/// value of its `api_key_env`.
pub fn endpoint_api_key(
    endpoint: &DecisionEndpoint,
    state_dir: &StateDir,
) -> Result<Option<ApiKey>, DecisionsError> {
    if endpoint.lent {
        return Ok(named_endpoints::lent_api_key::<DecisionEndpoints>(
            endpoint,
        )?);
    }
    if endpoint.protocol == DecisionProtocol::Copilot {
        return Ok(Some(named_endpoints::copilot_sign_in(endpoint)?));
    }
    let stored = load_decision_credentials(state_dir, &endpoint.name)?;
    Ok(endpoint.api_key(stored.map(|credentials| credentials.api_key))?)
}

/// Saves `name` as `def` in `providers.toml`, and `api_key` when it is not
/// blank; a blank key keeps the stored one while the destination stays. A
/// new endpoint becomes active. Re-keying an existing one keeps whichever
/// endpoint was active.
pub fn save_decision_endpoint(
    state_dir: &StateDir,
    name: &str,
    def: DecisionEndpointDef,
    api_key: Option<&str>,
) -> Result<SavedDecisionEndpoint, DecisionsError> {
    Ok(named_endpoints::save::<DecisionEndpoints>(
        state_dir,
        None,
        Locking::BestEffort,
        name,
        def,
        KeyInput::typed(api_key),
    )?
    .value)
}

/// Deletes `name`'s `providers.toml` table and stored key, and turns
/// decisions off when it was the active endpoint.
pub fn remove_decision_endpoint(
    state_dir: &StateDir,
    name: &str,
) -> Result<RemovedDecisionEndpoint, DecisionsError> {
    Ok(
        named_endpoints::remove::<DecisionEndpoints>(state_dir, None, Locking::BestEffort, name)?
            .value,
    )
}

/// Makes `name` the active endpoint once it resolves, or turns decisions off
/// for `None`. Answers the endpoint new sessions screen with.
pub fn use_decision_endpoint(
    state_dir: &StateDir,
    name: Option<&str>,
) -> Result<Option<DecisionEndpoint>, DecisionsError> {
    Ok(
        named_endpoints::activate::<DecisionEndpoints>(state_dir, None, Locking::BestEffort, name)?
            .value,
    )
}

#[cfg(test)]
mod tests {
    use caudra_config::api_key::ApiKeySetting;
    use caudra_config::decisions::DECISION_PRESETS;
    use caudra_config::named_endpoint::KeySource;
    use caudra_storage::auth::save_decision_credentials;
    use caudra_storage::decisions::persist_active_decision_endpoint;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const MISSING: &str = "gone";
    const STORED_KEY: &str = "stored-decision-key";
    const ENV_KEY: &str = "env-decision-key";
    const KEY_VARIABLE: &str = "TEST_CAUDRA_ACTIVE_DECISION_KEY";
    const PROVIDERS_UNREAD: &str = "providers.toml must not be read while decisions are off";

    fn state_dir() -> (TempDir, StateDir) {
        let tmp = TempDir::new().unwrap();
        let dir = StateDir::from_path(tmp.path().to_path_buf());
        (tmp, dir)
    }

    fn providers() -> ProvidersConfig {
        let mut providers = ProvidersConfig::default();
        for preset in &DECISION_PRESETS {
            let mut def = preset.def();
            def.api_key = Some(ApiKeySetting::env(KEY_VARIABLE));
            providers.decisions.insert(preset.name.into(), def);
        }
        providers
    }

    #[test]
    fn no_active_row_is_off_without_reading_providers() {
        let (_tmp, dir) = state_dir();
        let config = resolve_active_decisions(&DecisionsConfig::default(), &dir, || {
            panic!("{PROVIDERS_UNREAD}")
        })
        .unwrap();
        assert!(config.endpoint.is_none());
    }

    #[test]
    fn missing_active_endpoint_is_off() {
        let (_tmp, dir) = state_dir();
        persist_active_decision_endpoint(&dir, Some(MISSING)).unwrap();
        let config =
            resolve_active_decisions(&DecisionsConfig::default(), &dir, providers).unwrap();
        assert!(config.endpoint.is_none());
    }

    #[test]
    fn active_endpoint_joins_the_shared_settings() {
        let (_tmp, dir) = state_dir();
        let preset = &DECISION_PRESETS[1];
        persist_active_decision_endpoint(&dir, Some(preset.name)).unwrap();
        let shared = DecisionsConfig {
            log: true,
            ..DecisionsConfig::default()
        };
        let config = resolve_active_decisions(&shared, &dir, providers).unwrap();
        let endpoint = config.endpoint.as_ref().unwrap();
        assert_eq!(endpoint.name, preset.name);
        assert_eq!(endpoint.protocol, preset.protocol);
        assert!(config.log);
    }

    #[test]
    fn invalid_active_endpoint_is_an_error() {
        let (_tmp, dir) = state_dir();
        let preset = &DECISION_PRESETS[0];
        persist_active_decision_endpoint(&dir, Some(preset.name)).unwrap();
        let mut broken = providers();
        broken.decisions.get_mut(preset.name).unwrap().base_url = "http://192.0.2.1".into();
        assert!(resolve_active_decisions(&DecisionsConfig::default(), &dir, || broken).is_err());
    }

    #[test_case(Some(STORED_KEY), Some(ENV_KEY), Some((STORED_KEY, KeySource::Stored)); "stored_over_env")]
    #[test_case(None, Some(ENV_KEY), Some((ENV_KEY, KeySource::Environment)); "env_fallback")]
    #[test_case(None, None, None; "keyless")]
    fn endpoint_key_prefers_the_saved_one(
        stored: Option<&str>,
        environment: Option<&str>,
        expected: Option<(&str, KeySource)>,
    ) {
        let (_tmp, dir) = state_dir();
        let preset = &DECISION_PRESETS[0];
        if let Some(key) = stored {
            save_decision_credentials(&dir, preset.name, key).unwrap();
        }
        match environment {
            Some(value) => unsafe { std::env::set_var(KEY_VARIABLE, value) },
            None => unsafe { std::env::remove_var(KEY_VARIABLE) },
        }
        let endpoint = resolve_decision_endpoint(&providers(), preset.name)
            .unwrap()
            .unwrap();
        let key = endpoint_api_key(&endpoint, &dir).unwrap();
        unsafe { std::env::remove_var(KEY_VARIABLE) };
        assert_eq!(
            key.map(|key| (key.value, key.source)),
            expected.map(|(value, source)| (value.to_owned(), source))
        );
    }
}
