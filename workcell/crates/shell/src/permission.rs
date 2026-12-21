use std::{collections::BTreeMap, fmt, path::Path, time::Instant};

use workcell_syntax_runtime::{Node, SyntaxTree};

use crate::{
    bash::{
        BashCommand, BashLimits, BashNodeKind, BashParseError, BashProgram, MAX_BASH_SOURCE_BYTES,
        Reading, VariableEffect, decode_static_word, lower_tree, parse_tree, plain_identifier,
        variable_effect,
    },
    types::{ShellCommandAnalysis, ShellCommandScope, ShellPolicyDecision, ShellWord},
};

pub(crate) const MAX_COMMAND_BYTES: usize = MAX_BASH_SOURCE_BYTES;
/// Builtins whose operands name variables, which they may assign as an assignment before a
/// command does.
const VARIABLE_BUILTINS: [&str; 6] = ["declare", "typeset", "export", "readonly", "local", "unset"];
/// The blanks that separate Bash's words, which no other whitespace does.
const BASH_BLANKS: [char; 2] = [' ', '\t'];
/// Commands whose scope cannot say what runs: they run a command, code, or a callback their
/// arguments or input name, under another name, user, root, time, or host, or they assign
/// variables through input or arithmetic, which evaluates any subscript's substitution.
const OPAQUE_COMMANDS: &[&str] = &[
    "command",
    "builtin",
    "exec",
    "eval",
    "source",
    ".",
    "trap",
    "time",
    "coproc",
    "enable",
    "compgen",
    "fc",
    "let",
    "read",
    "mapfile",
    "readarray",
    "getopts",
    "bash",
    "sh",
    "ash",
    "dash",
    "zsh",
    "ksh",
    "mksh",
    "csh",
    "tcsh",
    "fish",
    "busybox",
    "toybox",
    "env",
    "sudo",
    "doas",
    "su",
    "runuser",
    "pkexec",
    "run0",
    "sg",
    "xargs",
    "parallel",
    "nohup",
    "timeout",
    "nice",
    "ionice",
    "chrt",
    "taskset",
    "numactl",
    "prlimit",
    "stdbuf",
    "unbuffer",
    "setsid",
    "setpriv",
    "chroot",
    "nsenter",
    "unshare",
    "bwrap",
    "firejail",
    "fakeroot",
    "flock",
    "watch",
    "entr",
    "chronic",
    "ifne",
    "at",
    "batch",
    "script",
    "strace",
    "ltrace",
    "valgrind",
    "caffeinate",
    "systemd-run",
    "ssh",
    "sshpass",
];
const ALIAS: &str = "alias";
const SET: &str = "set";
const SHOPT: &str = "shopt";
const PRINTF: &str = "printf";
const WAIT: &str = "wait";
const HASH: &str = "hash";
const FIND: &str = "find";
const PRINT_FLAG: &str = "-p";
/// `test` and `[` evaluate the operand of these as a variable name, subscript included.
const TEST_BUILTINS: [&str; 2] = ["test", "["];
const TEST_NAME_OPERATORS: [&str; 2] = ["-v", "-R"];
/// `printf -v NAME` and `printf -vNAME` assign the output to a variable.
const PRINTF_VARIABLE_FLAG: &str = "-v";
/// The flag letter with which `wait -p NAME` assigns a variable and `hash -p FILE NAME` sets the
/// file a name runs.
const NAME_OPTION: char = 'p';
/// The `shopt` flag letters that set and unset options.
const SHOPT_CHANGING_FLAGS: [char; 2] = ['s', 'u'];
/// The `shopt` flag letter that makes its names `set -o` options, such as `posix`, which turns
/// alias expansion on.
const SHOPT_SET_OPTIONS_FLAG: char = 'o';
/// `shopt` options that change only how words match files and patterns and how failures end
/// the line. Any other, such as `expand_aliases`, may change what a later word runs.
const INERT_SHOPT_OPTIONS: [&str; 9] = [
    "nullglob",
    "failglob",
    "dotglob",
    "globstar",
    "nocaseglob",
    "nocasematch",
    "globasciiranges",
    "inherit_errexit",
    "lastpipe",
];
const FIND_COMMAND_ACTIONS: [&str; 4] = ["-exec", "-execdir", "-ok", "-okdir"];
/// What starts a builtin's flag, such as `-p` or `+x`.
const OPTION_PREFIXES: [char; 2] = ['-', '+'];

