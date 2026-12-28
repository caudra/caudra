//! A host module: names a snippet can reach beyond the language, and the calls behind them.
//!
//! A module only describes a call. The gateway alone holds it to plan and read-only modes, asks
//! permission, opens the run's change record, runs it, and settles its row, so no module can let a
//! call skip any of that.

use std::collections::BTreeMap;
use std::slice;

use futures_lite::future;
use serde_json::Value;

use super::gateway::Permission;
use super::output::CodeCall;
use super::runner::{
    ErrorCode, ScriptCall, ScriptError, ScriptErrorKind, ScriptInvocation, ScriptName,
};
use super::types::{NamedType, Param, Side, TS_INDENT, TS_MEMBER_INDENT, Type, doc_comment};
use crate::mcp::error::McpError;
use crate::mcp::output::{McpInteraction, McpOutput};
use crate::tools::registry::{BoxFuture, ToolError};
use crate::tools::{ToolContext, ToolFailure};

/// The interface a module's namespace is typed as, inside the namespace's own declarations.
pub(super) const MODULE_INTERFACE: &str = "Module";
const OPTIONS_SUFFIX: &str = "Options";
const OPTIONS_PARAM: &str = "options";
/// A member's name that TypeScript reads as a construct signature in an interface unless quoted.
const CONSTRUCT_KEYWORD: &str = "new";
const NO_WAIT: &str = "this module starts no work to wait on";
/// The line above the named types a help page lists, around the namespace.
const TYPES_LEAD: &str =
    "A snippet names these types through their namespace, as in `const items: ";
const TYPES_TAIL: &str = ".<Name>[] = []`:";
/// Follows the call's name in what a read-first call throws before its reference was read.
pub const UNREAD_NOTE: &str =
    " did not run: its reference comes first, and follows. Call it again with what it says.";

/// Makes a permitted call under the call's own context: what its row shows and what the snippet
/// receives, or why it failed.
pub type CallRun = Box<
    dyn FnOnce(ToolContext) -> BoxFuture<'static, Result<(McpOutput, Value), CallFailure>> + Send,
>;

/// Whether a module's calls can hand the snippet text strangers wrote, which decides whether the
/// run's result is screened.
#[derive(Clone, Copy, Debug)]
pub enum Reach {
    /// They cannot, beyond what the agent's other tools read unscreened, such as files, or tool
    /// dispatch screens it before the snippet sees it, as it does for `messaging`.
    Local,
    /// Every call may, except those in `exempt`. List a call only after checking in its code that
    /// neither its answer nor its error text can hold outside text.
    External { exempt: &'static [&'static str] },
}

/// What a module says about itself in two layers: `summary` sits in the `code` tool's description
/// for every session, and the pages answer `help()` on demand.
pub struct ModuleDoc {
    pub namespace: &'static str,
    pub reach: Reach,
    /// Request words that suggest this namespace, singular: a plural in the request matches
    /// too. A multi-word cue needs every word.
    pub cues: &'static [&'static str],
    /// One index line, always loaded, so it must be the same for every session: "`name`: what it
    /// is for; keywords", never how to call it, which `help()` and the cue reminder carry.
    pub summary: &'static str,
    /// What `help("<namespace>")` returns before the member signatures.
    pub page: &'static str,
    pub members: &'static [MemberDoc],
}

pub struct MemberDoc {
    pub name: &'static str,
    /// Required ones first.
    pub params: &'static [Param],
    pub returns: Type,
    /// Whether a call still in flight when its run stopped may be made again when the run resumes:
    /// it changes nothing and bills nothing, or its call key lands a repeat on what the first did.
    pub replay_safe: bool,
    /// Whether its reference must be read before its first call: an agent's first call throws
    /// with the page instead of running, unless `help` already showed it.
    pub read_first: bool,
    /// What `help("<namespace>.<name>")` returns after the signature.
    pub page: &'static str,
}

/// One namespace's TypeScript declarations, named so a session's set sorts by namespace.
pub struct Declaration {
    pub namespace: String,
    pub text: String,
}

