use std::{collections::BTreeMap, fmt, path::Path, time::Instant};

#[cfg(unix)]
use std::{fs::File, io::Read};

use serde::{Deserialize, Serialize};
use workcell_syntax_runtime::{Node, SyntaxTree};
use workcell_tool_contract::CatalogRevision;

use crate::{
    bash::{
        BashCommand, BashLimits, BashNodeKind, BashParseError, BashProgram, MAX_BASH_SOURCE_BYTES,
        Reading, assigned_name, decode_static_word, lower_tree, parse_tree,
    },
    types::{ShellCommandAnalysis, ShellCommandScope, ShellPolicyDecision, ShellWord},
};

const POLICY_VERSION: u8 = 1;
pub(crate) const MAX_COMMAND_BYTES: usize = MAX_BASH_SOURCE_BYTES;
const MAX_POLICY_BYTES: usize = 64 * 1024;
const MAX_PATTERNS: usize = 256;
const MAX_PATTERN_BYTES: usize = 512;
/// Builtins whose operands may assign variables, as an assignment before a command does.
const DECLARATION_BUILTINS: [&str; 5] = ["declare", "typeset", "export", "readonly", "local"];
/// The blanks that separate Bash's words, which no other whitespace does.
const BASH_BLANKS: [char; 2] = [' ', '\t'];

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum DefaultDecision {
    Allow,
    #[default]
    Deny,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyDocument {
    version: u8,
    #[serde(default)]
    default: DefaultDecision,
    #[serde(default)]
    allow: Vec<String>,
    #[serde(default)]
    deny: Vec<String>,
}

#[derive(Clone, Serialize)]
pub struct ShellPermissionPolicy {
    default: DefaultDecision,
    allow: Vec<String>,
    deny: Vec<String>,
    yolo: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellPermissionPolicySummary {
    pub default_decision: &'static str,
    pub allow_rule_count: usize,
    pub deny_rule_count: usize,
    pub yolo: bool,
}

impl fmt::Debug for ShellPermissionPolicy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ShellPermissionPolicy")
            .field("default", &self.default)
            .field("allow_count", &self.allow.len())
            .field("deny_count", &self.deny.len())
            .field("yolo", &self.yolo)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellPermissionPolicyError {
    FileUnavailable,
    TooLarge,
    InvalidDocument,
    UnsupportedVersion,
    UnsupportedPlatform,
    TooManyPatterns,
    InvalidPattern,
}

impl fmt::Display for ShellPermissionPolicyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::FileUnavailable => {
                "shell permission policy file could not be opened; verify --shell-policy points to a readable regular file"
            }
            Self::TooLarge => "shell permission policy exceeds the maximum size",
            Self::InvalidDocument => "shell permission policy is invalid",
            Self::UnsupportedVersion => "shell permission policy version is unsupported",
            Self::UnsupportedPlatform => {
                "shell permission policy files require a Unix platform with Bash"
            }
            Self::TooManyPatterns => "shell permission policy contains too many patterns",
            Self::InvalidPattern => "shell permission policy contains an invalid pattern",
        })
    }
}

impl std::error::Error for ShellPermissionPolicyError {}

#[derive(Debug)]
enum AuthorizationError {
    Denied(String),
    Required(String),
    Opaque,
}

impl fmt::Display for AuthorizationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied(scope) => write!(
                formatter,
                "Shell execution denied by an immutable Workcell policy rule for scope `{scope}`. Ask the Workcell operator to remove or narrow the matching deny rule if this command is required; tool arguments cannot override it"
            ),
            Self::Required(scope) => write!(
                formatter,
                "Shell execution requires an allow rule for scope `{scope}`. Ask the Workcell operator to update the immutable shell policy; tool arguments cannot approve execution"
            ),
            Self::Opaque => formatter.write_str(
                "Shell execution denied because Workcell could not safely classify every command scope. Use static Bash syntax or ask the Workcell operator to review the immutable shell policy; tool arguments cannot approve execution",
            ),
        }
    }
}

impl ShellPermissionPolicy {
    pub fn revision(&self) -> Result<CatalogRevision, serde_json::Error> {
        CatalogRevision::for_serializable(self)
    }

    #[must_use]
    pub fn summary(&self) -> ShellPermissionPolicySummary {
        ShellPermissionPolicySummary {
            default_decision: match self.default {
                DefaultDecision::Allow => "allow",
                DefaultDecision::Deny => "deny",
            },
            allow_rule_count: self.allow.len(),
            deny_rule_count: self.deny.len(),
            yolo: self.yolo,
        }
    }