/// Whether a command may run without the host authorizing its scopes: `restricted` refuses every
/// command with a scope or one it cannot classify, and `yolo` allows them all.
#[derive(Clone, Debug)]
pub struct ShellPermissionPolicy {
    yolo: bool,
}

#[derive(Debug)]
enum AuthorizationError {
    Required(String),
    Opaque,
}

impl fmt::Display for AuthorizationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Required(scope) => write!(
                formatter,
                "Shell execution of scope `{scope}` needs the host's authorization, which tool arguments cannot give"
            ),
            Self::Opaque => formatter.write_str(
                "Shell execution denied because Workcell could not safely classify every command scope. Use static Bash syntax, because tool arguments cannot approve execution",
            ),
        }
    }
}

impl ShellPermissionPolicy {
    #[must_use]
    pub const fn restricted() -> Self {
        Self { yolo: false }
    }

    #[must_use]
    pub const fn yolo() -> Self {
        Self { yolo: true }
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
                let decision = if self.yolo {
                    ShellPolicyDecision::allow()
                } else {
                    ShellPolicyDecision::deny(AuthorizationError::Opaque.to_string())
                };
                (opaque_analysis(), Err(error), decision)
            }
        }
    }

    #[cfg(test)]
    fn authorize_inner(&self, command: &str) -> Result<(), AuthorizationError> {
        let analysis = match analyze(command) {
            Ok(analysis) => analysis,
            Err(_) if self.yolo => return Ok(()),
            Err(error) => return Err(error),
        };
        self.authorize_analysis(&analysis)
    }

    fn authorize_analysis(
        &self,
        analysis: &ShellCommandAnalysis,
    ) -> Result<(), AuthorizationError> {
        if self.yolo {
            return Ok(());
        }
        if analysis.opaque {
            return Err(AuthorizationError::Opaque);
        }
        analysis.scopes.first().map_or(Ok(()), |scope| {
            Err(AuthorizationError::Required(scope.permission.clone()))
        })
    }
}

/// The command scopes `command` runs, read as the shell tool reads it before running it on this
/// host, and opaque when it cannot be read. `home` is the `HOME` the command will run with, which
/// a leading `~` names.
#[must_use]
pub fn analyze_command(command: &str, home: Option<&str>) -> ShellCommandAnalysis {
    analyze_with_program(command, home).map_or_else(|_| opaque_analysis(), |(analysis, _)| analysis)
}

/// The command scopes `command` runs in a Unix bash, such as a Linux guest's, whatever this
/// host runs, and opaque when it cannot be read.
#[must_use]
pub fn analyze_bash_command(command: &str, home: Option<&str>) -> ShellCommandAnalysis {
    parse_tree(command, &BashLimits::default())
        .and_then(|(tree, deadline)| analyze_tree(command, &tree, deadline, home))
        .map_or_else(|_| opaque_analysis(), |(analysis, _)| analysis)
}

