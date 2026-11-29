//! The commands a shell resource may run, each as the words Bash passes it.
//!
//! The shell tool records them on its command resources so that rules which
//! deny or ask weigh what runs beyond the reviewed text: the command a runner
//! or wrapper starts, git's subcommand past its global options, and the
//! commands of code handed to a shell. A word that does not decode may stand
//! for any words at all, so a rule the user wrote may name it, while Caudra's
//! own asks only name words that decode. Rules that allow stay bound to the
//! reviewed text.

use std::collections::BTreeSet;
use std::ops::Range;

use super::command_pattern::{MAX_PATTERN_TOKENS, PatternParts, decoded_tokens};
use super::executables::{
    HOST_PLATFORM, Inner, OPAQUE_RUNNERS, PRIVILEGED_EXECUTABLES, Platform, WRAPPERS, Words,
    command_flag, folded_name, git_globals, looks_up_names, restrained_name, runner,
};
use super::structured::{PermissionResource, PermissionResourceKind, PermissionResourceSelector};

/// Set by the shell tool on a command resource: the commands it may run.
pub const COMMAND_READINGS_ATTRIBUTE: &str = "command_readings";
/// A reading keeps no more words than the longest pattern can name, and one
/// that does not decode in place of the rest.
const MAX_READING_WORDS: usize = MAX_PATTERN_TOKENS + 1;
/// Past this many commands, the rest are recorded as one whose executable
/// does not decode, which any rule the user wrote may name.
const MAX_READINGS: usize = 256;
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

/// Each command a resource may run, its executable by the name it is found by.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CommandReadings(BTreeSet<Vec<Option<String>>>);

impl CommandReadings {
    /// Adds every command `words` may run: the command itself, the one a
    /// runner or wrapper starts, any a wrapper, a privileged command, or a
    /// flag that runs commands may start, and git's subcommand past its
    /// global options, each executable named as `platform` finds it. Returns
    /// where those commands start.
    pub fn add(&mut self, words: Words<'_, '_>, platform: Platform) -> CommandStarts {
        let starts = CommandStarts::of(words, platform);
        for start in starts.iter() {
            let command = words.after(start);
            self.insert(&command, platform);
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
        self.keep(vec![None]);
    }

    pub fn merge(&mut self, other: &Self) {
        for reading in &other.0 {
            self.keep(reading.clone());
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The attribute's value, or `None` when there is nothing to record.
    pub fn attribute(&self) -> Option<String> {
        (!self.is_empty()).then(|| {
            let mut attribute = String::new();
            for reading in &self.0 {
                for word in reading {
                    match word {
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
    fn add_git_subcommand(&mut self, command: Words<'_, '_>, platform: Platform) {
        let (_, consumed) = git_globals(&command[1..]);
        if consumed == 0 {
            return;
        }
        let subcommand: Vec<_> = command[..1]
            .iter()
            .chain(&command[1 + consumed..])
            .copied()
            .collect();
        self.insert(&subcommand, platform);
        if (1..=consumed).any(|index| command.spreads(index)) {
            let uncertain: Vec<_> = command[..1]
                .iter()
                .copied()
                .chain([None])
                .chain(command[1 + consumed..].iter().copied())
                .collect();
            self.insert(&uncertain, platform);
        }
    }

    fn insert(&mut self, words: &[Option<&str>], platform: Platform) {
        let Some((executable, arguments)) = words.split_first() else {
            return;
        };
        let mut reading: Vec<Option<String>> = Vec::with_capacity(MAX_READING_WORDS + 1);
        reading
            .push(executable.map(|executable| restrained_name(executable, platform).into_owned()));
        reading.extend(
            arguments
                .iter()
                .take(MAX_READING_WORDS - 1)
                .map(|word| word.map(str::to_owned)),
        );
        if words.len() > MAX_READING_WORDS {
            reading.push(None);
        }
        self.keep(reading);
    }

    fn keep(&mut self, reading: Vec<Option<String>>) {
        if self.0.len() < MAX_READINGS || self.0.contains(&reading) {
            self.0.insert(reading);
        } else {
            self.0.insert(vec![None]);
        }
    }
}

/// Where the commands that a command's words may run start: the first word,
/// each later one a runner places, and every word from where a wrapper, a
/// privileged command, or a flag that runs a command hides what it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandStarts {
    placed: Vec<usize>,
    hidden: Range<usize>,
}

impl CommandStarts {
    /// A runner places at most one command, so the placed starts are a chain
    /// that ends at a word that does not decode, a command that runs none, or
    /// the first that hides it. A name lookup runs nothing.
    fn of(words: Words<'_, '_>, platform: Platform) -> Self {
        let end = words.len();
        let mut placed = Vec::new();
        let mut start = 0;
        let hidden = loop {
            let Some(&word) = words.get(start) else {
                break end;
            };
            placed.push(start);
            let Some(executable) = word else {
                break end;
            };
            let name = restrained_name(executable, platform);
            let command = words.after(start);
            if looks_up_names(&name, &command[1..]) {
                break end;
            }
            match runner(&name).map(|runner| runner.inner(command)) {
                Some(Inner::At(offset)) => start += offset,
                Some(Inner::Absent) => break end,
                Some(Inner::Undecoded(offset) | Inner::Spread(offset)) => break start + offset,
                Some(Inner::Unknown) => break start + 1,
                None if [OPAQUE_RUNNERS, PRIVILEGED_EXECUTABLES, WRAPPERS]
                    .iter()
                    .any(|names| names.contains(&name.as_ref())) =>
                {
                    break start + 1;
                }
                None => {
                    break command_flag(&name, &command[1..])
                        .map_or(end, |position| start + position + 2);
                }
            }
        };
        Self {
            placed,
            hidden: hidden.min(end)..end,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.placed.iter().copied().chain(self.hidden.clone())
    }

    /// The words at which a command its words do not place may start.
    pub fn hidden(&self) -> Range<usize> {
        self.hidden.clone()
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
                    self.readings().any(|reading| {
                        may_match(&literals, None, false, reading, Certainty::Possible)
                    })
                })
            }
            PermissionResourceSelector::Prefix { value } => self
                .readings()
                .any(|reading| may_start_with(value, reading, HOST_PLATFORM)),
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
            self.readings().any(|reading| {
                may_match(
                    &parts.literals,
                    parts.component,
                    parts.wildcard,
                    reading,
                    certainty,
                )
            })
        })
    }

    fn readings(self) -> impl Iterator<Item = Reading<'a>> {
        self.0.split_terminator(READING_END).map(Reading)
    }
}

/// One recorded command.
#[derive(Debug, Clone, Copy)]
struct Reading<'a>(&'a str);

impl<'a> Reading<'a> {
    /// Its words, `None` for one that did not decode.
    fn words(self) -> impl Iterator<Item = Option<&'a str>> {
        self.0
            .split(WORD_END)
            .map(|word| word.strip_prefix(DECODED))
    }
}

/// What a word that did not decode may match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Certainty {
    /// Any words at all.
    Possible,
    /// Nothing.
    Decoded,
}

