//! A host module: names a snippet can reach beyond the language, and the calls behind them.
//!
//! A module only describes a call. The gateway alone holds it to plan and read-only modes, asks
//! permission, opens the run's change record, runs it, and settles its row, so no module can let a
//! call skip any of that.

use serde_json::Value;

use super::gateway::Permission;
use super::output::CodeCall;
use super::runner::{ScriptCall, ScriptError, ScriptErrorKind, ScriptInvocation, ScriptName};
use super::types::{Param, Side, TS_INDENT, TS_MEMBER_INDENT, Type, doc_comment};
use crate::mcp::output::{McpInteraction, McpOutput};
use crate::tools::registry::BoxFuture;
use crate::tools::{ToolContext, ToolFailure};

/// Names the class a module's namespace is typed as, apart from any MCP server's.
const MODULE_CLASS_PREFIX: &str = "_Module_";
/// The receiver every Python stub method takes first.
const PYTHON_RECEIVER: &str = "self";
/// The interface a module's namespace is typed as, inside the namespace's own declarations.
const MODULE_INTERFACE: &str = "Module";
const OPTIONS_SUFFIX: &str = "Options";
const OPTIONS_PARAM: &str = "options";
/// Follows the call's name in what a read-first call raises before its reference was read.
pub const UNREAD_NOTE: &str =
    " did not run: its reference comes first, and follows. Call it again with what it says.";

/// Makes a permitted call under the call's own context: what its row shows and what the snippet
/// receives, or why it failed.
pub type CallRun = Box<
    dyn FnOnce(ToolContext) -> BoxFuture<'static, Result<(McpOutput, Value), CallFailure>> + Send,
>;

/// What a module says about itself in two layers: `summary` sits in the `code` tool's description
/// for every session, and the pages answer `help()` on demand.
pub struct ModuleDoc {
    pub namespace: &'static str,
    /// One line, always loaded, so it must be the same for every session.
    pub summary: &'static str,
    /// What `help("<namespace>")` returns before the member signatures.
    pub page: &'static str,
    pub members: &'static [MemberDoc],
}

pub struct MemberDoc {
    pub name: &'static str,
    /// In Python order: required ones first.
    pub params: &'static [Param],
    pub returns: Type,
    /// Whether a Python call returns something to `await`, as every call that reaches beyond what
    /// the run already holds does. In TypeScript every call returns a promise.
    pub awaited: bool,
    /// Whether a call still in flight when its run stopped may be made again when the run resumes:
    /// it changes nothing and bills nothing.
    pub replay_safe: bool,
    /// Whether its reference must be read before its first call: an agent's first call raises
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
    /// The Python signature, `name(params) -> result`, without the namespace.
    pub fn signature(&self) -> String {
        self.with_params(None)
    }

    /// Its parameters' names in positional order, as a Python call binds them.
    pub fn param_names(&self) -> Vec<&'static str> {
        self.params.iter().map(|param| param.name).collect()
    }

    /// The member as a free Python function, as `help` is declared.
    pub fn function_stub(&self) -> String {
        format!("def {}: ...", self.signature())
    }

    fn with_params(&self, receiver: Option<&str>) -> String {
        let params: Vec<String> = receiver
            .map(str::to_owned)
            .into_iter()
            .chain(self.params.iter().map(Param::python))
            .collect();
        format!(
            "{}({}) -> {}",
            self.name,
            params.join(", "),
            self.returns.python()
        )
    }

    fn stub(&self) -> String {
        let signature = self.with_params(Some(PYTHON_RECEIVER));
        match self.awaited {
            true => format!("    async def {signature}: ..."),
            false => format!("    def {signature}: ..."),
        }
    }

    fn written(&self, namespace: &str) -> String {
        match self.awaited {
            true => format!("await {namespace}.{}", self.signature()),
            false => format!("{namespace}.{}", self.signature()),
        }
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
        format!(
            "{}{TS_MEMBER_INDENT}{}{};\n",
            doc_comment(&described, TS_MEMBER_INDENT),
            self.name,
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
        let text = format!(
            "declare namespace {namespace} {{\n{TS_INDENT}interface {MODULE_INTERFACE} {{\n{members}{TS_INDENT}}}\n{options}}}\ndeclare const {namespace}: {namespace}.{MODULE_INTERFACE};\n"
        );
        Declaration {
            namespace: namespace.to_owned(),
            text,
        }
    }

    /// The module's namespace as a typed object, one line per declaration.
    pub fn stubs(&self) -> String {
        let class = format!("{MODULE_CLASS_PREFIX}{}", self.namespace);
        let mut stubs = format!("class {class}:\n");
        for member in self.members {
            stubs.push_str(&member.stub());
            stubs.push('\n');
        }
        stubs.push_str(&format!("{}: {class}\n", self.namespace));
        stubs
    }

    pub fn member(&self, name: &str) -> Option<&MemberDoc> {
        self.members.iter().find(|member| member.name == name)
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
        help
    }

    pub fn member_help(&self, member: &MemberDoc) -> String {
        format!("{}\n\n{}", member.written(self.namespace), member.page)
    }

    /// `image.generate`: what a read-first member is remembered as read under.
    pub fn qualified(&self, member: &MemberDoc) -> String {
        format!("{}.{}", self.namespace, member.name)
    }

    /// The members whose reference must be read before their first call.
    pub fn read_first(&self) -> impl Iterator<Item = &MemberDoc> {
        self.members.iter().filter(|member| member.read_first)
    }

    /// What a read-first member's first call raises instead of running.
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
            "'{}' has no attribute '{name}'; it has {}",
            self.namespace,
            self.member_names().collect::<Vec<_>>().join(", ")
        )
    }
}

