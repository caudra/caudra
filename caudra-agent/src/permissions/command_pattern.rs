use std::borrow::Cow;
use std::cmp::Reverse;

use caudra_storage::permission_state::wildcard_component;
use caudra_workspace::path_components::component_prefixes;
use thiserror::Error;

use super::executables::{Words, runs_given_code, step, transparent_runner};
use super::structured::{BROAD_SHELL_PHRASE, PermissionCaution};

pub(super) const MAX_PATTERN_TOKENS: usize = 8;
const MAX_PREFIX_LITERALS: usize = 3;
/// How many starts of one word a ladder offers, deepest first. A real path
/// stays well under it; the bound is on what a request serializes to.
const MAX_COMPONENT_RUNGS: usize = 8;
const WILDCARD_TOKEN: &str = "*";
const WILDCARD_SUFFIX: &str = " *";
const PARENT_COMPONENT: &str = "..";
const COMPONENT_SEPARATORS: [char; 2] = ['/', '\\'];
const SED: &str = "sed";
/// The only characters that separate Bash's words. A no-break space, a form
/// feed, or a vertical tab stays inside the word it is written in.
const BASH_BLANKS: [char; 2] = [' ', '\t'];
/// The characters `decode_static_token` reads as anything but themselves.
const DECODED_CHARACTERS: &[char] = &[
    '\'', '"', '\\', '$', '`', '*', '?', '[', '{', '~', '(', ')', '<', '>',
];

pub(crate) const BUILTIN_ASK_PATTERNS: &[&str] = &[
    "rm *",
    "git push *",
    "git reset *",
    "git checkout *",
    "git rebase *",
    "git clean *",
    "chmod *",
    "chown *",
    "dd *",
    "mkfs *",
    "curl *",
    "wget *",
    "ssh *",
    "scp *",
    "kill *",
    "pkill *",
];

/// Command families a trusted native shell tool may run without a prompt.
///
/// An entry is honored only when every token is literal after quoting, so the
/// reviewed text is exactly what the shell runs. A configured ask or deny still
/// overrides the default.
pub(crate) const BUILTIN_ALLOW_PATTERNS: &[&str] = &["echo *"];

#[derive(Clone, Copy)]
enum Quote {
    Single,
    Double,
}

/// A command pattern read into its parts: the words it fixes, the start of the
/// word after them it leaves open, and whether any arguments may follow.
#[derive(Debug, PartialEq, Eq)]
pub struct PatternParts<'a> {
    pub literals: Vec<&'a str>,
    pub component: Option<&'a str>,
    pub wildcard: bool,
}

impl<'a> PatternParts<'a> {
    pub fn parse(pattern: &'a str) -> Option<Self> {
        let mut tokens: Vec<_> = pattern
            .split(BASH_BLANKS)
            .filter(|token| !token.is_empty())
            .collect();
        if tokens.is_empty() || tokens.len() > MAX_PATTERN_TOKENS {
            return None;
        }
        let wildcard = tokens.last() == Some(&WILDCARD_TOKEN);
        if wildcard {
            tokens.pop();
        }
        let component = tokens
            .last()
            .copied()
            .and_then(wildcard_component)
            .filter(|prefix| is_pattern_literal(prefix));
        if component.is_some() {
            tokens.pop();
        }
        let named = !tokens.is_empty() || (wildcard && component.is_none());
        (named && tokens.iter().all(|token| is_pattern_literal(token))).then_some(Self {
            literals: tokens,
            component,
            wildcard,
        })
    }

    /// Every word the pattern pins, the open one by the start it fixes.
    pub fn fixed_words(&self) -> impl Iterator<Item = &'a str> + '_ {
        self.literals.iter().copied().chain(self.component)
    }
}

pub(crate) fn tokenize(command: &str) -> Option<Vec<&str>> {
    let mut tokens = Vec::new();
    let mut token_start = None;
    let mut quote = None;
    let mut chars = command.char_indices().peekable();

    while let Some((index, character)) = chars.next() {
        match quote {
            None if matches!(character, '\n' | '\r') => return None,
            None if BASH_BLANKS.contains(&character) => {
                if let Some(start) = token_start.take() {
                    step();
                    tokens.push(&command[start..index]);
                }
            }
            None => {
                token_start.get_or_insert(index);
                match character {
                    '$' if chars
                        .peek()
                        .is_some_and(|(_, next)| matches!(next, '\'' | '"')) =>
                    {
                        return None;
                    }
                    '\'' => quote = Some(Quote::Single),
                    '"' => quote = Some(Quote::Double),
                    '\\' => {
                        chars.next()?;
                    }
                    _ => {}
                }
            }
            Some(Quote::Single) => {
                if character == '\'' {
                    quote = None;
                }
            }
            Some(Quote::Double) => match character {
                '"' => quote = None,
                '\\' if chars
                    .peek()
                    .is_some_and(|(_, next)| matches!(next, '$' | '`' | '"' | '\\' | '\n')) =>
                {
                    chars.next();
                }
                _ => {}
            },
        }
    }

    if quote.is_some() {
        return None;
    }
    if let Some(start) = token_start {
        tokens.push(&command[start..]);
    }
    Some(tokens)
}

/// Whether a pattern matches a command, or the command a transparent runner at
/// its start runs, so `cargo test *` covers `timeout 60 cargo test`.
pub(crate) fn matches(pattern: &str, command: &str) -> bool {
    PatternParts::parse(pattern).is_some_and(|pattern| {
        RunnerChain::of(command).is_some_and(|chain| chain.matches(&pattern))
    })
}

/// A command's tokens and where each command starts that a chain of
/// transparent runners at its start runs, the command itself first. Each
/// token is decoded once, so a chain costs its length.
struct RunnerChain<'a> {
    tokens: Vec<&'a str>,
    starts: Vec<usize>,
}