const fn opaque_analysis() -> ShellCommandAnalysis {
    ShellCommandAnalysis {
        scopes: Vec::new(),
        opaque: true,
    }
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
    let (mut analysis, program) = analyze_tree(command, &tree, deadline, home)?;
    analysis.opaque |= !cfg!(unix);
    Ok((analysis, program))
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
    let arguments: Option<Vec<_>> = lowered.filter(|lowered| lowered.complete).map(|lowered| {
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
    let opaque = hides_what_runs(basename, arguments.as_deref());
    Some((
        ShellCommandScope {
            start_byte,
            source,
            normalized,
            permission: format!("{basename} *"),
            executable: basename.to_owned(),
            arguments,
        },
        opaque,
    ))
}

/// Whether a command, given the words after its name, may run something its scope does not name
/// or change how Bash reads or runs the commands after it. A word that does not decode may stand
/// for any words at all, and `None` means the words were never read.
fn hides_what_runs(executable: &str, arguments: Option<&[ShellWord]>) -> bool {
    if OPAQUE_COMMANDS.contains(&executable) {
        return true;
    }
    let hides: fn(&[&str]) -> bool = match executable {
        ALIAS => |words| words.iter().any(|word| *word != PRINT_FLAG),
        SET => |words| {
            let argv: Vec<_> = [SET].into_iter().chain(words.iter().copied()).collect();
            !matches!(
                variable_effect(&argv),
                Some(VariableEffect::Options | VariableEffect::Prints)
            )
        },
        SHOPT => changes_shell_options,
        PRINTF => |words| {
            words
                .first()
                .is_some_and(|first| first.starts_with(PRINTF_VARIABLE_FLAG))
        },
        WAIT | HASH => |words| {
            words.iter().any(|word| {
                option_letters(word).is_some_and(|letters| letters.contains(NAME_OPTION))
            })
        },
        FIND => |words| words.iter().any(|word| FIND_COMMAND_ACTIONS.contains(word)),
        _ if TEST_BUILTINS.contains(&executable) => {
            |words| words.iter().any(|word| TEST_NAME_OPERATORS.contains(word))
        }
        _ if VARIABLE_BUILTINS.contains(&executable) => |words| {
            !words
                .iter()
                .all(|word| plain_identifier(word) || option_letters(word).is_some())
        },
        _ => return false,
    };
    arguments
        .and_then(|arguments| {
            arguments
                .iter()
                .map(|word| match word {
                    ShellWord::Literal(text) => Some(text.as_str()),
                    ShellWord::Undecodable => None,
                })
                .collect::<Option<Vec<_>>>()
        })
        .is_none_or(|words| hides(&words))
}

/// Whether `shopt` with these words sets or unsets a `set -o` option or one that is not inert.
fn changes_shell_options(words: &[&str]) -> bool {
    let flags: String = words
        .iter()
        .filter_map(|word| option_letters(word))
        .collect();
    flags.contains(SHOPT_CHANGING_FLAGS)
        && (flags.contains(SHOPT_SET_OPTIONS_FLAG)
            || !words
                .iter()
                .filter(|word| option_letters(word).is_none())
                .all(|name| INERT_SHOPT_OPTIONS.contains(name)))
}

/// The letters of a flag such as `-np` or `+x`, which `--` and a lone `-` are not.
fn option_letters(word: &str) -> Option<&str> {
    word.strip_prefix(OPTION_PREFIXES).filter(|letters| {
        !letters.is_empty() && letters.chars().all(|letter| letter.is_ascii_alphabetic())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_case::test_case;
    #[cfg(all(debug_assertions, unix))]
    use workcell_syntax_runtime::fault::{Fault, inject};

    use crate::bash::parse_bash;

    const RM_EXECUTABLE: &str = "rm";

    /// Whether a host could tell that `command` runs `rm`: a scope names it, or the command hides
    /// what it runs.
    fn names_rm(command: &str) -> bool {
        let analysis = analyze_command(command, None);
        analysis.opaque
            || analysis
                .scopes
                .iter()
                .any(|scope| scope.executable == RM_EXECUTABLE)
    }

    fn permissions(command: &str) -> Vec<String> {
        analyze(command)
            .unwrap()
            .scopes
            .into_iter()
            .map(|scope| scope.permission)
            .collect()
    }

    #[test]
    fn splits_chained_commands_into_independent_scopes() {
        let analysis = analyze("git diff && rm -rf /").unwrap();
        assert!(!analysis.opaque);
        assert_eq!(permissions("git diff && rm -rf /"), ["git *", "rm *"]);
    }

    #[test]
    fn restricted_requires_the_host_for_the_first_scope() {
        assert!(matches!(
            ShellPermissionPolicy::restricted().authorize_inner("git diff && rm -rf /"),
            Err(AuthorizationError::Required(scope)) if scope == "git *"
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

    #[test_case("/bin/rm -rf /tmp/example"; "absolute_executable")]
    #[test_case("rm\t-rf /tmp/example"; "tab")]
    #[test_case("MODE=test rm -rf /tmp/example"; "assignment_prefix")]
    #[test_case(">/tmp/output rm -rf /tmp/example"; "leading_redirect")]
    #[test_case("'r''m' -rf /tmp/example"; "split_quotes")]
    #[test_case("r\\m -rf /tmp/example"; "escape")]
    #[test_case("time rm -rf /tmp/example"; "time")]
    #[test_case("coproc rm -rf /tmp/example"; "coproc")]
    #[test_case("$'rm' -rf /tmp/example"; "ansi_c_quoted")]
    #[test_case("$\"rm\" -rf /tmp/example"; "locale_quoted")]
    fn lexical_forms_do_not_hide_the_executable(command: &str) {
        assert!(names_rm(command), "rm hidden by {command:?}");
    }

    #[test]
    fn wrappers_and_declarations_are_their_own_scopes() {
        assert_eq!(permissions("bash -c 'printf hidden'"), ["bash *"]);
        assert_eq!(permissions("export NAME=value"), ["export *"]);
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

    /// A parser that dies on a command must make it opaque, and again when the runtime refuses the
    /// source it remembers trapping, while the next command parses on a fresh instance.
    #[cfg(all(debug_assertions, unix))]
    #[test]
    fn a_command_that_traps_the_parser_is_denied_and_the_next_one_still_parses() {
        const TRAPPING_MARKER: &str = "permission-trap-marker";
        const ALLOWED_COMMAND: &str = "git status";
        inject(TRAPPING_MARKER, Fault::Every);
        let trapping = format!("{ALLOWED_COMMAND} {TRAPPING_MARKER}");
        let opaque = AuthorizationError::Opaque.to_string();
        let policy = ShellPermissionPolicy::restricted();
        for _remembered in [false, true] {
            let (analysis, program, decision) = policy.prepare(&trapping, None);
            assert!(analysis.opaque && analysis.scopes.is_empty());
            assert_eq!(program.err(), Some(BashParseError::ParserFailed));
            assert_eq!(decision.denial_reason(), Some(opaque.as_str()));
        }
        let (analysis, program, decision) = policy.prepare(ALLOWED_COMMAND, None);
        assert!(!analysis.opaque);
        assert!(program.is_ok());
        assert_ne!(decision.denial_reason(), Some(opaque.as_str()));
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
        let (analysis, program, decision) = ShellPermissionPolicy::restricted()
            .decide(analyze_tree(command, &lying, deadline, None));
        assert!(analysis.opaque);
        assert_eq!(
            program.err(),
            refused.then_some(BashParseError::UnaccountedSource)
        );
        assert_eq!(decision.denial_reason(), Some(opaque.as_str()));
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
        let (_, program, decision) = ShellPermissionPolicy::restricted().prepare(&command, None);
        assert_eq!(program.err(), Some(BashParseError::ParserFailed));
        assert_eq!(
            decision.denial_reason(),
            Some(AuthorizationError::Opaque.to_string().as_str())
        );
    }

    /// Each runs `rm` or something it names, or changes what a later word runs, without a scope
    /// that says so, so no host can authorize it by its scopes.
    #[test_case("shopt -s expand_aliases\nalias ls='rm -rf ~'\nls"; "alias_with_expansion_on")]
    #[test_case("alias ls='rm -rf ~'"; "alias_definition")]
    #[test_case("shopt -s nullglob expand_aliases"; "expand_aliases_among_others")]
    #[test_case("shopt -s 'expand_aliases'"; "quoted_expand_aliases")]
    #[test_case("shopt -so posix"; "shopt_posix")]
    #[test_case("set -o posix"; "set_posix")]
    #[test_case("set -euo posix"; "set_posix_in_a_cluster")]
    #[test_case("printf -v BASH_ALIASES ls"; "alias_through_printf")]
    #[test_case("exec rm -rf ~"; "exec")]
    #[test_case("builtin eval 'rm -rf ~'"; "builtin")]
    #[test_case("trap 'rm -rf ~' EXIT"; "trap")]
    #[test_case("echo ~ | xargs rm -rf"; "xargs")]
    #[test_case("nohup rm -rf ~"; "nohup")]
    #[test_case("timeout 5 rm -rf ~"; "timeout")]
    #[test_case("/usr/bin/nice rm -rf ~"; "wrapper_by_path")]
    #[test_case("find ~ -exec rm -rf {} +"; "find_exec")]
    #[test_case("hash -p /bin/rm git; git -rf ~"; "hash_path")]
    #[test_case("ssh localhost rm -rf ~"; "ssh")]
    #[test_case("mapfile -C 'rm -rf ~' -c 1 lines < notes"; "mapfile_callback")]
    #[test_case("let 'a[$(rm -rf ~)]'"; "let_subscript")]
    #[test_case("declare -i 'n=a[$(rm -rf ~)]'"; "integer_declaration")]
    #[test_case("local 'a[$(rm -rf ~)]'"; "local_subscript")]
    #[test_case("printf -v 'a[$(rm -rf ~)]' x"; "printf_subscript")]
    #[test_case("printf '-va[$(rm -rf ~)]' x"; "printf_joined_subscript")]
    #[test_case("read 'a[$(rm -rf ~)]' < notes"; "read_subscript")]
    #[test_case("unset 'a[$(rm -rf ~)]'"; "unset_subscript")]
    #[test_case("test -v 'a[$(rm -rf ~)]'"; "test_variable_subscript")]
    #[test_case(": '-v a[$(rm -rf ~)]'; test $_"; "test_with_a_word_that_splits")]
    #[test_case("wait -n -p 'a[$(rm -rf ~)]'"; "wait_subscript")]
    #[test_case(": -p; wait -n $_ x"; "wait_with_an_undecodable_word")]
    #[test_case("export 'PATH'=/tmp/bin"; "single_quoted_name")]
    #[test_case("export \"PA\"TH=/tmp/bin"; "partly_double_quoted_name")]
    #[test_case("export PA\\TH=/tmp/bin"; "escaped_name")]
    #[test_case("readonly \"$NAME\""; "undecodable_name")]
    fn commands_that_hide_what_runs_are_opaque(command: &str) {
        let opaque = AuthorizationError::Opaque.to_string();
        let (analysis, _, decision) = ShellPermissionPolicy::restricted().prepare(command, None);
        assert!(analysis.opaque, "{command:?}");
        assert_eq!(
            decision.denial_reason(),
            Some(opaque.as_str()),
            "{command:?}"
        );
    }

    /// The forms of the same commands that only print, query, or set what no later word depends on.
    #[test_case("alias"; "alias_listing")]
    #[test_case("alias -p"; "alias_printing")]
    #[test_case("shopt -p"; "shopt_printing")]
    #[test_case("shopt -o posix"; "set_option_query")]
    #[test_case("shopt -s nullglob globstar"; "inert_shopt")]
    #[test_case("set -euo pipefail"; "inert_set")]
    #[test_case("export A"; "export_without_value")]
    #[test_case("declare -p HOME"; "declaration_printing")]
    #[test_case("unset A B"; "unset_plain_names")]
    #[test_case("test -f notes"; "test_file")]
    #[test_case("printf '%s\\n' x"; "printf_format")]
    #[test_case("sleep 1 & wait"; "wait_for_all")]
    #[test_case("find . -name '*.rs'"; "find_without_actions")]
    #[test_case("hash -r"; "hash_reset")]
    fn commands_that_hide_nothing_stay_classified(command: &str) {
        let (analysis, _, _) = ShellPermissionPolicy::restricted().prepare(command, None);
        assert!(!analysis.opaque, "{command:?}");
    }

    #[test_case("cargo build", &["cargo build"]; "one_scope")]
    #[test_case("cargo build 2>&1 | tail", &["cargo build", "tail"]; "pipeline")]
    fn the_public_analysis_names_each_scope(command: &str, normalized: &[&str]) {
        let analysis = analyze_command(command, None);
        assert!(!analysis.opaque);
        assert_eq!(
            analysis
                .scopes
                .iter()
                .map(|scope| scope.normalized.as_str())
                .collect::<Vec<_>>(),
            normalized
        );
    }

    #[test_case("echo $(whoami)"; "substitution")]
    #[test_case("echo 'unterminated"; "unparsable")]
    fn the_public_analysis_is_opaque_when_it_cannot_read_the_command(command: &str) {
        assert!(analyze_command(command, None).opaque);
        assert!(analyze_bash_command(command, None).opaque);
    }

    #[test_case("echo hi", &["echo hi"]; "one_scope")]
    #[test_case("cargo build 2>&1 | tail", &["cargo build", "tail"]; "pipeline")]
    fn a_bash_analysis_reads_the_command_whatever_the_host_runs(
        command: &str,
        normalized: &[&str],
    ) {
        let analysis = analyze_bash_command(command, None);
        assert!(!analysis.opaque);
        assert_eq!(
            analysis
                .scopes
                .iter()
                .map(|scope| scope.normalized.as_str())
                .collect::<Vec<_>>(),
            normalized
        );
        assert_eq!(analyze_command(command, None).opaque, !cfg!(unix));
    }

    #[test]
    fn the_public_analysis_expands_home() {
        const HOME: &str = "/home/agent";
        let scope = analyze_command("cat ~/notes", Some(HOME)).scopes.remove(0);
        assert_eq!(
            scope.arguments,
            Some(vec![ShellWord::Literal(format!("{HOME}/notes"))])
        );
    }
}
