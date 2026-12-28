//! The globs a rule can review as written: literal names with `*`, `?` and
//! bracket classes, expanded the way bash does with its default options.

use std::{
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

use caudra_agent::permissions::entered_process;
use globset::Glob;

const GLOB_CHARACTERS: [char; 3] = ['*', ANY_CHARACTER, CLASS_OPEN];
/// `!` negates a class, and outside one bash and globset both read it as
/// itself.
const WILDCARDS: &str = "*?!";
const LITERAL_PUNCTUATION: &str = "._/+@:,=-";
const FLAG_PREFIX: char = '-';
const ANY_CHARACTER: char = '?';
const CLASS_OPEN: char = '[';
const CLASS_CLOSE: char = ']';
/// The length of a range that goes on, as in `0-9-_`.
const LONGER_RANGE: usize = 5;
const SEPARATOR: char = '/';
const FILESYSTEM_ROOT: &str = "/";
const HIDDEN_PREFIX: &str = ".";
const PARENT_DIRECTORY: &str = "..";
/// The name of a process, which any other could have in its place.
const ANY_PROCESS: &str = "1";
const MAX_SCANNED_ENTRIES: usize = 4096;
const MAX_MATCHES: usize = 1024;

/// Whether an unquoted word the shell globs is one a rule can review as
/// written: literal characters, wildcards and flat bracket classes, led by a
/// literal that is no flag, so no match can turn into one. `$`, quotes,
/// escapes, braces, `~`, parentheses and `^` all fail, since each makes the
/// text stand for something other than the names it matches.
pub(crate) fn safe_glob(word: &str) -> bool {
    let mut in_class = false;
    word.starts_with(|first: char| first != FLAG_PREFIX && literal(first))
        && word.contains(GLOB_CHARACTERS)
        && word.chars().all(|character| match character {
            CLASS_OPEN if !in_class => {
                in_class = true;
                true
            }
            CLASS_CLOSE if in_class => {
                in_class = false;
                true
            }
            SEPARATOR => !in_class,
            character => literal(character) || WILDCARDS.contains(character),
        })
        && !in_class
        && !word
            .split(CLASS_OPEN)
            .filter_map(|text| text.split_once(CLASS_CLOSE))
            .any(|(class, _)| range_goes_on(class))
}

/// Whether a class goes on with `-` behind a range, as in `[0-9-_]`. That is a
/// character of its own for bash, and a longer range for globset.
fn range_goes_on(class: &str) -> bool {
    class
        .as_bytes()
        .windows(LONGER_RANGE)
        .any(|text| matches!(text, [_, b'-', _, b'-', _]))
}

fn literal(character: char) -> bool {
    character.is_ascii_alphanumeric() || LITERAL_PUNCTUATION.contains(character)
}

/// How bash expands a pattern.
pub(crate) struct Expansion {
    /// The folders it lists on the way.
    pub(crate) listed: Vec<PathBuf>,
    /// The words it passes. None at all means it passes the pattern itself.
    pub(crate) matches: Vec<PathBuf>,
}

/// The expansion of `pattern` run from `workdir` with bash's default options:
/// no dotglob, so only a component that starts with `.` matches a name that
/// does, and no component crosses `/`. One at the end leaves only folders. Each
/// directory's matches come in sorted order. A name beyond ASCII counts as a
/// match of `?` and of a class, because there globset compares bytes, and bash
/// characters in most languages.
///
/// `None` when the expansion reads more than `MAX_SCANNED_ENTRIES` entries or
/// yields more than `MAX_MATCHES` words, when globset cannot read a component,
/// when a component matches `..`, which bash before 5.2 lists, or when it leads
/// through a process, where bash finds itself and what started since.
pub(crate) fn expand_glob(pattern: &str, workdir: &Path) -> Option<Expansion> {
    let start = if pattern.starts_with(SEPARATOR) {
        FILESYSTEM_ROOT
    } else {
        ""
    };
    let mut budget = MAX_SCANNED_ENTRIES;
    let mut listed = Vec::new();
    let mut components = pattern.split(SEPARATOR);
    let mut matches = components.try_fold(vec![PathBuf::from(start)], |words, component| {
        let globs = component.contains(GLOB_CHARACTERS);
        let name = if globs { ANY_PROCESS } else { component };
        let processes = words
            .iter()
            .any(|word| entered_process(&workdir.join(word).join(name)).is_some());
        if processes {
            return None;
        }
        let expanded = if globs {
            listed.extend(words.iter().map(|word| workdir.join(word)));
            matching_entries(component, &words, workdir, &mut budget)?
        } else {
            named_entries(component, &words, workdir)?
        };
        (expanded.len() <= MAX_MATCHES).then_some(expanded)
    })?;
    // Bash compares bytes too in some languages. It may then match none of
    // these names, and pass the pattern itself.
    let beyond_ascii = |word: &PathBuf| !word.as_os_str().as_encoded_bytes().is_ascii();
    if matches.iter().any(beyond_ascii) {
        matches.push(pattern.into());
    }
    Some(Expansion { listed, matches })
}

/// The entries of `directories` in `workdir` one literal component names. An
/// empty one, as behind a final `/`, names those that are folders.
fn named_entries(component: &str, directories: &[PathBuf], workdir: &Path) -> Option<Vec<PathBuf>> {
    let mut entries = Vec::new();
    for directory in directories {
        let entry = directory.join(component);
        match workdir.join(&entry).symlink_metadata() {
            Ok(_) => entries.push(entry),
            Err(error) if is_absent(&error) => {}
            Err(_) => return None,
        }
    }
    Some(entries)
}

/// Whether bash finds nothing there either. After any other error it still may,
/// because its paths start where it runs and are shorter.
fn is_absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::PermissionDenied
    )
}