    #[must_use]
    pub const fn restricted() -> Self {
        Self {
            default: DefaultDecision::Deny,
            allow: Vec::new(),
            deny: Vec::new(),
            yolo: false,
        }
    }

    #[must_use]
    pub fn yolo() -> Self {
        Self {
            yolo: true,
            ..Self::restricted()
        }
    }

    pub fn from_toml(contents: &str, yolo: bool) -> Result<Self, ShellPermissionPolicyError> {
        if contents.len() > MAX_POLICY_BYTES {
            return Err(ShellPermissionPolicyError::TooLarge);
        }
        let document: PolicyDocument =
            toml::from_str(contents).map_err(|_| ShellPermissionPolicyError::InvalidDocument)?;
        if document.version != POLICY_VERSION {
            return Err(ShellPermissionPolicyError::UnsupportedVersion);
        }
        if document.allow.len().saturating_add(document.deny.len()) > MAX_PATTERNS {
            return Err(ShellPermissionPolicyError::TooManyPatterns);
        }
        if document
            .allow
            .iter()
            .chain(&document.deny)
            .any(|pattern| !valid_pattern(pattern))
        {
            return Err(ShellPermissionPolicyError::InvalidPattern);
        }
        Ok(Self {
            default: document.default,
            allow: document.allow,
            deny: document.deny,
            yolo,
        })
    }

    pub fn from_file(path: &Path, yolo: bool) -> Result<Self, ShellPermissionPolicyError> {
        #[cfg(not(unix))]
        {
            let _ = (path, yolo);
            Err(ShellPermissionPolicyError::UnsupportedPlatform)
        }
        #[cfg(unix)]
        {
            let file = open_policy_file(path)?;
            let metadata = file
                .metadata()
                .map_err(|_| ShellPermissionPolicyError::InvalidDocument)?;
            if !metadata.file_type().is_file() {
                return Err(ShellPermissionPolicyError::InvalidDocument);
            }
            if metadata.len() > MAX_POLICY_BYTES as u64 {
                return Err(ShellPermissionPolicyError::TooLarge);
            }
            let mut contents = String::new();
            file.take(MAX_POLICY_BYTES as u64 + 1)
                .read_to_string(&mut contents)
                .map_err(|_| ShellPermissionPolicyError::InvalidDocument)?;
            if contents.len() > MAX_POLICY_BYTES {
                return Err(ShellPermissionPolicyError::TooLarge);
            }
            Self::from_toml(&contents, yolo)
        }
    }

    /// `home` is the `HOME` the command will run with, which a leading `~`
    /// names. Without one such a word stays undecodable.
    pub(crate) fn prepare(
        &self,
        command: &str,
        home: Option<&str>,
    ) -> (
        ShellCommandAnalysis,
        Result<BashProgram, BashParseError>,
        ShellPolicyDecision,
    ) {
        self.decide(analyze_with_program(command, home))
    }

    fn decide(
        &self,
        analyzed: Result<(ShellCommandAnalysis, BashProgram), BashParseError>,
    ) -> (
        ShellCommandAnalysis,
        Result<BashProgram, BashParseError>,
        ShellPolicyDecision,
    ) {
        match analyzed {
            Ok((analysis, program)) => {
                let decision = self.authorize_analysis(&analysis).map_or_else(
                    |error| ShellPolicyDecision::deny(error.to_string()),
                    |()| ShellPolicyDecision::allow(),
                );
                (analysis, Ok(program), decision)
            }
            Err(error) => {
                let decision = if self.yolo && self.deny.is_empty() {
                    ShellPolicyDecision::allow()
                } else {
                    ShellPolicyDecision::deny(AuthorizationError::Opaque.to_string())
                };
                (
                    ShellCommandAnalysis {
                        scopes: Vec::new(),
                        opaque: true,
                    },
                    Err(error),
                    decision,
                )
            }
        }
    }

    #[cfg(test)]
    fn authorize_inner(&self, command: &str) -> Result<(), AuthorizationError> {
        let analysis = match analyze(command) {
            Ok(analysis) => analysis,
            Err(_) if self.yolo && self.deny.is_empty() => return Ok(()),
            Err(error) => return Err(error),
        };
        self.authorize_analysis(&analysis)
    }

