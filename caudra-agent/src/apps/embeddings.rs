//! `ctx.embeddings` in an agent process: each call reads the embedding endpoint active now, and
//! books its spend in the usage ledger as apps', since no session runs an app call.

use std::sync::{Mutex, PoisonError};

use caudra_apps::health::EndpointReadiness;
use caudra_apps::{
    EmbeddingCall, EmbeddingKind, EndpointCause, EndpointFailure, FailureKind, HostFailure,
};
use caudra_config::embeddings::EmbeddingEndpoint;
use caudra_config::named_endpoint::ApiKey;
use caudra_config::providers::ProvidersConfig;
use caudra_config::spaces::SpaceContext;
use caudra_providers::embeddings::EmbeddingError;
use caudra_storage::StateDir;
use caudra_storage::endpoint_usage::UsageClass;
use caudra_storage::usage_ledger::{LedgerPurpose, TurnUsage};
use serde_json::Value;
use tracing::warn;

use super::endpoints::{self, KeyPrint, answer_within, key_print, unavailable};
use crate::agent::budget::write_rows;
use crate::cancel::CancelToken;
use crate::decisions::script::{FORBIDDEN, PAYMENT_REQUIRED, TOO_MANY_REQUESTS, UNAUTHORIZED};
use crate::embeddings::script::{self, CallError, Embedder, Spent};
use crate::embeddings::{EmbeddingsError, resolve_active_embedding_endpoint};

pub const NO_STATE: &str = "embeddings need the state directory, which this process has none of";
pub const KEY_REFUSED: &str =
    "the embedding endpoint refused its key: save another with `caudra auth login --embedding`";
pub const ACCESS_REFUSED: &str = "the embedding endpoint took its key but refused access to the model, for the key's plan or region: choose another model or key on the Models page";
pub const OVER_BUDGET: &str = "the embedding endpoint's quota or rate limit is spent";

/// Where a publish says an app's texts go: `-> <endpoint host>`, or `(not configured)`.
pub fn embeddings_target() -> String {
    let endpoint = StateDir::resolve().ok().and_then(|state| {
        resolve_active_embedding_endpoint(&state, ProvidersConfig::load)
            .ok()
            .flatten()
    });
    endpoints::target(
        endpoint
            .as_ref()
            .map(|endpoint| (endpoint.name.as_str(), &endpoint.base_url)),
    )
}

/// Whether `ctx.embeddings` of an app of `state` could answer now, as far as this process knows
/// without asking the endpoint. Blocks.
pub fn readiness(state: &StateDir) -> EndpointReadiness {
    let resolved = script::active_endpoint(state, ProvidersConfig::load)
        .map(|(endpoint, key)| print(&endpoint, key.as_ref()))
        .map_err(|error| refused(error.into()));
    endpoints::readiness(state, UsageClass::Embeddings, resolved)
}

/// Asks `call` in `space` of the endpoint active in `state`, remembering whether it refused its
/// key. Blocks.
pub(crate) fn embed(
    state: &StateDir,
    space: &SpaceContext,
    call: EmbeddingCall,
    cancel: &CancelToken,
) -> Result<Value, EndpointFailure> {
    let (endpoint, key) = script::active_endpoint(state, ProvidersConfig::load)
        .map_err(|error| refused(error.into()))?;
    let print = print(&endpoint, key.as_ref());
    let embedder = Embedder::new(endpoint, key.as_ref(), space)
        .map_err(|error| refused(CallError::Failed(error)))?;
    let spent = Mutex::default();
    let answer = ask(&embedder, &call, &spent, cancel);
    book(
        state,
        spent.into_inner().unwrap_or_else(PoisonError::into_inner),
    );
    endpoints::remember(state, UsageClass::Embeddings, print, &answer);
    answer
}

/// The failure a host without a state directory answers.
pub(crate) fn stateless() -> EndpointFailure {
    unavailable(NO_STATE, EndpointCause::NotConfigured)
}

fn print(endpoint: &EmbeddingEndpoint, key: Option<&ApiKey>) -> KeyPrint {
    key_print(&endpoint.name, &endpoint.base_url, key)
}

fn ask(
    embedder: &Embedder,
    call: &EmbeddingCall,
    spent: &Mutex<Vec<Spent>>,
    cancel: &CancelToken,
) -> Result<Value, EndpointFailure> {
    let keep = |one: Spent| {
        spent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(one);
    };
    answer_within(call.timeout, cancel, async {
        match call.kind {
            EmbeddingKind::Embed => {
                let request = script::embed_request(&call.arguments).map_err(refused)?;
                embedder.embed(&request, &keep, cancel).await
            }
            EmbeddingKind::Rank => {
                let request = script::rank_request(&call.arguments).map_err(refused)?;
                embedder.rank(&request, &keep, cancel).await
            }
        }
        .map_err(refused)
    })
}

fn book(state: &StateDir, spent: Vec<Spent>) {
    if spent.is_empty() {
        return;
    }
    let rows: Vec<TurnUsage> = spent
        .into_iter()
        .map(|spent| TurnUsage {
            provider: spent.provider,
            provider_account: String::new(),
            model: spent.model,
            cwd: String::new(),
            purpose: LedgerPurpose::App,
            input: spent.tokens,
            output: 0,
            cache_creation: 0,
            cache_read: 0,
            cost: spent.cost,
            subscription: false,
        })
        .collect();
    if let Err(error) = write_rows(state, &rows) {
        warn!(%error, "an app's embedding spend was not booked");
    }
}

