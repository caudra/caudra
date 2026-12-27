//! Reads an app's `export const meta = { … }` header and its exported tools without running
//! `app.ts`. The header holds literals only; each tool in `meta.tools` must be an exported
//! function of the same name, and every exported function must be a tool.

use std::collections::HashSet;
use std::net::IpAddr;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use caudra_integrations::registry;
use caudra_storage::id::PeerNameId;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use url::{Host, Url};
use workcell_js_runtime::{HeaderError, ScalarKind, parse_header};
use workcell_syntax_runtime::{Grammar, Node, ParseOptions, SyntaxRuntime};

use crate::host::Method;
use crate::schedule::{Cron, resolve_timezone};

pub const META_VARIABLE: &str = "meta";
/// A trigger's handler is the exported function of its name after this prefix.
pub const HANDLER_PREFIX: &str = "on_";
/// The trigger name the end of a commissioned session's first turn runs under; its handler is
/// `on_commission_finished`, and no declared trigger may take the name.
pub const COMMISSION_FINISHED: &str = "commission_finished";
pub const MAX_TRIGGERS: usize = 16;
pub const MAX_SOURCE_BYTES: usize = 256 * 1024;
pub const MAX_NAME_BYTES: usize = 32;
pub const MAX_TOOL_NAME_BYTES: usize = 64;
pub const MAX_DESCRIPTION_BYTES: usize = 1024;
pub const MAX_TOOLS: usize = 32;
/// The most entries `meta.uses.http`, `meta.uses.secrets`, `meta.uses.connections`,
/// `meta.uses.mcp` or one MCP role's `tools` holds.
pub const MAX_ENTRIES: usize = 16;
pub const MAX_SECRET_BYTES: usize = 128;
/// The longest MCP server or tool name, as Caudra's MCP client takes them.
pub const MAX_MCP_NAME_BYTES: usize = 64;
/// Names the engine defines beside the app's own, which no tool may take.
pub const RESERVED_PREFIX: &str = "__";

const HEADER_SCALARS: [ScalarKind; 5] = [
    ScalarKind::String,
    ScalarKind::Integer,
    ScalarKind::Float,
    ScalarKind::Bool,
    ScalarKind::Null,
];
const PARSE_DEADLINE: Duration = Duration::from_secs(1);
const LOOKED_UP_FIELDS: &[&str] = &["declaration", "name"];
const EXPORT_KEYWORD: &str = "export";
const BLANK: char = ' ';
const HTTPS: &str = "https";
const HTTP: &str = "http";
const ORIGIN_PATH: &str = "/";
const LOCALHOST: &str = "localhost";
const LOCALHOST_SUFFIX: &str = ".localhost";
const OBJECT_TYPE: &str = "object";
const TYPE_KEY: &str = "type";

const FIELD_NAME: &str = "name";
const FIELD_DESCRIPTION: &str = "description";
const FIELD_TOOLS: &str = "tools";
const FIELD_INPUT: &str = "input";
const FIELD_OUTPUT: &str = "output";
const FIELD_USES: &str = "uses";
const FIELD_HTTP: &str = "http";
const FIELD_SECRETS: &str = "secrets";
const FIELD_CONNECTIONS: &str = "connections";
const FIELD_APPS: &str = "apps";
const FIELD_SERVICE: &str = "service";
const FIELD_WRITE: &str = "write";
const FIELD_STATE_VERSION: &str = "state_version";
const FIELD_TRIGGERS: &str = "triggers";
const FIELD_SCHEDULE: &str = "schedule";
const FIELD_WEBHOOK: &str = "webhook";
const FIELD_CRON: &str = "cron";
const FIELD_TIMEZONE: &str = "timezone";
const FIELD_SECRET: &str = "secret";
const FIELD_SESSIONS: &str = "sessions";
const FIELD_CWD: &str = "cwd";
const FIELD_MESSAGE: &str = "message";
const FIELD_MCP: &str = "mcp";
const FIELD_SERVER: &str = "server";
pub(crate) const MESSAGING_PREFIX: char = '@';

pub const INVALID_NAME: &str =
    "must be a lowercase identifier: a letter, then letters, digits or `_`, at most 32 bytes";
pub const RESERVED_NAME: &str = "is a JavaScript reserved word";
pub const INVALID_TOOL_NAME: &str =
    "must be a JavaScript identifier of at most 64 ASCII bytes that does not start with `__`";
pub const BLANK_DESCRIPTION: &str = "must not be blank";
pub const DESCRIPTION_TOO_LONG: &str = "is longer than 1024 bytes";
pub const TOOL_COUNT: &str = "must declare between 1 and 32 tools";
pub const INPUT_NOT_OBJECT: &str = "must be a JSON Schema whose type is \"object\"";
pub const INVALID_SCHEMA: &str = "is not a valid JSON Schema";
pub const INVALID_ORIGIN: &str = "must be an origin such as https://api.example.com";
pub const INSECURE_ORIGIN: &str = "plain http is allowed only for loopback and private hosts";
pub const INVALID_SECRET: &str = "must be an upper-case name such as API_TOKEN";
pub const TOO_MANY_ENTRIES: &str = "holds more than 16 entries";
pub const DUPLICATE_ENTRY: &str = "repeats an earlier entry";
pub const NOT_SUPPORTED_YET: &str = "is not supported yet and must be empty";
pub const INVALID_ROLE: &str =
    "must be a lowercase identifier: a letter, then letters, digits or `_`, at most 32 bytes";
pub const ROLE_SHAPE: &str =
    "must be a service name such as \"jira\", or { service: \"jira\", write: [\"POST\"] }";
pub const UNKNOWN_SERVICE: &str = "is not a service Caudra connects to; one of";
pub const SAFE_WRITE: &str =
    "lists GET or HEAD, which every role may send: list only POST, PUT, PATCH or DELETE";
pub const MCP_ROLE_SHAPE: &str = "must be { server?: \"linear\", tools: [\"list_issues\"] }: the server in your MCP config, the role's name when left out, and the tools the app calls";
pub const INVALID_MCP_SERVER: &str =
    "must be an MCP server name: ASCII letters, digits and `-`, at most 64 bytes";
pub const INVALID_MCP_TOOL: &str =
    "must be an MCP tool name: ASCII letters, digits, `_` and `-`, at most 64 bytes";
pub const NO_MCP_TOOLS: &str = "must list at least one tool";
pub const ROLE_CLASH: &str = "is also a role in meta.uses.connections: rename one of them";
pub const STATE_VERSION_RANGE: &str = "must be a non-negative integer that fits 32 bits";
pub const INVALID_TRIGGER: &str =
    "must be a lowercase identifier: a letter, then letters, digits or `_`, at most 32 bytes";