impl<'a> RunnerChain<'a> {
    fn of(command: &'a str) -> Option<Self> {
        let tokens = tokenize(command)?;
        let decoded: Vec<Option<Cow<'_, str>>> = tokens
            .iter()
            .map(|token| {
                step();
                (!contains_unquoted_shell_operator(token))
                    .then(|| static_token(token))
                    .flatten()
            })
            .collect();
        let words: Vec<Option<&str>> = decoded.iter().map(Option::as_deref).collect();
        let mut starts = vec![0];
        let mut start = 0;
        while let Some(offset) = words
            .get(start)
            .copied()
            .flatten()
            .and_then(|name| transparent_runner(name)?.passes_to(Words::from(&words[start..])))
        {
            start += offset;
            starts.push(start);
        }
        Some(Self { tokens, starts })
    }

    fn matches(&self, pattern: &PatternParts<'_>) -> bool {
        self.starts
            .iter()
            .any(|&start| tokens_match(pattern, &self.tokens[start..]))
    }

    /// The command the innermost runner runs, as text.
    fn innermost(&self, command: &'a str) -> Cow<'a, str> {
        match self.starts.last() {
            Some(&start) if start > 0 => Cow::Owned(self.tokens[start..].join(" ")),
            _ => Cow::Borrowed(command),
        }
    }
}

/// Every token of a command decoded, or `None` when one does not decode.
pub(super) fn decoded_tokens(command: &str) -> Option<Vec<String>> {
    tokenize(command)?
        .iter()
        .map(|token| decode_static_token(token))
        .collect()
}

fn tokens_match(pattern: &PatternParts<'_>, command_tokens: &[&str]) -> bool {
    let fixed = pattern.literals.len() + usize::from(pattern.component.is_some());
    if command_tokens.len() < fixed || (!pattern.wildcard && command_tokens.len() != fixed) {
        return false;
    }

    let prefix_matches = pattern
        .literals
        .iter()
        .zip(command_tokens)
        .all(|(literal, token)| static_token(token).as_deref() == Some(*literal));
    prefix_matches
        && pattern
            .component
            .is_none_or(|prefix| continues(prefix, command_tokens[pattern.literals.len()]))
        && (!pattern.wildcard
            || command_tokens[fixed..]
                .iter()
                .all(|token| !contains_unquoted_shell_operator(token)))
}

/// Whether a word is `prefix` and then one plain run of components: an
/// argument the shell passes as written, with no blank in it and no `..`
/// climbing back out of what the prefix names.
fn continues(prefix: &str, token: &str) -> bool {
    !contains_unquoted_shell_operator(token)
        && decode_static_token(token).is_some_and(|word| {
            word.strip_prefix(prefix).is_some_and(|rest| {
                !rest
                    .contains(|character: char| character.is_whitespace() || character.is_control())
                    && !rest
                        .split(COMPONENT_SEPARATORS)
                        .any(|component| component == PARENT_COMPONENT)
            })
        })
}

/// `matches` rejects operators, separators, newlines, and path-qualified
/// executables; decoding every token additionally rejects any expansion the
/// shell would perform after the command was reviewed.
pub(crate) fn builtin_allowed(command: &str) -> bool {
    builtin_allow_pattern(command).is_some()
}

/// The allowlist entry that admits this command, so a prompt can name the
/// authority rather than assert one.
pub(crate) fn builtin_allow_pattern(command: &str) -> Option<&'static str> {
    if !tokenize(command).is_some_and(|tokens| {
        tokens
            .iter()
            .all(|token| decode_static_token(token).is_some())
    }) {
        return None;
    }
    BUILTIN_ALLOW_PATTERNS
        .iter()
        .copied()
        .find(|pattern| matches(pattern, command))
}

/// A pattern keeps only leading literals, so an operand the shell would expand
/// disqualifies nothing: decoding stops at the first non-static token and the
/// prefix is derived from what came before it. `matches` is then the acceptance
/// boundary, exactly as it is at enforcement, so a suggestion is never offered
/// that the rule it becomes could not cover.
///
/// A transparent runner's command is offered its own prefix, which the rule
/// then covers under the runner too.
pub(crate) fn reusable_prefix(command: &str) -> Option<String> {
    let chain = RunnerChain::of(command)?;
    let inner = chain.innermost(command);
    let tokens = tokenize(&inner)?;
    let prefix: Vec<String> = tokens
        .iter()
        .map_while(|token| decode_static_token(token))
        .collect();
    if !is_pattern_literal(prefix.first()?) {
        return None;
    }

    let literals = match super::command_arity::curated_literals(&prefix) {
        Some((named, curated)) => curated_literals(&prefix, named, curated)?,
        None => heuristic_literals(&prefix, tokens.len())?,
    };
    if overlaps_builtin_ask(literals) || !sed_prefix_is_offerable(&prefix) {
        return None;
    }

    let pattern = format!("{}{WILDCARD_SUFFIX}", literals.join(" "));
    PatternParts::parse(&pattern)
        .is_some_and(|parts| chain.matches(&parts))
        .then_some(pattern)
}