impl MemberDoc {
    /// The TypeScript signature, `name(params): Promise<result>`, without the namespace.
    pub fn signature(&self) -> String {
        format!("{}{}", self.name, self.typescript())
    }

    /// Its parameters' names in positional order, as a call binds them.
    pub fn param_names(&self) -> Vec<&'static str> {
        self.params.iter().map(|param| param.name).collect()
    }

    fn written(&self, namespace: &str) -> String {
        format!("await {namespace}.{}", self.signature())
    }

    /// The options interface's name, `SearchOptions` for `search`, when the member has one.
    pub fn options_interface(&self) -> Option<String> {
        self.params.iter().any(Param::in_options).then(|| {
            let pascal: String = self
                .name
                .split('_')
                .map(|word| {
                    let mut chars = word.chars();
                    chars
                        .next()
                        .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
                        .unwrap_or_default()
                })
                .collect();
            format!("{pascal}{OPTIONS_SUFFIX}")
        })
    }

    /// The TypeScript parameter list and result: positional parameters, then the options object,
    /// returning a promise.
    pub fn typescript(&self) -> String {
        let positional = self
            .params
            .iter()
            .filter(|param| !param.in_options())
            .map(Param::typescript);
        let options = self
            .options_interface()
            .map(|interface| format!("{OPTIONS_PARAM}?: {interface}"));
        let params: Vec<String> = positional.chain(options).collect();
        format!(
            "({}): Promise<{}>",
            params.join(", "),
            self.returns.typescript(Side::Output)
        )
    }

    /// The named types its parameters and result refer to, each once.
    fn named_types(&self, into: &mut Vec<&'static NamedType>) {
        self.params.iter().for_each(|param| param.ty.named(into));
        self.returns.named(into);
    }

    /// The options interface, when the member has one.
    fn options_declaration(&self) -> Option<String> {
        let interface = self.options_interface()?;
        let fields: String = self
            .params
            .iter()
            .filter(|param| param.in_options())
            .map(|param| {
                format!(
                    "{}{TS_MEMBER_INDENT}{};\n",
                    doc_comment(&[param.comment()], TS_MEMBER_INDENT),
                    param.typescript()
                )
            })
            .collect();
        Some(format!(
            "{TS_INDENT}interface {interface} {{\n{fields}{TS_INDENT}}}\n"
        ))
    }

    /// The member in its namespace's interface, after a comment describing its positional
    /// parameters.
    fn declaration(&self) -> String {
        let described: Vec<String> = self
            .params
            .iter()
            .filter(|param| !param.in_options() && !param.description.is_empty())
            .map(|param| format!("@param {} {}", param.name, param.comment()))
            .collect();
        let name = match self.name {
            CONSTRUCT_KEYWORD => format!("\"{CONSTRUCT_KEYWORD}\""),
            name => name.to_owned(),
        };
        format!(
            "{}{TS_MEMBER_INDENT}{name}{};\n",
            doc_comment(&described, TS_MEMBER_INDENT),
            self.typescript()
        )
    }
}

impl ModuleDoc {
    /// The module's namespace in TypeScript: its `Module` interface with every member, each
    /// member's options interface, and the constant the snippet calls through.
    pub fn declaration(&self) -> Declaration {
        let namespace = self.namespace;
        let members: String = self.members.iter().map(MemberDoc::declaration).collect();
        let options: String = self
            .members
            .iter()
            .filter_map(MemberDoc::options_declaration)
            .collect();
        let named: String = named_declarations(self.members)
            .iter()
            .map(|line| format!("{TS_INDENT}{line}\n"))
            .collect();
        let text = format!(
            "declare namespace {namespace} {{\n{TS_INDENT}interface {MODULE_INTERFACE} {{\n{members}{TS_INDENT}}}\n{options}{named}}}\ndeclare const {namespace}: {namespace}.{MODULE_INTERFACE};\n"
        );
        Declaration {
            namespace: namespace.to_owned(),
            text,
        }
    }

