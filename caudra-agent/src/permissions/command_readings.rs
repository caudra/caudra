//! The commands a shell resource may run, each as the words Bash passes it.
//!
//! The shell tool records them on its command resources so that rules which
//! deny or ask weigh what runs beyond the reviewed text: the command a runner
//! or wrapper starts, git's subcommand past its global options, and the
//! commands of code handed to a shell. A word that does not decode may stand
//! for any words at all, so a rule the user wrote may name it, while Caudra's
//! own asks only name words that decode. Rules that allow stay bound to the
//! reviewed text.
//!
//! A command's words are recorded once, each marked where a command it may
//! run starts, so a line whose every word may start one costs its length.

use std::collections::BTreeSet;
use std::iter;
use std::ops::Range;

use super::command_pattern::{MAX_PATTERN_TOKENS, PatternParts, decoded_tokens};
use super::executables::{
    HOST_PLATFORM, Inner, OPAQUE_RUNNERS, PRIVILEGED_EXECUTABLES, Platform, WRAPPERS, Words, XARGS,
    XargsInput, command_flag, fills_placeholders, git_globals, holds_placeholder, looks_up_names,
    restrained_name, runner, step, xargs_input,
};
use super::structured::{PermissionResource, PermissionResourceKind, PermissionResourceSelector};

/// Set by the shell tool on a command resource: the commands it may run.
pub const COMMAND_READINGS_ATTRIBUTE: &str = "command_readings";
/// git's subcommand keeps no more words than the longest pattern can name,
/// and one that does not decode in place of the rest.
const MAX_SUBCOMMAND_WORDS: usize = MAX_PATTERN_TOKENS + 1;
/// How many words after git its global options are read from.
const MAX_GIT_GLOBAL_WORDS: usize = 64;
/// How many replacement strings of `xargs` a line's words are searched for.
/// Past it, every word of the next one's command may be anything.
const MAX_REPLACEMENTS: usize = 8;
/// How many `xargs` a command may hide are read for where they place their
/// input. Past it, every later word may be anything.
const MAX_HIDDEN_XARGS: usize = MAX_REPLACEMENTS;
const GIT: &str = "git";
const WORD_SEPARATOR: char = ' ';
/// Ends each recorded word. Bash words never hold a NUL, so no text needs
/// escaping.
const WORD_END: char = '\0';
/// Ends a recorded command: its last word's end and one more.
const READING_END: &str = "\0\0";
/// Starts a recorded word that decoded, its text following.
const DECODED: char = 'w';
/// A recorded word that did not decode.
const UNDECODED: char = '?';
/// Comes first in a recorded word at which a command the line may run starts.
const START: char = '>';
/// Starts a recorded name: the name the next word's executable is found by,
/// when it differs from the word.
const NAME: char = 'n';

/// One recorded word: its text, `None` when it does not decode, whether a
/// command starts at it, and then the name its executable is found by when
/// that differs from the text.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RecordedWord {
    text: Option<String>,
    start: bool,
    name: Option<String>,
}

impl RecordedWord {
    fn new(text: Option<&str>) -> Self {
        Self {
            text: text.map(str::to_owned),
            start: false,
            name: None,
        }
    }

    fn starting(text: Option<&str>, platform: Platform) -> Self {
        let name = text
            .map(|text| restrained_name(text, platform))
            .filter(|name| Some(name.as_ref()) != text)
            .map(|name| name.into_owned());
        Self {
            start: true,
            name,
            ..Self::new(text)
        }
    }
}

/// Each command a resource may run, its executable by the name it is found by.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CommandReadings(BTreeSet<Vec<RecordedWord>>);

impl CommandReadings {
    /// Adds every command `words` may run: the command itself, the one a
    /// runner or wrapper starts, any a wrapper, a privileged command, or a
    /// flag that runs commands may start, and git's subcommand past its
    /// global options, each executable named as `platform` finds it. Returns
    /// where those commands start, in the words as they receive them.
    pub fn add<'a>(&mut self, words: Words<'_, 'a>, platform: Platform) -> CommandStarts<'a> {
        let starts = CommandStarts::of(words, platform);
        let received = starts.words();
        let mut starting = vec![false; received.len()];
        for start in starts.iter() {
            starting[start] = true;
        }
        let reading = received
            .iter()
            .zip(&starting)
            .map(|(&word, &start)| {
                if start {
                    RecordedWord::starting(word, platform)
                } else {
                    RecordedWord::new(word)
                }
            })
            .collect();
        self.0.insert(reading);
        for start in starts.iter() {
            let command = received.after(start);
            if command
                .first()
                .copied()
                .flatten()
                .is_some_and(|executable| restrained_name(executable, platform) == GIT)
            {
                self.add_git_subcommand(command, platform);
            }
        }
        starts
    }