/// Every prefix of a command a rung can widen to, longest first, so a scope
/// grows one unit at a time out to the bare executable.
///
/// A unit is the executable, a `--flag=value`, a flag with its value, a lone
/// flag, or an operand, so no rung splits a flag from its value. The word
/// after a flag is its value when it is no flag itself and holds no `/` or
/// `.`, which keeps `--edition 2024` together and `--check f.rs` apart.
/// Decoding stops where `reusable_prefix` stops, and the bare executable is
/// offered only when the words after it cannot be code it runs.
///
/// Between two of those prefixes sit the starts of the word they differ by,
/// cut where a path component ends, so `gh api repos/a/b` climbs through
/// `repos/a/` and `repos/`. Each start is offered for that word alone and with
/// any arguments after it. An executable that runs code gets none, because a
/// start of its word is a start of the code.
///
/// A transparent runner's command climbs its own ladder, so no rung names the
/// runner and its arguments with any command after them.
pub(crate) fn ancestor_prefixes(command: &str) -> Vec<String> {
    let Some(chain) = RunnerChain::of(command) else {
        return Vec::new();
    };
    let inner = chain.innermost(command);
    let Some(tokens) = tokenize(&inner) else {
        return Vec::new();
    };
    let decoded: Vec<String> = tokens
        .iter()
        .map_while(|token| decode_static_token(token))
        .collect();
    let literals: Vec<&str> = decoded
        .iter()
        .map(String::as_str)
        .take_while(|token| is_pattern_literal(token))
        .collect();
    let Some(executable) = literals.first() else {
        return Vec::new();
    };
    if !sed_prefix_is_offerable(&decoded) {
        return Vec::new();
    }
    let bare = !runs_given_code(executable.rsplit('/').next().unwrap_or(executable));
    let mut ends = unit_ends(&literals);
    if literals.len() == tokens.len() {
        ends.pop();
    }
    let mut rungs: Vec<String> = ends
        .into_iter()
        .map(|end| &literals[..end])
        .filter(|prefix| {
            (bare || prefix.len() > 1)
                && prefix.len() < MAX_PATTERN_TOKENS
                && !overlaps_builtin_ask(prefix)
        })
        .map(|prefix| format!("{}{WILDCARD_SUFFIX}", prefix.join(" ")))
        .collect();
    if bare {
        for (index, word) in decoded.iter().enumerate().take(literals.len() + 1).skip(1) {
            for start in component_prefixes(word)
                .into_iter()
                .rev()
                .filter(|start| is_pattern_literal(start))
                .take(MAX_COMPONENT_RUNGS)
            {
                let named = &literals[..index];
                if overlaps_builtin_ask(&[named, &[start]].concat()) {
                    continue;
                }
                let alone = format!("{} {start}{WILDCARD_TOKEN}", named.join(" "));
                rungs.push(format!("{alone}{WILDCARD_SUFFIX}"));
                rungs.push(alone);
            }
        }
    }
    rungs.retain(|pattern| PatternParts::parse(pattern).is_some_and(|parts| chain.matches(&parts)));
    rungs.sort_by_key(|pattern| Reverse(ladder_rank(pattern)));
    rungs
}

/// Where a rung sits on its command's ladder, the narrowest greatest: more
/// whole words first, then a longer start of the word after them, then the
/// rung that lets nothing follow that word before the one that does.
pub(crate) fn ladder_rank(pattern: &str) -> Option<(usize, Option<usize>, bool)> {
    let parts = PatternParts::parse(pattern)?;
    Some((
        parts.literals.len(),
        parts.component.map(str::len),
        !parts.wildcard,
    ))
}

/// How many words each successive unit of a command ends after.
fn unit_ends(words: &[&str]) -> Vec<usize> {
    let mut ends = vec![1];
    let mut end = 1;
    while let Some(word) = words.get(end) {
        end += 1;
        if word.starts_with('-')
            && !word.contains('=')
            && words.get(end).is_some_and(|value| is_flag_value(value))
        {
            end += 1;
        }
        ends.push(end);
    }
    ends
}

fn is_flag_value(word: &str) -> bool {
    !word.starts_with('-') && !word.contains(['/', '.'])
}

/// A curated entry is a deliberate decision, so it may keep a bare executable or
/// the whole command where the heuristic may not. Past the tokens the entry
/// named, it still refuses to reach over a flag, because `git -C /repo commit`
/// would otherwise yield `git -C *`, and over a token that did not decode, which
/// is why it counts against the prefix rather than against the command.
fn curated_literals(prefix: &[String], named: usize, literals: usize) -> Option<&[String]> {
    (literals <= prefix.len()
        && prefix[named..literals]
            .iter()
            .all(|token| is_subcommand_word(token)))
    .then(|| &prefix[..literals])
}

/// `sed -n *` covers `sed -n '1w /etc/x'` too, because `-n` says nothing about
/// the script. Offering the rung only for a call whose own script only prints
/// keeps the suggestion and the read-only classifier on one definition.
fn sed_prefix_is_offerable(prefix: &[String]) -> bool {
    prefix.first().is_none_or(|executable| executable != SED)
        || super::sed_only_prints(
            &prefix[1..]
                .iter()
                .map(String::as_str)
                .collect::<Vec<&str>>(),
        )
}

/// Without curation the leading tokens are only guessed to be subcommands, so a
/// guess that degenerates to the bare executable or swallows every operand is
/// discarded rather than offered. Operands are counted from the command, not
/// from the decoded prefix, so a trailing glob still counts as one.
fn heuristic_literals(prefix: &[String], tokens: usize) -> Option<&[String]> {
    if prefix.get(1)?.starts_with('-') {
        return None;
    }
    let literals = prefix
        .iter()
        .skip(1)
        .take(MAX_PREFIX_LITERALS - 1)
        .take_while(|token| is_subcommand_word(token))
        .count()
        + 1;
    (literals > 1 && literals < tokens).then(|| &prefix[..literals])
}

/// A pattern that shares a prefix with an ask family in either direction covers
/// or is covered by it, and a stored rule silences the ask entirely.
fn overlaps_builtin_ask<S: AsRef<str>>(literals: &[S]) -> bool {
    BUILTIN_ASK_PATTERNS.iter().any(|pattern| {
        pattern
            .strip_suffix(WILDCARD_SUFFIX)
            .unwrap_or(pattern)
            .split_whitespace()
            .zip(literals)
            .all(|(ask, literal)| ask == literal.as_ref())
    })
}

/// Why a hand-written pattern cannot be granted, phrased for the person typing
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PatternFault {
    #[error("name at least one literal token before the `*`")]
    Empty,
    #[error("use at most {} tokens", MAX_PATTERN_TOKENS)]
    TooManyTokens,
    #[error("tokens may only contain letters, digits, and . _ / @ : = + -")]
    NonLiteralToken,
    #[error("end the pattern with ` *`, or its last word with `/*`")]
    MissingWildcard,
    #[error("a `*` inside a word must end the last word, right after / = : or @")]
    MisplacedWildcard,
    #[error("the pattern must match the command on this row")]
    DoesNotMatch,
}

/// How far a hand-written pattern reaches, and what it costs to store it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatternGrade {
    pub caution: Option<PermissionCaution>,
    pub confirmation: Option<&'static str>,
}