fn refused(error: CallError) -> EndpointFailure {
    let message = error.to_string();
    let status = match error {
        CallError::Refused(refusal) => return super::refused(refusal).into(),
        CallError::Type(_) | CallError::Value(_) => {
            return HostFailure::new(FailureKind::InvalidArgument, message).into();
        }
        CallError::Setup(EmbeddingsError::NotConfigured) => {
            return unavailable(message, EndpointCause::NotConfigured);
        }
        CallError::Setup(EmbeddingsError::NoKey | EmbeddingsError::Credential(_)) => {
            return unavailable(message, EndpointCause::Credential);
        }
        CallError::Failed(EmbeddingError::Timeout(_)) => {
            return HostFailure::new(FailureKind::Timeout, message).into();
        }
        CallError::Failed(EmbeddingError::Http { status, .. }) => status,
        CallError::Setup(_) | CallError::Failed(_) | CallError::Cancelled => {
            return HostFailure::new(FailureKind::Unavailable, message).into();
        }
    };
    match status {
        UNAUTHORIZED => unavailable(KEY_REFUSED, EndpointCause::Refused),
        FORBIDDEN => unavailable(ACCESS_REFUSED, EndpointCause::Forbidden),
        PAYMENT_REQUIRED | TOO_MANY_REQUESTS => unavailable(OVER_BUDGET, EndpointCause::Budget),
        _ => HostFailure::new(FailureKind::Unavailable, message).into(),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use caudra_storage::usage_ledger::UsageLedger;
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::embeddings::testing::{REFUSED_TEXT, SPEC, Server, TOKENS_PER_TEXT, active_state};

    const TIMEOUT: Duration = Duration::from_secs(30);
    const NOT_FOUND: u16 = 404;
    const LEVEL: &str = "scout";

    fn by_length(text: &str) -> Vec<f32> {
        vec![1.0, text.len() as f32]
    }

    fn call(kind: EmbeddingKind, arguments: Value) -> EmbeddingCall {
        EmbeddingCall {
            kind,
            arguments: arguments.as_object().unwrap().clone(),
            timeout: TIMEOUT,
        }
    }

    fn asked(call: &EmbeddingCall) -> (Result<Value, EndpointFailure>, Vec<Spent>) {
        asked_in(&SpaceContext::detached(), call)
    }

    fn asked_in(
        space: &SpaceContext,
        call: &EmbeddingCall,
    ) -> (Result<Value, EndpointFailure>, Vec<Spent>) {
        let server = Server::start(by_length);
        let (_dir, state) = active_state();
        let embedder = Embedder::active(&state, || server.providers(), space).unwrap();
        let spent = Mutex::default();
        let answer = ask(&embedder, call, &spent, &CancelToken::none());
        (answer, spent.into_inner().unwrap())
    }

    #[test]
    fn a_rank_answers_and_files_its_spend_as_the_apps() {
        let (answer, spent) = asked(&call(
            EmbeddingKind::Rank,
            json!({ "query": "aaaa", "texts": ["a", "aaaa"], "top_k": 1 }),
        ));
        assert_eq!(answer.unwrap(), json!([{ "index": 1, "score": 1.0 }]));

        let (_dir, state) = active_state();
        book(&state, spent);

        let rows = UsageLedger::open(&state).unwrap().buckets(None).unwrap();
        assert!(
            rows.iter()
                .all(|row| row.purpose == LedgerPurpose::App.storage_name())
        );
        assert_eq!(
            rows.iter().map(|row| row.input).sum::<u64>(),
            3 * TOKENS_PER_TEXT
        );
    }

    #[test]
    fn a_spent_quota_names_its_cause() {
        let (answer, _) = asked(&call(
            EmbeddingKind::Embed,
            json!({ "texts": [REFUSED_TEXT] }),
        ));
        assert_eq!(answer.unwrap_err().cause, Some(EndpointCause::Budget));
    }

    /// Without a cause, the app's health stays what the endpoint last made it.
    #[test]
    fn a_refusal_of_the_space_is_no_fault_of_the_endpoint() {
        let limits = json!({ "models": { "embeddings": { "except": [SPEC] } } });
        let space = SpaceContext::detached()
            .with_limits(LEVEL, serde_json::from_value(limits).unwrap())
            .unwrap();
        let call = call(EmbeddingKind::Embed, json!({ "texts": ["a"] }));
        let failed = asked_in(&space, &call).0.unwrap_err();
        assert_eq!(failed.failure.kind, FailureKind::Refused);
        assert_eq!(failed.cause, None);
    }

    #[test]
    fn a_malformed_call_is_the_apps_to_fix() {
        let (answer, _) = asked(&call(EmbeddingKind::Embed, json!({ "texts": [1] })));
        let failed = answer.unwrap_err();
        assert_eq!(failed.failure.kind, FailureKind::InvalidArgument);
        assert_eq!(failed.cause, None);
    }

    #[test_case(CallError::Setup(EmbeddingsError::NotConfigured), Some(EndpointCause::NotConfigured) ; "none_set_up")]
    #[test_case(CallError::Setup(EmbeddingsError::NoKey), Some(EndpointCause::Credential) ; "no_key")]
    #[test_case(http(UNAUTHORIZED), Some(EndpointCause::Refused) ; "a_refused_key")]
    #[test_case(http(FORBIDDEN), Some(EndpointCause::Forbidden) ; "a_forbidden_model")]
    #[test_case(http(PAYMENT_REQUIRED), Some(EndpointCause::Budget) ; "an_unpaid_plan")]
    #[test_case(http(NOT_FOUND), None ; "another_status")]
    fn a_failure_names_its_cause(error: CallError, cause: Option<EndpointCause>) {
        let failed = refused(error);
        assert_eq!(failed.failure.kind, FailureKind::Unavailable);
        assert_eq!(failed.cause, cause);
    }

    fn http(status: u16) -> CallError {
        CallError::Failed(EmbeddingError::Http {
            status,
            message: None,
        })
    }
}