    pub fn member(&self, name: &str) -> Option<&MemberDoc> {
        self.members.iter().find(|member| member.name == name)
    }

    /// Whether what `member` answers or throws may hold outside text.
    pub fn is_external(&self, member: &str) -> bool {
        match self.reach {
            Reach::Local => false,
            Reach::External { exempt } => !exempt.contains(&member),
        }
    }

    pub fn member_names(&self) -> impl Iterator<Item = &'static str> {
        self.members.iter().map(|member| member.name)
    }

    /// The module page followed by every member's signature, with the whole page of each member
    /// that must be read before its first call, so this page reads them too.
    pub fn module_help(&self) -> String {
        let mut help = format!("{}\n", self.page);
        for member in self.members {
            help.push('\n');
            help.push_str(&member.written(self.namespace));
            if member.read_first {
                help.push_str(&format!("\n{}\n", member.page));
            }
        }
        let types = self.types_help(self.members);
        if !types.is_empty() {
            help.push_str(&format!("\n\n{types}"));
        }
        help
    }

    /// The member's signature, its options interface when it takes one, the named types it
    /// refers to, then its page.
    pub fn member_help(&self, member: &MemberDoc) -> String {
        format!(
            "{}\n{}{}\n{}",
            member.written(self.namespace),
            member.options_declaration().unwrap_or_default(),
            self.types_help(slice::from_ref(member)),
            member.page
        )
    }

    /// The named types `members` refer to, under a line that says how a snippet names them; empty
    /// when they refer to none.
    fn types_help(&self, members: &[MemberDoc]) -> String {
        let named = named_declarations(members);
        match named.is_empty() {
            true => String::new(),
            false => format!(
                "{TYPES_LEAD}{}{TYPES_TAIL}\n{}\n",
                self.namespace,
                named.join("\n")
            ),
        }
    }

    /// `image.generate`: what a read-first member is remembered as read under.
    pub fn qualified(&self, member: &MemberDoc) -> String {
        format!("{}.{}", self.namespace, member.name)
    }

    /// The members whose reference must be read before their first call.
    pub fn read_first(&self) -> impl Iterator<Item = &MemberDoc> {
        self.members.iter().filter(|member| member.read_first)
    }

    /// What a read-first member's first call throws instead of running.
    pub fn unread(&self, member: &MemberDoc) -> String {
        format!(
            "`{}`{UNREAD_NOTE}\n\n{}",
            self.qualified(member),
            self.member_help(member)
        )
    }

    /// What a snippet reading a member the module lacks is told.
    pub fn no_member(&self, name: &str) -> String {
        format!(
            "`{}` has no member `{name}`. It has {}",
            self.namespace,
            self.member_names().collect::<Vec<_>>().join(", ")
        )
    }
}

/// `type Name = ...;` for each named type `members` refer to, each once, in the order first met.
fn named_declarations(members: &[MemberDoc]) -> Vec<String> {
    let mut named = Vec::new();
    members
        .iter()
        .for_each(|member| member.named_types(&mut named));
    named.iter().map(|named| named.declaration()).collect()
}