    /// Adds a command whose executable does not decode, which any rule the
    /// user wrote may name.
    pub fn add_unknown(&mut self) {
        self.0
            .insert(vec![RecordedWord::starting(None, HOST_PLATFORM)]);
    }

    pub fn merge(&mut self, other: &Self) {
        self.0.extend(other.0.iter().cloned());
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether a command it holds starts with a word that decodes.
    pub fn names_a_command(&self) -> bool {
        self.0
            .iter()
            .flatten()
            .any(|word| word.start && word.text.is_some())
    }

    /// The attribute's value, or `None` when there is nothing to record.
    pub fn attribute(&self) -> Option<String> {
        (!self.is_empty()).then(|| {
            let mut attribute = String::new();
            for reading in &self.0 {
                for word in reading {
                    if let Some(name) = &word.name {
                        attribute.push(NAME);
                        attribute.push_str(name);
                        attribute.push(WORD_END);
                    }
                    if word.start {
                        attribute.push(START);
                    }
                    match &word.text {
                        Some(text) => {
                            attribute.push(DECODED);
                            attribute.push_str(text);
                        }
                        None => attribute.push(UNDECODED),
                    }
                    attribute.push(WORD_END);
                }
                attribute.push(WORD_END);
            }
            attribute
        })
    }

    /// git's subcommand past its global options, and, when one of their
    /// values may become several words, a reading in which any word may be it.
    ///
    /// Global options are read only from the first `MAX_GIT_GLOBAL_WORDS`
    /// words. When they may run on past those, any word may be the
    /// subcommand.
    fn add_git_subcommand(&mut self, command: Words<'_, '_>, platform: Platform) {
        let window = command.len().min(1 + MAX_GIT_GLOBAL_WORDS);
        let (_, consumed) = git_globals(&command[1..window]);
        if consumed == 0 {
            return;
        }
        let cut_short = window < command.len() && consumed + 1 >= MAX_GIT_GLOBAL_WORDS;
        let rest = || {
            command[1 + consumed..]
                .iter()
                .copied()
                .take(MAX_SUBCOMMAND_WORDS)
                .inspect(|_| step())
        };
        if !cut_short {
            let subcommand: Vec<_> = command[..1].iter().copied().chain(rest()).collect();
            self.insert_subcommand(&subcommand, platform);
        }
        if cut_short || (1..=consumed).any(|index| command.spreads(index)) {
            let uncertain: Vec<_> = command[..1]
                .iter()
                .copied()
                .chain([None])
                .chain(rest())
                .collect();
            self.insert_subcommand(&uncertain, platform);
        }
    }

    fn insert_subcommand(&mut self, words: &[Option<&str>], platform: Platform) {
        let Some((executable, arguments)) = words.split_first() else {
            return;
        };
        let reading = iter::once(RecordedWord::starting(*executable, platform))
            .chain(
                arguments
                    .iter()
                    .take(MAX_SUBCOMMAND_WORDS - 1)
                    .map(|word| RecordedWord::new(*word)),
            )
            .chain((words.len() > MAX_SUBCOMMAND_WORDS).then(|| RecordedWord::new(None)))
            .collect();
        self.0.insert(reading);
    }
}

/// Where the commands that a command's words may run start: the first word,
/// each later one a runner places, and every word from where a wrapper, a
/// privileged command, or a flag that runs a command hides what it runs.
///
/// It also holds the words as those commands receive them. A word that
/// `xargs` or a flag that runs a command for each file fills in from what it
/// finds does not decode, and `xargs` adds one that does not decode after
/// the words of a command it appends its input to. A filled word after the
/// command it belongs to is an argument, so it starts no command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandStarts<'a> {
    placed: Vec<usize>,
    hidden: Range<usize>,
    texts: Vec<Option<&'a str>>,
    spreads: Vec<bool>,
    filled: Vec<Option<Fill>>,
}

/// What fills in an argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fill {
    /// A file a flag that runs a command for each finds.
    Path,
    /// What `xargs` reads, which may be any words.
    Input,
}

