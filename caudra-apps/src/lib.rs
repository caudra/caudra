//! Apps: durable, agent-authored bundles of TypeScript tools that apply a user's rules in code,
//! with durable key-value state. Chat, the web UI and triggers all call a tool through
//! [`Apps::invoke`], so a rule lives once and is refused or applied the same way from each.

pub mod bindings;
pub mod bundle;
pub mod connections;
pub mod decisions;
pub mod embeddings;
pub mod endpoints;
pub mod engine;
pub mod health;
pub mod host;
mod http;
pub mod invoke;
pub mod mcp;
pub mod meta;
pub mod models;
pub mod notify;
pub mod schedule;
pub mod sessions;
mod state;
pub mod store;
pub mod testing;
mod tree;
pub mod triggers;
pub mod ui;
pub mod validate;
pub mod webhook;

pub use bundle::{Bundle, BundleError};
pub use decisions::{DecisionCall, DecisionKind};
pub use embeddings::{EmbeddingCall, EmbeddingKind};
pub use endpoints::{EndpointCause, EndpointFailure, Origin};
pub use engine::{AppLimits, DECLARATIONS, Effect, EngineError, ErrorKind, Program, ToolError};
pub use host::{
    AppHost, CommissionFailure, CommissionRequest, ConnectionAnswer, ConnectionCall,
    ConnectionReply, FailureKind, HostFailure, HttpAnswer, MessageRequest, Method, NotifyRequest,
    Operation, OutboundRequest, Redactor, Secret, TRIAL_CONNECTION, TRIAL_DECISIONS,
    TRIAL_EMBEDDINGS, TRIAL_MCP, TRIAL_MODELS, TRIAL_SECRET,
};
pub use invoke::{
    AppClock, Apps, Caller, Installed, Invocation, InvokeError, MAX_RUNS_PAGE, Trial, TrialState,
    UiAuthority,
};
pub use mcp::{McpAnswer, McpCall, McpCause, McpFailure};
pub use meta::{
    AppMeta, COMMISSION_FINISHED, MetaError, Sessions, ToolSpec, TriggerKind, TriggerSpec, Uses,
    WebhookScheme, parse_app,
};
pub use models::ModelCall;
pub use store::{Activation, Active, Published, Revision, RevisionStore, StoreError};
pub use testing::{TestResult, run_tests};
pub use triggers::{
    CommissionOutcome, Due, Fired, MAX_REPLY_BYTES, Preflight, Received, Reply, TriggerFailure,
    TriggerPolicy, TriggerView, Unreceived, trigger_views,
};
pub use validate::{Diagnostic, Report, validate, validate_dir};

/// The `caudra-app-dev` builtin skill: the authoring guide, named and described by its
/// frontmatter. It lives beside the engine so its example is tested against it.
pub const APP_SKILL: &str = include_str!("../skill/SKILL.md");
/// The declarations an app's UI compiles against, which the skill hands out as a page and the web
/// UI checks its kit and an author's fixture against.
pub const APP_UI_TYPES: &str = include_str!("../skill/app-ui.d.ts");