/// Whether a pattern's fixed words match the reading, a word that did not
/// decode standing for any words where `certainty` allows it.
fn may_match(
    literals: &[&str],
    component: Option<&str>,
    wildcard: bool,
    reading: Reading<'_>,
    certainty: Certainty,
) -> bool {
    let uncertain = certainty == Certainty::Possible;
    let mut words = reading.words();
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

/// Whether the reading's words, joined by blanks, may start with `prefix`,
/// whose first word is compared as `platform` compares executable names.
fn may_start_with(prefix: &str, reading: Reading<'_>, platform: Platform) -> bool {
    let mut remaining = prefix;
    for (index, word) in reading.words().enumerate() {
        let Some(word) = word else {
            return true;
        };
        if index == 0 {
            let end = remaining.find(WORD_SEPARATOR).unwrap_or(remaining.len());
            let executable = folded_name(&remaining[..end], platform);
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

    use super::{CommandReadings, MAX_READINGS, RecordedReadings, Words};
    use crate::permissions::executables::{HOST_PLATFORM, Platform};
    use crate::permissions::structured::PermissionResourceSelector;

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

    fn read_back(attribute: &str) -> BTreeSet<Vec<Option<&str>>> {
        RecordedReadings(attribute)
            .readings()
            .map(|reading| reading.words().collect())
            .collect()
    }

    #[test_case("git push origin", &[0]; "a_plain_command")]
    #[test_case("timeout 60 git push", &[0, 2]; "a_runner")]
    #[test_case("nice timeout 60 git push", &[0, 1, 3]; "nested_runners")]
    #[test_case("env FOO=1 git push", &[0, 2]; "a_wrapper_that_reads")]
    #[test_case("env -S x git push", &[0, 1, 2, 3, 4]; "a_wrapper_that_hides_its_command")]
    #[test_case("sudo -u root git push", &[0, 1, 2, 3, 4]; "a_privileged_command")]
    #[test_case("find . -exec rm -rf {} ;", &[0, 3, 4, 5, 6]; "a_flag_that_runs_a_command")]
    #[test_case("find . -name x", &[0]; "a_search")]
    #[test_case("command -v rm", &[0]; "a_name_lookup")]
    #[test_case("xargs ? push", &[0, 1, 2]; "an_undecodable_word_may_start_a_command")]
    #[test_case("timeout ! git push", &[0, 2]; "a_runner_operand_built_at_run_time")]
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

    /// `sudo` may start its command at any later word, so each is a reading,
    /// until the rest collapse into one any rule the user wrote may name.
    #[test]
    fn many_hidden_commands_stay_bounded() {
        let arguments: Vec<_> = (0..5000).map(|argument| argument.to_string()).collect();
        let long = format!("sudo {} git push", arguments.join(" "));
        let recorded = recorded(&long);
        let readings = read_back(&recorded);
        assert!(readings.len() <= MAX_READINGS + 1);
        assert!(readings.contains(&vec![None]));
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