impl<'a> CommandStarts<'a> {
    /// A runner places at most one command, so the placed starts are a chain
    /// that ends at a word that does not decode, a command that runs none, or
    /// the first that hides it. A name lookup runs nothing.
    fn of(words: Words<'_, 'a>, platform: Platform) -> Self {
        let mut starts = Self {
            placed: Vec::new(),
            hidden: 0..0,
            texts: words.to_vec(),
            spreads: (0..words.len()).map(|index| words.spreads(index)).collect(),
            filled: vec![None; words.len()],
        };
        let mut fills = Fills::default();
        let mut start = 0;
        let hidden = loop {
            let Some(&word) = starts.texts.get(start) else {
                break None;
            };
            starts.placed.push(start);
            let Some(executable) = word else {
                break None;
            };
            let name = restrained_name(executable, platform);
            if name == XARGS {
                let (input, from) = xargs_placement(starts.words(), start);
                fills.xargs(&mut starts, input, from);
            }
            let command = starts.words().after(start);
            if looks_up_names(&name, &command[1..]) {
                break None;
            }
            match runner(&name).map(|runner| runner.inner(command)) {
                Some(Inner::At(offset)) => start += offset,
                Some(Inner::Absent) => break None,
                Some(Inner::Operand { from, .. }) => break Some(start + from + 1),
                Some(Inner::Undecoded(offset) | Inner::Spread(offset)) => {
                    break Some(start + offset);
                }
                Some(Inner::Code(_) | Inner::Unknown) => break Some(start + 1),
                None if [OPAQUE_RUNNERS, PRIVILEGED_EXECUTABLES, WRAPPERS]
                    .iter()
                    .any(|names| names.contains(&name.as_ref())) =>
                {
                    break Some(start + 1);
                }
                None => {
                    let position = command_flag(&name, &command[1..]);
                    break position.map(|position| {
                        fills.placeholders(&mut starts, start + position + 2);
                        start + position + 2
                    });
                }
            }
        };
        let end = starts.texts.len();
        starts.hidden = hidden.map_or(end, |hidden| hidden.min(end))..end;
        let mut flagless = Vec::new();
        let mut placements = 0;
        for index in starts.hidden.clone() {
            let Some(name) = starts.texts[index].map(|word| restrained_name(word, platform)) else {
                continue;
            };
            if name == XARGS {
                placements += 1;
                let (input, from) = if placements > MAX_HIDDEN_XARGS {
                    (Some(XargsInput::Replaces(None)), index + 1)
                } else {
                    xargs_placement(starts.words(), index)
                };
                fills.xargs(&mut starts, input, from);
            } else if !fills.searched_placeholders
                && fills_placeholders(&name)
                && !flagless.contains(&name)
            {
                match command_flag(&name, &starts.texts[index + 1..]) {
                    Some(position) => fills.placeholders(&mut starts, index + position + 2),
                    None => flagless.push(name),
                }
            }
        }
        starts
    }

    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.placed.iter().copied().chain(
            self.hidden
                .clone()
                .filter(|&index| index == self.hidden.start || self.filled[index].is_none()),
        )
    }

    /// Whether the word at `index` is filled in with a file that a flag
    /// running a command for each file finds, so a shell it is handed to
    /// runs a script.
    pub fn fills_path(&self, index: usize) -> bool {
        self.filled.get(index) == Some(&Some(Fill::Path))
    }

    /// Whether `xargs` fills in the word at `index` with what it reads, which
    /// may be any words.
    pub fn fills_input(&self, index: usize) -> bool {
        self.filled.get(index) == Some(&Some(Fill::Input))
    }

    /// The words at which a command its words do not place may start.
    pub fn hidden(&self) -> Range<usize> {
        self.hidden.clone()
    }

    /// The words as the commands they start receive them.
    pub fn words(&self) -> Words<'_, 'a> {
        Words::new(&self.texts, &self.spreads)
    }

    /// Makes each word from `from` on that `filled` holds one that does not
    /// decode and may become any number of words, which `fill` fills in. A
    /// word that starts with a dash may read as an option, so it counts as
    /// input whatever fills it.
    fn fill(&mut self, from: usize, fill: Fill, filled: impl Fn(&str) -> bool) {
        for ((text, spreads), was_filled) in self
            .texts
            .iter_mut()
            .zip(&mut self.spreads)
            .zip(&mut self.filled)
            .skip(from)
        {
            if let Some(word) = text.filter(|word| filled(word)) {
                *was_filled = Some(if word.starts_with('-') {
                    Fill::Input
                } else {
                    fill
                });
                *text = None;
                *spreads = true;
            }
        }
        if let Some(command) = self.filled.get_mut(from) {
            *command = None;
        }
    }
}

/// What the words of a line are searched for so far: the placeholders of a
/// flag that runs a command for each file, which the first such search finds
/// all of, the replacement strings of `xargs`, and whether one appends its
/// input.
#[derive(Debug, Default)]
struct Fills {
    searched_placeholders: bool,
    replacements: usize,
    /// Every word from here on may be anything.
    unknown_from: Option<usize>,
    appended: bool,
}

impl Fills {
    fn placeholders(&mut self, starts: &mut CommandStarts<'_>, from: usize) {
        if !self.searched_placeholders {
            self.searched_placeholders = true;
            starts.fill(from, Fill::Path, holds_placeholder);
        }
    }

