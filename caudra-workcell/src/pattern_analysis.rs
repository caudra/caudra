use std::{
    borrow::Cow,
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    mem,
    path::Path,
};

use caudra_agent::permissions::{
    ScriptLanguage, ShellOpacity, canonical_json_sha256,
    command_readings::{CommandReadings, CommandStarts},
    executables::{
        CODE_BUILTINS, CodeSource, HOST_PLATFORM, INDIRECT_EXECUTABLES, Inner, OPAQUE_RUNNERS,
        PARALLEL, PARSED_SHELLS, PAYLOAD_EXECUTABLES, PRIVILEGED_EXECUTABLES, SOURCE_DOT,
        UNPARSED_SHELLS, WINDOWS_SHELLS, WRAPPERS, Words, code_source, command_flag, handed_code,
        is_runner, looks_up_names, may_read_commands, parallel_separator, reads_commands,
        restrained_name, runner, step, transparent_runner, versioned_interpreter,
    },
    pattern_recognition::{
        CommandObservation, InvocationOutcome, OBSERVATION_SCHEMA_VERSION, ObservationProvenance,
        ObservationSource, ObservationVerification, ShellEffectStatus,
    },
};
use caudra_storage::permission_patterns::{ArgumentRole, PatternContext};
use serde::Serialize;
use serde_json::json;
use workcell::shell::{
    ShellCommandScope, ShellWord,
    bash::{
        BashCommand, BashCommandContext, BashCommandContexts, BashCommandPart, BashCoverageKind,
        BashCwdSet, BashDiagnosticKind, BashFragmentValue, BashNodeId, BashNodeKind,
        BashParseError, BashProgram, BashQuoting, BashRedirect, BashRedirectKind,
        BashRegionCommand, BashWord, evaluates_code, names_variables, parse_bash, plain_identifier,
        variable_builtin, variable_effect, variable_name,
    },
};

use crate::read_only_shell::{SHELL_STATE_VARIABLES, decimal};
use crate::shell_glob::safe_glob;

pub use caudra_agent::permissions::COMMAND_OBSERVATION_ATTRIBUTE;
pub use workcell::shell::bash::{
    BashContextAssumptions, BashContextIssue, BashOperatorKind, BashSpan,
};

pub const MAX_PATTERN_DIAGNOSTIC_DETAILS: usize = 128;
const TOOL_IDENTITY: &str = "workcell/shell";
const ANALYSIS_VERSION: &str = "caudra-shell-patterns/v1";
const PREPARED_SOURCE: &str = "prepared-shell";
const IMPORTED_SOURCE: &str = "imported-shell";
pub(crate) const NULL_DEVICE: &str = "/dev/null";
const DEVICE_DIRECTORY: &str = "/dev/";
const END_OF_OPTIONS: &str = "--";
const SHELL_CODE_FLAG: char = 'c';
const SHELL_STDIN_FLAG: char = 's';
const SHELL_VALUE_OPTIONS: &[&str] = &["--rcfile", "--init-file"];
const SHELL_VALUE_FLAGS: [char; 2] = ['o', 'O'];
const SHELL_OPTION_PREFIXES: [char; 2] = ['-', '+'];
const STDIN_OPERAND: &str = "-";
/// Paths through which a script operand names stdin, or another descriptor
/// a heredoc or a pipe may feed.
const STDIN_PATHS: &[&str] = &[
    "/dev/stdin",
    "/dev/fd/",
    "/proc/self/fd/",
    "/proc/thread-self/fd/",
];
/// Bash writes a heredoc or here-string with no descriptor to stdin.
const STDIN_DESCRIPTOR: &str = "0";
/// Programs that run the job they read on stdin with `/bin/sh`.
const STDIN_JOBS: &[&str] = &["at", "batch"];
/// The options of a shell outside `PARSED_SHELLS` that only print and run
/// nothing.
const INFORMATIONAL_OPTIONS: &[&str] = &["--version", "--help"];
/// The one-letter options with which such a shell takes code, those of the
/// shells that take it with more, fish's `-C` and nu's `-e`, and words in the
/// names of its long ones that do.
const UNPARSED_CODE_FLAGS: &str = "c";
const UNPARSED_SHELL_CODE_FLAGS: &[(&str, &str)] = &[("fish", "cC"), ("nu", "ce")];
const UNPARSED_CODE_OPTIONS: &[&str] = &["command", "exec"];
/// How `cmd` and PowerShell switches start, the switches with which they
/// take code, which PowerShell takes cut short, and those short forms that
/// are no such cut.
const WINDOWS_SWITCH_PREFIXES: [char; 2] = ['-', '/'];
const OPTION_PREFIX: char = '-';
const WINDOWS_CODE_SWITCHES: &[&str] = &["command", "encodedcommand", "commandwithargs"];
const WINDOWS_CODE_ALIASES: &[&str] = &["k", "ec", "cwa"];
/// What starts an expansion in shell code.
const EXPANSION_MARKS: [char; 2] = ['$', '`'];
/// How many commands a command may hide whose own words place the code they
/// are handed are read for it. Past it, the rest could run anything.
const MAX_HIDDEN_HANDED: usize = 16;
const ASSIGNMENT: char = '=';
/// In a quoted expansion, names every element of a list, each its own word.
const EVERY_ELEMENT: char = '@';
const MAX_SHELL_NESTING: usize = 2;
/// How many pieces of shell code one line parses, nested code included.
const MAX_SHELL_PARSES: usize = 64;
const SOURCE: &str = "source";
const INLINE_SHELL: ShellOpacity = ShellOpacity::InlineScript {
    language: ScriptLanguage::Shell,
};
/// Interpreters that take code inline, the language of that code, and the
/// one-letter flags that carry it, keyed by the name `versioned_interpreter`
/// resolves to. Bash and sh are absent: their code is parsed, not named.
const SCRIPT_LANGUAGES: &[(&str, ScriptLanguage, &str)] = &[
    ("ash", ScriptLanguage::Shell, "c"),
    ("dash", ScriptLanguage::Shell, "c"),
    ("ksh", ScriptLanguage::Shell, "c"),
    ("zsh", ScriptLanguage::Shell, "c"),
    ("python", ScriptLanguage::Python, "c"),
    ("pypy", ScriptLanguage::Python, "c"),
    ("ipython", ScriptLanguage::Python, "c"),
    ("jython", ScriptLanguage::Python, "c"),
    ("micropython", ScriptLanguage::Python, "c"),
    ("node", ScriptLanguage::JavaScript, "ep"),
    ("nodejs", ScriptLanguage::JavaScript, "ep"),
    ("bun", ScriptLanguage::JavaScript, "ep"),
    ("ruby", ScriptLanguage::Ruby, "e"),
    ("perl", ScriptLanguage::Perl, "eE"),
    ("php", ScriptLanguage::Php, "r"),
    ("lua", ScriptLanguage::Lua, "e"),
    ("luajit", ScriptLanguage::Lua, "e"),
];
const INLINE_CODE_OPTIONS: &[&str] = &["--eval", "--print"];
/// Constructs the parser leaves unlowered that an engine may screen, because
/// Workcell lists every command inside them, and the cause each stands for.
/// Any other construct leaves the line unparsed.
const SCREENABLE_REGIONS: &[(&str, ShellOpacity)] = &[
    ("for_statement", ShellOpacity::ControlFlow),
    ("c_style_for_statement", ShellOpacity::ControlFlow),
    ("while_statement", ShellOpacity::ControlFlow),
    ("if_statement", ShellOpacity::ControlFlow),
    ("case_statement", ShellOpacity::ControlFlow),
    ("function_definition", ShellOpacity::ControlFlow),
    ("command_substitution", ShellOpacity::Dynamic),
    ("process_substitution", ShellOpacity::Dynamic),
    ("arithmetic_expansion", ShellOpacity::Dynamic),
];
const SCRIPT_EXTENSIONS: &[&str] = &[
    "sh", "bash", "zsh", "ksh", "fish", "py", "pyw", "js", "mjs", "cjs", "ts", "pl", "rb", "lua",
    "php", "ps1", "bat", "cmd",
];
const PAYLOAD_FLAGS: &[&str] = &[
    "--eval",
    "--evaluate",
    "--execute",
    "--exec",
    "--command",
    "--script",
    "--source",
    "--file",
    "--expression",
    "--config",
    "--configuration",
    "--config-file",
    "--config-env",
    "--config-path",
    "--rcfile",
    "--init-file",
    "--startup-file",
    "--response-file",
    "--args-file",
    "--argument-file",
    "--options-file",
    "--flags-file",
    "--flagfile",
    "--pre",
    "--pre-glob",
    "--rsh",
    "--exec-path",
    "--ext-diff",
    "--textconv",
    "--pager",
    "--use-compress-program",
    "--compress-program",
    "--upload-pack",
    "--receive-pack",
    "--rsync-path",
];
const SENSITIVE_MARKERS: &[&str] = &[
    "auth",
    "token",
    "password",
    "passwd",
    "secret",
    "credential",
    "apikey",
    "privatekey",
    "cookie",
    "header",
    "signature",
    "bearer",
    "basic",
    "-----begin",
    "sk-",
    "ghp_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
];
const SENSITIVE_FLAGS: &[&str] = &["-H", "-u", "-d", "--user", "--data", "--json"];