pub const TOO_MANY_TRIGGERS: &str = "holds more than 16 triggers";
pub const TRIGGER_SHAPE: &str = "must be { schedule: { cron: \"0 9 * * mon-fri\", timezone?: \"Europe/Berlin\" } } or { webhook: { secret: \"HOOK_SECRET\", scheme?: \"caudra\" | \"github\" } }";
pub const SESSIONS_SHAPE: &str = "must be { cwd?: [\"/absolute/root\"], message?: [\"@name\"] } with at least one of them: the directories a commissioned session may work under, and the sessions ctx.sessions.message may write to";
pub const NO_ROOTS: &str = "must name at least one directory";
pub const NO_TARGETS: &str = "must name at least one session";
pub const INVALID_TARGET: &str = "must be a session's messaging name such as @peer_ci-watch: `@`, then up to 32 lowercase letters, digits and single hyphens, with or without the `peer_` prefix";
pub const INVALID_ROOT: &str = "must be an absolute path without `.` or `..` components";
pub const HANDLER_COLLISION: &str =
    "is also the handler of a trigger: rename the tool or the trigger";
pub const RESERVED_TRIGGER: &str =
    "is reserved: on_commission_finished handles the end of a commissioned session's first turn";

/// JavaScript's reserved words, and the globals no binding may shadow.
const RESERVED_WORDS: [&str; 48] = [
    "arguments",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "eval",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "undefined",
    "var",
    "void",
    "while",
    "with",
];

/// An app's header, validated.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AppMeta {
    /// The namespace the app's tools are called under.
    pub name: String,
    pub description: String,
    /// In the order the header declares them.
    pub tools: Vec<ToolSpec>,
    pub uses: Uses,
    /// The layout of the app's state, which only moves forward.
    pub state_version: u32,
    /// In the order the header declares them.
    pub triggers: Vec<TriggerSpec>,
    /// Whether the app exports `on_commission_finished`, which runs once a session one of its
    /// handlers commissioned ends its first turn.
    pub commission_finished: bool,
}

/// Something that runs a handler without a chat, under `caudra serve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TriggerSpec {
    pub name: String,
    #[serde(flatten)]
    pub kind: TriggerKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TriggerKind {
    /// A five-field cron expression, read in `timezone` or the system zone.
    Schedule {
        cron: String,
        timezone: Option<String>,
    },
    /// `POST /apps/webhooks/<app>/<trigger>`, signed with the secret named `secret` the way
    /// `scheme` signs.
    Webhook {
        secret: String,
        scheme: WebhookScheme,
    },
}

/// How a webhook's deliveries are signed, pinned per trigger so a delivery signed another way
/// is turned away.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebhookScheme {
    /// `X-Caudra-Signature-256` over the timestamp, method, path and body, with
    /// `X-Caudra-Timestamp`: fresh and bound to the webhook it was sent to.
    #[default]
    Caudra,
    /// `X-Hub-Signature-256` over the body alone, as GitHub, Gitea and Forgejo send.
    Github,
}

impl WebhookScheme {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Caudra => "caudra",
            Self::Github => "github",
        }
    }
}

impl TriggerSpec {
    /// The exported function the trigger runs.
    pub fn handler(&self) -> String {
        format!("{HANDLER_PREFIX}{}", self.name)
    }

    /// The handler as the engine runs it: a call that may write, with the event as its input.
    pub(crate) fn tool(&self) -> ToolSpec {
        handler_tool(
            self.handler(),
            format!("{} trigger {}", self.kind.as_str(), self.name),
        )
    }
}

/// The exported function that runs once a commissioned session ends its first turn.
pub fn commission_handler() -> String {
    format!("{HANDLER_PREFIX}{COMMISSION_FINISHED}")
}

/// `on_commission_finished` as the engine runs it.
pub(crate) fn commission_tool() -> ToolSpec {
    handler_tool(
        commission_handler(),
        "the end of a commissioned session's first turn".to_owned(),
    )
}

fn handler_tool(name: String, description: String) -> ToolSpec {
    ToolSpec {
        name,
        description,
        input: json!({ "type": "object" }),
        output: None,
        read_only: false,
        destructive: false,
    }
}

impl TriggerKind {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Schedule { .. } => "schedule",
            Self::Webhook { .. } => "webhook",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// A JSON Schema of type `object`.
    pub input: Value,
    pub output: Option<Value>,
    /// The tool reads state and sends only GET and HEAD requests. The engine holds it to that.
    pub read_only: bool,
    /// The tool's effects are hard to undo, for callers that ask before calling it.
    pub destructive: bool,
}

/// What an app may reach beyond its own state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Uses {
    /// Origins `ctx.http` may send to, as `scheme://host[:port]`.
    pub http: Vec<String>,
    /// Secret names `ctx.http` may send in a header.
    pub secrets: Vec<String>,
    /// Connections the tools reach through `ctx.connections`, by role.
    pub connections: Vec<Role>,
    /// Trigger handlers may open sessions through `ctx.sessions`, working under these roots.
    pub sessions: Option<Sessions>,
    /// Trigger handlers may push notifications to the user's devices through `ctx.notify`.
    pub notify: bool,
    /// Tools and handlers may ask the user's decision engine through `ctx.decisions`.
    pub decisions: bool,
    /// Tools and handlers may ask the models of the user's accounts through `ctx.models`.
    pub models: bool,
    /// Tools and handlers may send texts to the user's embedding endpoint through
    /// `ctx.embeddings`.
    pub embeddings: bool,
    /// MCP servers the tools reach through `ctx.mcp`, by role.
    pub mcp: Vec<McpRole>,
}

/// An MCP server an app asks for: the name its tools use, the server in the user's MCP config,
/// and the tools it may call there once the user grants them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct McpRole {
    pub name: String,
    /// `None` when the header names no server, which then is the role's name.
    pub server: Option<String>,
    /// In declared order.
    pub tools: Vec<String>,
}

impl McpRole {
    /// The server the header asks for.
    pub fn server(&self) -> &str {
        self.server.as_deref().unwrap_or(&self.name)
    }
}

/// What `ctx.sessions` may reach.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Sessions {
    /// Absolute directories, each with no `.` or `..` component; a commissioned session works in
    /// one of them or below. Empty when the app commissions none.
    pub cwd: Vec<String>,
    /// The messaging names, each with its `@`, of the sessions `ctx.sessions.message` may write
    /// to. Empty when the app messages none.
    pub message: Vec<String>,
}

/// A connection an app asks for: the name its tools use, the service, and the methods
/// besides GET and HEAD it may send once the user grants them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Role {
    pub name: String,
    /// An integration id, such as `jira` or `github`.
    pub service: String,
    /// In declared order, without GET and HEAD.
    pub write: Vec<Method>,
}

impl Uses {
    pub fn role(&self, name: &str) -> Option<&Role> {
        self.connections.iter().find(|role| role.name == name)
    }

    pub fn mcp_role(&self, name: &str) -> Option<&McpRole> {
        self.mcp.iter().find(|role| role.name == name)
    }

    /// The messaging names `ctx.sessions.message` may write to.
    pub fn message_targets(&self) -> &[String] {
        self.sessions
            .as_ref()
            .map_or(&[], |sessions| &sessions.message)
    }
}