    /// Fills in the words of the command `xargs` runs from `from`, as `input`
    /// says it places what it reads, or, when that is unknown, appends it.
    fn xargs(
        &mut self,
        starts: &mut CommandStarts<'_>,
        input: Option<XargsInput<'_>>,
        from: usize,
    ) {
        if self.unknown_from.is_some_and(|unknown| unknown <= from) {
            return;
        }
        match input {
            Some(XargsInput::Replaces(Some(replaced))) if self.replacements < MAX_REPLACEMENTS => {
                self.replacements += 1;
                starts.fill(from, Fill::Input, |word| word.contains(replaced));
            }
            Some(XargsInput::Replaces(_)) => {
                self.unknown_from = Some(from);
                starts.fill(from, Fill::Input, |_| true);
            }
            Some(XargsInput::Appended) | None => {
                if !self.appended {
                    self.appended = true;
                    starts
                        .filled
                        .push((from < starts.texts.len()).then_some(Fill::Input));
                    starts.texts.push(None);
                    starts.spreads.push(true);
                }
            }
        }
    }
}

/// How the `xargs` at `index` of `words` places what it reads in the command
/// it runs, and where that command starts, or nothing and the end of the
/// words when its options do not say.
fn xargs_placement<'a>(words: Words<'_, 'a>, index: usize) -> (Option<XargsInput<'a>>, usize) {
    let command = words.after(index);
    match runner(XARGS).map(|xargs| xargs.inner(command)) {
        Some(Inner::At(offset)) => (xargs_input(XARGS, &command[1..offset]), index + offset),
        _ => (None, words.len()),
    }
}

/// The commands the shell tool recorded on a resource, read in place.
#[derive(Debug, Clone, Copy)]
pub struct RecordedReadings<'a>(&'a str);

impl<'a> RecordedReadings<'a> {
    /// What the shell tool recorded on a command resource. Anything else
    /// records nothing.
    pub fn of(resource: &'a PermissionResource) -> Self {
        Self(
            (resource.kind == PermissionResourceKind::Command)
                .then(|| resource.attributes.get(COMMAND_READINGS_ATTRIBUTE))
                .flatten()
                .map_or("", String::as_str),
        )
    }

    /// Whether a rule naming `selector` could be about one of the commands,
    /// for some value of the words that did not decode.
    pub fn restrained_by(self, selector: &PermissionResourceSelector) -> bool {
        match selector {
            PermissionResourceSelector::CommandPattern { pattern } => {
                self.matches_pattern(pattern, Certainty::Possible)
            }
            PermissionResourceSelector::Exact { value } => {
                decoded_tokens(value).is_some_and(|literals| {
                    let literals: Vec<&str> = literals.iter().map(String::as_str).collect();
                    self.any_command(|command| {
                        may_match(&literals, None, false, command, Certainty::Possible)
                    })
                })
            }
            PermissionResourceSelector::Prefix { value } => {
                self.any_command(|command| may_start_with(value, command, HOST_PLATFORM))
            }
            _ => false,
        }
    }

    /// Whether one of the commands matches a command pattern with every word
    /// the pattern names decoded, as Caudra's own asks require.
    pub fn certainly_match(self, pattern: &str) -> bool {
        self.matches_pattern(pattern, Certainty::Decoded)
    }

    fn matches_pattern(self, pattern: &str, certainty: Certainty) -> bool {
        PatternParts::parse(pattern).is_some_and(|parts| {
            self.any_command(|command| {
                may_match(
                    &parts.literals,
                    parts.component,
                    parts.wildcard,
                    command,
                    certainty,
                )
            })
        })
    }

    /// Whether `test` holds for one of the commands, given its words from
    /// where it starts.
    fn any_command(self, mut test: impl FnMut(&[Entry<'a>]) -> bool) -> bool {
        self.readings().any(|reading| {
            let entries = reading.entries();
            (0..entries.len()).any(|start| entries[start].start && test(&entries[start..]))
        })
    }

    fn readings(self) -> impl Iterator<Item = Reading<'a>> {
        self.0.split_terminator(READING_END).map(Reading)
    }
}

/// One recorded line of words.
#[derive(Debug, Clone, Copy)]
struct Reading<'a>(&'a str);

impl<'a> Reading<'a> {
    fn entries(self) -> Vec<Entry<'a>> {
        let mut entries = Vec::new();
        let mut name = None;
        for word in self.0.split(WORD_END) {
            if let Some(found) = word.strip_prefix(NAME) {
                name = Some(found);
                continue;
            }
            let (start, word) = match word.strip_prefix(START) {
                Some(word) => (true, word),
                None => (false, word),
            };
            entries.push(Entry {
                text: word.strip_prefix(DECODED),
                start,
                name: name.take(),
            });
        }
        entries
    }
}

/// One recorded word read back.
#[derive(Debug, Clone, Copy)]
struct Entry<'a> {
    text: Option<&'a str>,
    start: bool,
    name: Option<&'a str>,
}