pub struct PatternCallAnalysis {
    pub observations: Vec<CommandObservation>,
    pub contexts: BashCommandContexts,
    pub requires_exact_source: bool,
    pub diagnostics: PatternCallDiagnostics,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PatternCallDiagnostics {
    pub represented_command_count: usize,
    pub observed_command_count: usize,
    pub omission_counts: BTreeMap<PatternOmissionReason, usize>,
    pub omissions: Vec<PatternCommandOmission>,
    pub omissions_truncated: usize,
    pub obligations: PatternSourceObligations,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PatternCommandOmission {
    pub span: BashSpan,
    pub reason: PatternOmissionReason,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PatternOmissionReason {
    IncompleteSource,
    UnrepresentableScope,
    ShellAssignments,
    ShellRedirects,
    NonStaticArguments,
    ExecutableIdentity,
    OpaqueWrapper,
    InterpretedExecutable,
    PotentialPayloadArgument,
    SensitiveArguments,
    UnknownContext,
    AmbiguousWorkdir,
    InvalidContextPath,
    InvalidObservationMetadata,
    ObservationValidation,
    ExactSourceRequired,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PatternSourceObligations {
    pub source_coverage_complete: bool,
    pub context_complete: bool,
    pub counts: Vec<PatternObligationCount>,
    pub details: Vec<PatternSourceObligation>,
    pub details_truncated: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PatternObligationCount {
    pub kind: PatternObligationKind,
    pub count: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PatternSourceObligation {
    pub span: BashSpan,
    pub kind: PatternObligationKind,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum PatternObligationKind {
    ProgramEffectsNotAssessed,
    ExactSourceRequired,
    Operator(BashOperatorKind),
    Assignment,
    Redirect,
    Payload,
    UnknownSource,
    SyntaxError,
    SourceGap,
    OverlappingCoverage,
    UnsupportedSyntax,
    AmbiguousRedirect,
    Context(BashContextIssue),
}

impl PatternCallDiagnostics {
    fn omit(&mut self, span: &BashSpan, reason: PatternOmissionReason) {
        *self.omission_counts.entry(reason.clone()).or_default() += 1;
        if self.omissions.len() < MAX_PATTERN_DIAGNOSTIC_DETAILS {
            self.omissions.push(PatternCommandOmission {
                span: span.clone(),
                reason,
            });
        } else {
            self.omissions_truncated += 1;
        }
    }
}

impl PatternSourceObligations {
    fn record(&mut self, span: &BashSpan, kind: PatternObligationKind) {
        if let Some(count) = self.counts.iter_mut().find(|count| count.kind == kind) {
            count.count += 1;
        } else {
            self.counts.push(PatternObligationCount {
                kind: kind.clone(),
                count: 1,
            });
        }
        if self.details.len() < MAX_PATTERN_DIAGNOSTIC_DETAILS {
            self.details.push(PatternSourceObligation {
                span: span.clone(),
                kind,
            });
        } else {
            self.details_truncated += 1;
        }
    }
}

pub fn analyze_pattern_calls(
    source: &str,
    initial_workdir: &Path,
    project: &Path,
    assumptions: BashContextAssumptions,
) -> Result<PatternCallAnalysis, BashParseError> {
    let program = parse_bash(source)?;
    let contexts = program.command_contexts_with_assumptions(initial_workdir, assumptions);
    let facts = shell_facts(&program, &contexts);
    let facts_by_span: BTreeMap<_, _> = facts
        .commands
        .iter()
        .map(|command| ((command.span.start, command.span.end), command))
        .collect();
    let mut spans: Vec<_> = program
        .commands()
        .map(|(id, _)| &program.nodes()[id.0].span)
        .collect();
    spans.sort_by_key(|span| span.start);
    let mut diagnostics = PatternCallDiagnostics {
        represented_command_count: spans.len(),
        observed_command_count: 0,
        omission_counts: BTreeMap::new(),
        omissions: Vec::new(),
        omissions_truncated: 0,
        obligations: source_obligations(&program, &contexts, facts.opaque),
    };
    let mut observations = Vec::new();
    for span in spans {
        let result = facts_by_span
            .get(&(span.start, span.end))
            .ok_or(PatternOmissionReason::UnrepresentableScope)
            .and_then(|command| {
                checked_command_observation(
                    &program,
                    command,
                    initial_workdir,
                    project,
                    ObservationProvenance::Imported,
                )
            });
        match result {
            Ok(observation) if !facts.opaque => observations.push(observation),
            Ok(_) => diagnostics.omit(span, PatternOmissionReason::ExactSourceRequired),
            Err(reason) => diagnostics.omit(span, reason),
        }
    }
    diagnostics.observed_command_count = observations.len();
    let requires_exact_source = facts.opaque;
    Ok(PatternCallAnalysis {
        observations,
        contexts,
        requires_exact_source,
        diagnostics,
    })
}

fn source_obligations(
    program: &BashProgram,
    contexts: &BashCommandContexts,
    requires_exact_source: bool,
) -> PatternSourceObligations {
    let mut obligations = PatternSourceObligations {
        source_coverage_complete: program.is_complete(),
        context_complete: contexts.complete,
        counts: Vec::new(),
        details: Vec::new(),
        details_truncated: 0,
    };
    let source_span = BashSpan {
        start: 0,
        end: program.source().len(),
    };
    obligations.record(
        &source_span,
        PatternObligationKind::ProgramEffectsNotAssessed,
    );
    if requires_exact_source {
        obligations.record(&source_span, PatternObligationKind::ExactSourceRequired);
    }
    for coverage in program.coverage() {
        let kind = match &coverage.role {
            BashCoverageKind::Word | BashCoverageKind::Trivia => continue,
            BashCoverageKind::Operator(operator) => {
                PatternObligationKind::Operator(operator.clone())
            }
            BashCoverageKind::Assignment => PatternObligationKind::Assignment,
            BashCoverageKind::Redirect => PatternObligationKind::Redirect,
            BashCoverageKind::Payload => PatternObligationKind::Payload,
            BashCoverageKind::Unknown => PatternObligationKind::UnknownSource,
        };
        obligations.record(&coverage.span, kind);
    }
    for diagnostic in program.diagnostics() {
        let kind = match &diagnostic.kind {
            BashDiagnosticKind::SyntaxError => PatternObligationKind::SyntaxError,
            BashDiagnosticKind::SourceGap => PatternObligationKind::SourceGap,
            BashDiagnosticKind::OverlappingCoverage => PatternObligationKind::OverlappingCoverage,
            BashDiagnosticKind::UnsupportedSyntax(_) => PatternObligationKind::UnsupportedSyntax,
            BashDiagnosticKind::AmbiguousRedirect => PatternObligationKind::AmbiguousRedirect,
        };
        obligations.record(&diagnostic.span, kind);
    }
    for diagnostic in &contexts.diagnostics {
        let span = program
            .nodes()
            .get(diagnostic.node.0)
            .map_or(&source_span, |node| &node.span);
        obligations.record(
            span,
            PatternObligationKind::Context(diagnostic.issue.clone()),
        );
    }
    obligations
}

pub(crate) struct CommandFacts<'a> {
    pub span: &'a BashSpan,
    pub command: &'a BashCommand,
    pub context: Option<&'a BashCommandContext>,
    pub scope: ShellCommandScope,
    /// Each argument's pattern when it is a safe glob, aligned with
    /// `scope.arguments`.
    pub globs: Vec<Option<&'a str>>,
    /// The files its redirects read.
    pub reads: Vec<&'a str>,
    /// The commands it may run, for rules that deny or ask.
    pub readings: CommandReadings,
}

pub(crate) struct ShellFacts<'a> {
    pub commands: Vec<CommandFacts<'a>>,
    /// Why approving the line's commands one by one does not cover it, the
    /// most severe cause found, or `None` when it does.
    pub opacity: Option<ShellOpacity>,
    /// `opacity`, with a redirect that reads a named file taken as a read of
    /// it, which each command's `reads` lists, rather than as a cause. Only
    /// the question of whether a line only reads may use it: a rule that
    /// approves a command never saw what its redirects feed it.
    pub read_opacity: Option<ShellOpacity>,
    /// Whether `commands` falls short of what the line runs, so it cannot be
    /// learned or templated command by command. Code handed inline to an
    /// interpreter does not count here: the interpreter is still a command a
    /// rule can name, as it is when the same code sits in a file.
    pub opaque: bool,
    /// Part of the line is beyond the analysis: syntax it does not model, a
    /// command it cannot scope or place, a wrapper, or a word, assignment,
    /// redirect, heredoc or here-string it cannot read. Unlike `opaque`, a
    /// redirect to a file it can name, or fixed text a heredoc or here-string
    /// feeds, leaves the line accounted for.
    pub unaccounted: bool,
    /// Every command the line may run, those the parser left in regions it
    /// did not lower and those of code it hands a shell included.
    pub readings: CommandReadings,
}

/// What a redirect reaches beyond the descriptors the command already holds.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RedirectEffect<'a> {
    /// Duplicates or closes a descriptor, or opens the null device.
    Inert,
    Reads(&'a str),
    Writes(&'a str),
    /// A descriptor or target the source does not spell out.
    Unknown,
}

pub(crate) fn shell_facts<'a>(
    program: &'a BashProgram,
    contexts: &'a BashCommandContexts,
) -> ShellFacts<'a> {
    let contexts_by_node: BTreeMap<_, _> = contexts
        .commands
        .iter()
        .map(|context| (context.command.0, context))
        .collect();
    let mut commands = Vec::new();
    let parses = Parses::default();
    let piped = piped_nodes(program);
    let regions = region_opacity(program, &parses);
    let mut opaque_cause = line_opacity(program, contexts, regions);
    let mut read_cause = opaque_cause;
    let mut inline_code = None;
    let mut unaccounted = !program.is_complete() || !contexts.complete;
    let mut line_readings = CommandReadings::default();
    add_unlowered_readings(&mut line_readings, program, 0, &parses);
    for (id, command) in program.commands() {
        let texts = literal_words(&command.words);
        let spreads = spreading_words(program, &command.words);
        let words = Words::new(&texts, &spreads);
        let sources = source_words(program, &command.words);
        let mut readings = CommandReadings::default();
        add_readings(
            &mut readings,
            words,
            &sources,
            &Stdin::of(program, command, piped[id.0]),
            0,
            &parses,
        );
        line_readings.merge(&readings);
        let cause =
            command_opacity(words, &sources, 0, &parses).max(fed_shell(command, words, &parses));
        inline_code = inline_code
            .max(inline_script(words))
            .max(fed_script(command, words));
        let Some(scope) = command_scope(program, command) else {
            opaque_cause = opaque_cause.max(cause.or(Some(ShellOpacity::Unparsed)));
            read_cause = read_cause.max(cause.or(Some(ShellOpacity::Unparsed)));
            unaccounted = true;
            continue;
        };
        let context = contexts_by_node.get(&id.0).copied();
        let workdir = workdir_opacity(context);
        let globs = safe_globs(program, command);
        unaccounted |= cause.is_some()
            || workdir.is_some()
            || unreviewable_values(command, &globs)
            || command
                .redirects
                .iter()
                .any(|redirect| redirect_effect(program, redirect) == RedirectEffect::Unknown);
        opaque_cause = opaque_cause
            .max(cause)
            .max(workdir)
            .max(effect_opacity(program, command, &globs, false));
        read_cause = read_cause
            .max(cause)
            .max(workdir)
            .max(effect_opacity(program, command, &globs, true));
        let reads = command
            .redirects
            .iter()
            .filter_map(|redirect| match redirect_effect(program, redirect) {
                RedirectEffect::Reads(target) => Some(target),
                _ => None,
            })
            .collect();
        commands.push(CommandFacts {
            span: &program.nodes()[id.0].span,
            command,
            context,
            scope,
            globs,
            reads,
            readings,
        });
    }
    commands.sort_by_key(|command| command.span.start);
    let represented = program.commands().count();
    if represented == 0 && regions.is_none() || represented != contexts_by_node.len() {
        opaque_cause = Some(ShellOpacity::Unparsed);
        read_cause = Some(ShellOpacity::Unparsed);
    }
    unaccounted |= commands.is_empty() || commands.len() != contexts_by_node.len();
    ShellFacts {
        commands,
        opacity: opaque_cause.max(inline_code),
        read_opacity: read_cause.max(inline_code),
        opaque: opaque_cause.is_some(),
        unaccounted,
        readings: line_readings,
    }
}

/// Causes that belong to the line rather than to one command: a parse that did
/// not finish, unless only regions an engine can screen stopped it, and
/// whatever the cwd analysis could not follow. A state change it could not
/// model leaves the cwd computed, except a name lookup's, which changes
/// nothing. A screenable region's own cause already accounts for the cwd it
/// leaves behind.
fn line_opacity(
    program: &BashProgram,
    contexts: &BashCommandContexts,
    regions: Option<ShellOpacity>,
) -> Option<ShellOpacity> {
    if !program.is_complete() && regions.is_none() {
        return Some(ShellOpacity::Unparsed);
    }
    contexts
        .diagnostics
        .iter()
        .map(|diagnostic| {
            let structure = program
                .nodes()
                .get(diagnostic.node.0)
                .map(|node| &node.structure);
            match (&diagnostic.issue, structure) {
                (BashContextIssue::IncompleteProgram, _)
                | (BashContextIssue::UnknownStateEffect, Some(BashNodeKind::Unknown { .. }))
                    if regions.is_some() =>
                {
                    None
                }
                (BashContextIssue::UnknownStateEffect, Some(BashNodeKind::Command { command }))
                    if looks_up(&literal_words(&command.words)) =>
                {
                    None
                }
                (
                    BashContextIssue::UnknownStateEffect,
                    Some(BashNodeKind::Command { .. } | BashNodeKind::Assignments { .. }),
                ) => Some(ShellOpacity::Dynamic),
                _ => Some(ShellOpacity::Unparsed),
            }
        })
        .max()
        .flatten()
        .max(regions)
}

/// The cause the regions the parser left unlowered stand for, when each is a
/// construct an engine can screen and Workcell listed every command inside:
/// the construct's own cause, or what a command inside runs when that is worse.
/// `None` when nothing was left unlowered, or anything else left the line
/// incomplete.
fn region_opacity(program: &BashProgram, parses: &Parses) -> Option<ShellOpacity> {
    let inventory = program.region_inventory();
    if !inventory.complete {
        return None;
    }
    let constructs = program
        .diagnostics()
        .iter()
        .map(|diagnostic| match &diagnostic.kind {
            BashDiagnosticKind::UnsupportedSyntax(kind) => SCREENABLE_REGIONS
                .iter()
                .find(|(construct, _)| construct == kind)
                .map(|&(_, cause)| cause),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    constructs
        .into_iter()
        .map(Some)
        .chain(
            inventory
                .commands
                .iter()
                .map(|command| region_command_opacity(program, command, parses)),
        )
        .max()
        .flatten()
}

/// What a command inside an unlowered region runs. When the tree does not
/// expose all its words, one unknown word stands for the rest, which a wrapper
/// or a shell reads as an unknown command.
fn region_command_opacity(
    program: &BashProgram,
    command: &BashRegionCommand,
    parses: &Parses,
) -> Option<ShellOpacity> {
    let (texts, spreads) = region_words(program, command);
    let words = Words::new(&texts, &spreads);
    let sources = match &command.words {
        Some(words) => source_words(program, words),
        None => texts.clone(),
    };
    command_opacity(words, &sources, 0, parses)
        .max(inline_script(words))
        .max(texts.contains(&None).then_some(ShellOpacity::Dynamic))
}

/// A region command's words and which may become any number of words, or its
/// name and one unknown word when the tree does not expose them all.
fn region_words<'a>(
    program: &BashProgram,
    command: &'a BashRegionCommand,
) -> (Vec<Option<&'a str>>, Vec<bool>) {
    match &command.words {
        Some(words) => (literal_words(words), spreading_words(program, words)),
        None => (vec![command.executable.as_deref(), None], Vec::new()),
    }
}

/// What a variable builtin leaves the commands after it. Clearing a variable Bash itself reads,
/// such as `PATH`, changes how it runs later commands, and setting any variable can change what a
/// later program runs, as an assignment can. A name that is not a plain identifier, or that the
/// source does not spell out, can hold a subscript, which Bash evaluates as arithmetic and so runs
/// any substitution inside.
fn variable_opacity(words: &[Option<&str>], sources: &[Option<&str>]) -> Option<ShellOpacity> {
    let builtin = words.first().copied().flatten()?;
    if !variable_builtin(builtin) {
        return None;
    }
    if names_hide_code(words, sources) {
        return Some(ShellOpacity::Unparsed);
    }
    let inert = words
        .iter()
        .copied()
        .collect::<Option<Vec<_>>>()
        .is_some_and(|argv| {
            variable_effect(&argv).is_some_and(|effect| effect.keeps(SHELL_STATE_VARIABLES))
        });
    (!inert).then_some(ShellOpacity::Dynamic)
}

/// Whether a builtin whose operands name variables names one that is not a
/// plain identifier, or that the source does not spell out, whose subscript
/// Bash evaluates as arithmetic and so runs any substitution inside.
fn names_hide_code(words: &[Option<&str>], sources: &[Option<&str>]) -> bool {
    let Some(builtin) = words.first().copied().flatten() else {
        return false;
    };
    names_variables(builtin)
        && words
            .iter()
            .zip(sources)
            .skip(1)
            .any(|(word, source)| match word {
                Some(option) if option.starts_with(SHELL_OPTION_PREFIXES) => false,
                Some(operand) => !plain_identifier(variable_name(builtin, operand)),
                None => source.is_none_or(|source| {
                    !source.contains(ASSIGNMENT)
                        || !plain_identifier(variable_name(builtin, source))
                }),
            })
}

/// A command runs where the analysis says, somewhere a state change before it
/// made unknowable, or, with no context at all, somewhere nobody looked.
fn workdir_opacity(context: Option<&BashCommandContext>) -> Option<ShellOpacity> {
    match context {
        Some(BashCommandContext {
            complete: true,
            incoming: BashCwdSet::Known(paths),
            ..
        }) if !paths.is_empty() => None,
        Some(BashCommandContext {
            incoming: BashCwdSet::Unknown,
            ..
        }) => Some(ShellOpacity::Dynamic),
        _ => Some(ShellOpacity::Unparsed),
    }
}

/// Words, assignments, and heredoc or here-string text whose values the text
/// does not fix, safe globs aside, and redirects to anything but a descriptor
/// or the null device. A heredoc or here-string is a redirect too: no rule's
/// argv sees the text it feeds, which a program like `psql` runs.
///
/// With `reads_are_reads`, a redirect reading a named file is left to the
/// caller to confine, except a device: Bash opens a socket for
/// `/dev/tcp/host/port`.
fn effect_opacity(
    program: &BashProgram,
    command: &BashCommand,
    globs: &[Option<&str>],
    reads_are_reads: bool,
) -> Option<ShellOpacity> {
    let dynamic = unreviewable_values(command, globs).then_some(ShellOpacity::Dynamic);
    let redirect = (!command.payloads.is_empty()
        || command
            .redirects
            .iter()
            .any(|redirect| match redirect_effect(program, redirect) {
                RedirectEffect::Inert => false,
                RedirectEffect::Reads(target) => {
                    !reads_are_reads || target.starts_with(DEVICE_DIRECTORY)
                }
                RedirectEffect::Writes(_) | RedirectEffect::Unknown => true,
            }))
    .then_some(ShellOpacity::Redirect);
    dynamic.max(redirect)
}

/// Whether a word, an assignment, or the text of a heredoc or here-string can
/// take a value the source does not spell out for review. A safe glob can be
/// reviewed: a rule reads the pattern the shell matches, and confinement
/// checks what it matches. An unquoted heredoc can still run code without a
/// substitution, as `${prompt@P}` does.
fn unreviewable_values(command: &BashCommand, globs: &[Option<&str>]) -> bool {
    !command.complete
        || command.words.iter().enumerate().any(|(index, word)| {
            word.literal.is_none()
                && (index == 0 || globs.get(index - 1).copied().flatten().is_none())
        })
        || !command.assignments.is_empty()
        || command
            .payloads
            .iter()
            .any(|payload| payload.literal.is_none())
}

/// Each argument's text when the shell globs it and `safe_glob` holds, aligned
/// with the scope's arguments.
fn safe_globs<'a>(program: &'a BashProgram, command: &BashCommand) -> Vec<Option<&'a str>> {
    command
        .words
        .iter()
        .skip(1)
        .map(|word| {
            program
                .text(&word.span)
                .filter(|text| word.literal.is_none() && safe_glob(text))
        })
        .collect()
}

/// What running `words` hands to code the line does not show, `depth` shells
/// deep, with `sources` the text of each word. Each command a runner places is
/// read in turn, with the builtins `command` and `builtin` run; from where a
/// wrapper, a runner, or a flag hides what it runs, `hidden_opacity` reads
/// every later word once. An executable that is not literal could be anything.
fn command_opacity(
    words: Words<'_, '_>,
    sources: &[Option<&str>],
    depth: usize,
    parses: &Parses,
) -> Option<ShellOpacity> {
    let mut cause = None;
    let mut wrapped = false;
    let mut start = 0;
    let hidden = loop {
        let command = words.after(start);
        let Some(name) = executable_name(&command) else {
            return Some(ShellOpacity::Unparsed);
        };
        cause = cause
            .max(variable_opacity(
                &command,
                sources.get(start..).unwrap_or_default(),
            ))
            .max(evaluating_opacity(&command));
        if wrapped {
            cause = cause.max(script_code(&command));
        }
        let name = name.as_ref();
        if PRIVILEGED_EXECUTABLES.contains(&name) {
            return cause.max(Some(ShellOpacity::Privilege));
        }
        if INDIRECT_EXECUTABLES.contains(&name) {
            return cause.max(Some(ShellOpacity::Indirect));
        }
        if PARSED_SHELLS.contains(&name) {
            return cause.max(Some(shell_opacity(
                shell_operands(&command)[1],
                depth,
                parses,
            )));
        }
        if looks_up_names(name, &command[1..]) {
            return cause;
        }
        let Some(runner) = runner(name) else {
            if WRAPPERS.contains(&name) || OPAQUE_RUNNERS.contains(&name) {
                break start + 1;
            }
            match command_flag(name, &command[1..]) {
                Some(position) => break start + position + 2,
                None => return cause,
            }
        };
        let inner = runner.inner(command);
        if !runner.transparent() && inner != Inner::Absent {
            wrapped = true;
            cause = cause.max(Some(ShellOpacity::Wrapper));
        }
        match inner {
            Inner::At(offset) | Inner::Operand { at: offset, .. } => start += offset,
            Inner::Absent => return cause,
            Inner::Undecoded(_) => return Some(ShellOpacity::Unparsed),
            Inner::Spread(offset) => break start + offset + 1,
            Inner::Code(_) | Inner::Unknown => break start + 1,
        }
    };
    cause
        .max(hidden_opacity(
            words.get(hidden..).unwrap_or_default(),
            depth,
            parses,
        ))
        .max(Some(ShellOpacity::Wrapper))
}

/// Any word a wrapper passes on may be the command it runs, so each is read as
/// one, and a word that is not literal could be any command. A builtin such
/// as `eval` or `source` runs only where the line itself starts it, never
/// from a word a wrapper is handed. A runner or wrapper among them adds
/// nothing, since the scan reads its words too. Every shell among them reads
/// its options in one pass, and code that several of them would run is parsed
/// once.
fn hidden_opacity(words: &[Option<&str>], depth: usize, parses: &Parses) -> Option<ShellOpacity> {
    let operands = shell_operands(words);
    let mut parsed = BTreeSet::new();
    (0..words.len())
        .map(|start| {
            let command = &words[start..];
            let Some(name) = executable_name(command) else {
                return Some(ShellOpacity::Unparsed);
            };
            let name = name.as_ref();
            let cause = if PRIVILEGED_EXECUTABLES.contains(&name) {
                Some(ShellOpacity::Privilege)
            } else if PARSED_SHELLS.contains(&name) {
                let operand = operands[start + 1];
                (!matches!(operand.input(), ShellInput::Code(_)) || parsed.insert(operand.at))
                    .then(|| shell_opacity(operand, depth, parses))
            } else {
                None
            };
            cause.max(script_code(command))
        })
        .max()
        .flatten()
}

/// A builtin that evaluates code its words carry, which no reading of the
/// line can screen.
fn evaluating_opacity(words: &[Option<&str>]) -> Option<ShellOpacity> {
    evaluates_code(words).then_some(ShellOpacity::Unparsed)
}

/// The words of the command a line runs once each transparent runner at its
/// start has started the next.
fn launched<'s, 'a>(words: Words<'s, 'a>) -> Words<'s, 'a> {
    let mut words = words;
    while let Some(Inner::At(start) | Inner::Operand { at: start, .. }) = executable_name(&words)
        .and_then(|name| transparent_runner(&name))
        .map(|runner| runner.inner(words))
    {
        words = words.after(start);
    }
    words
}

/// Bash or sh. Code given with `-c` is parsed for the causes that always ask;
/// otherwise the shell runs a script file, or whatever arrives on stdin.
fn shell_opacity(operand: ShellOperand<'_>, depth: usize, parses: &Parses) -> ShellOpacity {
    match operand.input() {
        ShellInput::Code(code) => script_opacity(code, depth, parses),
        ShellInput::Unknown => ShellOpacity::Unparsed,
        ShellInput::Stdin | ShellInput::Script => ShellOpacity::Wrapper,
    }
}

/// What a shell's words say it runs, read from one word on: whether a `-c`
/// among its options takes code, whether `-s` has it read code from stdin,
/// and its first operand and where that stands. `Some(None)` is an operand
/// that does not decode.
#[derive(Debug, Clone, Copy, Default)]
struct ShellOperand<'a> {
    takes_code: bool,
    reads_stdin: bool,
    operand: Option<Option<&'a str>>,
    at: usize,
}

/// Where a shell finds the code it runs.
enum ShellInput<'a> {
    /// Given with `-c`.
    Code(&'a str),
    /// Code or a script that does not decode, or `-c` with nothing after it.
    Unknown,
    Stdin,
    Script,
}

impl<'a> ShellOperand<'a> {
    fn input(self) -> ShellInput<'a> {
        match (self.takes_code, self.operand) {
            (true, Some(Some(code))) => ShellInput::Code(code),
            (true, _) => ShellInput::Unknown,
            (false, _) if self.reads_stdin => ShellInput::Stdin,
            (false, None) => ShellInput::Stdin,
            (false, Some(None)) => ShellInput::Unknown,
            (false, Some(Some(script))) => script_input(script),
        }
    }
}

/// A script a shell is told to run, which it reads from stdin when its path
/// names that or another descriptor.
fn script_input(path: &str) -> ShellInput<'static> {
    if STDIN_PATHS.iter().any(|prefix| path.starts_with(prefix)) {
        ShellInput::Stdin
    } else {
        ShellInput::Script
    }
}