/// `app.ts` read statically: its header and the source that runs, with every `export` keyword
/// blanked so it runs as the body of an async function with each line and column in place.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedApp {
    pub meta: AppMeta,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MetaError {
    #[error("app.ts is {bytes} bytes; the limit is {MAX_SOURCE_BYTES}")]
    SourceTooLarge { bytes: usize },
    #[error("the first statement must be `export const {META_VARIABLE} = {{ … }};`")]
    NotFirst,
    #[error(transparent)]
    Header(HeaderError),
    #[error("app.ts could not be parsed: {0}")]
    Parser(String),
    /// `path` addresses the offending value, such as `meta.tools.add.input`.
    #[error("{path}: {reason}")]
    Invalid { path: String, reason: String },
    #[error("line {line}: {what} is not supported; export only `meta` and one function per tool")]
    UnsupportedStatement { line: usize, what: &'static str },
    #[error("meta.tools.{0} has no exported function of that name")]
    MissingExport(String),
    #[error("meta.triggers.{trigger} has no exported function {handler}")]
    MissingHandler { trigger: String, handler: String },
    #[error(
        "line {line}: the exported function {name} is neither a tool in meta.tools nor a trigger's handler"
    )]
    UndeclaredExport { name: String, line: usize },
    #[error("line {line}: {name} is exported twice")]
    DuplicateExport { name: String, line: usize },
}

impl From<HeaderError> for MetaError {
    fn from(error: HeaderError) -> Self {
        match error {
            HeaderError::NotFirst => Self::NotFirst,
            other => Self::Header(other),
        }
    }
}

impl AppMeta {
    pub fn tool(&self, name: &str) -> Option<&ToolSpec> {
        self.tools.iter().find(|tool| tool.name == name)
    }

    pub fn trigger(&self, name: &str) -> Option<&TriggerSpec> {
        self.triggers.iter().find(|trigger| trigger.name == name)
    }

