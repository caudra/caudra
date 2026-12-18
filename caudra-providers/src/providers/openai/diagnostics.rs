use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use caudra_storage::log::target;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tracing::{Level, debug, enabled};

use crate::CacheKey;
use crate::providers::ResolvedAuth;

const MAX_BRANCHES: usize = 64;
const MAX_ID_BYTES: usize = 256;
const MAX_MODEL_BYTES: usize = 64;
const TTL: Duration = Duration::from_secs(300);
const MISS_REASONS: &[&str] = &[
    "model_changed",
    "prompt_cache_key_changed",
    "service_tier_changed",
    "tools_changed",
    "text_format_changed",
    "reasoning_effort_changed",
    "verbosity_changed",
    "context_compacted",
    "input_changed",
];

type Scope = ([u8; 32], &'static str);

#[derive(Default)]
pub(super) struct Diagnostics {
    entries: Arc<Mutex<VecDeque<Entry>>>,
}

struct Entry {
    scope: Arc<Scope>,
    baseline: Option<(Instant, String)>,
}

pub(super) struct Attempt {
    entries: Arc<Mutex<VecDeque<Entry>>>,
    scope: Arc<Scope>,
    model: Option<String>,
    completed: Option<String>,
}

fn scope(
    auth: &ResolvedAuth,
    url: &str,
    key: Option<&CacheKey>,
    purpose: Option<&str>,
) -> Option<Scope> {
    let purpose = match purpose? {
        "chat" => "chat",
        "subagent" => "subagent",
        _ => return None,
    };
    let key = key?.as_str();
    let authenticated = auth.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("authorization") && !value.trim().is_empty()
    });
    if key.is_empty() || url.is_empty() || !authenticated {
        return None;
    }
    let mut hash = Sha256::new();
    let mut add = |part: &str| {
        hash.update(part.len().to_le_bytes());
        hash.update(part.as_bytes());
    };
    add(url);
    add(key);
    for (name, value) in &auth.headers {
        add(name);
        add(value);
    }
    Some((hash.finalize().into(), purpose))
}

impl Diagnostics {
    pub(super) fn begin(
        &self,
        auth: &ResolvedAuth,
        url: &str,
        key: Option<&CacheKey>,
        purpose: Option<&str>,
        body: &mut Value,
    ) -> Option<Attempt> {
        if !enabled!(target: target::PROVIDER, Level::DEBUG) {
            return None;
        }
        self.reserve(scope(auth, url, key, purpose)?, body)
    }

    #[cfg(test)]
    pub(super) fn test_attempt(&self, body: &mut Value) -> Attempt {
        self.reserve(([0; 32], "chat"), body).unwrap()
    }

    fn reserve(&self, scope: Scope, body: &mut Value) -> Option<Attempt> {
        let mut entries = self.entries.lock().ok()?;
        entries.retain(|e| e.baseline.as_ref().is_none_or(|(at, _)| at.elapsed() < TTL));
        let baseline = entries
            .iter()
            .position(|e| *e.scope == scope)
            .and_then(|i| entries.remove(i))
            .and_then(|e| e.baseline);
        if let Some((_, id)) = &baseline {
            body["prompt_cache_options"]["comparison_response_id"] = Value::String(id.clone());
        }
        if entries.len() == MAX_BRANCHES {
            entries.pop_front();
        }
        // Equal digests share a baseline; only the newest allocation can advance it.
        let scope = Arc::new(scope);
        entries.push_back(Entry {
            scope: scope.clone(),
            baseline,
        });
        Some(Attempt {
            entries: self.entries.clone(),
            scope,
            model: body["model"]
                .as_str()
                .filter(|name| {
                    name.len() <= MAX_MODEL_BYTES
                        && name.starts_with("gpt-")
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
                })
                .map(str::to_owned),
            completed: None,
        })
    }
}

