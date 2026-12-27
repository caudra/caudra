//! `ctx.embeddings`: the user's embedding endpoint, which ranks texts by similarity of meaning or
//! answers their vectors. [`check`] holds a call to what the app declared and to the run's
//! limits, and [`perform`] hands its arguments to the host as JSON, which reads them and asks the
//! endpoint. Neither the effect nor the run ledger keeps the texts.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::endpoints::{Signature, admit};
use crate::engine::Effect;
use crate::host::{AppHost, Redactor};
use crate::http::{Performed, Refusal, failed};

/// The most embedding calls one run may make.
pub const MAX_EMBEDDING_CALLS: u32 = 16;
/// The most texts one `embed` call takes, whose vectors must fit the result a snippet of the
/// `code` tool can receive.
pub const MAX_EMBED_TEXTS: usize = 256;
/// The most texts one `rank` call takes.
pub const MAX_RANK_TEXTS: usize = 2_048;
pub const UNDECLARED_EMBEDDINGS: &str = "ctx.embeddings needs `embeddings: true` in meta.uses";
pub const TOO_MANY_TEXTS: &str = "takes at most";
const TEXTS: &str = "texts";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbeddingKind {
    /// `embed(texts, options?)`: `{ vectors, model, dimensions }`.
    Embed,
    /// `rank(query, texts, options?)`: `[{ index, score }]`, best first.
    Rank,
}

/// A checked embedding call, its arguments as the guest gave them in one map: `texts`, `role`,
/// `dimensions` and `timeout_ms` for [`EmbeddingKind::Embed`], and `query`, `texts`, `top_k`,
/// `dimensions` and `timeout_ms` for [`EmbeddingKind::Rank`].
#[derive(Debug, Clone, PartialEq)]
pub struct EmbeddingCall {
    pub kind: EmbeddingKind,
    pub arguments: Map<String, Value>,
    /// What the call's wall time has left.
    pub timeout: Duration,
}

/// A call waiting for its turn, its arguments not yet read beyond their shape.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Pending {
    kind: EmbeddingKind,
    arguments: Map<String, Value>,
    texts: usize,
}

/// The call the guest asked for, refused when the app did not declare embeddings, the run made
/// its last one, or an option is not the call's.
pub(crate) fn check(
    kind: EmbeddingKind,
    arguments: Value,
    declared: bool,
    made: u32,
) -> Result<Pending, Refusal> {
    admit(
        declared,
        UNDECLARED_EMBEDDINGS,
        made,
        MAX_EMBEDDING_CALLS,
        "embedding",
    )?;
    let (signature, max) = match kind {
        EmbeddingKind::Embed => (
            Signature {
                call: kind.call(),
                arguments: &[TEXTS],
                options: &["role", "dimensions", "timeout_ms"],
                items: TEXTS,
            },
            MAX_EMBED_TEXTS,
        ),
        EmbeddingKind::Rank => (
            Signature {
                call: kind.call(),
                arguments: &["query", TEXTS],
                options: &["top_k", "dimensions", "timeout_ms"],
                items: TEXTS,
            },
            MAX_RANK_TEXTS,
        ),
    };
    let (arguments, texts) = signature.read(arguments)?;
    if texts > max {
        return Err(Refusal::Invalid(format!(
            "{} {TOO_MANY_TEXTS} {max} texts; filter the list first or split it",
            signature.call
        )));
    }
    Ok(Pending {
        kind,
        arguments,
        texts,
    })
}

/// Hands the call to the host; the guest gets the endpoint's answer or the host's failure.
pub(crate) fn perform(
    pending: Pending,
    host: &dyn AppHost,
    timeout: Duration,
    redactor: &Redactor,
) -> Performed {
    let answer = host.embed(EmbeddingCall {
        kind: pending.kind,
        arguments: pending.arguments,
        timeout,
    });
    let (error, cause) = match &answer {
        Ok(_) => (None, None),
        Err(failure) => (Some(failure.failure.kind), failure.cause),
    };
    Performed {
        effect: Effect::Embedding {
            call: pending.kind,
            items: pending.texts,
            error,
            cause,
        },
        settlement: match answer {
            Ok(answer) => Ok(answer.to_string()),
            Err(failure) => Err(failed(&failure.failure, redactor)),
        },
        halt: None,
    }
}

impl EmbeddingKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Embed => "embed",
            Self::Rank => "rank",
        }
    }

    fn call(self) -> String {
        format!("ctx.embeddings.{}", self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::{
        EmbeddingKind, MAX_EMBED_TEXTS, MAX_EMBEDDING_CALLS, MAX_RANK_TEXTS, Refusal,
        TOO_MANY_TEXTS, UNDECLARED_EMBEDDINGS, Value, check,
    };
    use crate::endpoints::UNKNOWN_OPTION;
    use crate::engine::ErrorKind;

    #[test_case(false, 0, ErrorKind::Capability, UNDECLARED_EMBEDDINGS ; "undeclared")]
    #[test_case(true, MAX_EMBEDDING_CALLS, ErrorKind::Limit, "a run makes at most 16 embedding calls" ; "past_the_limit")]
    fn a_call_the_run_may_not_make_stops_it(
        declared: bool,
        made: u32,
        kind: ErrorKind,
        wanted: &str,
    ) {
        let refusal = check(
            EmbeddingKind::Embed,
            json!({ "texts": ["a"] }),
            declared,
            made,
        );

        assert!(
            matches!(refusal, Err(Refusal::Stop(stopped, reason)) if stopped == kind && reason == wanted)
        );
    }

    #[test_case(EmbeddingKind::Embed, json!({ "texts": ["a"], "top_k": 3 }), UNKNOWN_OPTION ; "a_rank_option_on_embed")]
    #[test_case(EmbeddingKind::Embed, json!({ "texts": vec!["a"; MAX_EMBED_TEXTS + 1] }), TOO_MANY_TEXTS ; "too_many_to_embed")]
    #[test_case(EmbeddingKind::Rank, json!({ "query": "q", "texts": vec!["a"; MAX_RANK_TEXTS + 1] }), TOO_MANY_TEXTS ; "too_many_to_rank")]
    fn a_call_that_does_not_hold_is_catchable(kind: EmbeddingKind, arguments: Value, wanted: &str) {
        let refusal = check(kind, arguments, true, 0);

        assert!(matches!(refusal, Err(Refusal::Invalid(reason)) if reason.contains(wanted)));
    }
}