    fn handles(&self, export: &str) -> bool {
        export == commission_handler()
            || self
                .triggers
                .iter()
                .any(|trigger| trigger.handler() == export)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMeta {
    name: String,
    description: String,
    tools: Map<String, Value>,
    uses: Option<Value>,
    state_version: Option<i64>,
    triggers: Option<Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum RawTrigger {
    Schedule {
        cron: String,
        timezone: Option<String>,
    },
    Webhook {
        secret: String,
        #[serde(default)]
        scheme: WebhookScheme,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSessions {
    cwd: Option<Vec<String>>,
    message: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTool {
    description: String,
    input: Value,
    output: Option<Value>,
    #[serde(default)]
    read_only: bool,
    #[serde(default)]
    destructive: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRole {
    service: String,
    #[serde(default)]
    write: Vec<Method>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawUses {
    #[serde(default)]
    http: Vec<String>,
    #[serde(default)]
    secrets: Vec<String>,
    #[serde(default)]
    connections: Map<String, Value>,
    #[serde(default)]
    apps: Vec<Value>,
    sessions: Option<Value>,
    #[serde(default)]
    notify: bool,
    #[serde(default)]
    decisions: bool,
    #[serde(default)]
    models: bool,
    #[serde(default)]
    embeddings: bool,
    #[serde(default)]
    mcp: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMcpRole {
    server: Option<String>,
    tools: Vec<String>,
}

/// An exported function: its name and the byte range of its `export` keyword.
struct Export {
    name: String,
    keyword: Range<usize>,
    line: usize,
}

/// Reads the header and checks it against the exported functions, without running anything.
pub fn parse_app(source: &str) -> Result<ParsedApp, MetaError> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(MetaError::SourceTooLarge {
            bytes: source.len(),
        });
    }
    let header = parse_header(source, META_VARIABLE, &HEADER_SCALARS)?;
    let mut body = header.body(source);
    let mut meta = meta_from(header.value)?;
    let exports = exports(source, header.export.start)?;
    let finished = commission_handler();
    if meta.tool(&finished).is_some() {
        return Err(invalid(
            &field(&field(META_VARIABLE, FIELD_TOOLS), &finished),
            RESERVED_TRIGGER,
        ));
    }
    meta.commission_finished = exports.iter().any(|export| export.name == finished);
    for tool in &meta.tools {
        if !exports.iter().any(|export| export.name == tool.name) {
            return Err(MetaError::MissingExport(tool.name.clone()));
        }
    }
    for trigger in &meta.triggers {
        let handler = trigger.handler();
        if meta.tool(&handler).is_some() {
            return Err(invalid(
                &field(&field(META_VARIABLE, FIELD_TOOLS), &handler),
                HANDLER_COLLISION,
            ));
        }
        if !exports.iter().any(|export| export.name == handler) {
            return Err(MetaError::MissingHandler {
                trigger: trigger.name.clone(),
                handler,
            });
        }
    }
    for (index, export) in exports.iter().enumerate() {
        if meta.tool(&export.name).is_none() && !meta.handles(&export.name) {
            return Err(MetaError::UndeclaredExport {
                name: export.name.clone(),
                line: export.line,
            });
        }
        if exports[..index]
            .iter()
            .any(|earlier| earlier.name == export.name)
        {
            return Err(MetaError::DuplicateExport {
                name: export.name.clone(),
                line: export.line,
            });
        }
        body.replace_range(
            export.keyword.clone(),
            &BLANK.to_string().repeat(export.keyword.len()),
        );
    }
    Ok(ParsedApp { meta, body })
}

/// The exported functions after the header, which starts at byte `header`. Any other export or
/// import is refused.
fn exports(source: &str, header: usize) -> Result<Vec<Export>, MetaError> {
    let runtime = SyntaxRuntime::shared().map_err(|error| MetaError::Parser(error.to_string()))?;
    let options = ParseOptions {
        deadline: Some(Instant::now() + PARSE_DEADLINE),
        fields: Some(LOOKED_UP_FIELDS),
        ..ParseOptions::default()
    };
    let tree = runtime
        .parse(Grammar::TypeScript, source.as_bytes(), &options)
        .map_err(|error| MetaError::Parser(error.to_string()))?;
    let root = tree.root_node();
    let mut cursor = root.walk();
    let mut exports = Vec::new();
    for statement in root.named_children(&mut cursor) {
        let line = statement.start_position().row + 1;
        match statement.kind() {
            "import_statement" => {
                return Err(MetaError::UnsupportedStatement {
                    line,
                    what: "an import",
                });
            }
            "export_statement" if statement.start_byte() != header => {
                exports.push(exported_function(source, statement, line)?);
            }
            _ => {}
        }
    }
    Ok(exports)
}

fn exported_function(source: &str, statement: Node<'_>, line: usize) -> Result<Export, MetaError> {
    let unsupported = |what| MetaError::UnsupportedStatement { line, what };
    let declaration = statement
        .child_by_field_name("declaration")
        .ok_or(unsupported("an export list or default export"))?;
    if declaration.kind() != "function_declaration" {
        return Err(unsupported("an export other than a function declaration"));
    }
    let name = declaration
        .child_by_field_name("name")
        .ok_or(unsupported("an unnamed function"))?;
    let keyword = statement
        .child(0)
        .filter(|keyword| keyword.kind() == EXPORT_KEYWORD)
        .ok_or(unsupported("a decorated export"))?
        .byte_range();
    Ok(Export {
        name: source[name.byte_range()].to_owned(),
        keyword,
        line,
    })
}

fn meta_from(header: Value) -> Result<AppMeta, MetaError> {
    let raw: RawMeta = section(META_VARIABLE, header)?;
    let path = |key: &str| field(META_VARIABLE, key);
    if !is_app_name(&raw.name) {
        return Err(invalid(&path(FIELD_NAME), INVALID_NAME));
    }
    if is_reserved(&raw.name) {
        return Err(invalid(&path(FIELD_NAME), RESERVED_NAME));
    }
    description(&path(FIELD_DESCRIPTION), &raw.description)?;
    let tools_path = path(FIELD_TOOLS);
    if raw.tools.is_empty() || raw.tools.len() > MAX_TOOLS {
        return Err(invalid(&tools_path, TOOL_COUNT));
    }
    let tools = raw
        .tools
        .into_iter()
        .map(|(name, tool)| parse_tool(&field(&tools_path, &name), name, tool))
        .collect::<Result<Vec<_>, _>>()?;
    let uses = raw
        .uses
        .map(|uses| parse_uses(&path(FIELD_USES), uses))
        .transpose()?
        .unwrap_or_default();
    let state_version = raw
        .state_version
        .map(|version| {
            u32::try_from(version)
                .map_err(|_| invalid(&path(FIELD_STATE_VERSION), STATE_VERSION_RANGE))
        })
        .transpose()?
        .unwrap_or_default();
    let triggers = triggers(&path(FIELD_TRIGGERS), raw.triggers.unwrap_or_default())?;
    Ok(AppMeta {
        name: raw.name,
        description: raw.description,
        tools,
        uses,
        state_version,
        triggers,
        commission_finished: false,
    })
}

/// Each trigger of `meta.triggers`, its cron expression and zone or its secret's name checked.
fn triggers(path: &str, given: Map<String, Value>) -> Result<Vec<TriggerSpec>, MetaError> {
    if given.len() > MAX_TRIGGERS {
        return Err(invalid(path, TOO_MANY_TRIGGERS));
    }
    given
        .into_iter()
        .map(|(name, value)| {
            let path = field(path, &name);
            if !is_app_name(&name) || is_reserved(&name) {
                return Err(invalid(&path, INVALID_TRIGGER));
            }
            if name == COMMISSION_FINISHED {
                return Err(invalid(&path, RESERVED_TRIGGER));
            }
            let raw: RawTrigger =
                serde_json::from_value(value).map_err(|_| invalid(&path, TRIGGER_SHAPE))?;
            let kind = match raw {
                RawTrigger::Schedule { cron, timezone } => {
                    let schedule = field(&path, FIELD_SCHEDULE);
                    cron.parse::<Cron>().map_err(|error| {
                        invalid(&field(&schedule, FIELD_CRON), error.to_string())
                    })?;
                    if let Some(zone) = &timezone {
                        resolve_timezone(Some(zone)).map_err(|error| {
                            invalid(&field(&schedule, FIELD_TIMEZONE), error.to_string())
                        })?;
                    }
                    TriggerKind::Schedule { cron, timezone }
                }
                RawTrigger::Webhook { secret, scheme } => {
                    if !is_secret_name(&secret) {
                        return Err(invalid(
                            &field(&field(&path, FIELD_WEBHOOK), FIELD_SECRET),
                            INVALID_SECRET,
                        ));
                    }
                    TriggerKind::Webhook { secret, scheme }
                }
            };
            Ok(TriggerSpec { name, kind })
        })
        .collect()
}

fn parse_tool(path: &str, name: String, value: Value) -> Result<ToolSpec, MetaError> {
    if !is_tool_name(&name) {
        return Err(invalid(path, INVALID_TOOL_NAME));
    }
    let raw: RawTool = section(path, value)?;
    description(&field(path, FIELD_DESCRIPTION), &raw.description)?;
    let input_path = field(path, FIELD_INPUT);
    if raw.input.get(TYPE_KEY).and_then(Value::as_str) != Some(OBJECT_TYPE) {
        return Err(invalid(&input_path, INPUT_NOT_OBJECT));
    }
    compile_schema(&input_path, &raw.input)?;
    if let Some(output) = &raw.output {
        compile_schema(&field(path, FIELD_OUTPUT), output)?;
    }
    Ok(ToolSpec {
        name,
        description: raw.description,
        input: raw.input,
        output: raw.output,
        read_only: raw.read_only,
        destructive: raw.destructive,
    })
}

fn parse_uses(path: &str, value: Value) -> Result<Uses, MetaError> {
    let raw: RawUses = section(path, value)?;
    if !raw.apps.is_empty() {
        return Err(invalid(&field(path, FIELD_APPS), NOT_SUPPORTED_YET));
    }
    let connections = roles(&field(path, FIELD_CONNECTIONS), raw.connections)?;
    let mcp = mcp_roles(&field(path, FIELD_MCP), raw.mcp, &connections)?;
    Ok(Uses {
        http: entries(&field(path, FIELD_HTTP), raw.http, origin)?,
        secrets: entries(&field(path, FIELD_SECRETS), raw.secrets, |path, name| {
            if is_secret_name(&name) {
                Ok(name)
            } else {
                Err(invalid(path, INVALID_SECRET))
            }
        })?,
        connections,
        sessions: raw
            .sessions
            .map(|sessions| parse_sessions(&field(path, FIELD_SESSIONS), sessions))
            .transpose()?,
        notify: raw.notify,
        decisions: raw.decisions,
        models: raw.models,
        embeddings: raw.embeddings,
        mcp,
    })
}

/// Each role of `meta.uses.mcp`, as `{ server?, tools }`, none named like a connection role.
fn mcp_roles(
    path: &str,
    given: Map<String, Value>,
    connections: &[Role],
) -> Result<Vec<McpRole>, MetaError> {
    if given.len() > MAX_ENTRIES {
        return Err(invalid(path, TOO_MANY_ENTRIES));
    }
    given
        .into_iter()
        .map(|(name, value)| {
            let path = field(path, &name);
            if !is_app_name(&name) || is_reserved(&name) {
                return Err(invalid(&path, INVALID_ROLE));
            }
            if connections.iter().any(|role| role.name == name) {
                return Err(invalid(&path, ROLE_CLASH));
            }
            let raw: RawMcpRole = match value {
                Value::Object(_) => {
                    serde_json::from_value(value).map_err(|_| invalid(&path, MCP_ROLE_SHAPE))?
                }
                _ => return Err(invalid(&path, MCP_ROLE_SHAPE)),
            };
            if let Some(server) = &raw.server
                && !is_mcp_server_name(server)
            {
                return Err(invalid(&field(&path, FIELD_SERVER), INVALID_MCP_SERVER));
            }
            let tools_path = field(&path, FIELD_TOOLS);
            if raw.tools.is_empty() {
                return Err(invalid(&tools_path, NO_MCP_TOOLS));
            }
            let tools = entries(&tools_path, raw.tools, |path, tool| {
                match is_mcp_name(&tool, b'_') {
                    true => Ok(tool),
                    false => Err(invalid(path, INVALID_MCP_TOOL)),
                }
            })?;
            Ok(McpRole {
                name,
                server: raw.server,
                tools,
            })
        })
        .collect()
}

/// A server name Caudra's MCP config takes: ASCII letters, digits and `-`.
pub fn is_mcp_server_name(name: &str) -> bool {
    is_mcp_name(name, b'-')
}

/// ASCII letters, digits, `-` and `extra`, within [`MAX_MCP_NAME_BYTES`].
fn is_mcp_name(name: &str, extra: u8) -> bool {
    !name.is_empty()
        && name.len() <= MAX_MCP_NAME_BYTES
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == extra)
}

/// `meta.uses.sessions`: the roots a commissioned session may work under, and the sessions a
/// handler may message.
fn parse_sessions(path: &str, value: Value) -> Result<Sessions, MetaError> {
    let raw: RawSessions =
        serde_json::from_value(value).map_err(|_| invalid(path, SESSIONS_SHAPE))?;
    if raw.cwd.is_none() && raw.message.is_none() {
        return Err(invalid(path, SESSIONS_SHAPE));
    }
    let listed = |key: &str, given: Option<Vec<String>>, empty: &str| {
        let path = field(path, key);
        match given {
            Some(given) if given.is_empty() => Err(invalid(&path, empty)),
            given => Ok((path, given.unwrap_or_default())),
        }
    };
    let (cwd_path, cwd) = listed(FIELD_CWD, raw.cwd, NO_ROOTS)?;
    let cwd = entries(&cwd_path, cwd, |path, root| {
        match is_plain_absolute(&root) {
            true => Ok(root),
            false => Err(invalid(path, INVALID_ROOT)),
        }
    })?;
    let (message_path, message) = listed(FIELD_MESSAGE, raw.message, NO_TARGETS)?;
    let message = entries(&message_path, message, |path, target| {
        messaging_target(&target).ok_or_else(|| invalid(path, INVALID_TARGET))
    })?;
    Ok(Sessions { cwd, message })
}

/// `target`, `@` and a session's messaging name, spelled canonically: a bare
/// name gains its `peer_` prefix.
pub fn messaging_target(target: &str) -> Option<String> {
    let name = target
        .strip_prefix(MESSAGING_PREFIX)?
        .parse::<PeerNameId>()
        .ok()?;
    Some(format!("{MESSAGING_PREFIX}{name}"))
}

/// Whether `target` is `@` and a session's messaging name, spelled canonically.
pub fn is_messaging_name(target: &str) -> bool {
    messaging_target(target).is_some_and(|canonical| canonical == target)
}

/// An absolute path written as its components: no `.` or `..` to resolve, and no repeated or
/// trailing separator.
pub fn is_plain_absolute(path: &str) -> bool {
    let path = Path::new(path);
    path.is_absolute()
        && path.components().all(|part| {
            matches!(
                part,
                Component::RootDir | Component::Prefix(_) | Component::Normal(_)
            )
        })
        && path.components().collect::<PathBuf>().as_os_str() == path.as_os_str()
}

/// Each role of `meta.uses.connections`, as a service name or `{ service, write }`.
fn roles(path: &str, given: Map<String, Value>) -> Result<Vec<Role>, MetaError> {
    if given.len() > MAX_ENTRIES {
        return Err(invalid(path, TOO_MANY_ENTRIES));
    }
    given
        .into_iter()
        .map(|(name, value)| {
            let path = field(path, &name);
            if !is_app_name(&name) || is_reserved(&name) {
                return Err(invalid(&path, INVALID_ROLE));
            }
            let raw = match value {
                Value::String(service) => RawRole {
                    service,
                    write: Vec::new(),
                },
                Value::Object(_) => section(&path, value)?,
                _ => return Err(invalid(&path, ROLE_SHAPE)),
            };
            if registry::integration(&raw.service).is_none() {
                let known: Vec<&str> = registry::integrations()
                    .iter()
                    .map(|integration| integration.descriptor().id)
                    .collect();
                return Err(invalid(
                    &field(&path, FIELD_SERVICE),
                    format!("{UNKNOWN_SERVICE} {}", known.join(", ")),
                ));
            }
            let write_path = field(&path, FIELD_WRITE);
            if raw.write.iter().any(|method| method.is_safe()) {
                return Err(invalid(&write_path, SAFE_WRITE));
            }
            if raw.write.iter().collect::<HashSet<_>>().len() != raw.write.len() {
                return Err(invalid(&write_path, DUPLICATE_ENTRY));
            }
            Ok(Role {
                name,
                service: raw.service,
                write: raw.write,
            })
        })
        .collect()
}

/// Compiles `schema` offline, so a `$ref` never reaches the network.
pub(crate) fn compile_schema(
    path: &str,
    schema: &Value,
) -> Result<jsonschema::Validator, MetaError> {
    jsonschema::options()
        .offline()
        .build(schema)
        .map_err(|error| invalid(path, format!("{INVALID_SCHEMA}: {error}")))
}

fn description(path: &str, text: &str) -> Result<(), MetaError> {
    if text.trim().is_empty() {
        return Err(invalid(path, BLANK_DESCRIPTION));
    }
    if text.len() > MAX_DESCRIPTION_BYTES {
        return Err(invalid(path, DESCRIPTION_TOO_LONG));
    }
    Ok(())
}

fn section<T: DeserializeOwned>(path: &str, value: Value) -> Result<T, MetaError> {
    serde_json::from_value(value).map_err(|error| invalid(path, error.to_string()))
}

fn invalid(path: &str, reason: impl Into<String>) -> MetaError {
    MetaError::Invalid {
        path: path.to_owned(),
        reason: reason.into(),
    }
}

fn field(path: &str, key: &str) -> String {
    format!("{path}.{key}")
}

/// Parses each entry of a list of at most [`MAX_ENTRIES`] and refuses a repeated result.
fn entries(
    path: &str,
    given: Vec<String>,
    parse: impl Fn(&str, String) -> Result<String, MetaError>,
) -> Result<Vec<String>, MetaError> {
    if given.len() > MAX_ENTRIES {
        return Err(invalid(path, TOO_MANY_ENTRIES));
    }
    let mut parsed: Vec<String> = Vec::with_capacity(given.len());
    for (index, entry) in given.into_iter().enumerate() {
        let entry_path = format!("{path}[{index}]");
        let value = parse(&entry_path, entry)?;
        if parsed.contains(&value) {
            return Err(invalid(&entry_path, DUPLICATE_ENTRY));
        }
        parsed.push(value);
    }
    Ok(parsed)
}

/// `^[a-z][a-z0-9_]{0,31}$`.
pub fn is_app_name(name: &str) -> bool {
    name.len() <= MAX_NAME_BYTES
        && name
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// An ASCII JavaScript identifier that is no reserved word and leaves the engine's names alone.
fn is_tool_name(name: &str) -> bool {
    let identifier = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$';
    name.len() <= MAX_TOOL_NAME_BYTES
        && !name.starts_with(RESERVED_PREFIX)
        && name
            .bytes()
            .next()
            .is_some_and(|first| identifier(first) && !first.is_ascii_digit())
        && name.bytes().all(identifier)
        && !is_reserved(name)
}

fn is_reserved(name: &str) -> bool {
    RESERVED_WORDS.contains(&name)
}

/// `[A-Z_][A-Z0-9_]*` within [`MAX_SECRET_BYTES`].
pub fn is_secret_name(name: &str) -> bool {
    name.len() <= MAX_SECRET_BYTES
        && name
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_uppercase() || first == b'_')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

/// `scheme://host[:port]` of an https origin, or of an http one on a loopback or private host.
fn origin(path: &str, value: String) -> Result<String, MetaError> {
    let url = Url::parse(&value).map_err(|_| invalid(path, INVALID_ORIGIN))?;
    let bare = url.path() == ORIGIN_PATH
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    let host = url
        .host()
        .filter(|_| bare)
        .ok_or_else(|| invalid(path, INVALID_ORIGIN))?;
    match url.scheme() {
        HTTPS => {}
        HTTP if private_host(host) => {}
        HTTP => return Err(invalid(path, INSECURE_ORIGIN)),
        _ => return Err(invalid(path, INVALID_ORIGIN)),
    }
    Ok(url.origin().ascii_serialization())
}

/// `localhost` or a name under it, or a loopback or private address literal.
pub fn private_host(host: Host<&str>) -> bool {
    let address = match host {
        Host::Domain(domain) => return domain == LOCALHOST || domain.ends_with(LOCALHOST_SUFFIX),
        Host::Ipv4(address) => IpAddr::V4(address),
        Host::Ipv6(address) => IpAddr::V6(address).to_canonical(),
    };
    match address {
        IpAddr::V4(address) => address.is_loopback() || address.is_private(),
        IpAddr::V6(address) => address.is_loopback() || address.is_unique_local(),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const TOOL_BODY: &str = "\nexport async function add(input, ctx) { return input; }\n";

    fn app(meta: &str) -> String {
        format!("export const meta = {meta};{TOOL_BODY}")
    }

    fn with_tool(extra: &str) -> String {
        app(&format!(
            "{{ name: \"notes\", description: \"Notes\", tools: {{ add: {{ description: \"Add\", input: {{ type: \"object\" }} }} }}{extra} }}"
        ))
    }

    fn reason(source: &str) -> (String, String) {
        match parse_app(source) {
            Err(MetaError::Invalid { path, reason }) => (path, reason),
            other => panic!("expected an invalid header, got {other:?}"),
        }
    }

    #[test]
    fn a_valid_app_keeps_its_tools_in_order_and_blanks_every_export() {
        let source = "export const meta = { name: \"notes\", description: \"Notes\", tools: { \
             zeta: { description: \"Z\", input: { type: \"object\" }, read_only: true }, \
             alpha: { description: \"A\", input: { type: \"object\" }, output: { type: \"string\" } } }, \
             uses: { http: [\"https://API.example.com/\"], secrets: [\"API_TOKEN\"] }, state_version: 2 };\n\
             export async function zeta() { return 1; }\nexport function alpha() { return \"a\"; }\n";
        let parsed = parse_app(source).unwrap();
        let names: Vec<&str> = parsed
            .meta
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        assert_eq!(names, ["zeta", "alpha"]);
        assert!(parsed.meta.tools[0].read_only);
        assert_eq!(parsed.meta.uses.http, ["https://api.example.com"]);
        assert_eq!(parsed.meta.uses.secrets, ["API_TOKEN"]);
        assert_eq!(parsed.meta.state_version, 2);
        assert!(!parsed.body.contains(EXPORT_KEYWORD));
        assert_eq!(parsed.body.len(), source.len());
    }

    #[test_case("{ name: \"Notes\", description: \"d\", tools: {} }", "meta.name", INVALID_NAME ; "upper_case_name")]
    #[test_case("{ name: \"1notes\", description: \"d\", tools: {} }", "meta.name", INVALID_NAME ; "leading_digit_name")]
    #[test_case("{ name: \"a_name_that_is_much_longer_than_32\", description: \"d\", tools: {} }", "meta.name", INVALID_NAME ; "long_name")]
    #[test_case("{ name: \"delete\", description: \"d\", tools: {} }", "meta.name", RESERVED_NAME ; "reserved_name")]
    #[test_case("{ name: \"notes\", description: \" \", tools: {} }", "meta.description", BLANK_DESCRIPTION ; "blank_description")]
    #[test_case("{ name: \"notes\", description: \"d\", tools: {} }", "meta.tools", TOOL_COUNT ; "no_tools")]
    #[test_case("{ name: \"notes\", description: \"d\", tools: { add: { description: \"a\", input: { type: \"string\" } } } }", "meta.tools.add.input", INPUT_NOT_OBJECT ; "input_not_object")]
    #[test_case("{ name: \"notes\", description: \"d\", tools: { __add: { description: \"a\", input: { type: \"object\" } } } }", "meta.tools.__add", INVALID_TOOL_NAME ; "reserved_tool_prefix")]
    #[test_case("{ name: \"notes\", description: \"d\", tools: { \"add-note\": { description: \"a\", input: { type: \"object\" } } } }", "meta.tools.add-note", INVALID_TOOL_NAME ; "tool_name_not_identifier")]
    fn an_invalid_header_names_its_path(meta: &str, path: &str, expected: &str) {
        let (found_path, found_reason) = reason(&app(meta));
        assert_eq!(found_path, path);
        assert_eq!(found_reason, expected);
    }

    #[test_case(", uses: { http: [\"http://api.example.com\"] }", "meta.uses.http[0]", INSECURE_ORIGIN ; "insecure_origin")]
    #[test_case(", uses: { http: [\"https://api.example.com/v1\"] }", "meta.uses.http[0]", INVALID_ORIGIN ; "origin_with_path")]
    #[test_case(", uses: { http: [\"https://a.example\", \"https://A.example/\"] }", "meta.uses.http[1]", DUPLICATE_ENTRY ; "duplicate_origin")]
    #[test_case(", uses: { secrets: [\"api_token\"] }", "meta.uses.secrets[0]", INVALID_SECRET ; "lower_case_secret")]
    #[test_case(", uses: { connections: { Tracker: \"jira\" } }", "meta.uses.connections.Tracker", INVALID_ROLE ; "upper_case_role")]
    #[test_case(", uses: { connections: { tracker: 1 } }", "meta.uses.connections.tracker", ROLE_SHAPE ; "role_not_a_service")]
    #[test_case(", uses: { connections: { tracker: { service: \"jira\", write: [\"GET\"] } } }", "meta.uses.connections.tracker.write", SAFE_WRITE ; "safe_write")]
    #[test_case(", uses: { connections: { tracker: { service: \"jira\", write: [\"POST\", \"POST\"] } } }", "meta.uses.connections.tracker.write", DUPLICATE_ENTRY ; "duplicate_write")]
    #[test_case(", uses: { mcp: { Tracker: { tools: [\"list\"] } } }", "meta.uses.mcp.Tracker", INVALID_ROLE ; "upper_case_mcp_role")]
    #[test_case(", uses: { mcp: { tracker: \"linear\" } }", "meta.uses.mcp.tracker", MCP_ROLE_SHAPE ; "mcp_role_not_an_object")]
    #[test_case(", uses: { mcp: { tracker: { tools: [\"list\"], write: true } } }", "meta.uses.mcp.tracker", MCP_ROLE_SHAPE ; "mcp_role_unknown_key")]
    #[test_case(", uses: { mcp: { tracker: { server: \"lin ear\", tools: [\"list\"] } } }", "meta.uses.mcp.tracker.server", INVALID_MCP_SERVER ; "invalid_mcp_server")]
    #[test_case(", uses: { mcp: { tracker: { tools: [] } } }", "meta.uses.mcp.tracker.tools", NO_MCP_TOOLS ; "no_mcp_tools")]
    #[test_case(", uses: { mcp: { tracker: { tools: [\"list issues\"] } } }", "meta.uses.mcp.tracker.tools[0]", INVALID_MCP_TOOL ; "invalid_mcp_tool")]
    #[test_case(", uses: { mcp: { tracker: { tools: [\"list\", \"list\"] } } }", "meta.uses.mcp.tracker.tools[1]", DUPLICATE_ENTRY ; "duplicate_mcp_tool")]
    #[test_case(", uses: { mcp: { tracker: { tools: [\"a\",\"b\",\"c\",\"d\",\"e\",\"f\",\"g\",\"h\",\"i\",\"j\",\"k\",\"l\",\"m\",\"n\",\"o\",\"p\",\"q\"] } } }", "meta.uses.mcp.tracker.tools", TOO_MANY_ENTRIES ; "too_many_mcp_tools")]
    #[test_case(", uses: { connections: { tracker: \"jira\" }, mcp: { tracker: { tools: [\"list\"] } } }", "meta.uses.mcp.tracker", ROLE_CLASH ; "mcp_role_named_like_a_connection_role")]
    #[test_case(", uses: { apps: [\"other\"] }", "meta.uses.apps", NOT_SUPPORTED_YET ; "apps")]
    #[test_case(", state_version: -1", "meta.state_version", STATE_VERSION_RANGE ; "negative_state_version")]
    fn invalid_uses_name_their_path(extra: &str, path: &str, expected: &str) {
        let (found_path, found_reason) = reason(&with_tool(extra));
        assert_eq!(found_path, path);
        assert_eq!(found_reason, expected);
    }

    #[test]
    fn a_role_names_its_service_alone_or_with_the_writes_it_may_send() {
        let parsed = parse_app(&with_tool(
            ", uses: { connections: { tracker: \"jira\", code: { service: \"github\", write: [\"POST\", \"PATCH\"] } } }",
        ))
        .unwrap();
        assert_eq!(
            parsed.meta.uses.connections,
            [
                Role {
                    name: "tracker".to_owned(),
                    service: "jira".to_owned(),
                    write: Vec::new(),
                },
                Role {
                    name: "code".to_owned(),
                    service: "github".to_owned(),
                    write: vec![Method::Post, Method::Patch],
                },
            ]
        );
    }

    #[test]
    fn an_mcp_role_reaches_the_server_of_its_name_unless_it_names_one() {
        let uses = parse_app(&with_tool(
            ", uses: { mcp: { linear: { tools: [\"list_issues\"] }, tracker: { server: \"my-linear\", tools: [\"create_issue\"] } } }",
        ))
        .unwrap()
        .meta
        .uses;
        let servers: Vec<&str> = uses.mcp.iter().map(McpRole::server).collect();
        assert_eq!(servers, ["linear", "my-linear"]);
    }

    #[test]
    fn an_unknown_service_lists_the_known_ones() {
        let (path, reason) = reason(&with_tool(
            ", uses: { connections: { tracker: \"jiraa\" } }",
        ));
        assert_eq!(path, "meta.uses.connections.tracker.service");
        assert!(
            reason.starts_with(UNKNOWN_SERVICE) && reason.contains("jira"),
            "{reason}"
        );
    }

    #[test]
    fn a_plain_http_origin_on_a_private_host_is_allowed() {
        let parsed =
            parse_app(&with_tool(", uses: { http: [\"http://127.0.0.1:8080\"] }")).unwrap();
        assert_eq!(parsed.meta.uses.http, ["http://127.0.0.1:8080"]);
    }

    #[test]
    fn an_uncompilable_schema_is_refused() {
        let (path, reason) = reason(&app(
            "{ name: \"notes\", description: \"d\", tools: { add: { description: \"a\", input: { type: \"object\", minProperties: \"x\" } } } }",
        ));
        assert_eq!(path, "meta.tools.add.input");
        assert!(reason.starts_with(INVALID_SCHEMA));
    }

    #[test_case("export function other() {}" => matches MetaError::UndeclaredExport { .. } ; "undeclared_export")]
    #[test_case("export async function add() {}" => matches MetaError::DuplicateExport { .. } ; "duplicate_export")]
    #[test_case("export const other = 1;" => matches MetaError::UnsupportedStatement { .. } ; "exported_const")]
    #[test_case("export default function () {}" => matches MetaError::UnsupportedStatement { .. } ; "default_export")]
    #[test_case("import x from \"y\";" => matches MetaError::UnsupportedStatement { .. } ; "import")]
    fn only_tool_functions_are_exported(extra: &str) -> MetaError {
        parse_app(&format!("{}\n{extra}\n", with_tool(""))).unwrap_err()
    }

    #[test]
    fn triggers_keep_their_order_and_export_their_handlers() {
        let source = format!(
            "{}\nexport async function on_nightly() {{}}\nexport async function on_ci() {{}}\n",
            with_tool(
                ", triggers: { nightly: { schedule: { cron: \"@daily\", timezone: \"UTC\" } }, ci: { webhook: { secret: \"CI_HOOK\", scheme: \"github\" } } }, uses: { sessions: { cwd: [\"/srv/work\"] } }"
            )
        );

        let meta = parse_app(&source).unwrap().meta;

        assert_eq!(
            meta.triggers,
            [
                TriggerSpec {
                    name: "nightly".to_owned(),
                    kind: TriggerKind::Schedule {
                        cron: "@daily".to_owned(),
                        timezone: Some("UTC".to_owned()),
                    },
                },
                TriggerSpec {
                    name: "ci".to_owned(),
                    kind: TriggerKind::Webhook {
                        secret: "CI_HOOK".to_owned(),
                        scheme: WebhookScheme::Github,
                    },
                },
            ]
        );
        assert_eq!(
            meta.uses.sessions,
            Some(Sessions {
                cwd: vec!["/srv/work".to_owned()],
                message: Vec::new(),
            })
        );
    }

    #[test_case(", triggers: { Nightly: { schedule: { cron: \"@daily\" } } }", "meta.triggers.Nightly", INVALID_TRIGGER ; "upper_case_name")]
    #[test_case(", triggers: { nightly: { every: \"1h\" } }", "meta.triggers.nightly", TRIGGER_SHAPE ; "unknown_kind")]
    #[test_case(", triggers: { nightly: { webhook: { secret: \"hook\" } } }", "meta.triggers.nightly.webhook.secret", INVALID_SECRET ; "lower_case_secret")]
    #[test_case(", triggers: { nightly: { webhook: { secret: \"HOOK\", scheme: \"gitlab\" } } }", "meta.triggers.nightly", TRIGGER_SHAPE ; "unknown_scheme")]
    #[test_case(", uses: { sessions: true }", "meta.uses.sessions", SESSIONS_SHAPE ; "sessions_as_a_flag")]
    #[test_case(", uses: { sessions: { cwd: [] } }", "meta.uses.sessions.cwd", NO_ROOTS ; "no_roots")]
    #[test_case(", uses: { sessions: { cwd: [\"work\"] } }", "meta.uses.sessions.cwd[0]", INVALID_ROOT ; "relative_root")]
    #[test_case(", uses: { sessions: { cwd: [\"/srv/../etc\"] } }", "meta.uses.sessions.cwd[0]", INVALID_ROOT ; "parent_in_root")]
    #[test_case(", uses: { sessions: { cwd: [\"/srv/./work\"] } }", "meta.uses.sessions.cwd[0]", INVALID_ROOT ; "dot_in_root")]
    #[test_case(", uses: { sessions: {} }", "meta.uses.sessions", SESSIONS_SHAPE ; "neither_cwd_nor_message")]
    #[test_case(", uses: { sessions: { message: [] } }", "meta.uses.sessions.message", NO_TARGETS ; "no_targets")]
    #[test_case(", uses: { sessions: { message: [\"ci-watch\"] } }", "meta.uses.sessions.message[0]", INVALID_TARGET ; "target_without_its_at")]
    #[test_case(", uses: { sessions: { message: [\"@CI\"] } }", "meta.uses.sessions.message[0]", INVALID_TARGET ; "upper_case_target")]
    #[test_case(", uses: { sessions: { message: [\"@ci\", \"@ci\"] } }", "meta.uses.sessions.message[1]", DUPLICATE_ENTRY ; "duplicate_target")]
    #[test_case(", uses: { sessions: { message: [\"@ci\", \"@peer_ci\"] } }", "meta.uses.sessions.message[1]", DUPLICATE_ENTRY ; "target_repeated_with_its_prefix")]
    #[test_case(", uses: { sessions: { message: [\"@tsk_ci\"] } }", "meta.uses.sessions.message[0]", INVALID_TARGET ; "target_of_another_kind")]
    fn an_invalid_trigger_names_its_path(extra: &str, path: &str, expected: &str) {
        let (found_path, found_reason) = reason(&with_tool(extra));
        assert_eq!(found_path, path);
        assert_eq!(found_reason, expected);
    }

    #[test_case("@ci-watch" ; "bare")]
    #[test_case("@peer_ci-watch" ; "prefixed")]
    fn a_message_target_is_kept_with_its_prefix(target: &str) {
        let source = with_tool(&format!(
            ", uses: {{ sessions: {{ message: [\"{target}\"] }} }}"
        ));
        let meta = parse_app(&source).unwrap().meta;
        assert_eq!(meta.uses.message_targets(), ["@peer_ci-watch"]);
    }

    #[test_case("{ cron: \"61 * * * *\" }", "meta.triggers.nightly.schedule.cron", "out of its range" ; "bad_cron")]
    #[test_case("{ cron: \"@daily\", timezone: \"Mars/Base\" }", "meta.triggers.nightly.schedule.timezone", "Mars/Base" ; "unknown_zone")]
    fn an_invalid_schedule_says_why(schedule: &str, path: &str, mention: &str) {
        let (found_path, found_reason) = reason(&with_tool(&format!(
            ", triggers: {{ nightly: {{ schedule: {schedule} }} }}"
        )));
        assert_eq!(found_path, path);
        assert!(found_reason.contains(mention), "{found_reason}");
    }

    #[test]
    fn a_trigger_without_its_handler_is_refused() {
        let source = with_tool(", triggers: { nightly: { schedule: { cron: \"@daily\" } } }");
        assert_eq!(
            parse_app(&source),
            Err(MetaError::MissingHandler {
                trigger: "nightly".to_owned(),
                handler: "on_nightly".to_owned(),
            })
        );
    }

    #[test]
    fn a_tool_named_like_a_handler_is_refused() {
        let source = "export const meta = { name: \"notes\", description: \"d\", tools: { on_nightly: { description: \"a\", input: { type: \"object\" } } }, triggers: { nightly: { schedule: { cron: \"@daily\" } } } };\nexport async function on_nightly() {}\n";
        let (path, reason) = reason(source);
        assert_eq!(path, "meta.tools.on_nightly");
        assert_eq!(reason, HANDLER_COLLISION);
    }

    #[test]
    fn exporting_on_commission_finished_handles_commissions_ending() {
        let without = parse_app(&with_tool("")).unwrap().meta;
        let source = format!(
            "{}\nexport async function on_commission_finished() {{}}\n",
            with_tool("")
        );

        let with = parse_app(&source).unwrap().meta;

        assert!(!without.commission_finished);
        assert!(with.commission_finished);
    }

    #[test_case("export const meta = { name: \"notes\", description: \"d\", tools: { on_commission_finished: { description: \"a\", input: { type: \"object\" } } } };\nexport async function on_commission_finished() {}\n", "meta.tools.on_commission_finished" ; "a_tool")]
    #[test_case("export const meta = { name: \"notes\", description: \"d\", tools: { add: { description: \"a\", input: { type: \"object\" } } }, triggers: { commission_finished: { schedule: { cron: \"@daily\" } } } };\nexport async function add() {}\nexport async function on_commission_finished() {}\n", "meta.triggers.commission_finished" ; "a_trigger")]
    fn the_commission_handlers_name_is_reserved(source: &str, expected: &str) {
        let (path, reason) = reason(source);
        assert_eq!(path, expected);
        assert_eq!(reason, RESERVED_TRIGGER);
    }

    #[test]
    fn a_tool_without_its_function_is_refused() {
        let source = "export const meta = { name: \"notes\", description: \"d\", tools: { add: { description: \"a\", input: { type: \"object\" } } } };\nasync function add() {}\n";
        assert_eq!(
            parse_app(source),
            Err(MetaError::MissingExport("add".to_owned()))
        );
    }

    #[test]
    fn a_non_literal_header_is_refused() {
        let source = "export const meta = { name: process.env.NAME };";
        assert!(matches!(parse_app(source), Err(MetaError::Header(_))));
    }

    #[test]
    fn an_oversized_source_is_refused() {
        let source = with_tool("") + &" ".repeat(MAX_SOURCE_BYTES);
        assert!(matches!(
            parse_app(&source),
            Err(MetaError::SourceTooLarge { .. })
        ));
    }
}