/// For each word of `words`, what the words of a shell whose options start
/// there say it runs, and past the last word, a shell with no options. Read
/// from the last word back, so every shell a hiding runner may start costs
/// one pass.
fn shell_operands<'a>(words: &[Option<&'a str>]) -> Vec<ShellOperand<'a>> {
    let mut operands = vec![ShellOperand::default(); words.len() + 1];
    for index in (0..words.len()).rev() {
        step();
        let word = words[index];
        let operand = match word.filter(|word| word.starts_with(SHELL_OPTION_PREFIXES)) {
            None => ShellOperand {
                operand: Some(word),
                at: index,
                ..ShellOperand::default()
            },
            Some(option) if option == END_OF_OPTIONS || option == STDIN_OPERAND => ShellOperand {
                operand: words.get(index + 1).copied(),
                at: index + 1,
                ..ShellOperand::default()
            },
            Some(option) => {
                let cluster = option
                    .strip_prefix(SHELL_OPTION_PREFIXES)
                    .filter(|cluster| !cluster.starts_with(SHELL_OPTION_PREFIXES));
                let (letters, taken) = match cluster {
                    Some(cluster) => (
                        option.starts_with('-').then_some(cluster),
                        if cluster.ends_with(SHELL_VALUE_FLAGS) {
                            2
                        } else {
                            1
                        },
                    ),
                    None => (
                        None,
                        if SHELL_VALUE_OPTIONS.contains(&option) {
                            2
                        } else {
                            1
                        },
                    ),
                };
                let rest = operands.get(index + taken).copied().unwrap_or_default();
                ShellOperand {
                    takes_code: rest.takes_code
                        || letters.is_some_and(|letters| letters.contains(SHELL_CODE_FLAG)),
                    reads_stdin: rest.reads_stdin
                        || letters.is_some_and(|letters| letters.contains(SHELL_STDIN_FLAG)),
                    ..rest
                }
            }
        };
        operands[index] = operand;
    }
    operands
}

/// Literal shell code, parsed only for the causes that always ask, since every
/// other cause ranks below the script itself. Code that does not parse
/// completely, sits more than `MAX_SHELL_NESTING` shells deep, or comes past
/// the line's parse bound, is unparsed.
fn script_opacity(code: &str, depth: usize, parses: &Parses) -> ShellOpacity {
    let depth = depth + 1;
    if depth > MAX_SHELL_NESTING {
        return ShellOpacity::Unparsed;
    }
    let Some(program) = parses.parse(code).filter(BashProgram::is_complete) else {
        return ShellOpacity::Unparsed;
    };
    program
        .commands()
        .filter_map(|(_, command)| {
            let texts = literal_words(&command.words);
            let spreads = spreading_words(&program, &command.words);
            command_opacity(
                Words::new(&texts, &spreads),
                &source_words(&program, &command.words),
                depth,
                parses,
            )
        })
        .filter(|cause| !cause.screenable())
        .max()
        .unwrap_or(INLINE_SHELL)
}

/// How many pieces of shell code a line has parsed, nested code included.
/// Past `MAX_SHELL_PARSES`, the rest could run anything.
#[derive(Debug, Default)]
struct Parses(Cell<usize>);

impl Parses {
    fn parse(&self, code: &str) -> Option<BashProgram> {
        let parsed = self.0.get();
        if parsed >= MAX_SHELL_PARSES {
            return None;
        }
        self.0.set(parsed + 1);
        step();
        parse_bash(code).ok()
    }
}

/// What one descriptor of a command reads.
enum Input<'a> {
    /// The text of a heredoc or here-string, `None` when it is not literal.
    Payload(Option<&'a str>),
    /// A file or descriptor a redirect opens, which could hold anything.
    Opened,
    Closed,
}

/// What a command's stdin may carry: what each descriptor its heredocs,
/// here-strings, and redirects feed reads, the last of them on each, whether
/// one of them sets stdin itself, which a pipe then does not feed, and
/// whether a pipe may feed it.
struct Stdin<'a> {
    inputs: Vec<Input<'a>>,
    replaces_pipe: bool,
    piped: bool,
}

impl<'a> Stdin<'a> {
    fn of(program: &'a BashProgram, command: &'a BashCommand, piped: bool) -> Self {
        let descriptor = |span: &Option<BashSpan>| {
            span.as_ref()
                .map_or(Some(STDIN_DESCRIPTOR), |span| program.text(span))
        };
        let mut inputs = BTreeMap::new();
        for part in &command.parts {
            let fed = match part {
                BashCommandPart::Payload(index) => command.payloads.get(*index).map(|payload| {
                    (
                        descriptor(&payload.descriptor),
                        Input::Payload(payload.literal.as_deref()),
                    )
                }),
                BashCommandPart::Redirect(index) => {
                    command
                        .redirects
                        .get(*index)
                        .and_then(|redirect| match redirect.kind {
                            BashRedirectKind::Read | BashRedirectKind::DuplicateInput => {
                                Some((descriptor(&redirect.descriptor), Input::Opened))
                            }
                            BashRedirectKind::CloseInput => {
                                Some((descriptor(&redirect.descriptor), Input::Closed))
                            }
                            _ => None,
                        })
                }
                BashCommandPart::Word(_) | BashCommandPart::Assignment(_) => None,
            };
            if let Some((descriptor, input)) = fed {
                inputs.insert(descriptor, input);
            }
        }
        Self {
            replaces_pipe: inputs.contains_key(&Some(STDIN_DESCRIPTOR)),
            inputs: inputs.into_values().collect(),
            piped,
        }
    }

    /// Whatever a pipe may feed it.
    fn fed() -> Self {
        Self {
            inputs: Vec::new(),
            replaces_pipe: false,
            piped: true,
        }
    }

    /// Whether anything may feed it.
    fn fed_at_all(&self) -> bool {
        (self.piped && !self.replaces_pipe)
            || self
                .inputs
                .iter()
                .any(|input| !matches!(input, Input::Closed))
    }

    /// Adds the commands of the code a shell reading it runs, `depth` shells
    /// deep: what each descriptor reads, and whatever a pipe that nothing on
    /// stdin replaces feeds, which could be anything.
    fn add_readings(&self, readings: &mut CommandReadings, depth: usize, parses: &Parses) {
        for input in &self.inputs {
            match input {
                Input::Payload(Some(code)) => {
                    add_script_readings(readings, code, depth + 1, parses, true);
                }
                Input::Payload(None) | Input::Opened => readings.add_unknown(),
                Input::Closed => {}
            }
        }
        if self.piped && !self.replaces_pipe {
            readings.add_unknown();
        }
    }
}

/// Each node of `program`, marked when a pipe feeds it: every element of a
/// pipeline after the first, and everything inside one.
fn piped_nodes(program: &BashProgram) -> Vec<bool> {
    let nodes = program.nodes();
    let mut piped = vec![false; nodes.len()];
    let mut pending: Vec<BashNodeId> = nodes
        .iter()
        .flat_map(|node| match &node.structure {
            BashNodeKind::Pipeline { commands, .. } => commands.get(1..).unwrap_or_default(),
            _ => &[][..],
        })
        .copied()
        .collect();
    while let Some(id) = pending.pop() {
        if mem::replace(&mut piped[id.0], true) {
            continue;
        }
        match &nodes[id.0].structure {
            BashNodeKind::Sequence { items, .. } => pending.extend(items),
            BashNodeKind::AndOr { left, right, .. } => pending.extend([*left, *right]),
            BashNodeKind::Pipeline { commands, .. } => pending.extend(commands),
            BashNodeKind::Background { body, .. }
            | BashNodeKind::Subshell { body, .. }
            | BashNodeKind::BraceGroup { body, .. } => pending.push(*body),
            BashNodeKind::Command { .. }
            | BashNodeKind::Assignments { .. }
            | BashNodeKind::Unknown { .. } => {}
        }
    }
    piped
}

