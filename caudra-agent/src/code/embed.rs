//! The `embeddings` module: `embeddings.rank()` and `embeddings.embed()` in a snippet, sent to
//! the active embedding endpoint, so a snippet can sort many texts by meaning before any of them
//! reaches the context.

use std::sync::Arc;

use caudra_config::providers::ProvidersConfig;
use caudra_providers::embeddings::EmbeddingError;
use caudra_providers::{Billing, TokenUsage};
use caudra_storage::StateDir;
use caudra_storage::usage_ledger::LedgerPurpose;
use serde_json::{Map, Value};

use super::args::bind;
use super::gateway::Permission;
use super::module::{
    CallFailure, CallRun, HostCallPlan, HostModule, MemberDoc, ModuleDoc, Prepared, Reach,
};
use super::names::{EMBED_HELPER, EMBEDDINGS_MODULE, RANK_HELPER};
use super::output::CodeCall;
use super::runner::{ScriptCall, ScriptError, ScriptErrorKind};
use super::types::{Fallback, Param, Type};
use crate::embeddings::EmbeddingsError;
use crate::embeddings::script::{
    CallError, DIMENSIONS_FIELD, DIMENSIONS_PARAM, EmbedRequest, Embedder, INDEX_FIELD,
    MODEL_FIELD, QUERY_PARAM, ROLE_PARAM, RankRequest, SCORE_FIELD, Spent, TEXTS_PARAM,
    TIMEOUT_PARAM, TOP_K_PARAM, VECTORS_FIELD, embed_request, is_active, rank_request,
};
use crate::mcp::code::signature::one_line;
use crate::mcp::output::{McpBlock, McpOutput};
use crate::tools::json_repair::ToolSpend;
use crate::tools::{ToolContext, ToolFailure};

/// The module's page, and what the `# MCP servers` reminder says while an endpoint is active.
pub const GUIDANCE: &str = "`await embeddings.rank(query, texts, { top_k })` sorts up to 2,048 strings by similarity of meaning: `[{ index, score }]`, best first. Use it to shortlist more texts than `decisions.rerank` takes, then judge the shortlist with `await decisions.rerank(query, top.map(t => texts[t.index]))`, whose `index` points into `top`. `score` is a cosine similarity, not a probability, and its scale differs per model, so never cut at a fixed score. `await embeddings.embed(texts)` returns the vectors, to deduplicate or cluster.";

const TEXTS: Param = Param::required(
    TEXTS_PARAM,
    Type::List(&Type::Str),
    "Up to 32 KiB each and 2 MiB together.",
);
const DIMENSIONS_OPTION: Param = Param::optional(
    DIMENSIONS_PARAM,
    Type::Int,
    Fallback::Null,
    "The vector width to use instead of the endpoint's, for a model trained for shorter vectors (Matryoshka).",
);
const TIMEOUT_OPTION: Param = Param::optional(
    TIMEOUT_PARAM,
    Type::Int,
    Fallback::Null,
    "How long each request waits, in milliseconds: 30,000 by default.",
);
pub static DOC: ModuleDoc = ModuleDoc {
    cues: &[],
    namespace: EMBEDDINGS_MODULE,
    reach: Reach::Local,
    summary: "`embeddings`: rank many texts by meaning; vectors",
    page: GUIDANCE,
    members: &[
        MemberDoc {
            name: RANK_HELPER,
            params: &[
                Param::required(QUERY_PARAM, Type::Str, "What the texts are compared with."),
                TEXTS,
                Param::optional(
                    TOP_K_PARAM,
                    Type::Int,
                    Fallback::Null,
                    "Keeps at most this many.",
                ),
                DIMENSIONS_OPTION,
                TIMEOUT_OPTION,
            ],
            returns: Type::List(&Type::Dict),
            replay_safe: false,
            read_first: false,
            page: "Returns `[{ index, score }]` best first, for up to 2,048 texts. `score` is the cosine similarity with the query, from -1 to 1. It asks no permission, and works while planning.",
        },
        MemberDoc {
            name: EMBED_HELPER,
            params: &[
                TEXTS,
                Param::optional(
                    ROLE_PARAM,
                    Type::Str,
                    Fallback::Null,
                    "`\"query\"` or `\"document\"`, when the vectors serve a search. Leave it out to compare the texts with each other.",
                ),
                DIMENSIONS_OPTION,
                TIMEOUT_OPTION,
            ],
            returns: Type::Dict,
            replay_safe: false,
            read_first: false,
            page: "Returns `{ vectors, model, dimensions }` for up to 256 texts, a vector for each in their order. Each has length 1, so the dot product of two is their cosine similarity. Vectors of different models or widths cannot be compared. Keep them in the snippet: a printed vector is thousands of tokens.",
        },
    ],
};
const RANK_CALL: &str = "embeddings.rank";
const EMBED_CALL: &str = "embeddings.embed";
const RANK_PARAMS: &[&str] = &[
    QUERY_PARAM,
    TEXTS_PARAM,
    TOP_K_PARAM,
    DIMENSIONS_PARAM,
    TIMEOUT_PARAM,
];
const EMBED_PARAMS: &[&str] = &[TEXTS_PARAM, ROLE_PARAM, DIMENSIONS_PARAM, TIMEOUT_PARAM];
const NO_TEXTS: &str = "no texts";
/// Ranked texts a call's row shows.
const SHOWN_RANKS: usize = 10;
const LABEL_CHARS: usize = 80;