impl Attempt {
    pub(super) fn observe(&mut self, response: &Value) {
        self.completed = None;
        if response["status"] != "completed" {
            return;
        }
        self.completed = response["id"]
            .as_str()
            .filter(|id| {
                id.len() <= MAX_ID_BYTES
                    && id.starts_with("resp_")
                    && id.len() > "resp_".len()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
            .map(str::to_owned);
        let result = parse(&response["prompt_cache_diagnostics"]);
        let usage = &response["usage"];
        let details = &usage["input_tokens_details"];
        debug!(target: target::PROVIDER,
            purpose = self.scope.1,
            model = self.model.as_deref(),
            outcome = result.outcome,
            reason = result.reason,
            comparison_reusable_tokens = result.reusable,
            cache_missed_tokens = result.missed,
            input_tokens = usage["input_tokens"].as_u64(),
            cached_tokens = details["cached_tokens"].as_u64(),
            cache_write_tokens = details["cache_write_tokens"].as_u64(),
            "OpenAI prompt cache diagnostics"
        );
    }

    pub(super) fn finish(self) {
        if let Some(id) = self.completed
            && let Ok(mut entries) = self.entries.lock()
            && let Some(entry) = entries
                .iter_mut()
                .find(|e| Arc::ptr_eq(&e.scope, &self.scope))
        {
            entry.baseline = Some((Instant::now(), id));
        }
    }
}

#[derive(Default)]
struct Comparison {
    outcome: &'static str,
    reason: Option<&'static str>,
    missed: Option<u64>,
    reusable: Option<u64>,
}

fn parse(value: &Value) -> Comparison {
    let reason = MISS_REASONS.iter().copied().find(|&r| value["reason"] == r);
    let outcome = match (
        value["type"].as_str(),
        reason,
        value["cache_missed_tokens"].as_u64(),
    ) {
        (Some("cache_hit"), _, _) => "cache_hit",
        (Some("comparison_response_not_found"), _, _) => "comparison_response_not_found",
        (Some("unavailable"), _, _) => "unavailable",
        (Some("cache_miss"), Some(reason), Some(missed)) => {
            return Comparison {
                outcome: "cache_miss",
                reason: Some(reason),
                missed: Some(missed),
                reusable: value["comparison_reusable_tokens"].as_u64(),
            };
        }
        _ if value.is_null() => "absent",
        _ => "invalid",
    };
    Comparison {
        outcome,
        ..Comparison::default()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use test_case::test_case;
    use tracing::dispatcher::{Dispatch, with_default};

    use super::{Attempt, Diagnostics, MAX_BRANCHES, MAX_ID_BYTES, Scope, TTL, parse, scope};
    use crate::CacheKey;
    use crate::providers::ResolvedAuth;

    const MAIN: Scope = ([0; 32], "chat");
    const FIRST: &str = "resp_first";
    const SECOND: &str = "resp_second";

    fn start(state: &Diagnostics, key: Scope, expected: Option<&str>) -> Attempt {
        let mut body = json!({});
        let attempt = state.reserve(key, &mut body).unwrap();
        match expected {
            Some(id) => assert_eq!(
                body,
                json!({"prompt_cache_options":{"comparison_response_id":id}})
            ),
            None => assert_eq!(body, json!({})),
        }
        attempt
    }

    fn complete(mut attempt: Attempt, id: &str) {
        attempt.observe(&json!({"status":"completed", "id":id}));
        attempt.finish();
    }

    #[test]
    fn disabled_debug_never_sends_or_reserves_a_comparison() {
        let state = Diagnostics::default();
        let auth = ResolvedAuth::bearer("one");
        let key = CacheKey::task(None, "main");
        let main = scope(&auth, "responses", Some(&key), Some("chat")).unwrap();
        complete(start(&state, main, None), FIRST);
        let mut body = json!({});
        let attempt = with_default(&Dispatch::none(), || {
            state.begin(&auth, "responses", Some(&key), Some("chat"), &mut body)
        });
        assert!(attempt.is_none());
        assert_eq!(body, json!({}));
    }

    #[test]
    fn only_keyed_conversations_with_the_same_identity_compare() {
        let auth = ResolvedAuth::bearer("one");
        let key = CacheKey::task(None, "main");
        let task = CacheKey::task(None, "task");
        let chat = Some("chat");
        let endpoint = "responses";
        let main = scope(&auth, endpoint, Some(&key), chat).unwrap();
        let state = Diagnostics::default();
        complete(start(&state, main, None), FIRST);
        for other in [
            scope(&ResolvedAuth::bearer("two"), endpoint, Some(&key), chat),
            scope(&auth, "other", Some(&key), chat),
            scope(&auth, endpoint, Some(&key), Some("subagent")),
            scope(&auth, endpoint, Some(&task), Some("subagent")),
        ] {
            complete(start(&state, other.unwrap(), None), SECOND);
        }
        start(&state, main, Some(FIRST));
        start(&Diagnostics::default(), main, None);
        assert!(scope(&auth, endpoint, None, chat).is_none());
        for purpose in [None, Some("btw"), Some("title")] {
            assert!(scope(&auth, endpoint, Some(&key), purpose).is_none());
        }
    }

    #[test_case(true ; "newer_finishes_first")]
    #[test_case(false ; "newer_canceled_after_observation")]
    fn stale_completions_never_advance(newer_succeeds: bool) {
        let state = Diagnostics::default();
        complete(start(&state, MAIN, None), FIRST);
        let older = start(&state, MAIN, Some(FIRST));
        let mut newer = start(&state, MAIN, Some(FIRST));
        newer.observe(&json!({"status":"completed", "id":SECOND}));
        if newer_succeeds {
            newer.finish();
        } else {
            drop(newer);
        }
        complete(older, "resp_stale");
        start(
            &state,
            MAIN,
            Some(if newer_succeeds { SECOND } else { FIRST }),
        );
    }

    #[test_case("failed", SECOND)]
    #[test_case("incomplete", SECOND)]
    #[test_case("cancelled", SECOND)]
    #[test_case("completed", "resp_bad\n")]
    #[test_case("completed", &"resp_".repeat(MAX_ID_BYTES))]
    fn unusable_responses_keep_the_baseline(status: &str, id: &str) {
        let state = Diagnostics::default();
        complete(start(&state, MAIN, None), FIRST);
        let mut next = start(&state, MAIN, Some(FIRST));
        next.observe(&json!({"status":status,"id":id}));
        next.finish();
        start(&state, MAIN, Some(FIRST));
    }

    #[test]
    fn expiry_and_eviction_cannot_resurrect_a_baseline() {
        let state = Diagnostics::default();
        complete(start(&state, MAIN, None), FIRST);
        state.entries.lock().unwrap()[0]
            .baseline
            .as_mut()
            .unwrap()
            .0 -= TTL;
        let stale = start(&state, MAIN, None);
        for i in 1..=MAX_BRANCHES {
            start(&state, ([i as u8; 32], "chat"), None);
        }
        assert_eq!(state.entries.lock().unwrap().len(), MAX_BRANCHES);
        complete(start(&state, MAIN, None), SECOND);
        complete(stale, FIRST);
        start(&state, MAIN, Some(SECOND));
    }

    #[test_case(Value::Null, "absent")]
    #[test_case(json!({"type":"cache_hit"}), "cache_hit")]
    #[test_case(json!({"type":"comparison_response_not_found"}), "comparison_response_not_found")]
    #[test_case(json!({"type":"unavailable"}), "unavailable")]
    #[test_case(json!({"type":"private text"}), "invalid")]
    #[test_case(json!({"type":"cache_miss","reason":"private text","cache_missed_tokens":50}), "invalid")]
    #[test_case(json!({"type":"cache_miss","cache_missed_tokens":-1}), "invalid")]
    fn non_misses_expose_only_the_outcome(value: Value, outcome: &str) {
        let result = parse(&value);
        assert_eq!(result.outcome, outcome);
        assert_eq!(
            (result.reason, result.missed, result.reusable),
            (None, None, None)
        );
    }

    #[test_case("tools_changed")]
    #[test_case("model_changed")]
    fn miss_reasons_are_allowlisted(reason: &str) {
        let result = parse(&json!({
            "type":"cache_miss", "reason":reason,
            "cache_missed_tokens":50, "comparison_reusable_tokens":100
        }));
        assert_eq!(result.outcome, "cache_miss");
        assert_eq!(result.reason, Some(reason));
        assert_eq!((result.missed, result.reusable), (Some(50), Some(100)));
    }
}