/// Judges a pattern a user typed against the command it is being granted for.
///
/// `reusable_prefix` decides what Caudra *suggests* and stays conservative.
/// This decides what Caudra *accepts*, so it admits shapes the suggestion
/// refuses and grades them instead. Requiring the pattern to match the reviewed
/// command is the containment: a prompt about `rg` cannot be turned into a
/// grant for `sed`.
///
/// A single literal is graded gravest. `sed *` or `python *` is every
/// invocation of an interpreter, which is arbitrary execution wearing one name.
/// The exception is a pattern Caudra itself suggests for this command: `ls *` is
/// offered as a rung one keypress away, so typing it out cannot be graver than
/// picking it. A start of a word after that one literal, as in `cat /etc/*`,
/// narrows it enough to drop the grade, unless the executable runs code.
pub fn grade_command_pattern(pattern: &str, command: &str) -> Result<PatternGrade, PatternFault> {
    let mut literals: Vec<&str> = pattern.split_whitespace().collect();
    if literals.len() > MAX_PATTERN_TOKENS {
        return Err(PatternFault::TooManyTokens);
    }
    let normalized = literals.join(" ");
    let wildcard = literals.last() == Some(&WILDCARD_TOKEN);
    if wildcard {
        literals.pop();
    }
    let component = literals.last().copied().and_then(wildcard_component);
    if component.is_some() {
        literals.pop();
    }
    let misplaced = literals.iter().any(|token| token.contains(WILDCARD_TOKEN));
    if !wildcard && component.is_none() {
        return Err(match misplaced {
            true => PatternFault::MisplacedWildcard,
            false => PatternFault::MissingWildcard,
        });
    }
    let Some(executable) = literals.first() else {
        return Err(PatternFault::Empty);
    };
    if misplaced {
        return Err(PatternFault::MisplacedWildcard);
    }
    if !literals
        .iter()
        .copied()
        .chain(component)
        .all(is_pattern_literal)
    {
        return Err(PatternFault::NonLiteralToken);
    }
    if !matches(pattern, command) {
        return Err(PatternFault::DoesNotMatch);
    }
    let single = literals.len() == 1
        && (component.is_none()
            || runs_given_code(executable.rsplit('/').next().unwrap_or(executable)));
    let caution = if reusable_prefix(command).as_deref() == Some(normalized.as_str()) {
        None
    } else if single {
        Some(PermissionCaution::Danger)
    } else if overlaps_builtin_ask(&[literals.as_slice(), component.as_slice()].concat()) {
        Some(PermissionCaution::Warn)
    } else {
        None
    };
    Ok(PatternGrade {
        caution,
        confirmation: (caution == Some(PermissionCaution::Danger)).then_some(BROAD_SHELL_PHRASE),
    })
}

pub(crate) fn specificity(pattern: &str) -> Option<(usize, usize)> {
    let pattern = PatternParts::parse(pattern)?;
    Some((
        pattern.fixed_words().count(),
        pattern.fixed_words().map(str::len).sum(),
    ))
}

fn is_pattern_literal(token: &str) -> bool {
    !token.is_empty()
        && token.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'.' | b'_' | b'/' | b'@' | b':' | b'=' | b'+' | b'-')
        })
}

fn is_subcommand_word(token: &str) -> bool {
    let mut bytes = token.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
}

fn contains_unquoted_shell_operator(token: &str) -> bool {
    let mut quote = None;
    let mut chars = token.chars().peekable();
    while let Some(character) = chars.next() {
        let substitutes = character == '`' || (character == '$' && chars.peek() == Some(&'('));
        match quote {
            None => match character {
                '\'' => quote = Some(Quote::Single),
                '"' => quote = Some(Quote::Double),
                '\\' => {
                    chars.next();
                }
                '<' | '>' | '|' | '&' | ';' => return true,
                _ if substitutes => return true,
                _ => {}
            },
            Some(Quote::Single) if character == '\'' => quote = None,
            Some(Quote::Double) if character == '"' => quote = None,
            Some(Quote::Double) if character == '\\' => {
                chars.next();
            }
            Some(Quote::Double) if substitutes => return true,
            Some(Quote::Single | Quote::Double) => {}
        }
    }
    false
}

/// `decode_static_token`, borrowing a token that quoting, escapes, and
/// expansion leave as written.
fn static_token(token: &str) -> Option<Cow<'_, str>> {
    if token.contains(DECODED_CHARACTERS) {
        decode_static_token(token).map(Cow::Owned)
    } else {
        Some(Cow::Borrowed(token))
    }
}