impl From<CallError> for ScriptError {
    fn from(error: CallError) -> Self {
        let kind = match &error {
            CallError::Type(_) => ScriptErrorKind::Type,
            CallError::Value(_) => ScriptErrorKind::Value,
            CallError::Refused(_) => ScriptErrorKind::Permission,
            CallError::Setup(_) | CallError::Failed(_) | CallError::Cancelled => {
                ScriptErrorKind::Runtime
            }
        };
        Self::new(kind, error.to_string())
    }
}

type ReadProviders = Arc<dyn Fn() -> ProvidersConfig + Send + Sync>;

/// The embedding endpoint active in `state` as a module, read again by each call.
pub struct EmbeddingsModule {
    state: Option<StateDir>,
    providers: ReadProviders,
}

impl EmbeddingsModule {
    pub fn for_session() -> Self {
        Self {
            state: StateDir::resolve().ok(),
            providers: Arc::new(ProvidersConfig::load),
        }
    }
}

impl HostModule for EmbeddingsModule {
    fn doc(&self) -> &'static ModuleDoc {
        &DOC
    }

    fn unavailable(&self) -> Option<String> {
        (!self.state.as_ref().is_some_and(is_active))
            .then(|| EmbeddingsError::NotConfigured.to_string())
    }

    /// A call shown as a row like any other. It asks no permission: setting an endpoint up is the
    /// user's consent to send it text, and an answer is numbers that grant nothing.
    fn prepare(&self, ctx: &ToolContext, call: ScriptCall) -> Prepared {
        let Some(state) = self.state.clone() else {
            return Prepared::Plan(Err(CallError::from(EmbeddingsError::NotConfigured).into()));
        };
        let (providers, space) = (Arc::clone(&self.providers), ctx.space.clone());
        let open = move || Embedder::active(&state, || providers(), &space);
        Prepared::Plan(
            pending(&call).map(|(pending, arguments)| Box::new(pending.plan(arguments, open))),
        )
    }
}

/// What a call asks, with the arguments its row keeps.
fn pending(call: &ScriptCall) -> Result<(Pending, Map<String, Value>), ScriptError> {
    match call.name.as_str() {
        RANK_HELPER => {
            let arguments = bind(RANK_CALL, RANK_PARAMS, call)?;
            Ok((Pending::Rank(rank_request(&arguments)?), arguments))
        }
        EMBED_HELPER => {
            let arguments = bind(EMBED_CALL, EMBED_PARAMS, call)?;
            Ok((Pending::Embed(embed_request(&arguments)?), arguments))
        }
        name => Err(ScriptError::new(
            ScriptErrorKind::Attribute,
            DOC.no_member(name),
        )),
    }
}

/// An embedding call whose arguments were read.
enum Pending {
    Embed(EmbedRequest),
    Rank(RankRequest),
}

impl Pending {
    fn plan(
        self,
        mut arguments: Map<String, Value>,
        open: impl FnOnce() -> Result<Embedder, EmbeddingsError> + Send + 'static,
    ) -> HostCallPlan {
        let (helper, texts) = match &self {
            Self::Embed(request) => (EMBED_HELPER, request.texts.len()),
            Self::Rank(request) => (RANK_HELPER, request.texts.len()),
        };
        let texts = match texts {
            1 => "1 text".to_owned(),
            texts => format!("{texts} texts"),
        };
        let called_as = format!("{helper}: {texts}");
        arguments.insert(TEXTS_PARAM.to_owned(), texts.into());
        let row = CodeCall {
            server: EMBEDDINGS_MODULE.to_owned(),
            tool: helper.to_owned(),
            called_as,
            input: Value::Object(arguments),
            ..CodeCall::default()
        };
        let run: CallRun = Box::new(move |ctx: ToolContext| {
            Box::pin(async move {
                self.answer(open, &ctx)
                    .await
                    .map_err(|error| failed(&error))
            })
        });
        HostCallPlan {
            row,
            permission: Permission::none(),
            read_only: true,
            run,
        }
    }