/// Adds the commands `words` may run, `depth` shells deep, with `sources`
/// the text of each word, and those of any code one of them runs: code
/// handed to a shell, read from its stdin, or given to a program that runs
/// it, and any a builtin evaluates or a sourced file holds, which could be
/// anything. Code that several of the commands would run is read once.
///
/// A word a wrapper may start is never a builtin, and a shell there runs
/// code only when a flag of its own hands it some or the command is fed
/// what it reads. Any other operand is a script, as is a file a flag fills
/// in. `parallel` there runs commands only with arguments after a separator.
/// Each such word whose own words place the code it is handed is read on its
/// own, up to `MAX_HIDDEN_HANDED`, and its code counts only when it shows it
/// is code. Code there that does not decode adds nothing, since each of its
/// words that does not decode may start a command of its own, unless `xargs`
/// fills one in with what it reads.
fn add_readings(
    readings: &mut CommandReadings,
    words: Words<'_, '_>,
    sources: &[Option<&str>],
    stdin: &Stdin<'_>,
    depth: usize,
    parses: &Parses,
) {
    let starts = readings.add(words, HOST_PLATFORM);
    let received = starts.words();
    let hidden = starts.hidden();
    let fed = stdin.fed_at_all();
    let mut operands = None;
    let mut shells = ShellScans::default();
    let mut last_separator = None;
    let mut parsed = BTreeSet::new();
    let mut flagged = BTreeSet::new();
    let mut hidden_handed = 0;
    let mut hidden_readers = 0;
    let mut reads_stdin = false;
    for start in starts.iter() {
        let command = received.after(start);
        let Some(name) = executable_name(&command) else {
            continue;
        };
        let placed = !hidden.contains(&start);
        if placed
            && (evaluates_code(&command)
                || names_hide_code(&command, sources.get(start..).unwrap_or_default())
                || name == SOURCE
                || name == SOURCE_DOT)
        {
            readings.add_unknown();
        }
        if PARSED_SHELLS.contains(&name.as_ref()) {
            let operand = operands.get_or_insert_with(|| shell_operands(&received))[start + 1];
            match operand.input() {
                _ if starts.fills_path(operand.at) => {}
                ShellInput::Code(code) if parsed.insert(operand.at) => {
                    add_script_readings(readings, code, depth + 1, parses, fed);
                }
                ShellInput::Code(_) | ShellInput::Script => {}
                ShellInput::Unknown => readings.add_unknown(),
                ShellInput::Stdin => reads_stdin = true,
            }
        } else if STDIN_JOBS.contains(&name.as_ref()) {
            reads_stdin = true;
        } else if fed && may_read_commands(&name) && (placed || name != PARALLEL) {
            hidden_readers += usize::from(!placed);
            reads_stdin |= hidden_readers > MAX_HIDDEN_HANDED || reads_commands(&name, command);
        } else if let Some(input) = shells.input(&name, start, placed, &starts) {
            match input {
                ShellInput::Code(_) | ShellInput::Unknown => readings.add_unknown(),
                ShellInput::Stdin if fed => readings.add_unknown(),
                ShellInput::Stdin | ShellInput::Script => {}
            }
        }
        let source = match code_source(&name) {
            Some(_) if !placed && CODE_BUILTINS.contains(&name.as_ref()) => continue,
            Some(CodeSource::AnyFlag) if !flagged.insert(name.clone()) => continue,
            Some(_)
                if !placed
                    && name == PARALLEL
                    && last_separator
                        .get_or_insert_with(|| {
                            received
                                .iter()
                                .rposition(|word| word.is_some_and(parallel_separator))
                        })
                        .is_none_or(|separator| separator < start) =>
            {
                continue;
            }
            Some(source) => source,
            None => continue,
        };
        if !placed && source == CodeSource::Placed {
            hidden_handed += 1;
            if hidden_handed > MAX_HIDDEN_HANDED {
                if hidden_handed == MAX_HIDDEN_HANDED + 1 {
                    readings.add_unknown();
                }
                continue;
            }
        }
        for code in handed_code(&name, command) {
            match code {
                Some(code) if placed || source == CodeSource::AnyFlag => {
                    add_script_readings(readings, &code, depth + 1, parses, fed);
                }
                Some(code) => add_hidden_code(readings, &code, depth, parses, fed),
                None if placed
                    || source == CodeSource::AnyFlag
                    || (start..received.len()).any(|index| starts.fills_input(index)) =>
                {
                    readings.add_unknown();
                }
                None => {}
            }
        }
    }
    if reads_stdin {
        stdin.add_readings(readings, depth, parses);
    }
}

/// Adds the commands of the code `code` that a command its words do not
/// place is handed, `depth` shells deep, when the code shows it is one: it
/// names a command or holds an expansion. Code such as a pattern a search
/// is given, which only shares its word with the command's, runs nothing.
fn add_hidden_code(
    readings: &mut CommandReadings,
    code: &str,
    depth: usize,
    parses: &Parses,
    fed: bool,
) {
    let mut code_readings = CommandReadings::default();
    add_script_readings(&mut code_readings, code, depth + 1, parses, fed);
    if code.contains(EXPANSION_MARKS) || code_readings.names_a_command() {
        readings.merge(&code_readings);
    }
}

/// What the shells outside `PARSED_SHELLS` a command's words may start run,
/// read for every word at once, so a line of their names costs its length:
/// the words from each one on as each set of code flags reads them, and
/// from each on whether a word hands a Windows shell code.
#[derive(Default)]
struct ShellScans<'a> {
    unparsed: Vec<(&'static str, Vec<ShellScan<'a>>)>,
    windows_code: Option<Vec<bool>>,
}

impl<'a> ShellScans<'a> {
    /// What the shell named `name` at word `start` of `starts`' words runs,
    /// `None` when `name` is no such shell. A Windows shell its words place
    /// may run code given any word, and one they do not only when a word
    /// hands it some.
    fn input(
        &mut self,
        name: &str,
        start: usize,
        placed: bool,
        starts: &CommandStarts<'a>,
    ) -> Option<ShellInput<'static>> {
        let words = starts.words();
        let after = start + 1;
        if WINDOWS_SHELLS.contains(&name) {
            let handed = if placed {
                after < words.len()
            } else {
                self.windows_code
                    .get_or_insert_with(|| windows_code(&words, |index| starts.fills_path(index)))
                    [after]
            };
            return Some(if handed {
                ShellInput::Unknown
            } else if after < words.len() {
                ShellInput::Script
            } else {
                ShellInput::Stdin
            });
        }
        if !UNPARSED_SHELLS.contains(&name) {
            return None;
        }
        let flags = UNPARSED_SHELL_CODE_FLAGS
            .iter()
            .find(|(shell, _)| *shell == name)
            .map_or(UNPARSED_CODE_FLAGS, |&(_, flags)| flags);
        let position = self
            .unparsed
            .iter()
            .position(|(read, _)| *read == flags)
            .unwrap_or_else(|| {
                let scans = unparsed_scans(&words, flags, |index| starts.fills_path(index));
                self.unparsed.push((flags, scans));
                self.unparsed.len() - 1
            });
        Some(self.unparsed[position].1[after].input())
    }
}

/// What a shell outside `PARSED_SHELLS` reads from one of its words on: where
/// its options end, and whether `-s` among them has it read stdin.
#[derive(Debug, Clone, Copy)]
struct ShellScan<'a> {
    end: ShellEnd<'a>,
    reads_stdin: bool,
}

/// Where such a shell's options end.
#[derive(Debug, Clone, Copy)]
enum ShellEnd<'a> {
    /// At an option that hands it code, or a word that does not decode, which
    /// may be one.
    Code,
    /// At a script operand, empty for a file a flag fills in.
    Script(&'a str),
    /// Past the last word.
    Stdin,
}

impl ShellScan<'_> {
    fn input(self) -> ShellInput<'static> {
        match self.end {
            ShellEnd::Code => ShellInput::Unknown,
            ShellEnd::Script(_) if self.reads_stdin => ShellInput::Stdin,
            ShellEnd::Script(script) => script_input(script),
            ShellEnd::Stdin => ShellInput::Stdin,
        }
    }
}

/// For each word of `words`, and past the last, what a shell outside
/// `PARSED_SHELLS` whose options start there reads, with `flags` its
/// one-letter options that take code, read from the last word back. A word
/// that `fills_path` says a flag fills in with a file it finds is always a
/// script.
fn unparsed_scans<'a>(
    words: &[Option<&'a str>],
    flags: &str,
    fills_path: impl Fn(usize) -> bool,
) -> Vec<ShellScan<'a>> {
    let ends = |end| ShellScan {
        end,
        reads_stdin: false,
    };
    let operand = |index: usize| match words.get(index) {
        _ if fills_path(index) => ShellEnd::Script(""),
        None => ShellEnd::Stdin,
        Some(None) => ShellEnd::Code,
        Some(Some(script)) => ShellEnd::Script(script),
    };
    let mut scans = vec![ends(ShellEnd::Stdin); words.len() + 1];
    for (index, &word) in words.iter().enumerate().rev() {
        step();
        let rest = scans[index + 1];
        scans[index] = match word {
            _ if fills_path(index) => ends(ShellEnd::Script("")),
            None => ends(ShellEnd::Code),
            Some(word) if INFORMATIONAL_OPTIONS.contains(&word) => rest,
            Some(word) if word == END_OF_OPTIONS || word == STDIN_OPERAND => {
                ends(operand(index + 1))
            }
            Some(word) => match word.strip_prefix(SHELL_OPTION_PREFIXES) {
                Some(long) if long.starts_with(SHELL_OPTION_PREFIXES) => {
                    if UNPARSED_CODE_OPTIONS.iter().any(|code| long.contains(code)) {
                        ends(ShellEnd::Code)
                    } else {
                        rest
                    }
                }
                Some(cluster) if cluster.contains(|letter| flags.contains(letter)) => {
                    ends(ShellEnd::Code)
                }
                Some(cluster) => ShellScan {
                    reads_stdin: rest.reads_stdin || cluster.contains(SHELL_STDIN_FLAG),
                    ..rest
                },
                None => ends(ShellEnd::Script(word)),
            },
        };
    }
    scans
}

/// For each word of `words`, and past the last, whether one from there on
/// hands a Windows shell code: a switch that takes it, or a word that does
/// not decode, which may be one, unless `fills_path` says a flag fills it in
/// with a file it finds.
fn windows_code(words: &[Option<&str>], fills_path: impl Fn(usize) -> bool) -> Vec<bool> {
    let mut code = vec![false; words.len() + 1];
    for (index, &word) in words.iter().enumerate().rev() {
        step();
        code[index] = code[index + 1]
            || match word {
                Some(word) => windows_code_switch(word),
                None => !fills_path(index),
            };
    }
    code
}

/// Whether `word` is a switch with which `cmd` or PowerShell takes code:
/// `/c` or `/k`, or `-Command`, `-EncodedCommand`, or `-CommandWithArgs`,
/// which PowerShell takes cut short, in any case, and after `/` or `--` too.
fn windows_code_switch(word: &str) -> bool {
    let Some(switch) = word.strip_prefix(WINDOWS_SWITCH_PREFIXES) else {
        return false;
    };
    let switch = switch.strip_prefix(OPTION_PREFIX).unwrap_or(switch);
    !switch.is_empty()
        && (WINDOWS_CODE_ALIASES
            .iter()
            .any(|alias| alias.eq_ignore_ascii_case(switch))
            || WINDOWS_CODE_SWITCHES.iter().any(|full| {
                full.get(..switch.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(switch))
            }))
}

/// Adds the commands of shell code whose stdin `fed` says may carry
/// something. Code that sits more than `MAX_SHELL_NESTING` shells deep, does
/// not parse, or comes past the line's parse bound, could run anything.
fn add_script_readings(
    readings: &mut CommandReadings,
    code: &str,
    depth: usize,
    parses: &Parses,
    fed: bool,
) {
    let Some(program) = (depth <= MAX_SHELL_NESTING)
        .then(|| parses.parse(code))
        .flatten()
    else {
        readings.add_unknown();
        return;
    };
    add_program_readings(readings, &program, depth, parses, fed);
}

/// Adds the commands of a program `depth` shells deep, whose stdin `fed`
/// says may carry something.
fn add_program_readings(
    readings: &mut CommandReadings,
    program: &BashProgram,
    depth: usize,
    parses: &Parses,
    fed: bool,
) {
    let piped = piped_nodes(program);
    for (id, command) in program.commands() {
        let texts = literal_words(&command.words);
        let spreads = spreading_words(program, &command.words);
        add_readings(
            readings,
            Words::new(&texts, &spreads),
            &source_words(program, &command.words),
            &Stdin::of(program, command, fed || piped[id.0]),
            depth,
            parses,
        );
    }
    add_unlowered_readings(readings, program, depth, parses);
}

/// Adds the commands inside the regions the parser left unlowered, and one
/// that could be anything when part of the program is beyond them: a syntax
/// error, or a region whose commands the inventory could not list.
fn add_unlowered_readings(
    readings: &mut CommandReadings,
    program: &BashProgram,
    depth: usize,
    parses: &Parses,
) {
    let inventory = program.region_inventory();
    for command in &inventory.commands {
        let (texts, spreads) = region_words(program, command);
        let sources = match &command.words {
            Some(words) => source_words(program, words),
            None => texts.clone(),
        };
        add_readings(
            readings,
            Words::new(&texts, &spreads),
            &sources,
            &Stdin::fed(),
            depth,
            parses,
        );
    }
    if !inventory.complete
        || program
            .diagnostics()
            .iter()
            .any(|diagnostic| !matches!(diagnostic.kind, BashDiagnosticKind::UnsupportedSyntax(_)))
    {
        readings.add_unknown();
    }
}

/// Bash or sh reading its script from a heredoc or here-string, parsed like
/// `-c` code. Text with expansions in it could be any script.
fn fed_shell(command: &BashCommand, words: Words<'_, '_>, parses: &Parses) -> Option<ShellOpacity> {
    executable_name(&launched(words)).filter(|name| PARSED_SHELLS.contains(&&**name))?;
    command
        .payloads
        .iter()
        .map(|payload| {
            payload
                .literal
                .as_deref()
                .map_or(ShellOpacity::Unparsed, |code| {
                    script_opacity(code, 0, parses)
                })
        })
        .max()
}

/// An interpreter handed a heredoc or here-string, which it reads as its
/// program unless a file operand names another.
fn fed_script(command: &BashCommand, words: Words<'_, '_>) -> Option<ShellOpacity> {
    if command.payloads.is_empty() {
        return None;
    }
    script_language(&launched(words)).map(|(language, _)| ShellOpacity::InlineScript { language })
}

/// The language an interpreter runs and the one-letter flags that carry its
/// code inline.
fn script_language(words: &[Option<&str>]) -> Option<(ScriptLanguage, &'static str)> {
    let name = executable_name(words)?;
    let name = versioned_interpreter(&name).unwrap_or(&name);
    SCRIPT_LANGUAGES
        .iter()
        .find(|(interpreter, ..)| *interpreter == name)
        .map(|&(_, language, flags)| (language, flags))
}

/// Code the interpreter a line launches is handed in its arguments.
fn inline_script(words: Words<'_, '_>) -> Option<ShellOpacity> {
    script_code(&launched(words))
}