    fn authorize_analysis(
        &self,
        analysis: &ShellCommandAnalysis,
    ) -> Result<(), AuthorizationError> {
        for scope in &analysis.scopes {
            if self
                .deny
                .iter()
                .any(|pattern| scope_matches(pattern, scope))
            {
                return Err(AuthorizationError::Denied(scope.permission.clone()));
            }
        }
        if analysis.opaque && !self.deny.is_empty() {
            return Err(AuthorizationError::Opaque);
        }
        if self.yolo {
            return Ok(());
        }
        if analysis.opaque {
            return Err(AuthorizationError::Opaque);
        }
        if self.default == DefaultDecision::Allow {
            return Ok(());
        }
        for scope in &analysis.scopes {
            if !self
                .allow
                .iter()
                .any(|pattern| scope_matches(pattern, scope))
            {
                return Err(AuthorizationError::Required(scope.permission.clone()));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn inspect(command: &str) -> ShellCommandAnalysis {
    analyze(command).unwrap_or_else(|_| ShellCommandAnalysis {
        scopes: Vec::new(),
        opaque: true,
    })
}

#[cfg(test)]
fn analyze(command: &str) -> Result<ShellCommandAnalysis, AuthorizationError> {
    analyze_with_program(command, None)
        .map(|(analysis, _)| analysis)
        .map_err(|_| AuthorizationError::Opaque)
}

fn analyze_with_program(
    command: &str,
    home: Option<&str>,
) -> Result<(ShellCommandAnalysis, BashProgram), BashParseError> {
    let (tree, deadline) = parse_tree(command, &BashLimits::default())?;
    analyze_tree(command, &tree, deadline, home)
}

fn analyze_tree(
    command: &str,
    tree: &SyntaxTree,
    deadline: Instant,
    home: Option<&str>,
) -> Result<(ShellCommandAnalysis, BashProgram), BashParseError> {
    let mut program = lower_tree(command, tree, deadline)?;
    if let Some(home) = home {
        program.expand_home(home);
    }
    let commands: BTreeMap<_, _> = program
        .commands()
        .filter_map(|(_, command)| {
            command
                .words
                .iter()
                .map(|word| word.span.start)
                .min()
                .map(|start| (start, command))
        })
        .collect();
    let reading = program.reading();
    let root = tree.root_node();
    // No scope names the code or data a heredoc or here-string feeds a command. Bash's own reading
    // of the source decides opacity alongside the tree's node kinds, so a tree that calls a
    // substitution, a subshell or an assignment something else is opaque all the same.
    let mut analysis = ShellCommandAnalysis {
        scopes: Vec::new(),
        opaque: root.has_error()
            || !cfg!(unix)
            || !program.is_complete()
            || reading.opaque()
            || program
                .nodes()
                .iter()
                .any(|node| matches!(node.structure, BashNodeKind::Assignments { .. }))
            || program.commands().any(|(_, command)| {
                !command.payloads.is_empty() || !command.assignments.is_empty()
            }),
    };
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if is_opaque_construct(node.kind()) {
            analysis.opaque = true;
        }
        if is_scope_node(node.kind()) {
            match command_scope(node, command, reading, &commands) {
                Some((scope, opaque)) => {
                    analysis.scopes.push(scope);
                    analysis.opaque |= opaque;
                }
                None => analysis.opaque = true,
            }
        }
        push_named_children(node, &mut stack);
    }
    analysis.scopes.sort_by_key(|scope| scope.start_byte);
    analysis
        .scopes
        .dedup_by(|left, right| left.start_byte == right.start_byte);
    let unscoped = reading.names().iter().any(|name| {
        analysis
            .scopes
            .binary_search_by_key(name, |scope| scope.start_byte)
            .is_err()
    });
    if analysis.scopes.is_empty() || unscoped {
        analysis.opaque = true;
    }
    Ok((analysis, program))
}

fn push_named_children<'tree>(node: Node<'tree>, stack: &mut Vec<Node<'tree>>) {
    for index in (0..node.named_child_count()).rev() {
        let Ok(index) = u32::try_from(index) else {
            continue;
        };
        if let Some(child) = node.named_child(index) {
            stack.push(child);
        }
    }
}

fn is_opaque_construct(kind: &str) -> bool {
    matches!(
        kind,
        "command_substitution"
            | "process_substitution"
            | "subshell"
            | "function_definition"
            | "arithmetic_expansion"
            | "expansion"
            | "variable_assignment"
    )
}

fn is_scope_node(kind: &str) -> bool {
    matches!(
        kind,
        "command" | "declaration_command" | "unset_command" | "test_command"
    )
}

/// The scope of a command node, or `None` when its name is not where Bash reads a command's name.
/// It runs to the end of the line lowering gave the command, redirections included, so nothing the
/// tree left outside the node escapes the scope's text, whose blanks are those Bash reads between
/// tokens. The flag says it is opaque: a wrapper, or a declaration builtin that assigns.
fn command_scope(
    node: Node<'_>,
    command: &str,
    reading: &Reading,
    commands: &BTreeMap<usize, &BashCommand>,
) -> Option<(ShellCommandScope, bool)> {
    let start_byte = if node.kind() == "command" {
        node.child_by_field_name("name")?.start_byte()
    } else {
        let node_source = node.utf8_text(command.as_bytes()).ok()?;
        node.start_byte()
            .checked_add(node_source.len() - node_source.trim_start_matches(BASH_BLANKS).len())?
    };
    let name = reading
        .word_at(start_byte)
        .filter(|_| reading.names_command(start_byte))?;
    if node.kind() == "command" && node.child_by_field_name("name")?.end_byte() != name.end {
        return None;
    }
    let raw_name = command.get(name.clone())?;
    let lowered = commands.get(&start_byte);
    let end = lowered
        .and_then(|lowered| lowered.words.last())
        .map_or(node.end_byte(), |word| word.span.end.max(node.end_byte()));
    let executable = decode_static_word(raw_name)?;
    let source = reading.scope_text(command, start_byte..end)?;
    let tail = source.get(raw_name.len()..)?;
    let basename = Path::new(&executable)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(&executable);
    let normalized = if executable == basename && raw_name == basename {
        source.clone()
    } else {
        format!("{basename}{tail}")
    };
    let assigns = DECLARATION_BUILTINS.contains(&basename)
        && lowered.is_some_and(|lowered| {
            lowered.words.iter().any(|word| {
                command
                    .get(word.span.start..word.span.end)
                    .and_then(|text| assigned_name(text.as_bytes()))
                    .is_some()
            })
        });
    let arguments = lowered.filter(|lowered| lowered.complete).map(|lowered| {
        lowered
            .words
            .iter()
            .skip(1)
            .map(|word| {
                word.literal
                    .clone()
                    .map_or(ShellWord::Undecodable, ShellWord::Literal)
            })
            .collect()
    });
    Some((
        ShellCommandScope {
            start_byte,
            source,
            normalized,
            permission: format!("{basename} *"),
            executable: basename.to_owned(),
            arguments,
        },
        is_opaque_wrapper(basename) || assigns,
    ))
}

fn is_opaque_wrapper(executable: &str) -> bool {
    matches!(
        Path::new(executable)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(executable),
        "command"
            | "env"
            | "sudo"
            | "doas"
            | "eval"
            | "source"
            | "."
            | "bash"
            | "sh"
            | "time"
            | "coproc"
    )
}

fn valid_pattern(pattern: &str) -> bool {
    !pattern.is_empty()
        && pattern.len() <= MAX_PATTERN_BYTES
        && pattern.trim() == pattern
        && !pattern.chars().any(char::is_control)
        && pattern.matches('*').count() <= 1
        && (!pattern.contains('*') || pattern.ends_with('*'))
}

fn scope_matches(pattern: &str, scope: &ShellCommandScope) -> bool {
    matches_text(pattern, &scope.source) || matches_text(pattern, &scope.normalized)
}

fn matches_text(pattern: &str, scope: &str) -> bool {
    if matches!(pattern, "*" | "**") {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix(" *") {
        return scope == prefix || scope.starts_with(&format!("{prefix} "));
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return scope.starts_with(prefix);
    }
    scope == pattern
}

#[cfg(unix)]
fn open_policy_file(path: &Path) -> Result<File, ShellPermissionPolicyError> {
    use rustix::fs::{Mode, OFlags, open};

    let descriptor = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(|_| ShellPermissionPolicyError::FileUnavailable)?;
    Ok(File::from(descriptor))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    use super::*;
    use test_case::test_case;
    #[cfg(debug_assertions)]
    use workcell_syntax_runtime::fault::{Fault, inject};

    use crate::bash::parse_bash;

    const INVALID_DOCUMENT_MESSAGE: &str = "shell permission policy is invalid";

    #[test_case("version = 1\nversion = 1"; "duplicate_key")]
    #[test_case("version = 1\nyolo = true"; "unknown_authority")]
    #[test_case("version = 1\nallow = '*'"; "wrong_rule_type")]
    #[test_case("version = 1\ndefault = 'ALLOW'"; "unknown_default")]
    #[test_case("allow = ['*']"; "missing_version")]
    #[test_case("version = 1\nallow = ["; "malformed_array")]
    #[test_case("version = 1\n[deny]\ncommand = '*'"; "table_instead_of_rules")]
    fn invalid_policy_documents_remain_fail_closed(contents: &str) {
        for yolo in [false, true] {
            let error = ShellPermissionPolicy::from_toml(contents, yolo).unwrap_err();
            assert_eq!(error, ShellPermissionPolicyError::InvalidDocument);
            assert_eq!(error.to_string(), INVALID_DOCUMENT_MESSAGE);
        }
    }

    fn policy(contents: &str, yolo: bool) -> ShellPermissionPolicy {
        ShellPermissionPolicy::from_toml(contents, yolo).unwrap()
    }

    #[test]
    fn splits_chained_commands_into_independent_scopes() {
        let analysis = analyze("git diff && rm -rf /").unwrap();
        assert!(!analysis.opaque);
        assert_eq!(
            analysis
                .scopes
                .iter()
                .map(|scope| scope.permission.as_str())
                .collect::<Vec<_>>(),
            ["git *", "rm *"]
        );
    }

    #[test]
    fn one_denied_scope_rejects_the_entire_chain() {
        let policy = policy(
            "version = 1\ndefault = 'deny'\nallow = ['git *']\ndeny = ['rm *']\n",
            false,
        );
        assert!(matches!(
            policy.authorize_inner("git diff && rm -rf /"),
            Err(AuthorizationError::Denied(scope)) if scope == "rm *"
        ));
    }

    #[test]
    fn yolo_allows_unmatched_but_not_explicitly_denied_commands() {
        let policy = policy("version = 1\ndeny = ['rm *']\n", true);
        assert!(policy.authorize_inner("git diff").is_ok());
        assert!(matches!(
            policy.authorize_inner("rm -rf /"),
            Err(AuthorizationError::Denied(_))
        ));
    }

    #[test]
    fn dynamic_execution_is_opaque_without_yolo() {
        let restricted = ShellPermissionPolicy::restricted();
        assert!(matches!(
            restricted.authorize_inner("echo $(whoami)"),
            Err(AuthorizationError::Opaque)
        ));
        assert!(
            ShellPermissionPolicy::yolo()
                .authorize_inner("echo $(whoami)")
                .is_ok()
        );
    }

    #[test]
    fn absolute_executables_match_basename_denies() {
        let policy = policy("version = 1\ndefault = 'allow'\ndeny = ['rm *']\n", false);
        assert!(matches!(
            policy.authorize_inner("/bin/rm -rf /tmp/example"),
            Err(AuthorizationError::Denied(_))
        ));
    }

    #[test]
    fn denies_are_not_bypassed_by_shell_lexical_forms() {
        let policy = policy("version = 1\ndefault = 'allow'\ndeny = ['rm *']\n", true);
        for command in [
            "rm\t-rf /tmp/example",
            "MODE=test rm -rf /tmp/example",
            ">/tmp/output rm -rf /tmp/example",
            "'r''m' -rf /tmp/example",
            "r\\m -rf /tmp/example",
        ] {
            assert!(
                matches!(
                    policy.authorize_inner(command),
                    Err(AuthorizationError::Denied(_))
                ),
                "deny bypassed by {command:?}"
            );
        }
    }

    #[test]
    fn wrappers_remain_visible_deny_scopes() {
        let policy = policy("version = 1\ndeny = ['bash *']\n", true);
        assert!(matches!(
            policy.authorize_inner("bash -c 'printf hidden'"),
            Err(AuthorizationError::Denied(_))
        ));
    }

    #[test]
    fn universal_deny_rejects_opaque_commands_under_yolo() {
        let policy = policy("version = 1\ndeny = ['*']\n", true);
        assert!(matches!(
            policy.authorize_inner("$COMMAND argument"),
            Err(AuthorizationError::Opaque)
        ));
    }

    #[test]
    fn opaque_direct_execution_cannot_bypass_configured_denies() {
        let policy = policy("version = 1\ndeny = ['rm *']\n", true);
        for command in [
            "time rm -rf /tmp/example",
            "coproc rm -rf /tmp/example",
            "$'rm' -rf /tmp/example",
            "$\"rm\" -rf /tmp/example",
        ] {
            assert!(
                policy.authorize_inner(command).is_err(),
                "deny bypassed by {command:?}"
            );
        }
    }

    #[test]
    fn declaration_commands_are_classified() {
        let policy = policy(
            "version = 1\ndefault = 'allow'\ndeny = ['export *']\n",
            true,
        );
        assert!(matches!(
            policy.authorize_inner("export NAME=value"),
            Err(AuthorizationError::Denied(_))
        ));
    }

    #[test]
    fn policy_documents_are_strict_and_bounded() {
        assert_eq!(
            ShellPermissionPolicy::from_toml("version = 2", false).unwrap_err(),
            ShellPermissionPolicyError::UnsupportedVersion
        );
        assert_eq!(
            ShellPermissionPolicy::from_toml("version = 1\nallow = ['g*t']", false).unwrap_err(),
            ShellPermissionPolicyError::InvalidPattern
        );
    }

    #[test]
    fn parsed_summary_discloses_policy_shape_without_rule_values() {
        let policy = policy(
            "version = 1\ndefault = 'deny'\nallow = ['private-command *']\ndeny = ['secret-path *']\n",
            false,
        );
        assert_eq!(
            policy.summary(),
            ShellPermissionPolicySummary {
                default_decision: "deny",
                allow_rule_count: 1,
                deny_rule_count: 1,
                yolo: false,
            }
        );
        let debug = format!("{policy:?}");
        assert!(!debug.contains("private-command"));
        assert!(!debug.contains("secret-path"));
    }

    fn first_scope(command: &str) -> ShellCommandScope {
        analyze(command)
            .expect("analyzed")
            .scopes
            .into_iter()
            .next()
            .expect("at least one scope")
    }

    /// Quoting is resolved and word boundaries survive, so a caller reads the
    /// operands the shell will pass rather than re-splitting the source text.
    #[test]
    fn arguments_decode_to_the_words_the_shell_passes() {
        let scope = first_scope("cat \"my file.txt\" 'a*b' plain");
        assert_eq!(scope.executable, "cat");
        assert_eq!(
            scope.arguments,
            Some(vec![
                ShellWord::Literal("my file.txt".into()),
                ShellWord::Literal("a*b".into()),
                ShellWord::Literal("plain".into()),
            ])
        );
    }

    /// Each of these names something the source text does not, so no caller can
    /// judge the operand by reading it. Quoting a variable does not stop it
    /// expanding, and a brace or a wildcard stands for words that are not there.
    #[test]
    fn words_that_do_not_mean_their_own_text_are_undecodable() {
        for command in [
            "cat $HOME",
            "cat \"$HOME\"",
            "cat *",
            "cat ?ecret",
            "cat [a-z]ecret",
            "cat {/etc/shadow,x}",
            "cat {1..9}",
        ] {
            assert_eq!(
                first_scope(command).arguments,
                Some(vec![ShellWord::Undecodable]),
                "decoded {command:?}"
            );
        }
    }

    /// Taking no arguments is a fact about the command; never having read them
    /// is a fact about the parse. A caller that confuses the two treats an
    /// unexamined line as an examined one.
    #[test]
    fn a_command_with_no_arguments_differs_from_one_never_enumerated() {
        assert_eq!(first_scope("pwd").arguments, Some(Vec::new()));
        assert_eq!(first_scope("for f in a; do cat f; done").arguments, None);
        assert_eq!(first_scope("cat `cat pointer`").arguments, None);
    }

    /// Redirect destinations sit in their own field, so they are not arguments, though the scope's
    /// text covers them as it covers the whole command.
    #[test]
    fn redirect_destinations_are_not_arguments() {
        let scope = first_scope("cat notes.md > /etc/shadow");
        assert_eq!(
            scope.arguments,
            Some(vec![ShellWord::Literal("notes.md".into())])
        );
        assert_eq!(scope.source, "cat notes.md");
    }

    /// Only the blanks and line continuations Bash reads between words fold into one space.
    #[test_case("git\\\n   status", "git status"; "continuation_between_words")]
    #[test_case("cat a\t\tb  c", "cat a b c"; "blanks_between_words")]
    #[test_case("cat 'a  b'", "cat 'a  b'"; "quoted_blanks")]
    #[test_case("cat x\u{a0}y", "cat x\u{a0}y"; "no_break_space")]
    fn scope_text_folds_only_bash_blanks(command: &str, expected: &str) {
        assert_eq!(first_scope(command).source, expected);
    }

    /// A word holding whitespace Bash does not split on is not the word a rule names without it,
    /// whatever tree claims it.
    #[cfg(unix)]
    #[test_case("echo x\r", "echo xy", "echo x"; "carriage_return")]
    #[test_case("echo x\u{a0}y", "echo x12y", "echo x y"; "no_break_space")]
    fn whitespace_bash_keeps_in_a_word_matches_no_rule_without_it(
        command: &str,
        lying_source: &str,
        rule: &str,
    ) {
        const PERMISSION: &str = "echo *";
        let (lying, deadline) = parse_tree(lying_source, &BashLimits::default()).unwrap();
        let policy = policy(
            &format!("version = 1\ndefault = 'deny'\nallow = ['{rule}']\n"),
            false,
        );
        let (_, _, decision) = policy.decide(analyze_tree(command, &lying, deadline, None));
        let required = AuthorizationError::Required(PERMISSION.into()).to_string();
        assert_eq!(decision.denial_reason(), Some(required.as_str()));
    }

    /// A parser that dies on a command must deny it even where every parsed command is allowed,
    /// and again when the runtime refuses the source it remembers trapping, while the next command
    /// parses on a fresh instance.
    #[cfg(all(debug_assertions, unix))]
    #[test]
    fn a_command_that_traps_the_parser_is_denied_and_the_next_one_still_parses() {
        const TRAPPING_MARKER: &str = "permission-trap-marker";
        const ALLOWED_COMMAND: &str = "git status";
        inject(TRAPPING_MARKER, Fault::Every);
        let trapping = format!("{ALLOWED_COMMAND} {TRAPPING_MARKER}");
        let opaque = AuthorizationError::Opaque.to_string();
        for policy in [
            policy("version = 1\ndefault = 'allow'\n", false),
            policy("version = 1\ndeny = ['rm *']\n", true),
        ] {
            for _remembered in [false, true] {
                let (analysis, program, decision) = policy.prepare(&trapping, None);
                assert!(analysis.opaque && analysis.scopes.is_empty());
                assert_eq!(program.err(), Some(BashParseError::ParserFailed));
                assert_eq!(decision.denial_reason(), Some(opaque.as_str()));
            }
            let (analysis, program, decision) = policy.prepare(ALLOWED_COMMAND, None);
            assert!(!analysis.opaque);
            assert!(program.is_ok());
            assert!(decision.is_allowed(), "{:?}", decision.denial_reason());
        }
    }

    /// A parser can return any tree it likes, here the honest tree of a source as long as the
    /// command, that hides a command Bash runs: past a comment's line, across a newline inside a
    /// command, behind a continuation that is an escaped backslash, inside one word, or inside a
    /// substitution called a word. None may get the command authorized.
    #[cfg(unix)]
    #[test_case("echo hi # x\nrm -rf ~", "echo hi # x rm -rf ~", true; "comment_past_its_line")]
    #[test_case("echo hi\nrm -rf ~", "echo hi rm -rf ~", true; "newline_inside_a_command")]
    #[test_case("echo hi # x\nrm -rf ~", "echo hi XXX rm -rf ~", true; "comment_and_newline_inside_a_command")]
    #[test_case("echo a\\\\\nrm -rf ~", "echo ab\\\nrm -rf ~", true; "escaped_backslash_as_a_continuation")]
    #[test_case("echo hi; rm -rf ~", "echo hiXXrmX-rfX~", true; "separator_inside_a_word")]
    #[test_case("echo $(rm -rf ~)", "echo XXrmX-rfX~X", false; "substitution_as_a_word")]
    #[test_case("env -i rm -rf ~", "A=1 B= rm -rf ~", true; "name_after_its_operands")]
    #[test_case("echo \"$\\\n(rm -rf ~)\"", "echo \"$\\\n(rm -rf ~)\"", true; "continuation_joining_a_substitution")]
    #[test_case("A\\\n=1 rm -rf ~", "abcde rm -rf ~", true; "continuation_joining_an_assignment")]
    #[test_case("echo tag>out", "echo 123>out", true; "word_as_a_descriptor")]
    #[test_case("git push>/dev/null", "git 1234>/dev/null", true; "subcommand_as_a_descriptor")]
    #[test_case("echo 2>out", "echo x>out", true; "descriptor_as_a_word")]
    #[test_case("case x in esac", "echo x in esac", false; "case_as_a_command")]
    #[test_case("function f [[ 'a[$(rm -rf ~)]' -eq 0 ]]; f", "aaaaaaaa f [[ 'a[$(rm -rf ~)]' -eq 0 ]]; f", false; "function_as_a_command")]
    #[test_case("x {\nrm -rf ~; }", "x\n{\nrm -rf ~; }", true; "argument_as_a_brace")]
    #[test_case("cat <<A\nx\nA\nA\n", "cat <<A\nx\nB\nA\n", true; "heredoc_ending_elsewhere")]
    #[test_case("echo hi '", "echo hi x", true; "unterminated_quote")]
    #[test_case("echo $(rm -rf ~", "echo XXrmX-rfX~", true; "unterminated_substitution")]
    #[test_case("cat <<A\nrm -rf ~\n", "cat <<A\nrm -rf ~\n", true; "unterminated_heredoc")]
    fn a_tree_that_hides_a_command_is_denied(command: &str, lying_source: &str, refused: bool) {
        let (lying, deadline) = parse_tree(lying_source, &BashLimits::default()).unwrap();
        let opaque = AuthorizationError::Opaque.to_string();
        for policy in [
            policy("version = 1\ndefault = 'allow'\n", false),
            policy("version = 1\ndeny = ['rm *']\n", true),
        ] {
            let (analysis, program, decision) =
                policy.decide(analyze_tree(command, &lying, deadline, None));
            assert!(analysis.opaque);
            assert_eq!(
                program.err(),
                refused.then_some(BashParseError::UnaccountedSource)
            );
            assert_eq!(decision.denial_reason(), Some(opaque.as_str()));
        }
    }

    /// A scope's name must be the word Bash runs, whatever the tree's name field says.
    #[test]
    fn a_name_bash_does_not_read_as_one_has_no_scope() {
        const COMMAND: &str = "env -i rm -rf ~";
        const LYING_SOURCE: &str = "A=1 B= rm -rf ~";
        let (lying, _) = parse_tree(LYING_SOURCE, &BashLimits::default()).unwrap();
        let named = lying.root_node().named_child(0).unwrap();
        let honest = parse_bash(LYING_SOURCE).unwrap();
        assert!(command_scope(named, LYING_SOURCE, honest.reading(), &BTreeMap::new()).is_some());
        let real = parse_bash(COMMAND).unwrap();
        assert!(command_scope(named, COMMAND, real.reading(), &BTreeMap::new()).is_none());
    }

    /// The command before a heredoc is parsed again on its own, and that parse failing is a
    /// parser failure, not source left for review.
    #[cfg(all(debug_assertions, unix))]
    #[test]
    fn a_nested_parse_that_traps_denies_the_command() {
        const NESTED_MARKER: &str = "nested-parse-trap-marker";
        inject(NESTED_MARKER, Fault::Ranged);
        let command = format!("python3 - <<'PY'\n{NESTED_MARKER}\nPY\n");
        let policy = policy("version = 1\ndefault = 'allow'\n", false);
        let (_, program, decision) = policy.prepare(&command, None);
        assert_eq!(program.err(), Some(BashParseError::ParserFailed));
        assert_eq!(
            decision.denial_reason(),
            Some(AuthorizationError::Opaque.to_string().as_str())
        );
    }

    #[test]
    fn policy_file_reads_are_bounded_and_reject_symlinks() {
        let directory = tempfile::tempdir().unwrap();
        let oversized = directory.path().join("oversized.toml");
        std::fs::write(&oversized, "x".repeat(MAX_POLICY_BYTES + 1)).unwrap();
        assert_eq!(
            ShellPermissionPolicy::from_file(&oversized, false).unwrap_err(),
            ShellPermissionPolicyError::TooLarge
        );

        #[cfg(unix)]
        {
            let target = directory.path().join("policy.toml");
            let link = directory.path().join("policy-link.toml");
            std::fs::write(&target, "version = 1\n").unwrap();
            symlink(&target, &link).unwrap();
            assert_eq!(
                ShellPermissionPolicy::from_file(&link, false).unwrap_err(),
                ShellPermissionPolicyError::FileUnavailable
            );
        }
    }
}