fn decode_static_token(token: &str) -> Option<String> {
    let mut decoded = String::with_capacity(token.len());
    let mut quote = None;
    let mut chars = token.chars().peekable();

    while let Some(character) = chars.next() {
        match quote {
            None => match character {
                '\'' => quote = Some(Quote::Single),
                '"' => quote = Some(Quote::Double),
                '\\' => match chars.next()? {
                    '\n' => {}
                    escaped => decoded.push(escaped),
                },
                '$' | '`' | '*' | '?' | '[' | '{' | '~' | '(' | ')' => return None,
                '<' | '>' if chars.peek() == Some(&'(') => return None,
                _ => decoded.push(character),
            },
            Some(Quote::Single) => {
                if character == '\'' {
                    quote = None;
                } else {
                    decoded.push(character);
                }
            }
            Some(Quote::Double) => match character {
                '"' => quote = None,
                '\\' => match chars.next()? {
                    '\n' => {}
                    escaped @ ('$' | '`' | '"' | '\\') => decoded.push(escaped),
                    escaped => {
                        decoded.push('\\');
                        decoded.push(escaped);
                    }
                },
                '$' | '`' => return None,
                _ => decoded.push(character),
            },
        }
    }

    quote.is_none().then_some(decoded)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use caudra_storage::permission_state::validate_command_pattern;

    use super::{
        BROAD_SHELL_PHRASE, BUILTIN_ALLOW_PATTERNS, BUILTIN_ASK_PATTERNS, MAX_COMPONENT_RUNGS,
        PatternFault, PatternGrade, PatternParts, PermissionCaution, ancestor_prefixes,
        builtin_allowed, grade_command_pattern, matches, reusable_prefix, specificity, tokenize,
    };
    use crate::permissions::executables::steps_of;

    const CHAIN: usize = 1000;
    const STEPS_PER_WORD: usize = 32;

    const SED_SLICE: &str = "sed -n 1,140p src/main.rs";
    const TIMELINE: &str = "gh api repos/tensorninja/ninfer-4090/issues/1/timeline";
    const TIMELINE_LADDER: &[&str] = &[
        "gh api repos/tensorninja/ninfer-4090/issues/1/*",
        "gh api repos/tensorninja/ninfer-4090/issues/1/* *",
        "gh api repos/tensorninja/ninfer-4090/issues/*",
        "gh api repos/tensorninja/ninfer-4090/issues/* *",
        "gh api repos/tensorninja/ninfer-4090/*",
        "gh api repos/tensorninja/ninfer-4090/* *",
        "gh api repos/tensorninja/*",
        "gh api repos/tensorninja/* *",
        "gh api repos/*",
        "gh api repos/* *",
        "gh api *",
        "gh *",
    ];
    const QUERY: &str = "gh api 'repos/x/issues?per_page=1'";
    const QUERY_LADDER: &[&str] = &[
        "gh api repos/x/*",
        "gh api repos/x/* *",
        "gh api repos/*",
        "gh api repos/* *",
        "gh api *",
        "gh *",
    ];
    const UNSTORABLE: &str = "a rung the ladder offers must be one storage accepts";

    #[test_case("rustfmt --edition 2024 --check f.rs", &["rustfmt --edition 2024 --check *", "rustfmt --edition 2024 *", "rustfmt *"] ; "a_flag_keeps_its_value")]
    #[test_case("git log -1 --format='%h %ci'", &["git log -1 *", "git log *"] ; "a_word_no_pattern_holds_ends_the_ladder")]
    #[test_case("docker -H tcp://h run x", &["docker -H tcp://h run *", "docker -H tcp://h *", "docker -H tcp://* *", "docker -H *", "docker *"] ; "a_path_is_no_flag_value")]
    #[test_case("python3 x.py", &[] ; "an_interpreter_has_no_bare_rung")]
    #[test_case("python3 -m pytest tests/", &["python3 -m pytest *"] ; "an_interpreter_keeps_its_module")]
    #[test_case(SED_SLICE, &["sed -n *"] ; "a_sed_script_that_only_prints")]
    #[test_case("sed -i s/a/b/ f.rs", &[] ; "a_sed_script_that_writes")]
    #[test_case("git push origin main", &[] ; "an_ask_family_is_never_widened")]
    #[test_case("git push origin/main", &[] ; "an_ask_family_is_never_cut_into")]
    #[test_case("curl https://example.com/a", &[] ; "a_url_under_an_ask_family")]
    #[test_case("ls", &[] ; "a_lone_executable_has_no_ancestor")]
    #[test_case(TIMELINE, TIMELINE_LADDER ; "a_path_climbs_one_component_at_a_time")]
    #[test_case(QUERY, QUERY_LADDER ; "a_word_no_pattern_holds_still_offers_its_components")]
    #[test_case("cat /etc/hosts", &["cat /etc/*", "cat /etc/* *", "cat /*", "cat /* *", "cat *"] ; "an_absolute_path")]
    #[test_case("cp a/b c", &["cp a/b *", "cp a/* *", "cp *"] ; "a_word_with_more_after_it_offers_only_its_arguments_rung")]
    #[test_case("gh pr list --repo=o/r", &["gh pr list --repo=o/*", "gh pr list --repo=o/* *", "gh pr list --repo=*", "gh pr list --repo=* *", "gh pr list *", "gh pr *", "gh *"] ; "a_flag_value")]
    #[test_case("bash scripts/run.sh", &[] ; "a_start_of_code_is_never_offered")]
    #[test_case("node ./bin/a/b/c", &[] ; "an_interpreter_gets_no_component_rungs")]
    fn ancestors_widen_one_unit_at_a_time(command: &str, expected: &[&str]) {
        let ladder = ancestor_prefixes(command);
        assert_eq!(ladder, expected);
        for rung in &ladder {
            assert_eq!(
                validate_command_pattern(rung),
                Ok(()),
                "{UNSTORABLE}: {rung}"
            );
        }
    }

    #[test_case("cargo test *", "timeout 60 cargo test", true; "timeout")]
    #[test_case("cargo test *", "timeout -s KILL 60 cargo test -p alpha", true; "timeout_with_a_signal")]
    #[test_case("cargo test *", "nice -n 5 nohup cargo test", true; "nested_runners")]
    #[test_case("cargo test *", "stdbuf -oL cargo test", true; "a_glued_option")]
    #[test_case("cargo test *", "timeout $LIMIT cargo test", false; "an_option_built_at_run_time")]
    #[test_case("cargo test *", "flock build.lock -c 'cargo test'", false; "a_shell_string")]
    #[test_case("cargo test *", "watch cargo test", false; "a_runner_that_hides_its_command")]
    #[test_case("cargo test *", "env cargo test", false; "a_wrapper")]
    #[test_case("timeout *", "timeout 60 cargo test", true; "the_runner_itself")]
    #[test_case("git push *", "git\tpush origin", true; "a_tab_splits_words")]
    #[test_case("git push *", "git\u{a0}push origin", false; "a_no_break_space_does_not")]
    #[test_case("git\u{a0}push *", "git push origin", false; "a_no_break_space_in_a_pattern_does_not")]
    #[test_case("cargo test *", "nice -n 1* cargo test", false; "a_value_that_may_glob")]
    #[test_case("cargo test *", "nice -n \"$N\" cargo test", false; "a_value_built_at_run_time")]
    #[test_case("make *", "flock build.lock make", false; "flock_takes_a_lock_file")]
    #[test_case("make *", "setsid -f make", false; "setsid_detaches")]
    #[test_case("make *", "eatmydata make", true; "eatmydata")]
    #[test_case("cargo test *", "xvfb-run -a cargo test", true; "xvfb_run")]
    #[test_case("echo *", "xvfb-run -e run.log echo ok", false; "xvfb_run_writes_an_error_file")]
    #[test_case("echo *", "xvfb-run --error-file=run.log echo ok", false; "xvfb_run_writes_a_long_error_file")]
    #[test_case("echo *", "xvfb-run -f auth echo ok", false; "xvfb_run_writes_an_auth_file")]
    #[test_case("echo *", "xvfb-run -s '-fbdir /tmp' echo ok", false; "xvfb_run_passes_server_arguments")]
    #[test_case("cargo test *", "nohup cargo test", true; "nohup_writes_no_file_without_a_terminal")]
    fn a_pattern_reaches_past_a_runner_that_only_changes_how_a_command_runs(
        pattern: &str,
        command: &str,
        expected: bool,
    ) {
        assert_eq!(matches(pattern, command), expected);
    }

    #[test]
    fn a_runner_that_writes_a_file_is_no_builtin_allow() {
        assert!(!builtin_allowed("xvfb-run -e run.log echo ok"));
    }

    /// A chain of runners is decoded once, so its cost grows with its length.
    #[test]
    fn a_chain_of_runners_costs_its_length() {
        let command = format!("{}echo ok", "nice ".repeat(CHAIN));
        let steps = steps_of(|| {
            assert!(matches("echo *", &command));
            reusable_prefix(&command);
            ancestor_prefixes(&command);
        });
        assert!(steps <= STEPS_PER_WORD * CHAIN, "{steps} steps");
    }

    #[test_case("timeout 60 cargo test -p alpha", "cargo test -p alpha"; "timeout")]
    #[test_case("nice -n 5 git log -1 --oneline", "git log -1 --oneline"; "nice")]
    fn a_runner_offers_the_rules_of_its_command(command: &str, inner: &str) {
        assert_eq!(reusable_prefix(command), reusable_prefix(inner));
        assert_eq!(ancestor_prefixes(command), ancestor_prefixes(inner));
        assert!(!ancestor_prefixes(inner).is_empty());
    }

    #[test]
    fn a_deep_path_offers_its_deepest_starts() {
        let components = (1..=12).map(|n| format!("s{n}")).collect::<Vec<_>>();
        let ladder = ancestor_prefixes(&format!("ls {}", components.join("/")));
        let starts = ladder
            .iter()
            .filter(|rung| PatternParts::parse(rung).is_some_and(|parts| parts.component.is_some()))
            .count();
        assert_eq!(starts, 2 * MAX_COMPONENT_RUNGS);
        assert_eq!(
            ladder[0],
            format!("ls {}/*", components[..components.len() - 1].join("/"))
        );
    }

    #[test_case("sed -n *", SED_SLICE, None ; "flag_prefix_is_plain")]
    #[test_case("sed *", SED_SLICE, Some(PermissionCaution::Danger) ; "bare_executable_is_grave")]
    #[test_case("python *", "python script.py", Some(PermissionCaution::Danger) ; "unsuggested_bare_executable_is_grave")]
    #[test_case("git push *", "git push origin main", Some(PermissionCaution::Warn) ; "ask_family_only_warns")]
    #[test_case("rm *", "rm -rf build", Some(PermissionCaution::Danger) ; "bare_ask_family_is_grave")]
    #[test_case("ls *", "ls -la", None ; "typing_the_suggestion_grades_like_the_rung")]
    #[test_case("wc *", "wc -l a.rs b/*.rs", None ; "suggestion_over_a_globbed_operand")]
    #[test_case("ls   *", "ls -la", None ; "spacing_does_not_change_the_grade")]
    #[test_case("gh api repos/x/*", "gh api repos/x/y", None ; "a_start_of_a_word")]
    #[test_case("cat /etc/*", "cat /etc/hosts", None ; "a_start_of_a_word_narrows_a_lone_executable")]
    #[test_case("python3 scripts/*", "python3 scripts/x.py", Some(PermissionCaution::Danger) ; "a_start_of_code_is_still_grave")]
    #[test_case("git push origin/* *", "git push origin/main", Some(PermissionCaution::Warn) ; "a_start_inside_an_ask_family_warns")]
    fn a_typed_pattern_is_graded_by_how_much_it_reaches(
        pattern: &str,
        command: &str,
        caution: Option<PermissionCaution>,
    ) {
        assert_eq!(
            grade_command_pattern(pattern, command),
            Ok(PatternGrade {
                caution,
                confirmation: (caution == Some(PermissionCaution::Danger))
                    .then_some(BROAD_SHELL_PHRASE),
            })
        );
    }

    #[test_case("rg *", SED_SLICE, PatternFault::DoesNotMatch ; "another_command")]
    #[test_case("sed -n", SED_SLICE, PatternFault::MissingWildcard ; "no_wildcard")]
    #[test_case("*", SED_SLICE, PatternFault::Empty ; "wildcard_alone")]
    #[test_case("", SED_SLICE, PatternFault::MissingWildcard ; "nothing_typed")]
    #[test_case("sed -n '1,140p' *", SED_SLICE, PatternFault::NonLiteralToken ; "quoted_token")]
    #[test_case("a b c d e f g h i *", SED_SLICE, PatternFault::TooManyTokens ; "past_the_token_cap")]
    #[test_case("sed -n*", SED_SLICE, PatternFault::MisplacedWildcard ; "mid_word")]
    #[test_case("sed src/* -n", SED_SLICE, PatternFault::MisplacedWildcard ; "not_the_last_word")]
    #[test_case("sed -n 1,140p src/* *", SED_SLICE, PatternFault::NonLiteralToken ; "a_literal_before_the_start")]
    #[test_case("src/*", SED_SLICE, PatternFault::Empty ; "a_start_of_the_executable")]
    #[test_case("sed -n 1/*", SED_SLICE, PatternFault::DoesNotMatch ; "a_start_the_word_does_not_have")]
    fn a_typed_pattern_is_refused_with_the_reason_to_show(
        pattern: &str,
        command: &str,
        fault: PatternFault,
    ) {
        assert_eq!(grade_command_pattern(pattern, command), Err(fault));
    }

    #[test]
    fn tokenize_preserves_source_spelling() {
        assert_eq!(
            tokenize(r#"git commit -m "message" 'other value' escaped\ space"#),
            Some(vec![
                "git",
                "commit",
                "-m",
                r#""message""#,
                "'other value'",
                r"escaped\ space",
            ])
        );
        assert_eq!(
            tokenize(r#"say '' a"b"c"#),
            Some(vec!["say", "''", r#"a"b"c"#])
        );
        assert_eq!(tokenize(""), Some(Vec::new()));
    }

    #[test_case("echo 'unterminated"; "single quote")]
    #[test_case(r#"echo "unterminated"#; "double quote")]
    #[test_case(r"echo trailing\"; "trailing escape")]
    fn tokenize_rejects_malformed_input(command: &str) {
        assert_eq!(tokenize(command), None);
    }

    #[test_case("git commit -m message", r#"git commit -m "message""#)]
    #[test_case("git commit -m message", "git commit -m 'message'")]
    #[test_case("git commit -m message", r"git commit -m mes\sage")]
    #[test_case("git status *", "git status")]
    #[test_case("git status *", "git status --short")]
    #[test_case("git status *", r#"git status "$FORMAT""#)]
    #[test_case("gh api repos/x/*", "gh api repos/x/y"; "a word under the start")]
    #[test_case("gh api repos/x/*", "gh api repos/x/y/z"; "a word deeper under the start")]
    #[test_case("gh api repos/x/*", "gh api repos/x/"; "the start itself")]
    #[test_case("gh api repos/x/*", "gh api 'repos/x/y'"; "a quoted word")]
    #[test_case("gh api repos/x/*", "gh api 'repos/x/y?a=1&b=2'"; "a quoted query")]
    #[test_case("gh api repos/x/*", "gh api repos/x/a..b"; "dots inside a name")]
    #[test_case("gh api repos/x/* *", "gh api repos/x/y"; "nothing after the word")]
    #[test_case("gh api repos/x/* *", "gh api repos/x/y --paginate -q .id"; "arguments after the word")]
    #[test_case("docker -H tcp://* *", "docker -H tcp://h run x"; "a run of separators")]
    fn patterns_match_static_literals_and_optional_wildcard(pattern: &str, command: &str) {
        assert!(matches(pattern, command));
    }

    #[test_case("git status", "git status --short"; "exact token count")]
    #[test_case("git status*", "git status"; "wildcard inside token")]
    #[test_case("git * status", "git status"; "nonfinal wildcard")]
    #[test_case("ls*", "lsof"; "no joined wildcard semantics")]
    #[test_case("ls", "lsof"; "no textual prefix semantics")]
    #[test_case("git commit -m message", r#"git commit -m "$MESSAGE""#; "parameter expansion")]
    #[test_case("git status", "git `status`"; "command expansion")]
    #[test_case("git status", r#"git "unterminated"#; "malformed command")]
    #[test_case("git status *", "git status > /tmp/status"; "output redirect")]
    #[test_case("git status *", "git status 2>>errors"; "fd redirect")]
    #[test_case("git status *", "git status <input"; "input redirect")]
    #[test_case("git status *", "git status\nrm -rf /"; "command separator newline")]
    #[test_case("git status *", r"git status $'a\'b' > victim"; "ansi c quote")]
    #[test_case("git status *", "/tmp/git status"; "path qualified executable")]
    #[test_case("git status *", "git status $(id)"; "command substitution")]
    #[test_case("git status *", r#"git status "$(id)""#; "quoted command substitution")]
    #[test_case("git status *", "git status `id`"; "backtick substitution")]
    #[test_case("git status *", r#"git status "`id`""#; "quoted backtick substitution")]
    #[test_case("gh api repos/x/*", "gh api repos/x/y --paginate"; "arguments after a lone word")]
    #[test_case("gh api repos/x/*", "gh api"; "no word to start")]
    #[test_case("gh api repos/x/*", "gh api repos/xy"; "a longer name is not under the start")]
    #[test_case("gh api repos/x/*", "gh api repos/x/../../y"; "climbing out of the start")]
    #[test_case("gh api repos/x/*", "gh api repos/x/.."; "the parent of the start")]
    #[test_case("gh api repos/x/*", r"gh api 'repos/x/..\y'"; "climbing out with a backslash")]
    #[test_case("gh api repos/x/*", "gh api repos/x/$(id)"; "a substitution under the start")]
    #[test_case("gh api repos/x/*", "gh api repos/x/a;id"; "a separator under the start")]
    #[test_case("gh api repos/x/*", "gh api repos/x/a|sh"; "a pipe under the start")]
    #[test_case("gh api repos/x/*", "gh api 'repos/x/a b'"; "a blank under the start")]
    #[test_case("gh api repos/x/*", "gh api repos/x/*.json"; "a glob under the start")]
    #[test_case("gh api repos/x/* *", "gh api repos/x/y > out"; "a redirect after the word")]
    #[test_case("gh api repos/x/* *", "gh repos/x/y"; "a missing literal")]
    #[test_case("git status*", "git status/x"; "a start that ends in no separator")]
    #[test_case("/usr/*", "/usr/bin"; "a start of the executable")]
    fn patterns_reject_invalid_or_nonliteral_matches(pattern: &str, command: &str) {
        assert!(!matches(pattern, command));
    }

    #[test_case("git diff --check -- file", Some("git diff *"))]
    #[test_case("git status --short", Some("git status *"))]
    #[test_case("git -c foo.bar=1 push", None)]
    #[test_case("rm -rf build", None)]
    #[test_case(r"printf '%s\n' x", None)]
    #[test_case("cargo nextest run --workspace", Some("cargo nextest run *"))]
    #[test_case(r#"git "status" --short"#, Some("git status *"))]
    #[test_case("git status", None; "complete prefix")]
    #[test_case(r#"git status "$FORMAT""#, Some("git status *"); "parameter expansion")]
    #[test_case("git status $(format)", None; "command substitution")]
    #[test_case("git status *.rs", Some("git status *"); "glob expansion")]
    #[test_case(r#"git status "unterminated"#, None; "malformed input")]
    #[test_case("rg foo src/", Some("rg *"); "curated tool keeps its operand out")]
    #[test_case("rg -n foo", Some("rg *"); "curated tool reaches past a leading flag")]
    #[test_case("wc -l src/lib.rs", Some("wc *"))]
    #[test_case("ls -la", Some("ls *"))]
    #[test_case("ls src/ src/*/", Some("ls *"); "curated tool tolerates a globbed operand")]
    #[test_case("wc -l a.rs b/*.rs", Some("wc *"); "globbed operand past a flag")]
    #[test_case("npm run $(x)", None; "curated prefix stops at a substitution")]
    #[test_case("npm run build", Some("npm run build *"); "curated prefix takes every operand")]
    #[test_case("npm install react", Some("npm install *"))]
    #[test_case("uv run pytest tests/", Some("uv run pytest *"))]
    #[test_case("just check", Some("just check *"); "curated prefix is the whole command")]
    #[test_case("make lint", Some("make lint *"))]
    #[test_case("docker run nginx", Some("docker run *"); "curated prefix caps the heuristic")]
    #[test_case("docker compose up -d", Some("docker compose up *"))]
    #[test_case("git stash pop", Some("git stash pop *"))]
    #[test_case("go build ./...", Some("go build *"))]
    #[test_case("go run ./cmd/app", None; "curated prefix stops at a path operand")]
    #[test_case("docker -H tcp://host run nginx", None; "curated prefix stops at a flag")]
    #[test_case("sed -n '1,140p' src/main.rs", Some("sed -n *"); "a curated entry may name a flag")]
    #[test_case(r#"sed -n '1,2p' "$F""#, Some("sed -n *"); "an operand does not decide the question")]
    #[test_case("sed -i 's/a/b/' f.rs", None; "a writing sed is offered nothing")]
    #[test_case("sed -n '1w /tmp/x' f.rs", None; "a printing flag over a writing script")]
    #[test_case(r#"sed -n "$SCRIPT" f.rs"#, None; "a script outside the command is offered nothing")]
    #[test_case("git checkout main --force", None; "prefix of a builtin ask family")]
    #[test_case("ssh host run backup", None; "extends a builtin ask family")]
    fn derives_only_reusable_static_prefixes(command: &str, expected: Option<&str>) {
        let derived = reusable_prefix(command);
        assert_eq!(derived.as_deref(), expected);
        if let Some(pattern) = derived {
            assert!(
                specificity(&pattern).is_some(),
                "{pattern} is not a pattern"
            );
            assert!(matches(&pattern, command), "{pattern} misses {command}");
        }
    }

    #[test]
    fn validates_pattern_grammar_and_calculates_specificity() {
        assert_eq!(specificity("git push *"), Some((2, 7)));
        assert_eq!(specificity("a b c d e f g *"), Some((7, 7)));
        assert_eq!(specificity("a b c d e f g h i"), None);
        assert_eq!(specificity(""), None);
        assert_eq!(specificity("*"), Some((0, 0)));
        assert_eq!(specificity("git status*"), None);
        assert_eq!(specificity("git * status"), None);
        assert_eq!(specificity("echo comma,"), None);
        assert_eq!(specificity("azAZ09._/@:=+-"), Some((1, 14)));
        assert_eq!(specificity("gh api repos/*"), Some((3, 11)));
        assert_eq!(specificity("gh api repos/* *"), Some((3, 11)));
        assert_eq!(specificity("gh api repos/* repos/*"), None);
        assert_eq!(specificity("/usr/*"), None);
        assert_eq!(specificity("echo comma,*"), None);
    }

    #[test]
    fn builtin_ask_patterns_are_exact() {
        assert_eq!(
            BUILTIN_ASK_PATTERNS,
            &[
                "rm *",
                "git push *",
                "git reset *",
                "git checkout *",
                "git rebase *",
                "git clean *",
                "chmod *",
                "chown *",
                "dd *",
                "mkfs *",
                "curl *",
                "wget *",
                "ssh *",
                "scp *",
                "kill *",
                "pkill *",
            ]
        );
    }

    #[test]
    fn builtin_allow_patterns_are_exact() {
        assert_eq!(BUILTIN_ALLOW_PATTERNS, &["echo *"]);
    }

    #[test_case("echo", true; "bare command")]
    #[test_case("echo hi", true)]
    #[test_case("echo hello world", true)]
    #[test_case("echo -n hi", true; "leading flag")]
    #[test_case(r#"echo "plain text""#, true; "double quoted literal")]
    #[test_case("echo 'a $HOME b'", true; "single quotes suppress expansion")]
    #[test_case(r#"echo -e "a\tb""#, true; "escape sequence stays literal")]
    #[test_case("echo $HOME", false; "parameter expansion")]
    #[test_case(r#"echo "$HOME""#, false; "quoted parameter expansion")]
    #[test_case("echo ${HOME}", false; "braced parameter expansion")]
    #[test_case("echo $(id)", false; "command substitution")]
    #[test_case("echo `id`", false; "backtick substitution")]
    #[test_case("echo *", false; "glob expansion")]
    #[test_case("echo *.rs", false; "suffixed glob expansion")]
    #[test_case("echo ~", false; "tilde expansion")]
    #[test_case("echo {a,b}", false; "brace expansion")]
    #[test_case("echo hi > victim", false; "output redirect")]
    #[test_case("echo hi | sh", false; "pipeline")]
    #[test_case("echo hi; rm -rf /", false; "command separator")]
    #[test_case("echo hi && rm -rf /", false; "conditional separator")]
    #[test_case("echo hi\nrm -rf /", false; "newline separator")]
    #[test_case("echo 'unterminated", false; "malformed input")]
    #[test_case("/bin/echo hi", false; "path qualified executable")]
    #[test_case("ls", false; "uncovered command")]
    fn builtin_allows_only_fully_literal_commands(command: &str, expected: bool) {
        assert_eq!(builtin_allowed(command), expected);
    }
}