pub trait HostModule: Send + Sync {
    fn doc(&self) -> &'static ModuleDoc;
    /// Why the module's own namespace cannot answer calls in this session, with what fixes it;
    /// `None` when it can. The gateway throws it for every call, before `prepare`.
    fn unavailable(&self) -> Option<String> {
        None
    }
    fn member_available(&self, _name: &str) -> bool {
        true
    }
    /// What `help(topic)` returns for a topic the static pages do not cover, such as an MCP
    /// server's namespace.
    fn dynamic_help(&self, _topic: &str) -> Option<String> {
        None
    }
    /// Lines `help()` lists under the module, such as the namespaces it adds.
    fn index_lines(&self) -> Vec<String> {
        Vec::new()
    }
    /// What a global name resolves to when the module defines it. `Undefined` with a message
    /// explains a name the module recognises as a slip; `None` leaves the name to others.
    fn global(&self, name: &str) -> Option<ScriptName> {
        (name == self.doc().namespace).then_some(ScriptName::Namespace)
    }
    /// TypeScript declarations for every namespace the module defines.
    fn declarations(&self) -> Vec<Declaration> {
        vec![self.doc().declaration()]
    }
    /// The namespaces [`declarations`](Self::declarations) declares, without building them.
    fn namespaces(&self) -> Vec<String> {
        vec![self.doc().namespace.to_owned()]
    }
    /// What each namespace the module defines that could name something else later is bound to
    /// now. A resumed run refuses calls on one bound otherwise since it started.
    fn bindings(&self) -> Vec<(String, Value)> {
        Vec::new()
    }
    /// Which of those namespaces `call` reaches through an argument that names one now or in
    /// `started`, the bindings its run started with. A run refuses the call when that namespace
    /// is not one it started with as it was bound then.
    fn reached(&self, _call: &ScriptCall, _started: &BTreeMap<String, Value>) -> Option<String> {
        None
    }
    /// Whether a call to `namespace.name` still in flight when its run stopped may be made again
    /// when the run resumes.
    fn replay_safe(&self, _namespace: &str, name: &str) -> bool {
        self.doc()
            .member(name)
            .is_some_and(|member| member.replay_safe)
    }
    /// What a call to one of the module's names becomes.
    fn prepare(&self, ctx: &ToolContext, call: ScriptCall) -> Prepared;
    /// Waits until the work a [`Prepared::Durable`] call started under `handle` is done, then
    /// names the read whose answer the snippet receives. It must stop once `ctx` is cancelled
    /// and leave the work itself running. A read that failed as one a later try may get past
    /// waits again, so the wait must tell a lost read from a refusal on every try.
    fn wait(
        &self,
        _ctx: &ToolContext,
        _call: &ScriptCall,
        _handle: Value,
    ) -> BoxFuture<'static, Result<ToolRead, ScriptError>> {
        Box::pin(future::ready(Err(ScriptError::new(
            ScriptErrorKind::Runtime,
            NO_WAIT,
        )
        .with_code(ErrorCode::Unavailable))))
    }
    /// What the module can add to a type checker's rejection of the snippet.
    fn rejection_hints(&self, _diagnostic: &str) -> Vec<String> {
        Vec::new()
    }
}

/// A module this session cannot have at all, such as `mcp` with no server enabled: its names
/// still resolve, so a snippet type-checks the same everywhere, and every call throws why.
pub struct AbsentModule {
    doc: &'static ModuleDoc,
    reason: &'static str,
}

impl AbsentModule {
    pub fn new(doc: &'static ModuleDoc, reason: &'static str) -> Self {
        Self { doc, reason }
    }
}

impl HostModule for AbsentModule {
    fn doc(&self) -> &'static ModuleDoc {
        self.doc
    }

    fn unavailable(&self) -> Option<String> {
        Some(self.reason.to_owned())
    }

    fn prepare(&self, _ctx: &ToolContext, _call: ScriptCall) -> Prepared {
        Prepared::Plan(Err(ScriptError::new(
            ScriptErrorKind::Runtime,
            self.reason.to_owned(),
        )
        .with_code(ErrorCode::Unavailable)))
    }
}