/// Code an interpreter is handed in its arguments: a code flag among the
/// options before its first operand.
fn script_code(words: &[Option<&str>]) -> Option<ShellOpacity> {
    let (language, flags) = script_language(words)?;
    words
        .iter()
        .skip(1)
        .copied()
        .map_while(|word| word.filter(|word| word.starts_with('-') && *word != END_OF_OPTIONS))
        .any(|option| {
            INLINE_CODE_OPTIONS.contains(&option.split_once('=').map_or(option, |(flag, _)| flag))
                || option.strip_prefix('-').is_some_and(|cluster| {
                    !cluster.starts_with('-') && cluster.ends_with(|flag| flags.contains(flag))
                })
        })
        .then_some(ShellOpacity::InlineScript { language })
}

/// Whether the words only look up what names resolve to.
fn looks_up(words: &[Option<&str>]) -> bool {
    executable_name(words).is_some_and(|name| looks_up_names(&name, &words[1..]))
}

fn literal_words(words: &[BashWord]) -> Vec<Option<&str>> {
    words.iter().map(|word| word.literal.as_deref()).collect()
}

/// Each word's text as the source spells it.
fn source_words<'a>(program: &'a BashProgram, words: &[BashWord]) -> Vec<Option<&'a str>> {
    words.iter().map(|word| program.text(&word.span)).collect()
}

/// Whether each word may become any number of words: one that is not literal
/// and holds an unquoted expansion or glob, or a quoted one that names every
/// element, as `"$@"` and `"${list[@]}"` do.
fn spreading_words(program: &BashProgram, words: &[BashWord]) -> Vec<bool> {
    words
        .iter()
        .map(|word| {
            word.literal.is_none()
                && (word.fragments.is_empty()
                    || word.fragments.iter().any(|fragment| {
                        matches!(fragment.value, BashFragmentValue::Dynamic(_))
                            && (fragment.quoting == BashQuoting::Unquoted
                                || program
                                    .text(&fragment.span)
                                    .is_none_or(|text| text.contains(EVERY_ELEMENT)))
                    }))
        })
        .collect()
}

/// The name a literal executable is found by, `.` included.
fn executable_name<'a>(words: &[Option<&'a str>]) -> Option<Cow<'a, str>> {
    words
        .first()
        .copied()
        .flatten()
        .map(|executable| restrained_name(executable, HOST_PLATFORM))
}

fn command_scope(program: &BashProgram, command: &BashCommand) -> Option<ShellCommandScope> {
    let first = command.words.first()?;
    let raw_executable = program.text(&first.span)?;
    let executable = first.literal.as_deref().unwrap_or(raw_executable);
    let basename = Path::new(executable).file_name()?.to_str()?;
    let words = command
        .words
        .iter()
        .map(|word| program.text(&word.span))
        .collect::<Option<Vec<_>>>()?;
    let source = words.join(" ");
    let normalized = if words.len() == 1 {
        basename.to_owned()
    } else {
        format!("{basename} {}", words[1..].join(" "))
    };
    Some(ShellCommandScope {
        start_byte: first.span.start,
        source,
        normalized,
        permission: format!("{basename} *"),
        executable: basename.into(),
        arguments: Some(
            command
                .words
                .iter()
                .skip(1)
                .map(|word| {
                    word.literal
                        .clone()
                        .map_or(ShellWord::Undecodable, ShellWord::Literal)
                })
                .collect(),
        ),
    })
}

pub(crate) fn redirect_effect<'a>(
    program: &BashProgram,
    redirect: &'a BashRedirect,
) -> RedirectEffect<'a> {
    let numbered = redirect
        .descriptor
        .as_ref()
        .is_none_or(|span| program.text(span).is_some_and(decimal));
    if !numbered {
        return RedirectEffect::Unknown;
    }
    let Some(target) = &redirect.target else {
        return match redirect.kind {
            BashRedirectKind::CloseInput | BashRedirectKind::CloseOutput => RedirectEffect::Inert,
            _ => RedirectEffect::Unknown,
        };
    };
    let Some(target) = target.literal.as_deref() else {
        return RedirectEffect::Unknown;
    };
    match redirect.kind {
        BashRedirectKind::CloseInput | BashRedirectKind::CloseOutput => RedirectEffect::Unknown,
        BashRedirectKind::DuplicateInput | BashRedirectKind::DuplicateOutput => {
            if target == "-" || decimal(target.strip_suffix('-').unwrap_or(target)) {
                RedirectEffect::Inert
            } else {
                RedirectEffect::Unknown
            }
        }
        _ if target == NULL_DEVICE => RedirectEffect::Inert,
        BashRedirectKind::Read => RedirectEffect::Reads(target),
        BashRedirectKind::Write
        | BashRedirectKind::Append
        | BashRedirectKind::WriteBoth
        | BashRedirectKind::AppendBoth
        | BashRedirectKind::Clobber => RedirectEffect::Writes(target),
    }
}

pub(crate) fn singleton_workdir<'a>(facts: &CommandFacts<'a>) -> Option<&'a Path> {
    checked_singleton_workdir(facts).ok()
}

fn checked_singleton_workdir<'a>(
    facts: &CommandFacts<'a>,
) -> Result<&'a Path, PatternOmissionReason> {
    let context = facts
        .context
        .filter(|context| context.complete)
        .ok_or(PatternOmissionReason::UnknownContext)?;
    match &context.incoming {
        BashCwdSet::Known(paths) if paths.len() == 1 => Ok(paths[0].as_path()),
        BashCwdSet::Known(paths) if !paths.is_empty() => {
            Err(PatternOmissionReason::AmbiguousWorkdir)
        }
        _ => Err(PatternOmissionReason::UnknownContext),
    }
}

pub(crate) fn command_observation(
    program: &BashProgram,
    facts: &CommandFacts<'_>,
    initial_workdir: &Path,
    project: &Path,
    provenance: ObservationProvenance,
) -> Option<CommandObservation> {
    checked_command_observation(program, facts, initial_workdir, project, provenance).ok()
}

fn checked_command_observation(
    program: &BashProgram,
    facts: &CommandFacts<'_>,
    initial_workdir: &Path,
    project: &Path,
    provenance: ObservationProvenance,
) -> Result<CommandObservation, PatternOmissionReason> {
    if !program.is_complete() {
        return Err(PatternOmissionReason::IncompleteSource);
    }
    if !facts.command.assignments.is_empty() {
        return Err(PatternOmissionReason::ShellAssignments);
    }
    if !facts.command.redirects.is_empty() || !facts.command.payloads.is_empty() {
        return Err(PatternOmissionReason::ShellRedirects);
    }
    let argv = facts
        .command
        .static_argv()
        .ok_or(PatternOmissionReason::NonStaticArguments)?;
    check_executable(&argv, &facts.scope)?;
    if argv.iter().any(|value| sensitive(value)) {
        return Err(PatternOmissionReason::SensitiveArguments);
    }
    let workdir = checked_singleton_workdir(facts)?;
    if !workdir.is_absolute() || !initial_workdir.is_absolute() || !project.is_absolute() {
        return Err(PatternOmissionReason::InvalidContextPath);
    }
    let initial_workdir = initial_workdir
        .to_str()
        .ok_or(PatternOmissionReason::InvalidContextPath)?;
    let project = project
        .to_str()
        .ok_or(PatternOmissionReason::InvalidContextPath)?;
    let workdir = workdir
        .to_str()
        .ok_or(PatternOmissionReason::InvalidContextPath)?;
    let input_hash = canonical_json_sha256(&json!({
        "command": program.source(),
        "workdir": initial_workdir,
        "project": project,
    }));
    let identity = canonical_json_sha256(&json!({
        "input": input_hash,
        "span": facts.span,
        "workdir": workdir,
    }));
    let source_kind = if provenance == ObservationProvenance::Native {
        PREPARED_SOURCE
    } else {
        IMPORTED_SOURCE
    };
    let observation = CommandObservation {
        version: OBSERVATION_SCHEMA_VERSION,
        roles: argument_roles(&argv),
        context: PatternContext {
            tool_identity: TOOL_IDENTITY.into(),
            executable_identity: argv
                .first()
                .ok_or(PatternOmissionReason::ExecutableIdentity)?
                .to_string(),
            effective_workdir: workdir.into(),
            path_binding: project.into(),
            analysis_version: format!(
                "{ANALYSIS_VERSION}/{}:{}",
                program.analysis_version(),
                program.grammar_version()
            ),
        },
        argv: argv.into_iter().map(str::to_owned).collect(),
        verification: ObservationVerification {
            complete_command: true,
            static_argv: true,
            context_verified: true,
            sensitivity_checked: true,
            shell_effects: ShellEffectStatus::Absent,
        },
        source: ObservationSource {
            source_identity: format!("{source_kind}:{input_hash}"),
            observation_id: identity,
            input_hash,
            session_id: source_kind.into(),
            timestamp_ms: u64::try_from(jiff::Timestamp::now().as_millisecond())
                .map_err(|_| PatternOmissionReason::InvalidObservationMetadata)?,
            outcome: if provenance == ObservationProvenance::Native {
                InvocationOutcome::Requested
            } else {
                InvocationOutcome::Unknown
            },
            provenance,
        },
    };
    observation
        .validate()
        .map_err(|_| PatternOmissionReason::ObservationValidation)?;
    Ok(observation)
}

fn check_executable(argv: &[&str], scope: &ShellCommandScope) -> Result<(), PatternOmissionReason> {
    let executable = argv
        .first()
        .ok_or(PatternOmissionReason::ExecutableIdentity)?;
    let executable = executable.to_ascii_lowercase();
    let name = executable.strip_suffix(".exe").unwrap_or(&executable);
    if scope.source != scope.normalized {
        return Err(PatternOmissionReason::ExecutableIdentity);
    }
    if [
        PRIVILEGED_EXECUTABLES,
        INDIRECT_EXECUTABLES,
        PARSED_SHELLS,
        WRAPPERS,
    ]
    .iter()
    .any(|names| names.contains(&name))
        || is_runner(name)
    {
        return Err(PatternOmissionReason::OpaqueWrapper);
    }
    if PAYLOAD_EXECUTABLES.contains(&name)
        || versioned_interpreter(name).is_some()
        || Path::new(name)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| SCRIPT_EXTENSIONS.contains(&extension))
    {
        return Err(PatternOmissionReason::InterpretedExecutable);
    }
    let arguments: Vec<_> = argv.iter().skip(1).copied().map(Some).collect();
    if argv
        .iter()
        .skip(1)
        .any(|argument| payload_argument(argument))
        || command_flag(name, &arguments).is_some()
    {
        return Err(PatternOmissionReason::PotentialPayloadArgument);
    }
    Ok(())
}

fn payload_argument(argument: &str) -> bool {
    if argument.starts_with('@') {
        return true;
    }
    if argument == "--" {
        return false;
    }
    if argument.starts_with("--") {
        let flag = argument
            .split_once('=')
            .map_or(argument, |(flag, _)| flag)
            .to_ascii_lowercase();
        return PAYLOAD_FLAGS
            .iter()
            .any(|payload| payload.starts_with(flag.as_str()));
    }
    argument.strip_prefix('-').is_some_and(|cluster| {
        cluster
            .bytes()
            .any(|byte| matches!(byte.to_ascii_lowercase(), b'c' | b'e' | b'f' | b'z'))
    })
}

fn argument_roles(argv: &[&str]) -> Vec<ArgumentRole> {
    let mut leading_operations = true;
    let mut terminated = false;
    argv.iter()
        .enumerate()
        .map(|(index, value)| {
            if index == 0 {
                ArgumentRole::Executable
            } else if terminated {
                ArgumentRole::Unknown
            } else if *value == "--" {
                leading_operations = false;
                terminated = true;
                ArgumentRole::OptionTerminator
            } else if value.starts_with('-') {
                leading_operations = false;
                ArgumentRole::Flag
            } else if leading_operations && !value.is_empty() {
                ArgumentRole::Operation
            } else {
                leading_operations = false;
                ArgumentRole::Unknown
            }
        })
        .collect()
}