    async fn answer(
        &self,
        open: impl FnOnce() -> Result<Embedder, EmbeddingsError> + Send + 'static,
        ctx: &ToolContext,
    ) -> Result<(McpOutput, Value), CallError> {
        let embedder = smol::unblock(open).await?;
        let book = |spent: Spent| {
            ctx.json_repair.record_spend(ToolSpend {
                usage: TokenUsage {
                    input: spent.tokens,
                    ..TokenUsage::default()
                },
                cost: spent.cost,
                billing: Billing::Api,
                provider: spent.provider,
                model: spent.model,
                purpose: LedgerPurpose::Embedding,
                provider_account: None,
            });
        };
        let (value, shown) = match self {
            Self::Embed(request) => {
                let value = embedder.embed(request, &book, &ctx.cancel).await?;
                let shown = embedded(&value);
                (value, shown)
            }
            Self::Rank(request) => {
                let value = embedder.rank(request, &book, &ctx.cancel).await?;
                let shown = ranked(&value, &request.texts);
                (value, shown)
            }
        };
        let output = McpOutput {
            blocks: vec![McpBlock::Text { text: shown }],
            ..McpOutput::default()
        };
        Ok((output, value))
    }
}

fn failed(error: &CallError) -> CallFailure {
    let failure = match error {
        CallError::Cancelled => ToolFailure::Cancelled,
        CallError::Refused(_) => ToolFailure::Denied,
        CallError::Failed(EmbeddingError::Timeout(_)) => ToolFailure::Timeout,
        _ => ToolFailure::Other,
    };
    CallFailure::new(failure, error.to_string())
}

/// What an `embed()` row shows in place of its vectors.
fn embedded(answer: &Value) -> String {
    match answer[VECTORS_FIELD].as_array().map_or(0, Vec::len) {
        0 => NO_TEXTS.to_owned(),
        count => format!(
            "{count} × {} dimensions, {}",
            answer[DIMENSIONS_FIELD],
            answer[MODEL_FIELD].as_str().unwrap_or_default()
        ),
    }
}