pub enum Prepared {
    /// Answered from what the module already holds: it asks nothing and leaves no row.
    Answer(ScriptInvocation),
    /// Awaited, then authorized, recorded and run by the gateway. An `Err` throws when awaited,
    /// before the call has a row.
    Plan(Result<Box<HostCallPlan>, ScriptError>),
    /// A plan that needs reads off the executor first, such as which project a call reaches,
    /// handled as `Plan` once it resolves.
    Later(BoxFuture<'static, Result<Box<HostCallPlan>, ScriptError>>),
    /// A registered tool the gateway runs through tool dispatch, which holds it to the session's
    /// mode, asks under the tool's own rules and records it, exactly as a call the model made.
    Tool(Box<ToolCallPlan>),
    /// Work that outlives its start: the gateway runs `start` as it runs [`Prepared::Tool`],
    /// reports the handle its answer holds, then answers once the module's
    /// [`wait`](HostModule::wait) does. A resume prepares the call again for its row and only
    /// waits.
    Durable(Box<DurablePlan>),
}

pub struct DurablePlan {
    pub call: ScriptCall,
    pub start: ToolCallPlan,
    /// What a resume waits on, read from the start's answer before screening.
    pub handle: fn(&Value) -> Option<Value>,
}

/// A registered tool's read the gateway runs through tool dispatch, so its answer is screened as
/// any tool's is.
pub struct ToolRead {
    pub tool: &'static str,
    pub input: Value,
}

pub struct ToolCallPlan {
    /// The call's row on the run's card, as it starts.
    pub row: CodeCall,
    pub tool: &'static str,
    pub input: Value,
}

pub struct HostCallPlan {
    /// The call's row on the run's card, as it starts.
    pub row: CodeCall,
    pub permission: Permission,
    /// Whether the call cannot change anything, which plan and read-only modes require.
    pub read_only: bool,
    pub run: CallRun,
}

/// Why a call that was let through failed, as its row keeps it.
pub struct CallFailure {
    pub(super) failure: ToolFailure,
    pub(super) error: String,
    /// An MCP server may have worded `error`, so a refusal it quotes is not the space's.
    pub(super) from_server: bool,
    pub(super) output: Option<Box<McpOutput>>,
    pub(super) interactions: Vec<McpInteraction>,
}

impl CallFailure {
    pub fn new(failure: ToolFailure, error: String) -> Self {
        Self {
            failure,
            error,
            from_server: false,
            output: None,
            interactions: Vec::new(),
        }
    }

    pub fn with_output(self, output: McpOutput) -> Self {
        Self {
            output: Some(Box::new(output)),
            ..self
        }
    }