/// The words of the command that starts at the first of `command`, its
/// executable by the name it is found by.
fn command_words<'e, 'a>(command: &'e [Entry<'a>]) -> impl Iterator<Item = Option<&'a str>> + 'e {
    command
        .split_first()
        .into_iter()
        .flat_map(|(executable, arguments)| {
            iter::once(executable.name.or(executable.text))
                .chain(arguments.iter().map(|argument| argument.text))
        })
}

/// What a word that did not decode may match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Certainty {
    /// Any words at all.
    Possible,
    /// Nothing.
    Decoded,
}

/// Whether a pattern's fixed words match the command, a word that did not
/// decode standing for any words where `certainty` allows it.
fn may_match(
    literals: &[&str],
    component: Option<&str>,
    wildcard: bool,
    command: &[Entry<'_>],
    certainty: Certainty,
) -> bool {
    let uncertain = certainty == Certainty::Possible;
    let mut words = command_words(command);
    for (index, literal) in literals.iter().enumerate() {
        match words.next() {
            None => return false,
            Some(None) => return uncertain,
            Some(Some(word)) if index == 0 => {
                if word != restrained_name(literal, HOST_PLATFORM) {
                    return false;
                }
            }
            Some(Some(word)) => {
                if word != *literal {
                    return false;
                }
            }
        }
    }
    if let Some(prefix) = component {
        match words.next() {
            None => return false,
            Some(None) => return uncertain,
            Some(Some(word)) if !word.starts_with(prefix) => return false,
            Some(Some(_)) => {}
        }
    }
    wildcard
        || match words.next() {
            None => true,
            Some(None) => uncertain && words.next().is_none(),
            Some(Some(_)) => false,
        }
}

/// Whether the command's words, joined by blanks, may start with `prefix`,
/// whose first word names an executable as `platform` finds it.
fn may_start_with(prefix: &str, command: &[Entry<'_>], platform: Platform) -> bool {
    let mut remaining = prefix;
    for (index, word) in command_words(command).enumerate() {
        let Some(word) = word else {
            return true;
        };
        if index == 0 {
            let end = remaining.find(WORD_SEPARATOR).unwrap_or(remaining.len());
            let executable = restrained_name(&remaining[..end], platform);
            if end == remaining.len() {
                return word.starts_with(executable.as_ref());
            }
            if word != executable {
                return false;
            }
            remaining = &remaining[end..];
            continue;
        }
        let Some(rest) = remaining.strip_prefix(WORD_SEPARATOR) else {
            return remaining.is_empty();
        };
        if rest.len() <= word.len() {
            return word.starts_with(rest);
        }
        let Some(rest) = rest.strip_prefix(word) else {
            return false;
        };
        remaining = rest;
    }
    remaining.is_empty()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use test_case::test_case;

    use super::{CommandReadings, RecordedReadings, Words, command_words};
    use crate::permissions::executables::{HOST_PLATFORM, Platform, steps_of};
    use crate::permissions::structured::PermissionResourceSelector;

    const MANY_COMMANDS: usize = 300;
    const CHAIN: usize = 1000;
    const STEPS_PER_WORD: usize = 8;
    /// Each word a command may hide reads a bounded number of words after it.
    const HIDDEN_STEPS_PER_WORD: usize = 64;

    /// Stands for a word that does not decode and may become any number of words.
    const SPREAD: &str = "?";
    /// Stands for one word that does not decode.
    const UNKNOWN: &str = "!";

    /// The words of a command and which of them may become several.
    fn words(command: &str) -> (Vec<Option<&str>>, Vec<bool>) {
        command
            .split(' ')
            .map(|word| {
                (
                    (word != SPREAD && word != UNKNOWN).then_some(word),
                    word == SPREAD,
                )
            })
            .unzip()
    }

    fn recorded_on(command: &str, platform: Platform) -> String {
        let (texts, spreads) = words(command);
        let mut readings = CommandReadings::default();
        readings.add(Words::new(&texts, &spreads), platform);
        readings.attribute().unwrap_or_default()
    }

    fn recorded(command: &str) -> String {
        recorded_on(command, HOST_PLATFORM)
    }

    fn starts(command: &str) -> Vec<usize> {
        let (texts, spreads) = words(command);
        CommandReadings::default()
            .add(Words::new(&texts, &spreads), HOST_PLATFORM)
            .iter()
            .collect()
    }

    /// Each command recorded, from the word it starts at.
    fn read_back(attribute: &str) -> BTreeSet<Vec<Option<&str>>> {
        RecordedReadings(attribute)
            .readings()
            .flat_map(|reading| {
                let entries = reading.entries();
                (0..entries.len())
                    .filter(|&start| entries[start].start)
                    .map(|start| command_words(&entries[start..]).collect())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test_case("git push origin", &[0]; "a_plain_command")]
    #[test_case("timeout 60 git push", &[0, 2]; "a_runner")]
    #[test_case("nice timeout 60 git push", &[0, 1, 3]; "nested_runners")]
    #[test_case("env FOO=1 git push", &[0, 2]; "a_wrapper_that_reads")]
    #[test_case("env -S x git push", &[0, 1, 2, 3, 4]; "a_wrapper_that_hides_its_command")]
    #[test_case("sudo -u root git push", &[0, 1, 2, 3, 4]; "a_privileged_command")]
    #[test_case("find . -exec rm -rf {} ;", &[0, 3, 4, 6]; "a_flag_that_runs_a_command")]
    #[test_case("find . -name x", &[0]; "a_search")]
    #[test_case("command -v rm", &[0]; "a_name_lookup")]
    #[test_case("xargs ? push", &[0, 1, 2, 3]; "an_undecodable_word_may_start_a_command")]
    #[test_case("timeout ! git push", &[0, 2, 3]; "a_runner_operand_built_at_run_time")]
    #[test_case("timeout ? git push", &[0, 1, 2, 3]; "a_runner_operand_that_may_split")]
    fn commands_start_where_their_runners_say(command: &str, expected: &[usize]) {
        assert_eq!(starts(command), expected);
    }

    #[test_case("timeout 60 git push --force", "git push *", true; "a_runner")]
    #[test_case("nohup rm -rf /abs/dir", "rm *", true; "nohup")]
    #[test_case("env git push", "git push *", true; "env")]
    #[test_case("xargs -n1 git push", "git push *", true; "xargs")]
    #[test_case("time git push", "git push *", true; "time")]
    #[test_case("command git push", "git push *", true; "command")]
    #[test_case("git -C . push", "git push *", true; "a_git_directory")]
    #[test_case("git --no-pager -c a=b push", "git push *", true; "git_options")]
    #[test_case("/usr/bin/git push", "git push *", true; "a_path")]
    #[test_case("git ? origin", "git push *", true; "an_undecodable_subcommand")]
    #[test_case("git ?", "git push", true; "an_undecodable_rest")]
    #[test_case("git push ? x", "git push", false; "a_word_past_an_exact_pattern")]
    #[test_case("git status", "git push *", false; "another_subcommand")]
    #[test_case("command -v rm", "rm *", false; "a_lookup")]
    #[test_case("gh api repos/x/y", "gh api repos/x/*", true; "a_start_of_a_word")]
    #[test_case("gh api repos/y", "gh api repos/x/*", false; "another_start")]
    #[test_case("git -C ? push", "git push *", true; "a_git_directory_that_does_not_decode")]
    #[test_case("git -C . -C ? push", "git push *", true; "a_second_git_directory_that_does_not_decode")]
    #[test_case("env - git push", "git push *", true; "env_with_a_lone_dash")]
    #[test_case("? push", "git push *", true; "an_executable_that_does_not_decode")]
    #[test_case("xargs ? push", "git push *", true; "xargs_of_an_executable_that_does_not_decode")]
    #[test_case("sudo ? push", "git push *", true; "sudo_of_an_executable_that_does_not_decode")]
    #[test_case("xargs --max-lines git push", "git push *", true; "xargs_with_an_optional_value")]
    #[test_case("xargs -l git push", "git push *", true; "xargs_with_an_optional_letter")]
    #[test_case("git status !", "git push *", false; "another_subcommand_with_a_word_built_at_run_time")]
    #[test_case("git -C ! rev-parse HEAD", "git push *", false; "another_subcommand_past_a_git_directory_built_at_run_time")]
    #[test_case("timeout ! 60 git push", "git push *", true; "a_runner_option_built_at_run_time")]
    #[test_case("taskset ! 0 git push", "git push *", true; "a_taskset_option_built_at_run_time")]
    #[test_case("flock ! 5 lk git push", "git push *", true; "a_flock_option_built_at_run_time")]
    #[test_case("chrt ! 0 git push", "git push *", true; "a_chrt_option_built_at_run_time")]
    #[test_case("find push -maxdepth 0 -exec git {} origin --force ;", "git push *", true; "a_find_placeholder")]
    #[test_case("fd -x git {}", "git push *", true; "an_fd_placeholder")]
    #[test_case("xargs -I{} git {} --force", "git push *", true; "an_xargs_replacement")]
    #[test_case("xargs -I @ git x@y", "git push *", true; "an_xargs_replacement_inside_a_word")]
    #[test_case("xargs -i git {}", "git push *", true; "an_xargs_default_replacement")]
    #[test_case("xargs --replace=R git R", "git push *", true; "a_long_xargs_replacement")]
    #[test_case("xargs git", "git push *", true; "xargs_appends_its_input")]
    #[test_case("xargs -n1 git", "git push *", true; "xargs_appends_its_input_after_options")]
    #[test_case("xargs -I{} git status {}", "git push *", false; "another_subcommand_with_a_replacement")]
    #[test_case("exec git push", "git push *", true; "exec")]
    #[test_case("exec -a name git push", "git push *", true; "exec_with_a_name")]
    #[test_case("exec -cl git push", "git push *", true; "exec_with_switches")]
    fn a_pattern_reaches_every_command_a_line_may_run(
        command: &str,
        pattern: &str,
        expected: bool,
    ) {
        assert_eq!(
            RecordedReadings(&recorded(command)).restrained_by(
                &PermissionResourceSelector::CommandPattern {
                    pattern: pattern.into()
                }
            ),
            expected
        );
    }

    /// Caudra's own asks name only commands whose words they fix decoded.
    #[test_case("timeout 60 git push", true; "a_runner")]
    #[test_case("git -C ! push", true; "a_git_directory_built_at_run_time")]
    #[test_case("git -C ? push", true; "a_git_directory_that_may_split")]
    #[test_case("git ? origin", false; "an_undecodable_subcommand")]
    #[test_case("? push", false; "an_undecodable_executable")]
    #[test_case("xargs ? push", false; "xargs_of_an_undecodable_executable")]
    fn caudras_asks_need_the_words_they_name(command: &str, expected: bool) {
        assert_eq!(
            RecordedReadings(&recorded(command)).certainly_match("git push *"),
            expected
        );
    }

    #[test_case("TIMEOUT 60 git push", Platform::MacOs; "a_runner_in_capitals")]
    #[test_case("Sudo git push", Platform::MacOs; "sudo_in_capitals")]
    #[test_case("GIT -C . push", Platform::MacOs; "git_in_capitals")]
    #[test_case("C:\\x\\git.exe push", Platform::Windows; "a_windows_path")]
    fn names_fold_where_the_platform_ignores_case(command: &str, platform: Platform) {
        assert!(RecordedReadings(&recorded_on(command, platform)).certainly_match("git push *"));
    }

    #[test]
    fn windows_folds_git_options_and_its_suffix() {
        assert!(
            RecordedReadings(&recorded_on("GIT.EXE -C . status", Platform::Windows))
                .certainly_match("git status")
        );
    }

    #[test_case("TIMEOUT 60 git push"; "a_runner_in_capitals")]
    #[test_case("C:\\x\\git.exe push"; "a_windows_path")]
    fn names_keep_their_case_elsewhere(command: &str) {
        assert!(
            !RecordedReadings(&recorded_on(command, Platform::Unix)).certainly_match("git push *")
        );
    }

    #[test]
    fn a_long_command_keeps_only_what_a_pattern_can_name() {
        let long = format!("git push {}", ["x"; 20].join(" "));
        let recorded = recorded(&long);
        let readings = RecordedReadings(&recorded);
        assert!(readings.certainly_match("git push *"));
        assert!(
            !readings.restrained_by(&PermissionResourceSelector::CommandPattern {
                pattern: "git push x".into()
            })
        );
    }

    /// `sudo` may start its command at any later word, and its words are
    /// still recorded once.
    #[test]
    fn a_line_of_hidden_commands_is_recorded_once() {
        let arguments: Vec<_> = (0..MANY_COMMANDS)
            .map(|argument| argument.to_string())
            .collect();
        let long = format!("sudo {} git push", arguments.join(" "));
        let recorded = recorded(&long);
        assert_eq!(RecordedReadings(&recorded).readings().count(), 1);
        assert_eq!(read_back(&recorded).len(), MANY_COMMANDS + 3);
    }

    /// Distinct commands are each kept, so none that one of Caudra's own asks
    /// names is lost among the rest.
    #[test]
    fn every_distinct_command_is_kept() {
        let mut readings = CommandReadings::default();
        let numbers: Vec<String> = (0..MANY_COMMANDS)
            .map(|number| number.to_string())
            .collect();
        for number in &numbers {
            readings.add(
                Words::from(&[Some("echo"), Some(number.as_str())][..]),
                HOST_PLATFORM,
            );
        }
        readings.add(
            Words::from(&[Some("curl"), Some("--version")][..]),
            HOST_PLATFORM,
        );
        let attribute = readings.attribute().unwrap();
        let readings = RecordedReadings(&attribute);
        assert!(readings.certainly_match("curl *"));
        assert!(
            !readings.restrained_by(&PermissionResourceSelector::CommandPattern {
                pattern: "rm *".into()
            })
        );
    }

    /// Any later word of a `sudo` line may start its command, however long
    /// the line, and a rule matches only a command one of them starts.
    #[test_case("rm *", false; "a_command_no_word_starts")]
    #[test_case("git push *", true; "the_command_at_the_end")]
    fn a_long_hidden_line_matches_only_what_its_words_start(pattern: &str, expected: bool) {
        let packages: Vec<_> = (0..MANY_COMMANDS)
            .map(|package| format!("package{package}"))
            .collect();
        let line = format!("sudo apt-get install -y {} git push", packages.join(" "));
        assert_eq!(
            RecordedReadings(&recorded(&line)).restrained_by(
                &PermissionResourceSelector::CommandPattern {
                    pattern: pattern.into()
                }
            ),
            expected
        );
    }

    #[test_case("timeout 5 /usr/bin/git push", "/usr/bin/git push", true; "a_path_behind_a_runner")]
    #[test_case("sudo /usr/bin/git push", "/usr/bin/git push", true; "a_path_behind_sudo")]
    #[test_case("timeout 5 git push", "/usr/bin/git pu", true; "a_path_to_the_start_of_a_subcommand")]
    #[test_case("timeout 5 /usr/bin/git push", "/usr/bin/git pull", false; "a_path_to_another_subcommand")]
    fn a_prefix_names_the_executable_by_its_last_component(
        command: &str,
        prefix: &str,
        expected: bool,
    ) {
        assert_eq!(
            RecordedReadings(&recorded(command)).restrained_by(
                &PermissionResourceSelector::Prefix {
                    value: prefix.into()
                }
            ),
            expected
        );
    }

    /// Each runner in a chain of lookups is read once.
    #[test]
    fn a_chain_of_runners_costs_its_length() {
        let line = format!("{}git push", "command ".repeat(CHAIN));
        let steps = steps_of(|| {
            assert!(RecordedReadings(&recorded(&line)).certainly_match("git push *"));
        });
        assert!(steps <= STEPS_PER_WORD * CHAIN, "{steps} steps");
    }

    /// However many programs after `sudo` search the rest of the line for a
    /// flag, or read options that may take later words, the line costs its
    /// length.
    #[test_case("sudo", " find"; "finds")]
    #[test_case("sudo echo", " find"; "finds_after_another_command")]
    #[test_case("sudo echo", " git -C ."; "git_directories")]
    #[test_case("sudo echo", " git -C"; "git_directories_named_git")]
    #[test_case("sudo", " xargs -a"; "xargs_files_named_xargs")]
    fn a_line_of_hidden_scans_costs_its_length(prefix: &str, repeated: &str) {
        let line = format!("{prefix}{} status", repeated.repeat(CHAIN));
        let words = line.split(' ').count();
        let steps = steps_of(|| {
            recorded(&line);
        });
        assert!(steps <= HIDDEN_STEPS_PER_WORD * words, "{steps} steps");
    }

    #[test_case(PermissionResourceSelector::Exact { value: "git push".into() }, true; "an_exact_command")]
    #[test_case(PermissionResourceSelector::Exact { value: "'git' push".into() }, true; "an_exact_quoted_command")]
    #[test_case(PermissionResourceSelector::Exact { value: "git pull".into() }, false; "another_exact_command")]
    #[test_case(PermissionResourceSelector::Prefix { value: "git pu".into() }, true; "a_prefix")]
    #[test_case(PermissionResourceSelector::Prefix { value: "git".into() }, true; "a_prefix_of_the_executable")]
    #[test_case(PermissionResourceSelector::Prefix { value: "git push".into() }, true; "a_whole_prefix")]
    #[test_case(PermissionResourceSelector::Prefix { value: "git pull".into() }, false; "another_prefix")]
    #[test_case(PermissionResourceSelector::Prefix { value: "git push origin".into() }, false; "a_prefix_past_the_command")]
    fn other_selectors_read_the_commands(selector: PermissionResourceSelector, expected: bool) {
        assert_eq!(
            RecordedReadings(&recorded("timeout 5 git push")).restrained_by(&selector),
            expected
        );
    }

    #[test]
    fn readings_survive_the_attribute() {
        let attribute = recorded("timeout 5 git ? \"push\"\tx '' y");
        assert_eq!(
            read_back(&attribute),
            BTreeSet::from([
                vec![
                    Some("timeout"),
                    Some("5"),
                    Some("git"),
                    None,
                    Some("\"push\"\tx"),
                    Some("''"),
                    Some("y"),
                ],
                vec![
                    Some("git"),
                    None,
                    Some("\"push\"\tx"),
                    Some("''"),
                    Some("y")
                ],
            ])
        );
    }

    #[test]
    fn an_empty_word_survives_the_attribute() {
        let mut readings = CommandReadings::default();
        readings.add(Words::from(&[Some("rm"), Some("")][..]), HOST_PLATFORM);
        let attribute = readings.attribute().unwrap();
        assert_eq!(
            read_back(&attribute),
            BTreeSet::from([vec![Some("rm"), Some("")]])
        );
    }
}