/// The entries of `directories` in `workdir` one glob component matches,
/// charging every entry read to `budget`.
fn matching_entries(
    component: &str,
    directories: &[PathBuf],
    workdir: &Path,
    budget: &mut usize,
) -> Option<Vec<PathBuf>> {
    let matcher = Glob::new(component).ok()?.compile_matcher();
    let one_character = component.contains([ANY_CHARACTER, CLASS_OPEN]);
    let hidden = component.starts_with(HIDDEN_PREFIX);
    if hidden && matcher.is_match(PARENT_DIRECTORY) {
        return None;
    }
    let mut matches = Vec::new();
    for directory in directories {
        let entries = match fs::read_dir(workdir.join(directory)) {
            Ok(entries) => entries,
            Err(error) if is_absent(&error) => continue,
            Err(_) => return None,
        };
        let mut names = Vec::new();
        for entry in entries {
            *budget = budget.checked_sub(1)?;
            names.push(entry.ok()?.file_name());
        }
        names.sort();
        matches.extend(
            names
                .into_iter()
                .filter(|name| {
                    let text = name.as_encoded_bytes();
                    (hidden || !text.starts_with(HIDDEN_PREFIX.as_bytes()))
                        && (matcher.is_match(name) || (one_character && !text.is_ascii()))
                })
                .map(|name| directory.join(name)),
        );
    }
    Some(matches)
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(target_os = "linux")]
    use std::path::Path;
    use std::path::PathBuf;

    use test_case::test_case;

    #[cfg(target_os = "linux")]
    use super::FILESYSTEM_ROOT;
    use super::{MAX_MATCHES, MAX_SCANNED_ENTRIES, expand_glob, safe_glob};

    const FIXTURE: &str = "fixture";

    #[test_case("src/*" => true; "a_directory_listing")]
    #[test_case("caudra-highlight/src/*.rs" => true; "a_suffix_under_literal_directories")]
    #[test_case("a?c" => true; "a_single_character")]
    #[test_case("src/[!a-c]*" => true; "a_negated_class")]
    #[test_case("src" => false; "no_wildcard")]
    #[test_case("*.rs" => false; "a_leading_wildcard")]
    #[test_case("-*" => false; "a_match_that_could_be_a_flag")]
    #[test_case("~/x*" => false; "a_home_directory")]
    #[test_case("src/$dir*" => false; "an_expansion")]
    #[test_case("src/{a,b}*" => false; "a_brace_expansion")]
    #[test_case(r"src/\**" => false; "an_escape")]
    #[test_case("src/'a'*" => false; "a_quote")]
    #[test_case("src/[[:alpha:]]*" => false; "a_nested_class")]
    #[test_case("src/[[:alpha:]*" => false; "a_class_opened_inside_a_class")]
    #[test_case("src/[a/b]*" => false; "a_separator_inside_a_class")]
    #[test_case("src/[ab*" => false; "an_unclosed_class")]
    #[test_case("src/a]*" => false; "a_stray_class_end")]
    #[test_case("log[0-9-_].txt" => false; "a_dash_behind_a_range")]
    #[test_case("log[0-9-].txt" => true; "a_dash_at_the_end_of_a_class")]
    #[test_case("a-b-c/*" => true; "dashes_outside_a_class")]
    fn a_safe_glob_is_literal_text_with_wildcards(word: &str) -> bool {
        safe_glob(word)
    }

    #[test_case("dir/*", Some(vec!["dir/a.rs", "dir/b.rs", "dir/sub"]); "a_star_skips_dotfiles_in_sorted_order")]
    #[test_case("dir/.h*", Some(vec!["dir/.hidden"]); "a_leading_dot_matches_dotfiles")]
    #[test_case("dir/?.rs", Some(vec!["dir/a.rs", "dir/b.rs"]); "a_question_mark_is_one_character")]
    #[test_case("dir/*/c.rs", Some(vec!["dir/sub/c.rs"]); "a_glob_descends_into_what_it_matched")]
    #[test_case("dir/*.md", Some(vec![]); "no_match_expands_to_nothing")]
    #[test_case("dir/*/", Some(vec!["dir/sub"]); "a_separator_at_the_end_leaves_folders")]
    #[test_case("dir/a*//", Some(vec![]); "two_separators_at_the_end_leave_no_file")]
    #[test_case("dir/.*", None; "a_component_matching_the_parent_is_refused")]
    fn a_glob_expands_like_bash(pattern: &str, expected: Option<Vec<&str>>) {
        let root = tempfile::tempdir().expect("root");
        let directory = root.path().join("dir");
        fs::create_dir_all(directory.join("sub")).expect("directories");
        for file in ["b.rs", "a.rs", ".hidden", "sub/c.rs"] {
            fs::write(directory.join(file), FIXTURE).expect("file");
        }

        assert_eq!(
            expand_glob(pattern, root.path()).map(|expansion| expansion.matches),
            expected.map(|words| words.iter().map(PathBuf::from).collect())
        );
    }

    #[cfg(target_os = "linux")]
    #[test_case("/proc/s*/cwd" => false; "the_one_that_looks")]
    #[test_case("/pro?/self/cwd" => false; "that_one_by_its_name")]
    #[test_case("/proc/99999999?/cwd" => false; "one_that_starts_later")]
    #[test_case("/pro?/999999999/cwd" => false; "such_a_one_by_its_name")]
    #[test_case("/proc/sys/kernel/host*" => true; "none")]
    fn a_glob_may_not_lead_through_a_process(pattern: &str) -> bool {
        expand_glob(pattern, Path::new(FILESYSTEM_ROOT)).is_some()
    }

    #[cfg(unix)]
    #[test_case("locked/n*"; "that_it_lists")]
    #[test_case("l*/notes.md"; "that_it_matches")]
    fn a_glob_finds_nothing_in_a_folder_nobody_may_enter(pattern: &str) {
        let root = tempfile::tempdir().expect("root");
        let folder = root.path().join("locked");
        fs::create_dir(&folder).expect("folder");
        let [locked, open] = [0o000, 0o700].map(fs::Permissions::from_mode);
        fs::set_permissions(&folder, locked).expect("locked");
        let expansion = expand_glob(pattern, root.path());
        fs::set_permissions(&folder, open).expect("open");
        assert_eq!(
            expansion.expect("an expansion").matches,
            Vec::<PathBuf>::new()
        );
    }

    #[test_case("./?.md", &["./ü.md", "./?.md"]; "a_question_mark")]
    #[test_case("./[!a-z].md", &["./ü.md", "./[!a-z].md"]; "a_class")]
    #[test_case("./a*", &[]; "no_star")]
    fn a_name_beyond_ascii_may_match_what_stands_for_one_character(pattern: &str, words: &[&str]) {
        let root = tempfile::tempdir().expect("root");
        fs::write(root.path().join("ü.md"), FIXTURE).expect("file");
        let expansion = expand_glob(pattern, root.path()).expect("an expansion");
        assert_eq!(
            expansion.matches,
            words.iter().map(PathBuf::from).collect::<Vec<_>>()
        );
    }

    #[test_case(MAX_MATCHES, "*" => Some(MAX_MATCHES); "every_match_within_the_bound")]
    #[test_case(MAX_MATCHES + 1, "*" => None; "one_match_past_the_bound")]
    #[test_case(MAX_SCANNED_ENTRIES, "f0*" => Some(1); "every_entry_within_the_scan_bound")]
    #[test_case(MAX_SCANNED_ENTRIES + 1, "f0*" => None; "one_entry_past_the_scan_bound")]
    fn an_expansion_is_bounded(entries: usize, pattern: &str) -> Option<usize> {
        let root = tempfile::tempdir().expect("root");
        for entry in 0..entries {
            fs::write(root.path().join(format!("f{entry}")), FIXTURE).expect("entry");
        }

        expand_glob(pattern, root.path()).map(|expansion| expansion.matches.len())
    }
}