pub trait HostModule: Send + Sync {
    fn doc(&self) -> &'static ModuleDoc;
    /// Why the module's own namespace cannot answer calls in this session, with what fixes it;
    /// `None` when it can. The gateway raises it for every call, before `prepare`.
    fn unavailable(&self) -> Option<String> {
        None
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
    /// What a member of one of the module's namespaces resolves to.
    fn member(&self, _namespace: &str, name: &str) -> ScriptName {
        let doc = self.doc();
        match doc.member(name) {
            Some(_) => ScriptName::Function,
            None => ScriptName::Undefined(Some(doc.no_member(name))),
        }
    }
    /// Type stubs for everything the module defines, one declaration per line.
    fn stubs(&self) -> String {
        self.doc().stubs()
    }
    /// TypeScript declarations for every namespace the module defines.
    fn declarations(&self) -> Vec<Declaration> {
        vec![self.doc().declaration()]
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
    /// What the module can add to a type checker's rejection of the snippet.
    fn rejection_hints(&self, _diagnostic: &str) -> Vec<String> {
        Vec::new()
    }
}

/// A module this session cannot have at all, such as `mcp` with no server enabled: its names
/// still resolve, so a snippet type-checks the same everywhere, and every call raises why.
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
        )))
    }
}

pub enum Prepared {
    /// Answered from what the module already holds: it asks nothing and leaves no row.
    Answer(ScriptInvocation),
    /// Awaited, then authorized, recorded and run by the gateway. An `Err` raises when awaited,
    /// before the call has a row.
    Plan(Result<Box<HostCallPlan>, ScriptError>),
    /// A plan that needs reads off the executor first, such as which project a call reaches,
    /// handled as `Plan` once it resolves.
    Later(BoxFuture<'static, Result<Box<HostCallPlan>, ScriptError>>),
    /// A registered tool the gateway runs through tool dispatch, which holds it to the session's
    /// mode, asks under the tool's own rules and records it, exactly as a call the model made.
    Tool(Box<ToolCallPlan>),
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
    pub(super) output: Option<Box<McpOutput>>,
    pub(super) interactions: Vec<McpInteraction>,
}

impl CallFailure {
    pub fn new(failure: ToolFailure, error: String) -> Self {
        Self {
            failure,
            error,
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

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{MemberDoc, ModuleDoc};
    use crate::code::gateway::HELP_DOC;
    use crate::code::{MODULE_DOCS, history, pstack, tool_module};

    const SEARCH_SIGNATURE: &str = r#"search(query: str, scope: str = "project", kinds: list[Literal["user", "assistant", "summary", "reasoning", "tool_call", "tool_result"]] | None = None, tools: list[str] | None = None, since: str | None = None, until: str | None = None, sort: Literal["relevance", "newest"] = "relevance", rerank: bool | None = None, limit: int | None = None, offset: int = 0) -> dict[str, Any]"#;
    const UNSAFE_CALLS: &[&str] = &[
        "decisions.decide",
        "decisions.rerank",
        "image.generate",
        "workflow.start",
        "workflow.pause",
        "workflow.resume",
        "workflow.stop",
        "automation.arm",
        "automation.disarm",
        "automation.delete",
        "pstack.log",
        "pstack.orch",
        "pstack.statechart",
    ];

    fn member(doc: &'static ModuleDoc, name: &str) -> &'static MemberDoc {
        doc.member(name).expect("a documented member")
    }

    #[test_case(member(&history::DOC, "search"), SEARCH_SIGNATURE ; "every_kind_of_parameter")]
    #[test_case(member(&history::DOC, "sessions"), r#"sessions(scope: str = "project", title: str | None = None, limit: int = 20, offset: int = 0) -> list[dict[str, Any]]"# ; "only_optional_parameters")]
    #[test_case(member(&tool_module::HOST_DOC, "environment"), "environment() -> dict[str, Any]" ; "no_parameters")]
    #[test_case(member(&pstack::DOC, "log"), "log(*argv: str) -> dict[str, Any]" ; "rest_parameter")]
    #[test_case(&HELP_DOC, "help(topic: str | None = None) -> str" ; "help")]
    fn the_python_signature_is_derived_from_the_parameters(member: &MemberDoc, expected: &str) {
        assert_eq!(member.signature(), expected);
    }

    #[test]
    fn a_python_stub_method_takes_the_receiver_first() {
        let stubs = history::DOC.stubs();
        let method = SEARCH_SIGNATURE.replacen('(', "(self, ", 1);
        assert!(
            stubs.contains(&format!("    async def {method}: ...")),
            "{stubs}"
        );
        assert!(
            tool_module::HOST_DOC
                .stubs()
                .contains("    async def environment(self) -> dict[str, Any]: ...")
        );
    }

    /// A call may be made again after a restart only when it changes nothing and bills nothing.
    #[test]
    fn only_calls_that_change_or_bill_nothing_are_replay_safe() {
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
}