    pub fn with_interactions(self, interactions: Vec<McpInteraction>) -> Self {
        Self {
            interactions,
            ..self
        }
    }
}

impl From<ToolError> for CallFailure {
    fn from(error: ToolError) -> Self {
        Self::new(error.failure, error.message)
    }
}

impl From<McpError> for CallFailure {
    fn from(error: McpError) -> Self {
        Self {
            from_server: !matches!(error, McpError::Limited(_)),
            ..Self::new(error.failure(), error.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{MemberDoc, ModuleDoc, Reach};
    use crate::code::gateway::HELP_DOC;
    use crate::code::{MODULE_DOCS, history, pstack, tool_module};

    const UNSAFE_CALLS: &[&str] = &[
        "board.create",
        "board.update",
        "board.move",
        "board.link",
        "board.unlink",
        "messaging.send",
        "messaging.publish",
        "messaging.complete_work",
        "messaging.retry_work",
        "messaging.fail_work",
        "messaging.commission",
        "messaging.accept_commission",
        "messaging.decline_commission",
        "messaging.report_commission",
        "messaging.complete_commission",
        "messaging.fail_commission",
        "messaging.guide_commission",
        "messaging.cancel_commission",
        "decisions.decide",
        "decisions.rerank",
        "models.structured",
        "embeddings.rank",
        "embeddings.embed",
        "image.generate",
        "render.html",
        "render.svg",
        "render.chart",
        "render.table",
        "render.screenshot",
        "sheet.create",
        "sheet.write",
        "sheet.set",
        "sheet.format",
        "drawing.create",
        "drawing.add",
        "drawing.update",
        "drawing.delete",
        "drawing.render",
        "drawing.export",
        "graph.create",
        "graph.patch",
        "graph.propose",
        "graph.review",
        "typst.compile",
        "typst.new",
        "pdf.images",
        "docs.convert",
        "hooks.arm",
        "hooks.disarm",
        "browser.open",
        "browser.navigate",
        "browser.perform",
        "browser.screenshot",
        "browser.save",
        "browser.evaluate",
        "browser.stop_script",
        "browser.request",
        "browser.har",
        "browser.dialog",
        "browser.upload",
        "browser.run",
        "browser.step",
        "browser.handoff",
        "browser.capture_cancel",
        "browser.capture_start",
        "browser.capture_stop",
        "browser.measure",
        "browser.memory",
        "browser.heap_snapshot",
        "browser.emulate",
        "browser.route",
        "browser.unroute",
        "computer.create",
        "computer.start",
        "computer.stop",
        "computer.remove",
        "computer.exec",
        "computer.write",
        "computer.upload",
        "computer.download",
        "computer.terminal",
        "computer.open",
        "computer.send",
        "computer.resize",
        "computer.close",
        "computer.click",
        "computer.double_click",
        "computer.move",
        "computer.drag",
        "computer.scroll",
        "computer.type",
        "computer.key",
        "computer.clipboard",
        "computer.handoff",
        "computer.act",
        "computer.run",
        "computer.step",
        "computer.update",
        "computer.transfer",
        "integrations.request",
        "apps.checkout",
        "apps.publish",
        "apps.rollback",
        "apps.bind",
        "apps.call",
        "apps.open",
        "pstack.log",
        "pstack.orch",
        "pstack.statechart",
    ];

    const EXTERNAL_MODULES: &[(&str, &[&str])] = &[
        ("mcp", &[]),
        ("browser", &[]),
        (
            "computer",
            &[
                "images", "list", "get", "stop", "remove", "send", "resize", "close",
            ],
        ),
        ("integrations", &["list"]),
        ("apps", &["validate", "test", "open"]),
    ];

    fn member(doc: &'static ModuleDoc, name: &str) -> &'static MemberDoc {
        doc.member(name).expect("a documented member")
    }

    #[test_case(member(&history::DOC, "search"), "search(query: string, options?: SearchOptions): Promise<Record<string, any>>" ; "required_then_options")]
    #[test_case(member(&history::DOC, "sessions"), "sessions(options?: SessionsOptions): Promise<Record<string, any>[]>" ; "only_options")]
    #[test_case(member(&tool_module::HOST_DOC, "environment"), "environment(): Promise<Record<string, any>>" ; "no_parameters")]
    #[test_case(member(&pstack::DOC, "log"), "log(...argv: string[]): Promise<Record<string, any>>" ; "rest_parameter")]
    #[test_case(&HELP_DOC, "help(topic?: string): Promise<string>" ; "help")]
    fn the_signature_is_derived_from_the_parameters(member: &MemberDoc, expected: &str) {
        assert_eq!(member.signature(), expected);
    }

    /// A call may be made again after a restart only when it changes nothing and bills nothing.
    #[test]
    fn only_calls_that_change_nothing_are_replay_safe() {
        let unsafe_calls: Vec<String> = MODULE_DOCS
            .iter()
            .copied()
            .chain([&pstack::DOC])
            .flat_map(|doc| {
                doc.members
                    .iter()
                    .filter(|member| !member.replay_safe)
                    .map(|member| doc.qualified(member))
            })
            .collect();
        assert_eq!(unsafe_calls, UNSAFE_CALLS);
        assert!(HELP_DOC.replay_safe);
    }

    #[test]
    fn only_the_listed_calls_of_external_modules_go_unscreened() {
        let external: Vec<(&str, &[&str])> = MODULE_DOCS
            .iter()
            .copied()
            .chain([&pstack::DOC])
            .filter_map(|doc| match doc.reach {
                Reach::Local => None,
                Reach::External { exempt } => Some((doc.namespace, exempt)),
            })
            .collect();
        assert_eq!(external, EXTERNAL_MODULES);
        for doc in MODULE_DOCS {
            if let Reach::External { exempt } = doc.reach {
                assert!(
                    exempt.iter().all(|name| doc.member(name).is_some()),
                    "{}",
                    doc.namespace
                );
            }
        }
    }
}