fn sensitive(value: &str) -> bool {
    let lowercase = value.to_ascii_lowercase();
    let compact = lowercase.replace(['-', '_'], "");
    value.chars().any(char::is_control)
        || value.contains("://")
        || value.contains('@')
        || value.starts_with("AKIA")
        || value.starts_with("eyJ")
        || SENSITIVE_MARKERS
            .iter()
            .any(|marker| lowercase.contains(marker) || compact.contains(marker))
        || SENSITIVE_FLAGS.iter().any(|flag| value.starts_with(flag))
        || compact
            .split(|character: char| !character.is_ascii_alphanumeric())
            .any(|part| matches!(part, "key" | "sig" | "accesskey" | "sessionid"))
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, path::Path};

    use caudra_agent::permissions::{
        PermissionResource, PermissionResourceKind, PermissionResourceSelector,
        command_readings::{COMMAND_READINGS_ATTRIBUTE, RecordedReadings},
        executables::steps_of,
        pattern_recognition::{InvocationOutcome, ObservationProvenance},
    };
    use caudra_storage::permission_patterns::ArgumentRole;
    use test_case::test_case;

    use super::{
        BashContextAssumptions, BashContextIssue, BashOperatorKind, BashSpan, INLINE_SHELL,
        MAX_PATTERN_DIAGNOSTIC_DETAILS, PatternCommandOmission, PatternObligationKind,
        PatternOmissionReason, PatternSourceObligations, ScriptLanguage, ShellOpacity,
        analyze_pattern_calls, argument_roles, command_observation, parse_bash, shell_facts,
    };

    const INLINE_PYTHON: ShellOpacity = ShellOpacity::InlineScript {
        language: ScriptLanguage::Python,
    };
    const HISTORICAL_ROOT: &str = "/nonexistent/historical-project";
    const ANALYSIS_EXPECTED: &str = "analysis";
    const SERIALIZATION_EXPECTED: &str = "serialized diagnostics";
    const COMMAND_SPAN_EXPECTED: &str = "fixture command span";
    const STATIC_COMMAND: &str = "cargo check -p core";
    const PAYLOAD_COMMAND: &str = "python3 -c 'print(1)'";
    const INTERPRETER_SIBLING: &str = "cargo check && python3 -c 'print(1)'";
    const DIAGNOSTIC_OVERFLOW: usize = 3;
    const MANY_COMMANDS: usize = 300;
    /// More shells than a line parses, and fewer than were ever kept.
    const MANY_SHELLS: usize = 100;
    const CHAIN: usize = 1000;
    const STEPS_PER_WORD: usize = 8;
    /// Each word a command may hide reads a bounded number of words after it.
    const HIDDEN_STEPS_PER_WORD: usize = 64;

    fn assumptions() -> BashContextAssumptions {
        BashContextAssumptions {
            startup_preserves_cwd: true,
            no_aliases_functions_or_command_not_found_hook: true,
            no_traps: true,
            default_shell_options: true,
            standard_builtins: true,
            directory_variables_are_standard: true,
            cdpath_empty: true,
            lastpipe_disabled: true,
            logical_pwd_matches_initial: true,
        }
    }

    #[test_case(false; "historical_assumptions_unknown")]
    #[test_case(true; "historical_assumptions_explicit")]
    fn historical_context_is_explicit_and_never_native(declared: bool) {
        let root = Path::new(HISTORICAL_ROOT);
        let result = analyze_pattern_calls(
            "cd crate && cargo check -p core",
            root,
            root,
            if declared {
                assumptions()
            } else {
                BashContextAssumptions::default()
            },
        )
        .expect("analysis");
        assert_eq!(result.contexts.complete, declared);
        assert_eq!(result.requires_exact_source, !declared);
        assert_eq!(result.observations.len(), usize::from(declared));
        if declared {
            let observation = &result.observations[0];
            observation.validate().expect("valid observation");
            assert_eq!(
                observation.source.provenance,
                ObservationProvenance::Imported
            );
            assert_eq!(observation.source.outcome, InvocationOutcome::Unknown);
            assert_eq!(
                Path::new(&observation.context.effective_workdir),
                root.join("crate")
            );
        }
    }

    #[test_case("cargo check -p core", 1; "plain_static_argv")]
    #[test_case("cd left && cargo check -p core", 1; "success_singleton")]
    #[test_case("cd left || cargo check -p core", 1; "failure_singleton")]
    #[test_case("cd left; cargo check -p core", 0; "multiple_possible_workdirs")]
    #[test_case("cd left || cd right; cargo check -p core", 0; "branches_not_fake_observations")]
    #[test_case("cargo check -p core >out", 0; "file_redirect")]
    #[test_case("cargo check -p core 2>&1", 0; "descriptor_is_not_absent")]
    #[test_case("cargo check -p core 2>/dev/null", 0; "discard_is_not_absent")]
    #[test_case("MODE=debug cargo check -p core", 0; "environment_attribute")]
    #[test_case("cargo check -p $(echo core)", 0; "substitution")]
    #[test_case("cargo check -p '*'", 1; "quoted_literal")]
    #[test_case("cargo check -p *", 0; "unquoted_expansion")]
    #[test_case("cargo check -p core --token=redacted", 0; "secret_flag")]
    #[test_case("cargo check -p core --api-key redacted", 0; "secret_separate_value")]
    #[test_case("cargo check -p core -HAuthorization:redacted", 0; "attached_credential_flag")]
    #[test_case("cargo check -p core --value ghp_redacted", 0; "credential_format")]
    #[test_case("cargo check -p core --value 'Basic YWJjZA=='", 0; "basic_credential")]
    #[test_case("cargo check -p core --value '{\"key\":\"abcd\"}'", 0; "quoted_credential_key")]
    #[test_case("cargo check -p core --value https://user:pass@example.test", 0; "url_credentials")]
    #[test_case("cargo check -p core --value '-----BEGIN PRIVATE KEY-----'", 0; "private_key")]
    #[test_case("cargo check -p core --config 'build.rustc-wrapper=helper'", 0; "cargo_helper")]
    #[test_case("git -c alias.status=helper status", 0; "git_helper")]
    #[test_case("rg --pre helper needle", 0; "search_helper")]
    #[test_case("python3 -c 'print(1)'", 0; "interpreter_payload")]
    #[test_case("bash -c 'cargo check'", 0; "shell_payload")]
    #[test_case("./cargo check -p core", 0; "executable_script")]
    #[test_case("/usr/bin/cargo check -p core", 0; "unverified_executable_path")]
    #[test_case("custom-tool --value literal", 1; "generic_cli_execution_observation")]
    #[test_case("git push origin main", 1; "execution_is_not_read_only_certification")]
    #[test_case("cargo custom-operation --name literal", 1; "no_positive_operation_allowlist")]
    #[test_case("python3.13 --version", 0; "versioned_interpreter")]
    #[test_case("python3.exe --version", 0; "interpreter_executable_suffix")]
    #[test_case("node --version", 0; "known_javascript_interpreter")]
    #[test_case("perl -v", 0; "known_perl_interpreter")]
    #[test_case("awk 'BEGIN { print 1 }'", 0; "embedded_awk_language")]
    #[test_case("sed -n '1p' file", 0; "read_only_sed_is_still_a_language")]
    #[test_case("ssh host true", 0; "remote_shell_payload")]
    #[test_case("task.py --name alpha", 0; "bare_script_extension")]
    #[test_case("novelctl inspect -c body", 0; "code_flag")]
    #[test_case("novelctl inspect -ebody", 0; "attached_expression_flag")]
    #[test_case("novelctl inspect -f code", 0; "script_file_flag")]
    #[test_case("novelctl inspect -xc body", 0; "clustered_code_flag")]
    #[test_case("novelctl inspect --eval=body", 0; "long_eval_flag")]
    #[test_case("novelctl inspect --script body", 0; "long_script_flag")]
    #[test_case("novelctl inspect --command body", 0; "long_command_flag")]
    #[test_case("novelctl inspect --config settings", 0; "configuration_flag")]
    #[test_case("novelctl inspect --conf settings", 0; "abbreviated_configuration_flag")]
    #[test_case("novelctl inspect @arguments.rsp", 0; "response_file")]
    #[test_case("novelctl inspect --name 'opaque language text'", 1; "unknown_callee_language_is_not_claimed_safe")]
    #[test_case("printf -v CDPATH /elsewhere; cargo check", 0; "shell_state")]
    fn observations_require_static_effect_absent_nonsensitive_facts(source: &str, count: usize) {
        let root = Path::new(HISTORICAL_ROOT);
        let result =
            analyze_pattern_calls(source, root, root, assumptions()).expect(ANALYSIS_EXPECTED);
        assert_eq!(result.observations.len(), count);
        let program = parse_bash(source).expect(ANALYSIS_EXPECTED);
        let contexts = program.command_contexts_with_assumptions(root, assumptions());
        let facts = shell_facts(&program, &contexts);
        let native_count = facts
            .commands
            .iter()
            .filter(|_| !facts.opaque)
            .filter_map(|command| {
                command_observation(&program, command, root, root, ObservationProvenance::Native)
            })
            .count();
        assert_eq!(native_count, count);
        assert_eq!(result.diagnostics.observed_command_count, count);
        assert_eq!(
            result.diagnostics.represented_command_count,
            count + result.diagnostics.omission_counts.values().sum::<usize>()
        );
    }

    fn obligation_count(
        obligations: &PatternSourceObligations,
        kind: PatternObligationKind,
    ) -> usize {
        obligations
            .counts
            .iter()
            .find(|entry| entry.kind == kind)
            .map_or(0, |entry| entry.count)
    }

    #[test_case("'cargo' check -p core", PatternOmissionReason::ExecutableIdentity, false; "quoted_executable")]
    #[test_case("/usr/bin/cargo check -p core", PatternOmissionReason::ExecutableIdentity, false; "absolute_executable")]
    #[test_case("./cargo check -p core", PatternOmissionReason::ExecutableIdentity, false; "relative_executable")]
    #[test_case("rg -n authentication source", PatternOmissionReason::SensitiveArguments, false; "sensitive_search_term")]
    #[test_case("cargo check --token=redacted", PatternOmissionReason::SensitiveArguments, false; "sensitive_argument")]
    #[test_case("git -C /fixture status", PatternOmissionReason::PotentialPayloadArgument, false; "conservative_payload_flag")]
    #[test_case("rg -i -e fixture source", PatternOmissionReason::PotentialPayloadArgument, false; "search_expression")]
    #[test_case(PAYLOAD_COMMAND, PatternOmissionReason::InterpretedExecutable, false; "interpreter")]
    #[test_case("cargo check -p core 2>/dev/null", PatternOmissionReason::ShellRedirects, false; "null_redirect")]
    #[test_case("cargo check -p core >out", PatternOmissionReason::ShellRedirects, true; "file_redirect")]
    #[test_case("cargo check -p core 2>&1", PatternOmissionReason::ShellRedirects, false; "descriptor_redirect")]
    #[test_case("MODE=debug cargo check -p core", PatternOmissionReason::ShellAssignments, true; "assignment")]
    #[test_case("cargo check -p *", PatternOmissionReason::NonStaticArguments, true; "expansion")]
    #[test_case("ls -la src/*", PatternOmissionReason::NonStaticArguments, false; "a_reviewable_glob_is_still_not_learned")]
    #[test_case("bash -c 'cargo check'", PatternOmissionReason::OpaqueWrapper, true; "opaque_wrapper")]
    #[test_case("''", PatternOmissionReason::UnrepresentableScope, true; "missing_scope")]
    fn omissions_identify_single_command_rejections(
        source: &str,
        reason: PatternOmissionReason,
        requires_exact_source: bool,
    ) {
        let root = Path::new(HISTORICAL_ROOT);
        let result =
            analyze_pattern_calls(source, root, root, assumptions()).expect(ANALYSIS_EXPECTED);
        assert!(result.observations.is_empty());
        assert_eq!(result.requires_exact_source, requires_exact_source);
        let diagnostics = result.diagnostics;
        assert_eq!(diagnostics.represented_command_count, 1);
        assert_eq!(diagnostics.observed_command_count, 0);
        assert_eq!(
            diagnostics.omissions,
            vec![PatternCommandOmission {
                span: BashSpan {
                    start: 0,
                    end: source.len(),
                },
                reason: reason.clone(),
            }]
        );
        assert_eq!(
            diagnostics.omission_counts,
            BTreeMap::from([(reason.clone(), 1)])
        );
        assert_eq!(diagnostics.omissions_truncated, 0);
        if reason == PatternOmissionReason::ShellRedirects {
            assert_eq!(
                obligation_count(&diagnostics.obligations, PatternObligationKind::Redirect),
                1
            );
        }
        if reason == PatternOmissionReason::ShellAssignments {
            assert_eq!(
                obligation_count(&diagnostics.obligations, PatternObligationKind::Assignment),
                1
            );
        }
    }

    #[test_case("cargo check -p core && python3 -c 'print(1)'", 1, false, vec![(PAYLOAD_COMMAND, PatternOmissionReason::InterpretedExecutable)]; "payload_sibling")]
    #[test_case("cd left || cd right; cargo check -p core", 0, false, vec![("cd left", PatternOmissionReason::InterpretedExecutable), ("cd right", PatternOmissionReason::InterpretedExecutable), (STATIC_COMMAND, PatternOmissionReason::AmbiguousWorkdir)]; "ambiguous_cwd")]
    #[test_case("cargo check -p core; git status >out", 0, true, vec![(STATIC_COMMAND, PatternOmissionReason::ExactSourceRequired), ("git status >out", PatternOmissionReason::ShellRedirects)]; "opaque_sibling_suppresses_observations")]
    fn omitted_scopes_are_not_hidden_by_returned_observations(
        source: &str,
        observed: usize,
        requires_exact_source: bool,
        omissions: Vec<(&str, PatternOmissionReason)>,
    ) {
        let root = Path::new(HISTORICAL_ROOT);
        let result =
            analyze_pattern_calls(source, root, root, assumptions()).expect(ANALYSIS_EXPECTED);
        assert_eq!(result.observations.len(), observed);
        assert_eq!(result.requires_exact_source, requires_exact_source);
        let diagnostics = result.diagnostics;
        assert_eq!(diagnostics.observed_command_count, observed);
        assert_eq!(
            diagnostics.represented_command_count,
            observed + omissions.len()
        );
        let omissions: Vec<_> = omissions
            .into_iter()
            .map(|(command, reason)| {
                let start = source.find(command).expect(COMMAND_SPAN_EXPECTED);
                PatternCommandOmission {
                    span: BashSpan {
                        start,
                        end: start + command.len(),
                    },
                    reason,
                }
            })
            .collect();
        assert_eq!(diagnostics.omissions, omissions);
    }

    #[test_case(STATIC_COMMAND, 1, PatternObligationKind::ProgramEffectsNotAssessed; "plain_command_still_has_unassessed_program_effects")]
    #[test_case("cargo check -p core &", 1, PatternObligationKind::Operator(BashOperatorKind::Background); "background")]
    #[test_case("cargo check -p core && git status", 2, PatternObligationKind::Operator(BashOperatorKind::And); "conditional")]
    #[test_case("cargo check -p core; git status", 2, PatternObligationKind::Operator(BashOperatorKind::Semicolon); "sequence")]
    #[test_case("cargo check -p core\ngit status", 2, PatternObligationKind::Operator(BashOperatorKind::Newline); "newline_sequence")]
    #[test_case("cargo check -p core | head -n 1", 2, PatternObligationKind::Operator(BashOperatorKind::Pipe); "pipeline")]
    #[test_case("(cargo check -p core)", 1, PatternObligationKind::Operator(BashOperatorKind::OpenSubshell); "subshell")]
    #[test_case("{ cargo check -p core; }", 1, PatternObligationKind::Operator(BashOperatorKind::OpenBrace); "brace_group")]
    fn observing_every_represented_command_does_not_discharge_source_obligations(
        source: &str,
        observed: usize,
        kind: PatternObligationKind,
    ) {
        let root = Path::new(HISTORICAL_ROOT);
        let result =
            analyze_pattern_calls(source, root, root, assumptions()).expect(ANALYSIS_EXPECTED);
        assert!(!result.requires_exact_source);
        assert_eq!(result.observations.len(), observed);
        assert_eq!(result.diagnostics.represented_command_count, observed);
        assert!(result.diagnostics.omissions.is_empty());
        let obligations = result.diagnostics.obligations;
        assert!(obligations.source_coverage_complete);
        assert!(obligations.context_complete);
        assert_eq!(obligation_count(&obligations, kind.clone()), 1);
        assert!(obligations.details.iter().any(|detail| detail.kind == kind));
        assert_eq!(
            obligation_count(
                &obligations,
                PatternObligationKind::ProgramEffectsNotAssessed
            ),
            1
        );
    }

    #[test_case(false; "undeclared_assumptions")]
    #[test_case(true; "declared_assumptions")]
    fn unknown_context_is_reported_without_exporting_paths(declared: bool) {
        let root = Path::new(HISTORICAL_ROOT);
        let result = analyze_pattern_calls(
            STATIC_COMMAND,
            root,
            root,
            if declared {
                assumptions()
            } else {
                BashContextAssumptions::default()
            },
        )
        .expect(ANALYSIS_EXPECTED);
        assert_eq!(result.requires_exact_source, !declared);
        assert_eq!(result.diagnostics.represented_command_count, 1);
        assert_eq!(
            result.diagnostics.observed_command_count,
            usize::from(declared)
        );
        assert_eq!(result.diagnostics.obligations.context_complete, declared);
        assert_eq!(
            result
                .diagnostics
                .omission_counts
                .get(&PatternOmissionReason::UnknownContext)
                .copied()
                .unwrap_or_default(),
            usize::from(!declared)
        );
        assert_eq!(
            obligation_count(
                &result.diagnostics.obligations,
                PatternObligationKind::Context(BashContextIssue::UndeclaredShellAssumptions)
            ),
            usize::from(!declared)
        );
        let serialized = serde_json::to_string(&result.diagnostics).expect(SERIALIZATION_EXPECTED);
        assert!(!serialized.contains(HISTORICAL_ROOT));
    }

    #[test]
    fn incomplete_ir_counts_are_not_whole_source_coverage() {
        let root = Path::new(HISTORICAL_ROOT);
        let result =
            analyze_pattern_calls("cargo check -p $(echo core)", root, root, assumptions())
                .expect(ANALYSIS_EXPECTED);
        assert!(result.requires_exact_source);
        assert!(result.observations.is_empty());
        assert_eq!(result.diagnostics.represented_command_count, 0);
        assert!(result.diagnostics.omissions.is_empty());
        let obligations = result.diagnostics.obligations;
        assert!(!obligations.source_coverage_complete);
        assert!(obligation_count(&obligations, PatternObligationKind::UnsupportedSyntax) > 0);
        assert!(obligation_count(&obligations, PatternObligationKind::UnknownSource) > 0);
        assert_eq!(
            obligation_count(&obligations, PatternObligationKind::Payload),
            0
        );
    }

    /// A heredoc lowers to a command with its text attached, so the source is
    /// covered, yet no rule's argv sees that text, so it is never learned.
    #[test_case("python3 - <<'PY'\nprint(1)\nPY\n"; "interpreter_code")]
    #[test_case("python3 <<'PY'\nprint(1)\nPY\n"; "interpreter_code_without_an_operand")]
    #[test_case("cat <<'EOF'\nnotes\nEOF\n"; "data")]
    fn heredoc_commands_are_covered_but_never_learned(source: &str) {
        let root = Path::new(HISTORICAL_ROOT);
        let result =
            analyze_pattern_calls(source, root, root, assumptions()).expect(ANALYSIS_EXPECTED);
        assert!(result.requires_exact_source);
        assert!(result.observations.is_empty());
        assert_eq!(result.diagnostics.represented_command_count, 1);
        let obligations = result.diagnostics.obligations;
        assert!(obligations.source_coverage_complete);
        assert!(obligation_count(&obligations, PatternObligationKind::Payload) > 0);
        assert_eq!(
            obligation_count(&obligations, PatternObligationKind::UnknownSource),
            0
        );
    }

    #[test_case("cargo check -p alpha && python3 -c 'print(\"alpha\")'", "cargo check -p bravo && python3 -c 'print(\"bravo\")'"; "payload_and_observed_arguments")]
    #[test_case("rg -n authentication_alpha fixture_alpha", "rg -n authentication_bravo fixture_bravo"; "sensitive_arguments")]
    #[test_case("/private/alpha/cargo check", "/private/bravo/cargo check"; "executable_paths")]
    #[test_case("cargo check >alpha", "cargo check >bravo"; "redirect_targets")]
    #[test_case("python3 - <<'ALPHA'\nprint('alpha')\nALPHA\n", "python3 - <<'BRAVO'\nprint('bravo')\nBRAVO\n"; "heredoc_payload")]
    fn diagnostic_serialization_contains_no_source_literals(first: &str, second: &str) {
        let first_root = Path::new("/private/alpha");
        let second_root = Path::new("/private/bravo");
        let first = analyze_pattern_calls(first, first_root, first_root, assumptions())
            .expect(ANALYSIS_EXPECTED);
        let second = analyze_pattern_calls(second, second_root, second_root, assumptions())
            .expect(ANALYSIS_EXPECTED);
        let first = serde_json::to_string(&first.diagnostics).expect(SERIALIZATION_EXPECTED);
        let second = serde_json::to_string(&second.diagnostics).expect(SERIALIZATION_EXPECTED);
        assert_eq!(first, second);
        assert!(!first.contains("alpha"));
        assert!(!second.contains("bravo"));
    }

    #[test_case(MAX_PATTERN_DIAGNOSTIC_DETAILS + DIAGNOSTIC_OVERFLOW)]
    fn bounded_details_retain_exact_omission_and_obligation_counts(command_count: usize) {
        let source = format!("{} &", vec![PAYLOAD_COMMAND; command_count].join("; "));
        let root = Path::new(HISTORICAL_ROOT);
        let result =
            analyze_pattern_calls(&source, root, root, assumptions()).expect(ANALYSIS_EXPECTED);
        assert!(!result.requires_exact_source);
        let diagnostics = result.diagnostics;
        assert_eq!(diagnostics.represented_command_count, command_count);
        assert_eq!(diagnostics.observed_command_count, 0);
        assert_eq!(diagnostics.omissions.len(), MAX_PATTERN_DIAGNOSTIC_DETAILS);
        assert_eq!(diagnostics.omissions_truncated, DIAGNOSTIC_OVERFLOW);
        assert_eq!(
            diagnostics.omission_counts,
            BTreeMap::from([(PatternOmissionReason::InterpretedExecutable, command_count)])
        );
        let obligations = diagnostics.obligations;
        assert_eq!(obligations.details.len(), MAX_PATTERN_DIAGNOSTIC_DETAILS);
        assert!(obligations.details_truncated > 0);
        assert_eq!(
            obligations
                .counts
                .iter()
                .map(|entry| entry.count)
                .sum::<usize>(),
            obligations.details.len() + obligations.details_truncated
        );
        assert_eq!(
            obligation_count(
                &obligations,
                PatternObligationKind::Operator(BashOperatorKind::Semicolon)
            ),
            command_count - 1
        );
        assert_eq!(
            obligation_count(
                &obligations,
                PatternObligationKind::Operator(BashOperatorKind::Background)
            ),
            1
        );
    }

    #[test_case(&["cargo", "check", "-p", "core"], vec![ArgumentRole::Executable, ArgumentRole::Operation, ArgumentRole::Flag, ArgumentRole::Unknown]; "cargo_package_is_not_guessed")]
    #[test_case(&["git", "branch", "topic"], vec![ArgumentRole::Executable, ArgumentRole::Operation, ArgumentRole::Operation]; "leading_positions_are_fixed")]
    #[test_case(&["cargo", "test", "--", "--option"], vec![ArgumentRole::Executable, ArgumentRole::Operation, ArgumentRole::OptionTerminator, ArgumentRole::Unknown]; "terminator_does_not_prove_cli_data_semantics")]
    #[test_case(&["tool", "", "value"], vec![ArgumentRole::Executable, ArgumentRole::Unknown, ArgumentRole::Unknown]; "empty_argument_is_not_an_operation")]
    fn roles_pin_operations_and_flags_without_guessing_data(
        argv: &[&str],
        roles: Vec<ArgumentRole>,
    ) {
        assert_eq!(argument_roles(argv), roles);
    }

    #[test_case(STATIC_COMMAND, None; "a_reviewable_command")]
    #[test_case("command -v rg", None; "a_command_lookup")]
    #[test_case("type -t rg", None; "a_type_lookup")]
    #[test_case("git status > status.txt", Some(ShellOpacity::Redirect); "a_file_redirect")]
    #[test_case("cat $HOME/notes", Some(ShellOpacity::Dynamic); "an_expansion")]
    #[test_case("ls src/*", None; "a_safe_glob")]
    #[test_case("ls *.rs", Some(ShellOpacity::Dynamic); "a_glob_led_by_a_wildcard")]
    #[test_case("ls ~/x*", Some(ShellOpacity::Dynamic); "a_glob_under_the_home_directory")]
    #[test_case("ls {a,b}/*", Some(ShellOpacity::Dynamic); "a_glob_under_a_brace")]
    #[test_case("MODE=debug cargo check", Some(ShellOpacity::Dynamic); "an_assignment")]
    #[test_case("cd - && ls", Some(ShellOpacity::Dynamic); "a_computed_directory")]
    #[test_case("git status > status.txt; MODE=debug cargo check", Some(ShellOpacity::Dynamic); "dynamic_outranks_redirect")]
    #[test_case("env cargo test", Some(ShellOpacity::Wrapper); "an_environment_wrapper")]
    #[test_case("command git status", Some(ShellOpacity::Wrapper); "a_command_wrapper")]
    #[test_case("bash scripts/build.sh", Some(ShellOpacity::Wrapper); "a_shell_running_a_file")]
    #[test_case("xargs rm < files.txt", Some(ShellOpacity::Wrapper); "wrapper_outranks_redirect")]
    #[test_case(PAYLOAD_COMMAND, Some(INLINE_PYTHON); "interpreter_code")]
    #[test_case("node -e '1'", Some(ShellOpacity::InlineScript { language: ScriptLanguage::JavaScript }); "javascript_code")]
    #[test_case(INTERPRETER_SIBLING, Some(INLINE_PYTHON); "interpreter_code_beside_a_command")]
    #[test_case("python3 -c 'x' > out", Some(INLINE_PYTHON); "inline_script_outranks_redirect")]
    #[test_case("perl -ne 'print' notes.txt > out.txt", Some(ShellOpacity::InlineScript { language: ScriptLanguage::Perl }); "clustered_interpreter_code")]
    #[test_case("env python3 -c 'print(1)'", Some(INLINE_PYTHON); "wrapped_interpreter_code")]
    #[test_case("bash -c 'cargo test'", Some(INLINE_SHELL); "shell_code")]
    #[test_case("bash -o pipefail -c 'cargo test | tee log'", Some(INLINE_SHELL); "shell_code_after_an_option_value")]
    #[test_case("bash -c \"bash -c 'ls'\"", Some(INLINE_SHELL); "shell_code_two_shells_deep")]
    #[test_case("eval cargo test", Some(ShellOpacity::Indirect); "eval")]
    #[test_case("source env.sh", Some(ShellOpacity::Indirect); "source")]
    #[test_case(". ./env.sh", Some(ShellOpacity::Indirect); "dot")]
    #[test_case("command eval ls", Some(ShellOpacity::Indirect); "wrapped_eval")]
    #[test_case("bash -c 'cargo test'; eval ls", Some(ShellOpacity::Indirect); "indirect_outranks_inline_script")]
    #[test_case("sudo apt install jq", Some(ShellOpacity::Privilege); "sudo")]
    #[test_case("doas reboot", Some(ShellOpacity::Privilege); "doas")]
    #[test_case("su -c ls", Some(ShellOpacity::Privilege); "su")]
    #[test_case("env sudo ls", Some(ShellOpacity::Privilege); "wrapped_sudo")]
    #[test_case("xargs -n 1 sudo rm", Some(ShellOpacity::Privilege); "sudo_past_an_option_value")]
    #[test_case("bash -c 'sudo ls'", Some(ShellOpacity::Privilege); "sudo_in_shell_code")]
    #[test_case("bash -c \"bash -c 'sudo ls'\"", Some(ShellOpacity::Privilege); "sudo_two_shells_deep")]
    #[test_case("eval ls; sudo ls", Some(ShellOpacity::Privilege); "privilege_outranks_indirect")]
    #[test_case("cargo check &&", Some(ShellOpacity::Unparsed); "a_syntax_error")]
    #[test_case("$EDITOR notes.md", Some(ShellOpacity::Unparsed); "a_dynamic_executable")]
    #[test_case("env $TOOL --version", Some(ShellOpacity::Unparsed); "a_dynamic_wrapped_word")]
    #[test_case("cargo build && cargo test 2>&1", None; "a_list_redirect_to_a_descriptor")]
    #[test_case("cat <<'EOF'\nnotes\nEOF\n", Some(ShellOpacity::Redirect); "heredoc_data")]
    #[test_case("psql app <<< 'drop table users'", Some(ShellOpacity::Redirect); "here_string_data")]
    #[test_case("cat <<EOF\n$HOME\nEOF\n", Some(ShellOpacity::Dynamic); "heredoc_data_with_expansions")]
    #[test_case("cat > notes.md <<'EOF'\nnotes\nEOF\n", Some(ShellOpacity::Redirect); "heredoc_data_written_to_a_file")]
    #[test_case("python3 - <<'PY'\nprint(1)\nPY\n", Some(INLINE_PYTHON); "heredoc_interpreter_code")]
    #[test_case("python3 <<< 'print(1)'", Some(INLINE_PYTHON); "here_string_interpreter_code")]
    #[test_case("bash <<'SH'\ncargo test\nSH\n", Some(INLINE_SHELL); "heredoc_shell_code")]
    #[test_case("if test -f Cargo.toml; then cargo check; fi", Some(ShellOpacity::ControlFlow); "a_conditional")]
    #[test_case("for f in a b; do wc -l $f; done", Some(ShellOpacity::Dynamic); "a_loop_over_an_expansion")]
    #[test_case("echo $(date)", Some(ShellOpacity::Dynamic); "a_substitution")]
    #[test_case("cat <<EOF\n$(date)\nEOF\n", Some(ShellOpacity::Dynamic); "a_substitution_in_a_heredoc")]
    #[test_case("for f in a; do eval ls; done", Some(ShellOpacity::Indirect); "eval_in_a_loop")]
    #[test_case("for f in a b; do sudo rm $f; done", Some(ShellOpacity::Privilege); "sudo_in_a_loop")]
    #[test_case("echo $(sudo cat /etc/shadow)", Some(ShellOpacity::Privilege); "sudo_in_a_substitution")]
    #[test_case("bash <<'SH'\nsudo ls\nSH\n", Some(ShellOpacity::Privilege); "sudo_in_heredoc_shell_code")]
    #[test_case("if true; then $EDITOR notes.md; fi", Some(ShellOpacity::Unparsed); "a_dynamic_executable_in_a_conditional")]
    #[test_case("[[ -f notes.md ]] && cat notes.md", Some(ShellOpacity::Unparsed); "a_construct_outside_the_screenable_ones")]
    #[test_case("cat <<EOF\n`id`\nEOF\n", Some(ShellOpacity::Unparsed); "backticks_in_a_heredoc")]
    #[test_case("bash <<SH\n$SCRIPT\nSH\n", Some(ShellOpacity::Unparsed); "heredoc_shell_code_that_is_not_literal")]
    #[test_case("bash -c \"$SCRIPT\"", Some(ShellOpacity::Unparsed); "shell_code_that_is_not_literal")]
    #[test_case("bash -c 'if true; then ls; fi'", Some(ShellOpacity::Unparsed); "shell_code_that_does_not_lower")]
    #[test_case("bash -c \"bash -c 'bash -c ls'\"", Some(ShellOpacity::Unparsed); "shell_code_three_shells_deep")]
    #[test_case("sudo ls; $EDITOR notes.md", Some(ShellOpacity::Unparsed); "unparsed_outranks_privilege")]
    #[test_case("unset FOO BAR; cargo check", None; "clearing_variables")]
    #[test_case("set -euo pipefail; cargo test", None; "options_that_only_stop_the_line")]
    #[test_case("export -p", None; "printing_exported_variables")]
    #[test_case("declare -p HOME", None; "printing_a_variable")]
    #[test_case("unset PATH; make", Some(ShellOpacity::Dynamic); "clearing_the_command_search_path")]
    #[test_case("unset FOO IFS; make", Some(ShellOpacity::Dynamic); "clearing_the_word_separators")]
    #[test_case("unset BASH_ENV", Some(ShellOpacity::Dynamic); "clearing_the_startup_file")]
    #[test_case("unset -f f", Some(ShellOpacity::Dynamic); "clearing_a_function")]
    #[test_case("export A=1; make", Some(ShellOpacity::Dynamic); "exporting_a_variable")]
    #[test_case("export PATH=\"$PATH:/opt/bin\"; make", Some(ShellOpacity::Dynamic); "extending_the_search_path")]
    #[test_case("declare -i n=1", Some(ShellOpacity::Unparsed); "declaring_an_integer")]
    #[test_case("readonly A", Some(ShellOpacity::Dynamic); "a_readonly_variable")]
    #[test_case("local x=1", Some(ShellOpacity::Dynamic); "a_local_variable")]
    #[test_case("set -k; make", Some(ShellOpacity::Dynamic); "an_option_that_moves_assignments")]
    #[test_case("set -- x", Some(ShellOpacity::Dynamic); "positional_parameters")]
    #[test_case("for f in a; do unset X; done", Some(ShellOpacity::ControlFlow); "clearing_a_variable_in_a_loop")]
    #[test_case("unset 'a[$(id)]'", Some(ShellOpacity::Unparsed); "a_subscript_in_an_unset_name")]
    #[test_case("declare 'a[$(id)]=1'", Some(ShellOpacity::Unparsed); "a_subscript_in_a_declared_name")]
    #[test_case("unset \"$name\"", Some(ShellOpacity::Unparsed); "an_unset_name_built_at_run_time")]
    #[test_case("export \"$assignment\"", Some(ShellOpacity::Unparsed); "a_declaration_built_at_run_time")]
    #[test_case("for f in a; do unset 'a[$(id)]'; done", Some(ShellOpacity::Unparsed); "a_subscript_in_a_loop")]
    #[test_case("let n=1", Some(ShellOpacity::Unparsed); "let")]
    #[test_case("read -r 'a[$(id)]'", Some(ShellOpacity::Unparsed); "read_into_a_subscript")]
    #[test_case("printf -v 'a[$(id)]' x", Some(ShellOpacity::Unparsed); "printf_into_a_subscript")]
    #[test_case("test -v 'a[$(id)]'", Some(ShellOpacity::Unparsed); "testing_a_subscript")]
    #[test_case("wait -p 'a[$(id)]'", Some(ShellOpacity::Unparsed); "waiting_into_a_subscript")]
    #[test_case("mapfile -C callback lines", Some(ShellOpacity::Unparsed); "a_mapfile_callback")]
    #[test_case("compgen -W '$(id)' x", Some(ShellOpacity::Unparsed); "compgen_words")]
    #[test_case("bash -c 'let n=1'", Some(ShellOpacity::Unparsed); "an_evaluating_builtin_in_shell_code")]
    #[test_case("bash -c \"unset 'a[1]'\"", Some(ShellOpacity::Unparsed); "a_subscript_in_shell_code")]
    #[test_case("test -f notes.md", None; "a_file_test")]
    #[test_case("printf '%s' notes", None; "printing")]
    #[test_case("timeout 60 cargo test", None; "a_runner")]
    #[test_case("nice -n 5 nohup cargo test", None; "nested_runners")]
    #[test_case("nohup sudo ls", Some(ShellOpacity::Privilege); "privilege_behind_a_runner")]
    #[test_case("timeout 5 bash -c 'eval x'", Some(ShellOpacity::Indirect); "shell_code_behind_a_runner")]
    #[test_case("runuser -u nobody ls", Some(ShellOpacity::Privilege); "runuser")]
    #[test_case("flock build.lock -c make", Some(ShellOpacity::Wrapper); "a_runner_given_a_shell_string")]
    #[test_case("timeout $LIMIT cargo test", Some(ShellOpacity::Wrapper); "a_runner_operand_that_may_split")]
    #[test_case("timeout \"$LIMIT\" cargo test", Some(ShellOpacity::Dynamic); "a_runner_operand_built_at_run_time")]
    #[test_case("nice -n 1* cargo test", Some(ShellOpacity::Wrapper); "a_runner_value_that_may_glob")]
    #[test_case("timeout $LIMIT sudo ls", Some(ShellOpacity::Privilege); "privilege_past_a_runner_operand_that_may_split")]
    #[test_case("flock build.lock make", Some(ShellOpacity::Wrapper); "flock")]
    #[test_case("setsid -f make", Some(ShellOpacity::Wrapper); "setsid")]
    #[test_case("builtin let '1+1'", Some(ShellOpacity::Unparsed); "let_behind_builtin")]
    #[test_case("command printf -v 'a[$(id)]' x", Some(ShellOpacity::Unparsed); "printf_behind_command")]
    #[test_case("builtin declare 'a[$(id)]=1'", Some(ShellOpacity::Unparsed); "a_subscript_behind_builtin")]
    #[test_case("printf \"$format\" x", Some(ShellOpacity::Unparsed); "printf_with_a_format_built_at_run_time")]
    #[test_case("find . -exec rm {} +", Some(ShellOpacity::Wrapper); "find_exec_batch")]
    #[test_case("[ -f notes.md ]", None; "a_bracket_test")]
    #[test_case("for f in a; do printf '%s' \"$f\"; done", Some(ShellOpacity::Dynamic); "printing_in_a_loop")]
    #[test_case("watch ls", Some(ShellOpacity::Wrapper); "a_runner_that_hides_its_command")]
    #[test_case("watch sudo ls", Some(ShellOpacity::Privilege); "privilege_behind_a_hiding_runner")]
    #[test_case("find . -exec rm x ';'", Some(ShellOpacity::Wrapper); "find_exec")]
    #[test_case("find . -name x", None; "find_name")]
    #[test_case("rg --pre cat x", Some(ShellOpacity::Wrapper); "rg_pre")]
    #[test_case("fd -X rm", Some(ShellOpacity::Wrapper); "fd_exec_batch")]
    #[test_case("sort --compress=sh notes", Some(ShellOpacity::Wrapper); "an_abbreviated_compress_program")]
    #[test_case("git -c core.pager=sh log", Some(ShellOpacity::Wrapper); "git_config")]
    #[test_case("git -C . log", None; "a_git_directory")]
    #[test_case("if [ -v 'a[$(id)]' ]; then :; fi", Some(ShellOpacity::Unparsed); "a_bracket_test_in_a_region_that_evaluates_a_subscript")]
    fn opacity_takes_the_most_severe_cause(source: &str, expected: Option<ShellOpacity>) {
        let program = parse_bash(source).expect(ANALYSIS_EXPECTED);
        let contexts =
            program.command_contexts_with_assumptions(Path::new(HISTORICAL_ROOT), assumptions());
        assert_eq!(shell_facts(&program, &contexts).opacity, expected);
    }

    /// Each word a hiding runner passes on is read once, so a chain of them
    /// costs time in proportion to its length rather than doubling with each.
    #[test]
    fn a_chain_of_hiding_runners_is_read_in_linear_time() {
        const REPEATS: usize = 200;
        let source = format!("{}sudo ls", "watch strace ".repeat(REPEATS));
        let program = parse_bash(&source).expect(ANALYSIS_EXPECTED);
        let contexts =
            program.command_contexts_with_assumptions(Path::new(HISTORICAL_ROOT), assumptions());
        assert_eq!(
            shell_facts(&program, &contexts).opacity,
            Some(ShellOpacity::Privilege)
        );
    }

    fn line_readings(source: &str) -> PermissionResource {
        let program = parse_bash(source).expect(ANALYSIS_EXPECTED);
        let contexts =
            program.command_contexts_with_assumptions(Path::new(HISTORICAL_ROOT), assumptions());
        PermissionResource {
            kind: PermissionResourceKind::Command,
            value: source.to_owned(),
            access: None,
            protected: false,
            requires_prompt: false,
            attributes: shell_facts(&program, &contexts)
                .readings
                .attribute()
                .map(|readings| (COMMAND_READINGS_ATTRIBUTE.to_owned(), readings))
                .into_iter()
                .collect(),
        }
    }

    /// A bracket test inside a loop or a branch is one of the commands the
    /// line runs.
    #[test_case("if [ -f note ]; then :; fi"; "a_branch")]
    #[test_case("while [ -f note ]; do :; done"; "a_loop")]
    fn a_bracket_test_in_a_region_is_read(source: &str) {
        let resource = line_readings(source);
        assert!(RecordedReadings::of(&resource).restrained_by(
            &PermissionResourceSelector::Prefix {
                value: "[ -f".into()
            }
        ));
    }

    /// However many commands shell code runs, one that Caudra's own asks name
    /// stays among them.
    #[test]
    fn a_builtin_ask_survives_many_nested_commands() {
        let echoes: Vec<_> = (0..MANY_COMMANDS)
            .map(|number| format!("echo {number}"))
            .collect();
        let resource = line_readings(&format!("bash -c '{}; curl --version'", echoes.join("; ")));
        assert!(RecordedReadings::of(&resource).certainly_match("curl *"));
    }

    /// Past a bound on how much shell code a line parses, the rest could run
    /// anything.
    #[test]
    fn shell_code_past_the_parse_bound_could_run_anything() {
        let shells: Vec<_> = (0..MANY_SHELLS)
            .map(|number| format!("bash -c 'echo {number}'"))
            .collect();
        let resource = line_readings(&shells.join("; "));
        assert!(RecordedReadings::of(&resource).restrained_by(
            &PermissionResourceSelector::CommandPattern {
                pattern: "rm *".into()
            }
        ));
    }

    /// Each shell a hiding runner may start reads its options once, so a chain
    /// of them costs its length.
    #[test]
    fn a_chain_of_hidden_shells_costs_its_length() {
        let source = format!("sudo {}-c true", "bash -o ".repeat(CHAIN));
        let steps = steps_of(|| {
            line_readings(&source);
        });
        assert!(steps <= STEPS_PER_WORD * CHAIN, "{steps} steps");
    }

    /// However many runners or remote shells after `sudo` read options that
    /// take the next one's name, the line costs its length.
    #[test_case(" env -u"; "env_unsetting_env")]
    #[test_case(" flock -w"; "flock_waiting")]
    #[test_case(" ssh -p"; "ssh_ports_named_ssh")]
    #[test_case(" nsenter -t"; "nsenter_targets_named_nsenter")]
    #[test_case(" sudo -u"; "sudo_users_named_sudo")]
    #[test_case(" parallel -j"; "parallel_jobs_named_parallel")]
    #[test_case(" zsh -o"; "zsh_options_named_zsh")]
    #[test_case(" systemd-run -p"; "systemd_properties_named_systemd_run")]
    fn a_line_of_hidden_runners_costs_its_length(repeated: &str) {
        let source = format!("sudo{} true", repeated.repeat(CHAIN));
        let words = source.split(' ').count();
        let steps = steps_of(|| {
            line_readings(&source);
        });
        assert!(steps <= HIDDEN_STEPS_PER_WORD * words, "{steps} steps");
    }

    /// However many words after `sudo` a shell's name ends, each read as that
    /// shell with every later word its option, the line costs its length.
    #[test_case("sudo echo", " -/dash"; "dash_paths_behind_echo")]
    #[test_case("sudo", " -/zsh"; "zsh_paths")]
    #[test_case("sudo", " +/zsh"; "zsh_paths_after_a_plus")]
    #[test_case("sudo", " --x/zsh"; "zsh_paths_after_two_dashes")]
    #[test_case("sudo", " -/pwsh"; "pwsh_paths")]
    #[test_case("sudo", " /cmd"; "cmd_paths")]
    fn a_line_of_hidden_shell_names_costs_its_length(start: &str, repeated: &str) {
        let source = format!("{start}{} true", repeated.repeat(CHAIN));
        let words = source.split(' ').count();
        let steps = steps_of(|| {
            line_readings(&source);
        });
        assert!(steps <= HIDDEN_STEPS_PER_WORD * words, "{steps} steps");
    }

    /// However many programs after `sudo` may read their commands from a
    /// pipe that feeds the line, it costs its length.
    #[test_case(" nsenter -t"; "nsenter_targets_named_nsenter")]
    #[test_case(" sudo -u"; "sudo_users_named_sudo")]
    #[test_case(" parallel -j"; "parallel_jobs_named_parallel")]
    fn a_fed_line_of_hidden_readers_costs_its_length(repeated: &str) {
        let source = format!("echo x | sudo{} true", repeated.repeat(CHAIN));
        let words = source.split(' ').count();
        let steps = steps_of(|| {
            line_readings(&source);
        });
        assert!(steps <= HIDDEN_STEPS_PER_WORD * words, "{steps} steps");
    }

    /// Every line here asks as a whole. Pattern learning still reads it command
    /// by command when interpreter code is all that hides, and not when anything
    /// else does, even a cause that the code outranks.
    #[test_case(PAYLOAD_COMMAND, false; "interpreter_code")]
    #[test_case("node -e '1'", false; "javascript_code")]
    #[test_case(INTERPRETER_SIBLING, false; "interpreter_code_beside_a_command")]
    #[test_case("python3 -c 'x' > out", true; "a_redirect_under_interpreter_code")]
    #[test_case("env python3 -c 'print(1)'", true; "wrapped_interpreter_code")]
    #[test_case("bash -c 'cargo test'", true; "shell_code")]
    #[test_case("python3 - <<'PY'\nprint(1)\nPY\n", true; "heredoc_interpreter_code")]
    #[test_case("bash <<'SH'\ncargo test\nSH\n", true; "heredoc_shell_code")]
    fn only_interpreter_code_leaves_the_commands_learnable(source: &str, opaque: bool) {
        let program = parse_bash(source).expect(ANALYSIS_EXPECTED);
        let contexts =
            program.command_contexts_with_assumptions(Path::new(HISTORICAL_ROOT), assumptions());
        let facts = shell_facts(&program, &contexts);
        assert!(facts.opacity.is_some());
        assert_eq!(facts.opaque, opaque);
    }

    #[test]
    fn globs_align_with_the_scope_arguments() {
        let program = parse_bash("ls -la src/* notes.md").expect(ANALYSIS_EXPECTED);
        let contexts =
            program.command_contexts_with_assumptions(Path::new(HISTORICAL_ROOT), assumptions());

        assert_eq!(
            shell_facts(&program, &contexts).commands[0].globs,
            [None, Some("src/*"), None]
        );
    }

    #[test_case(Path::new(HISTORICAL_ROOT), BashContextAssumptions::default(); "undeclared_assumptions")]
    #[test_case(Path::new("relative"), assumptions(); "relative_initial_cwd")]
    fn an_incomplete_command_context_is_unparsed(
        initial_cwd: &Path,
        declared: BashContextAssumptions,
    ) {
        let program = parse_bash(STATIC_COMMAND).expect(ANALYSIS_EXPECTED);
        let contexts = program.command_contexts_with_assumptions(initial_cwd, declared);
        assert_eq!(
            shell_facts(&program, &contexts).opacity,
            Some(ShellOpacity::Unparsed)
        );
    }
}