/// The best [`SHOWN_RANKS`] of a `rank()` answer, each with its score and the start of its text.
fn ranked(answer: &Value, texts: &[String]) -> String {
    let ranks = answer.as_array().map(Vec::as_slice).unwrap_or_default();
    if ranks.is_empty() {
        return NO_TEXTS.to_owned();
    }
    let mut lines: Vec<String> = ranks
        .iter()
        .take(SHOWN_RANKS)
        .map(|rank| {
            let label = rank[INDEX_FIELD]
                .as_u64()
                .and_then(|index| texts.get(usize::try_from(index).ok()?))
                .map(|text| one_line(text, LABEL_CHARS))
                .unwrap_or_default();
            format!(
                "{:.3}  {label}",
                rank[SCORE_FIELD].as_f64().unwrap_or_default()
            )
        })
        .collect();
    if ranks.len() > SHOWN_RANKS {
        lines.push(format!("and {} more", ranks.len() - SHOWN_RANKS));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use caudra_config::limits::{LimitPart, ModelUse};
    use caudra_config::spaces::SpaceContext;
    use caudra_storage::spaces::GENERAL;
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::AgentMode;
    use crate::code::gateway::{Gateway, MAX_RESULT_BYTES};
    use crate::code::runner::{ErrorCode, ScriptHost};
    use crate::embeddings::testing::{ENDPOINT, MODEL, SPEC, Server, active_state};
    use crate::hold::tests::limit;
    use crate::tools::test_support::stub_ctx;

    const WIDEST: usize = 3_072;
    const MOST_TEXTS: usize = 256;
    const PLAN_FILE: &str = "/tmp/caudra-plan.md";
    const PLAN_REFUSED: &str = "the call must be planned";
    /// How the limits of a space name `embeddings.rank()`.
    const RANK_TOOL: &str = "embeddings:rank";

    fn uneven(_text: &str) -> Vec<f32> {
        (0..WIDEST).map(|index| -1.0 - index as f32 / 7.0).collect()
    }

    fn by_length(text: &str) -> Vec<f32> {
        vec![1.0, text.len() as f32]
    }

    fn call(name: &str, kwargs: Value) -> ScriptCall {
        ScriptCall {
            namespace: Some(EMBEDDINGS_MODULE.to_owned()),
            name: name.to_owned(),
            args: Vec::new(),
            kwargs: kwargs.as_object().unwrap().clone(),
            timeout: None,
            key: None,
        }
    }

    fn module(state: StateDir, server: Server) -> EmbeddingsModule {
        EmbeddingsModule {
            state: Some(state),
            providers: Arc::new(move || server.providers()),
        }
    }

    /// The row and what the call answered, with the spend it booked.
    fn run(
        server: Server,
        mode: &AgentMode,
        call: ScriptCall,
    ) -> (CodeCall, McpOutput, Value, Vec<ToolSpend>) {
        let (_dir, state) = active_state();
        let module = module(state, server);
        assert_eq!(module.unavailable(), None);
        let ctx = stub_ctx(mode);
        let Prepared::Plan(Ok(plan)) = module.prepare(&ctx, call) else {
            panic!("{PLAN_REFUSED}");
        };
        assert!(plan.read_only);
        let row = plan.row.clone();
        let Ok((output, value)) = smol::block_on((plan.run)(ctx.clone())) else {
            panic!("{PLAN_REFUSED}");
        };
        (row, output, value, ctx.json_repair.take_usage())
    }

    #[test_case(AgentMode::Build ; "building")]
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)) ; "planning")]
    fn rank_shows_a_few_labels_and_books_its_tokens(mode: AgentMode) {
        let texts: Vec<String> = (1..=SHOWN_RANKS + 2).map(|len| "x".repeat(len)).collect();
        let (row, output, value, spent) = run(
            Server::start(by_length),
            &mode,
            call(RANK_HELPER, json!({"query": "long", "texts": texts})),
        );

        assert_eq!(row.called_as, format!("rank: {} texts", texts.len()));
        assert_eq!(
            row.input,
            json!({"query": "long", "texts": format!("{} texts", texts.len())})
        );
        assert_eq!(value.as_array().unwrap().len(), texts.len());
        let McpBlock::Text { text } = &output.blocks[0] else {
            panic!("{PLAN_REFUSED}");
        };
        assert_eq!(text.lines().count(), SHOWN_RANKS + 1);
        assert!(text.ends_with("and 2 more"), "{text}");
        assert_eq!(spent.len(), 2);
        assert!(
            spent
                .iter()
                .all(|spend| spend.purpose == LedgerPurpose::Embedding
                    && spend.provider == format!("embeddings:{ENDPOINT}")
                    && spend.cost.is_none())
        );
    }

    #[test]
    fn the_largest_embed_fits_a_result_and_its_row_holds_no_vector() {
        let (_, output, value, _) = run(
            Server::start(uneven),
            &AgentMode::Build,
            call(EMBED_HELPER, json!({"texts": vec!["a"; MOST_TEXTS]})),
        );

        assert!(serde_json::to_vec(&value).unwrap().len() <= MAX_RESULT_BYTES);
        assert_eq!(
            output.blocks,
            [McpBlock::Text {
                text: format!("{MOST_TEXTS} × {WIDEST} dimensions, {MODEL}")
            }]
        );
    }

    /// The row then offers the user to allow what the space blocks.
    #[test_case(json!({"tools": {"except": [RANK_TOOL]}}), LimitPart::Tool, RANK_TOOL ; "the_call")]
    #[test_case(json!({"models": {"embeddings": {"except": [SPEC]}}}), LimitPart::Model(ModelUse::Embedding), SPEC ; "the_model")]
    fn a_call_the_space_blocks_sends_nothing_and_keeps_its_refusal(
        limits: Value,
        part: LimitPart,
        item: &str,
    ) {
        let server = Server::start(by_length);
        let requests = Arc::clone(&server.requests);
        let (_dir, state) = active_state();
        let space = SpaceContext::enter(&state, None, GENERAL).unwrap();
        limit(&state, GENERAL, limits);
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.space = space.clone();
        let gateway = Gateway::new(ctx, vec![Arc::new(module(state, server))]);

        let ranked = gateway.call(call(RANK_HELPER, json!({"query": "a", "texts": ["b"]})));
        let error = smol::block_on(ranked.reply()).unwrap_err();

        let refusal = space.check(part, item).unwrap_err();
        assert_eq!(error.message, refusal.to_string());
        assert_eq!(error.code, Some(ErrorCode::Denied));
        assert_eq!(gateway.finish()[0].refusal.as_deref(), Some(&refusal));
        assert!(requests.lock().unwrap().is_empty());
    }

    #[test]
    fn without_an_endpoint_help_says_how_to_set_one_up() {
        let dir = tempfile::TempDir::new().unwrap();
        let module = EmbeddingsModule {
            state: Some(StateDir::from_path(dir.path().to_path_buf())),
            providers: Arc::new(ProvidersConfig::default),
        };
        assert_eq!(
            module.unavailable(),
            Some(EmbeddingsError::NotConfigured.to_string())
        );
    }

    #[test_case(json!({}), ScriptErrorKind::Type ; "missing_texts")]
    #[test_case(json!({"texts": [""]}), ScriptErrorKind::Value ; "empty_text")]
    fn a_malformed_call_raises_its_script_error_kind(kwargs: Value, kind: ScriptErrorKind) {
        let Err(error) = pending(&call(EMBED_HELPER, kwargs)) else {
            panic!("{PLAN_REFUSED}");
        };
        assert_eq!(error.kind, kind);
    }
}
