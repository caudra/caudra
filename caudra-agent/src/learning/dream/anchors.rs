//! Cheap checks of what a note names: a path in the project or the home
//! directory that is gone, a commit called unpushed that the main branch
//! already holds, a branch that is gone, a make target or variable the
//! Makefile no longer has. Each runs locally, never on the network, and git
//! runs a bounded number of times per worklist. For a note a dream rereads
//! because a check failed, one `git grep` finds where the code it names lives
//! now. In a folder that is no repository, the checks that need git, and
//! the code facts, are skipped.

use std::cell::Cell;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use caudra_storage::paths::canonicalize_clean;
use regex::Regex;
use tracing::warn;

use crate::permissions::ReadRoots;
use crate::worktree::git::Git;

/// Most git commands one worklist runs.
const MAX_GIT_CHECKS: usize = 48;
/// Longest the git checks of one worklist take together.
const GIT_DEADLINE: Duration = Duration::from_secs(10);
const MAIN_BRANCHES: [&str; 2] = ["main", "master"];
const GIT_MARKER: &str = ".git";
const ORIGIN_PREFIX: &str = "refs/remotes/origin/";
const MAKEFILE: &str = "Makefile";
const MAKE_INCLUDE_SUFFIX: &str = ".mk";
const MAKE_INCLUDE_DIRS: [&str; 2] = [".", "scripts"];
const MAKE_INCLUDE: [&str; 3] = ["include ", "-include ", "sinclude "];
/// What makes an included file's name one this cannot follow.
const MAKE_UNFOLLOWED: &[char] = &['$', '*', '?', '['];
const HOME_PREFIX: &str = "~/";
const URL_MARK: &str = "://";
const PATTERN_CHARACTERS: &[char] = &['*', '?', '{', '}', '<', '>', '$', ' ', '|', '[', ']', '#'];
const SYMBOL_SEPARATOR: &str = "::";
const TRAILING_PUNCTUATION: &[char] = &['.', ',', ';', ':', ')', '('];

static SPAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`([^`\n]+)`").expect("span regex"));
pub(super) static LINE_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?::\d+(?:-\d+)?)+$").expect("line suffix regex"));
static HASH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[0-9a-f]{7,40}\b").expect("hash regex"));
static STATUS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(unpushed|not (?:yet )?pushed|wip|uncommitted|local[- ]only)\b")
        .expect("status regex")
});
static VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bv?\d+\.\d+\.\d+(?:-[0-9A-Za-z.]+)?\b").expect("version regex"));
static BRANCH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bbranch\s+`([^`\s]+)`|`([^`\s]+)`\s+branch\b").expect("branch regex")
});
static GIT_STATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:un)?(?:pushed|merged|committed)\b|\bon (?:the )?branch\b|\bpull request\b",
    )
    .expect("git state regex")
});
static GIT_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bgit\b").expect("git word regex"));
static MAKE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^make\s+([A-Za-z0-9][A-Za-z0-9_.-]*)((?:\s+[A-Z][A-Z0-9_]*=\S*)*)\s*$")
        .expect("make regex")
});
static MAKE_VARIABLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([A-Z][A-Z0-9_]*)=").expect("make variable regex"));
/// A name only code uses: snake_case, SCREAMING_CASE or camelCase with at
/// least two parts, never a plain word.
static IDENTIFIER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:[a-z][a-z0-9]*(?:_[a-z0-9]+)+|[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)+|[A-Z][a-z0-9]+(?:[A-Z][a-z0-9]*)+|[a-z][a-z0-9]*(?:[A-Z][a-z0-9]*)+)$",
    )
    .expect("identifier regex")
});
/// The keywords that open a definition of the name after them, in the
/// languages a project most likely holds.
const DEFINITION_KEYWORDS: &str = "fn|struct|enum|trait|type|const|static|mod|union|macro_rules!|class|interface|def|function|func";
/// Code names one note's facts look up.
const MAX_FACT_NAMES: usize = 6;
/// Files a fact lists where a name is.
const MAX_FACT_FILES: usize = 3;
const CALL_SUFFIX: &str = "()";
/// What a branch name holds and a code name never does.
const BRANCH_MARKS: &[char] = &['-', '/'];
const NUL: char = '\0';
const LITERAL_PATHSPECS: &str = "--literal-pathspecs";
const LS_FILES: &str = "ls-files";
const NUL_SEPARATED: &str = "-z";
const END_OF_OPTIONS: &str = "--";

/// Whether `body` says something that goes stale on its own: a commit hash,
/// a work-in-progress status, or a version number.
pub fn volatile(body: &str) -> bool {
    STATUS.is_match(body) || VERSION.is_match(body) || commits(body).next().is_some()
}

/// Whether `text` says where work stands in git: a work-in-progress status,
/// a commit hash, a branch, or that something is pushed, merged or committed.
/// A file in the tree never settles such a claim.
pub fn git_status(text: &str) -> bool {
    STATUS.is_match(text)
        || GIT_STATE.is_match(text)
        || BRANCH.is_match(text)
        || commits(text).next().is_some()
}

/// Hex runs that look like commit hashes rather than words or numbers.
fn commits(body: &str) -> impl Iterator<Item = &str> {
    HASH.find_iter(body)
        .map(|found| found.as_str())
        .filter(|hash| {
            hash.bytes().any(|byte| byte.is_ascii_digit())
                && hash.bytes().any(|byte| byte.is_ascii_lowercase())
        })
}

/// The checks of one repository, sharing one git budget.
pub struct Anchors<'a> {
    root: &'a Path,
    home: Option<PathBuf>,
    git: Option<Git<'a>>,
    main: Option<String>,
    /// Every file git tracks, by path from the root, when git runs here.
    tracked: Option<Vec<String>>,
    make: Option<String>,
    git_budget: Cell<usize>,
    git_deadline: Instant,
}

impl<'a> Anchors<'a> {
    pub fn new(root: &'a Path) -> Self {
        let git_deadline = Instant::now() + GIT_DEADLINE;
        let git = root.join(GIT_MARKER).exists().then(|| Git::offline(root));
        let main = git.and_then(|git| {
            MAIN_BRANCHES
                .into_iter()
                .find(|branch| git.commit(branch).is_ok())
                .map(str::to_owned)
        });
        let tracked = git
            .and_then(|git| git.read("ls-files", &["ls-files"]).ok())
            .map(|listed| listed.lines().map(str::to_owned).collect());
        Self {
            root,
            home: env::home_dir(),
            git,
            main,
            tracked,
            make: makefiles(root),
            git_budget: Cell::new(MAX_GIT_CHECKS.saturating_sub(MAIN_BRANCHES.len() + 1)),
            git_deadline,
        }
    }

    /// What the first failed check found in `body`, `None` when every check
    /// passed or could not tell.
    pub fn failed(&self, body: &str) -> Option<String> {
        let spans: Vec<&str> = SPAN
            .captures_iter(body)
            .filter_map(|captures| Some(captures.get(1)?.as_str().trim()))
            .collect();
        spans
            .iter()
            .find_map(|span| self.missing_path(span))
            .or_else(|| spans.iter().find_map(|span| self.missing_make(span)))
            .or_else(|| self.merged_commit(body))
            .or_else(|| self.gone_branch(body))
    }

    fn missing_path(&self, span: &str) -> Option<String> {
        let span = span.split(SYMBOL_SEPARATOR).next()?;
        let path = LINE_SUFFIX
            .replace(span.trim_end_matches(TRAILING_PUNCTUATION), "")
            .into_owned();
        if !path.contains('/') || path.contains(URL_MARK) || path.contains(PATTERN_CHARACTERS) {
            return None;
        }
        let resolved = match path.strip_prefix(HOME_PREFIX) {
            Some(rest) => self.within_home(self.home.as_ref()?.join(rest))?,
            None if Path::new(&path).is_absolute() => self.within_home(PathBuf::from(&path))?,
            None => {
                let first = Path::new(&path).components().next()?;
                let Component::Normal(first) = first else {
                    return None;
                };
                let resolved = self.root.join(&path);
                if !self.root.join(first).exists() || resolved.exists() {
                    return None;
                }
                if let Some(tracked) = &self.tracked {
                    let first = first.to_str()?;
                    if !tracked
                        .iter()
                        .any(|file| file.split('/').next() == Some(first))
                        || tracked.iter().any(|file| holds(file, &path))
                    {
                        return None;
                    }
                }
                resolved
            }
        };
        (!resolved.exists()).then(|| format!("`{path}` no longer exists"))
    }

    /// `path` when it lies in the home directory beside something that still
    /// exists, so an alias such as a bundler's `~/` is never taken for home.
    fn within_home(&self, path: PathBuf) -> Option<PathBuf> {
        let home = self.home.as_ref()?;
        (path.starts_with(home) && path.parent()?.exists()).then_some(path)
    }

    fn missing_make(&self, span: &str) -> Option<String> {
        let make = self.make.as_deref()?;
        let captures = MAKE.captures(span)?;
        let target = captures.get(1)?.as_str();
        if !has_target(make, target) {
            return Some(format!("the Makefile has no `{target}` target"));
        }
        MAKE_VARIABLE
            .captures_iter(captures.get(2)?.as_str())
            .filter_map(|variable| Some(variable.get(1)?.as_str()))
            .find(|variable| !make.contains(variable))
            .map(|variable| format!("the Makefile never reads `{variable}`"))
    }

    /// A commit a line calls unpushed or in progress that main now holds.
    fn merged_commit(&self, body: &str) -> Option<String> {
        let (git, main) = (self.git?, self.main.as_deref()?);
        body.lines()
            .filter(|line| STATUS.is_match(line))
            .flat_map(commits)
            .find(|hash| self.spend() && git.is_ancestor(hash, main).unwrap_or(false))
            .map(|hash| format!("commit {hash} is on {main} now"))
    }

    /// A branch the body names that is gone. A name before "branch" counts
    /// only when it holds a `-` or `/` or its line says "git", since "the
    /// `not_found` branch" is a match arm; and a code name the tracked files
    /// hold is never a branch.
    fn gone_branch(&self, body: &str) -> Option<String> {
        let git = self.git?;
        BRANCH
            .captures_iter(body)
            .filter_map(|captures| {
                if let Some(named) = captures.get(1) {
                    return Some(named.as_str());
                }
                let named = captures.get(2)?;
                (named.as_str().contains(BRANCH_MARKS)
                    || GIT_WORD.is_match(line_around(body, named.start())))
                .then_some(named.as_str())
            })
            .find(|branch| {
                self.spend()
                    && git.branch_name(branch).is_ok()
                    && matches!(git.has_branch(branch), Ok(false))
                    && git.commit(&format!("{ORIGIN_PREFIX}{branch}")).is_err()
                    && !(is_code_name(branch) && self.in_source(branch))
            })
            .map(|branch| format!("branch `{branch}` is gone"))
    }

    /// Whether the tracked files hold `name` as a whole word, or this cannot
    /// tell.
    fn in_source(&self, name: &str) -> bool {
        let Some(git) = self.git else {
            return true;
        };
        !self.spend()
            || git
                .grep_words(&[name])
                .map_or(true, |found| !found.is_empty())
    }

    /// Takes one git command from the budget, false once it is spent or the
    /// checks ran past their deadline.
    fn spend(&self) -> bool {
        let left = self.git_budget.get();
        self.git_budget.set(left.saturating_sub(1));
        left > 0 && Instant::now() < self.git_deadline
    }
}

/// The code names `body` gives in backticks, at most [`MAX_FACT_NAMES`], each
/// once: of a `path::name`, the last part that is a code name, and without a
/// call's `()`. Paths, flags, commands and plain words are left out.
pub fn code_names(body: &str) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for captures in SPAN.captures_iter(body) {
        let Some(span) = captures.get(1) else {
            continue;
        };
        let span = span.as_str().trim();
        if span.contains('/') {
            continue;
        }
        let span = span.strip_suffix(CALL_SUFFIX).unwrap_or(span);
        let Some(name) = span
            .rsplit(SYMBOL_SEPARATOR)
            .find(|part| is_code_name(part))
        else {
            continue;
        };
        if !names.contains(&name) {
            names.push(name);
            if names.len() == MAX_FACT_NAMES {
                break;
            }
        }
    }
    names
}

pub fn is_code_name(name: &str) -> bool {
    IDENTIFIER.is_match(name)
}

/// What the files git tracks in `root` say of each code name `body` gives: where
/// it is defined, else the first files it appears in, else that it appears
/// nowhere. One git command, and none when the note names no code or `root`
/// is no repository.
pub fn code_facts(root: &Path, body: &str) -> Vec<String> {
    let names = code_names(body);
    if names.is_empty() || !root.join(GIT_MARKER).exists() {
        return Vec::new();
    }
    let found = match Git::offline(root).grep_words(&names) {
        Ok(found) => found,
        Err(error) => {
            warn!(%error, "code names not looked up");
            return Vec::new();
        }
    };
    let hits: Vec<(&str, &str)> = found
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, NUL);
            let path = fields.next()?;
            Some((path, fields.nth(1)?))
        })
        .collect();
    names.into_iter().map(|name| fact(name, &hits)).collect()
}

/// What `hits`, each a path and a line of it, say of `name`.
fn fact(name: &str, hits: &[(&str, &str)]) -> String {
    let definition = Regex::new(&format!(
        r"(?:^|[^A-Za-z0-9_])(?:{DEFINITION_KEYWORDS})\s+{name}(?:[^A-Za-z0-9_]|$)|^{name}\s*(?:[:?+]?=)",
        name = regex::escape(name)
    ))
    .ok();
    let mut defined: Vec<&str> = Vec::new();
    let mut appears: Vec<&str> = Vec::new();
    for (path, text) in hits.iter().filter(|(_, text)| holds_word(text, name)) {
        if !appears.contains(path) {
            appears.push(path);
        }
        if definition
            .as_ref()
            .is_some_and(|definition| definition.is_match(text))
            && !defined.contains(path)
        {
            defined.push(path);
        }
    }
    match (defined.is_empty(), appears.is_empty()) {
        (false, _) => format!("`{name}` is defined in {}", listed(&defined)),
        (true, false) => format!("`{name}` appears in {}", listed(&appears)),
        (true, true) => format!("`{name}` appears nowhere in the tracked files"),
    }
}

/// Of `paths`, each from `root`, the files a dream may cite: the files git
/// tracks there, or in a folder that is no repository, its regular files a
/// background run may read, so never a protected file such as `.env` or a
/// link out of the folder.
pub fn citable(root: &Path, paths: &[&str]) -> HashSet<String> {
    if paths.is_empty() {
        return HashSet::new();
    }
    if !root.join(GIT_MARKER).exists() {
        let readable = ReadRoots::project(canonicalize_clean(root));
        return paths
            .iter()
            .filter(|path| {
                let file = root.join(path);
                file.is_file() && readable.admits(&file)
            })
            .map(|path| (*path).to_owned())
            .collect();
    }
    let mut args = vec![LITERAL_PATHSPECS, LS_FILES, NUL_SEPARATED, END_OF_OPTIONS];
    args.extend_from_slice(paths);
    match Git::offline(root).read(LS_FILES, &args) {
        Ok(listed) => listed
            .split(NUL)
            .filter(|file| paths.contains(file))
            .map(str::to_owned)
            .collect(),
        Err(error) => {
            warn!(%error, "cited files not checked");
            HashSet::new()
        }
    }
}

/// The first [`MAX_FACT_FILES`] of `paths`, and how many more there are.
fn listed(paths: &[&str]) -> String {
    let shown = paths[..paths.len().min(MAX_FACT_FILES)].join(", ");
    match paths.len().saturating_sub(MAX_FACT_FILES) {
        0 => shown,
        more => format!("{shown} and {more} more files"),
    }
}

/// The line of `text` that byte `at` lies on.
fn line_around(text: &str, at: usize) -> &str {
    let start = text[..at].rfind('\n').map_or(0, |newline| newline + 1);
    let end = text[at..]
        .find('\n')
        .map_or(text.len(), |newline| at + newline);
    &text[start..end]
}

/// Whether `text` holds `word` with no word character either side of it.
fn holds_word(text: &str, word: &str) -> bool {
    let is_word = |character: Option<char>| {
        character.is_some_and(|character| character.is_alphanumeric() || character == '_')
    };
    text.match_indices(word).any(|(start, _)| {
        !is_word(text[..start].chars().next_back())
            && !is_word(text[start + word.len()..].chars().next())
    })
}

/// The Makefile, the `.mk` files beside it or under `scripts/`, and the files
/// they include, joined. `None` when an include names a file this cannot
/// read, so no check claims a target or variable is gone.
fn makefiles(root: &Path) -> Option<String> {
    let mut queue = vec![root.join(MAKEFILE)];
    for dir in MAKE_INCLUDE_DIRS {
        let Ok(entries) = fs::read_dir(root.join(dir)) else {
            continue;
        };
        queue.extend(
            entries
                .flatten()
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .ends_with(MAKE_INCLUDE_SUFFIX)
                })
                .map(|entry| entry.path()),
        );
    }
    let mut read = HashSet::new();
    let mut text = String::new();
    while let Some(path) = queue.pop() {
        if !read.insert(path.clone()) {
            continue;
        }
        let file = fs::read_to_string(&path).ok()?;
        for line in file.lines() {
            let Some(included) = MAKE_INCLUDE
                .iter()
                .find_map(|directive| line.strip_prefix(directive))
            else {
                continue;
            };
            for name in included.split_whitespace() {
                if name.contains(MAKE_UNFOLLOWED) {
                    return None;
                }
                queue.push(root.join(name));
            }
        }
        text.push_str(&file);
        text.push('\n');
    }
    Some(text)
}

/// Whether the tracked `file` is `path`, or lies within it, from the root or
/// from deeper down: a note may name a path from a subproject's root.
fn holds(file: &str, path: &str) -> bool {
    let path = path.trim_end_matches('/');
    let at = |start: usize| {
        file[start..]
            .strip_prefix(path)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    at(0) || file.match_indices('/').any(|(slash, _)| at(slash + 1))
}

/// Whether `make` may build `target`: a rule names it or a pattern rule
/// matches it, or a rule's targets come from a variable this cannot expand.
fn has_target(make: &str, target: &str) -> bool {
    make.lines()
        .filter(|line| !line.starts_with(['\t', '#']))
        .filter_map(|line| line.split_once(':'))
        .filter(|(targets, _)| !targets.contains('='))
        .flat_map(|(targets, _)| targets.split_whitespace())
        .any(|named| {
            named == target
                || named.contains('$')
                || named.split_once('%').is_some_and(|(prefix, suffix)| {
                    target.len() > prefix.len() + suffix.len()
                        && target.starts_with(prefix)
                        && target.ends_with(suffix)
                })
        })
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::worktree::git::fixture::{Repository, git};

    const MAKEFILE_TEXT: &str = ".PHONY: check\ncheck:\n\tcargo check $(ARGS)\nlint test: check\ntest-%:\n\tcargo test $*\n";
    const KEPT: &str = "src/kept.rs";
    const WRITER: &str = "src/writer.rs";
    const WRITER_TEXT: &str = "pub fn report_growth() {}\n";
    const CALLER_TEXT: &str = "fn main() {\n    report_growth(GROWTH_LIMIT);\n}\n";
    const UNTRACKED: &str = "src/scratch.rs";
    const UNTRACKED_TEXT: &str = "const MAINLINE_MODEL: u8 = 0;\n";
    const FOLDER: &str = "research";
    const OUTSIDE: &str = "outside.md";
    const NOTES: &str = "notes.md";
    const CHAPTERS: &str = "chapters";
    const CHAPTER: &str = "chapters/one.md";
    const PROTECTED: &str = ".env";
    #[cfg(unix)]
    const ESCAPE: &str = "escape.md";
    const MISSING: &str = "missing.md";
    const FOLDER_BODY: &str = "Commit 1a2b3c4 is unpushed on branch `draft-chapter`.\n`report_growth` is in `chapters/one.md`.";

    fn repository() -> Repository {
        let repository = Repository::new();
        let root = &repository.root;
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/kept.rs"), "").unwrap();
        fs::create_dir_all(root.join("web/src")).unwrap();
        fs::write(root.join("web/src/app.tsx"), "").unwrap();
        fs::write(root.join(MAKEFILE), MAKEFILE_TEXT).unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "--quiet", "--message", "anchors"]);
        fs::create_dir(root.join("target")).unwrap();
        repository
    }

    #[test_case("Edit `src/kept.rs:12` first.", None ; "a_path_that_exists")]
    #[test_case("Edit `src/gone.rs`.", Some("`src/gone.rs` no longer exists") ; "a_path_that_is_gone")]
    #[test_case("Edit `other/gone.rs`.", None ; "a_path_outside_the_repository")]
    #[test_case("See `src/kept.rs::helper`.", None ; "a_symbol_in_a_path")]
    #[test_case("Edit `src/app.tsx`.", None ; "a_path_from_a_subproject_root")]
    #[test_case("Run `target/debug/caudra`.", None ; "a_path_git_does_not_track")]
    #[test_case("Run `make lint ARGS=-q`.", None ; "a_target_and_a_variable")]
    #[test_case("Run `make docs`.", Some("the Makefile has no `docs` target") ; "a_missing_target")]
    #[test_case("Run `make test-agent`.", None ; "a_pattern_target")]
    #[test_case("Run `make check FAST=1`.", Some("the Makefile never reads `FAST`") ; "a_missing_variable")]
    #[test_case("Work on branch `feature` next.", Some("branch `feature` is gone") ; "a_gone_branch")]
    #[test_case("Work on branch `main` next.", None ; "a_branch_that_exists")]
    #[test_case("Merge the `main` branch in.", None ; "a_branch_before_the_word_that_exists")]
    #[test_case("Merge the `ft-serve` branch first.", Some("branch `ft-serve` is gone") ; "a_gone_branch_before_the_word")]
    #[test_case("Work on branch `rl/RT4` next.", Some("branch `rl/RT4` is gone") ; "a_gone_branch_with_a_slash")]
    #[test_case("It returns early in the `not_found` branch.", None ; "a_match_arm")]
    #[test_case("The `handle_ctrl_key` branch handles it.", None ; "a_function")]
    #[test_case("The `old_topic` branch is in git.", Some("branch `old_topic` is gone") ; "a_branch_its_line_calls_git")]
    #[test_case("Rebase onto branch `report_growth`.", None ; "a_code_name_the_tracked_files_hold")]
    fn a_check_finds_what_is_gone(body: &str, failed: Option<&str>) {
        let repository = code_repository();

        assert_eq!(
            Anchors::new(&repository.root).failed(body).as_deref(),
            failed
        );
    }

    #[test]
    fn an_unpushed_commit_main_holds_fails() {
        let repository = repository();
        let commit = repository.git().head().unwrap();
        let anchors = Anchors::new(&repository.root);

        let failed = anchors.failed(&format!("Commit {commit} is unpushed."));

        assert_eq!(failed, Some(format!("commit {commit} is on main now")));
        assert_eq!(anchors.failed(&format!("Commit {commit} fixed it.")), None);
        assert_eq!(
            anchors.failed(&format!("Commit {commit} fixed it.\nThe WIP is elsewhere.")),
            None
        );
    }

    #[test_case("", Some("the Makefile has no `site` target") ; "no_include")]
    #[test_case("include mk/site.make\n", None ; "an_include_it_reads")]
    #[test_case("-include $(CONFIG)\n", None ; "an_include_it_cannot_follow")]
    #[test_case("include mk/missing.make\n", None ; "an_include_that_is_missing")]
    fn an_included_makefile_is_followed_or_nothing_is_flagged(include: &str, failed: Option<&str>) {
        let repository = repository();
        let root = &repository.root;
        fs::create_dir(root.join("mk")).unwrap();
        fs::write(root.join("mk/site.make"), "site:\n\tmdbook build\n").unwrap();
        fs::write(root.join(MAKEFILE), format!("{include}{MAKEFILE_TEXT}")).unwrap();

        let found = Anchors::new(root).failed("Run `make site`.");

        assert_eq!(found.as_deref(), failed);
    }

    fn code_repository() -> Repository {
        let repository = repository();
        let root = &repository.root;
        fs::write(root.join(WRITER), WRITER_TEXT).unwrap();
        fs::write(root.join(KEPT), CALLER_TEXT).unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "--quiet", "--message", "code"]);
        fs::write(root.join(UNTRACKED), UNTRACKED_TEXT).unwrap();
        repository
    }

    #[test_case("Call `report_growth()` from `src/gone.rs`.", &["`report_growth` is defined in src/writer.rs"] ; "a_definition_elsewhere")]
    #[test_case("See `writer::report_growth`.", &["`report_growth` is defined in src/writer.rs"] ; "a_qualified_name")]
    #[test_case("`GROWTH_LIMIT` caps it.", &["`GROWTH_LIMIT` appears in src/kept.rs"] ; "a_name_only_used")]
    #[test_case("`MAINLINE_MODEL` picks it.", &["`MAINLINE_MODEL` appears nowhere in the tracked files"] ; "a_name_only_an_untracked_file_holds")]
    #[test_case("`report_grow` is a prefix.", &["`report_grow` appears nowhere in the tracked files"] ; "a_part_of_a_word")]
    #[test_case("`ToolFilter::Reads` gates it.", &["`ToolFilter` appears nowhere in the tracked files"] ; "the_code_part_of_a_path")]
    #[test_case("Run `make check` with `--fast` on `main` in `src/kept.rs`.", &[] ; "no_code_name")]
    fn code_facts_say_where_names_are(body: &str, expected: &[&str]) {
        let repository = code_repository();

        assert_eq!(code_facts(&repository.root, body), expected);
    }

    #[test]
    fn code_names_are_capped() {
        let body: String = (0..=MAX_FACT_NAMES)
            .map(|index| format!("`name_{index}` "))
            .collect();

        assert_eq!(code_names(&body).len(), MAX_FACT_NAMES);
    }

    #[test_case(&["a.rs", "b.rs"], "a.rs, b.rs" ; "few")]
    #[test_case(&["a.rs", "b.rs", "c.rs", "d.rs", "e.rs"], "a.rs, b.rs, c.rs and 2 more files" ; "many")]
    fn listed_files(paths: &[&str], expected: &str) {
        assert_eq!(listed(paths), expected);
    }

    /// A folder of notes that is no repository, with a protected file, a
    /// link out of it, and a subdirectory.
    fn folder() -> (TempDir, PathBuf) {
        let temp = TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap().join(FOLDER);
        fs::create_dir_all(root.join(CHAPTERS)).unwrap();
        for file in [NOTES, CHAPTER, PROTECTED] {
            fs::write(root.join(file), file).unwrap();
        }
        fs::write(temp.path().join(OUTSIDE), OUTSIDE).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(temp.path().join(OUTSIDE), root.join(ESCAPE)).unwrap();
        (temp, root)
    }

    #[test_case(NOTES => true ; "a_file")]
    #[test_case(CHAPTER => true ; "a_file_in_a_subdirectory")]
    #[test_case(PROTECTED => false ; "a_protected_file")]
    #[test_case(CHAPTERS => false ; "a_directory")]
    #[test_case(MISSING => false ; "a_missing_file")]
    #[cfg_attr(unix, test_case(ESCAPE => false ; "a_link_out"))]
    fn a_folder_cites_the_files_a_run_may_read(path: &str) -> bool {
        let (_temp, root) = folder();

        citable(&root, &[path]).contains(path)
    }

    #[test]
    fn a_folder_makes_no_git_finding() {
        let (_temp, root) = folder();

        assert_eq!(Anchors::new(&root).failed(FOLDER_BODY), None);
        assert!(code_facts(&root, FOLDER_BODY).is_empty());
    }

    #[test_case("Commit 1a2b3c4 is the fix.", true ; "a_hash")]
    #[test_case("Release v0.3.0 shipped.", true ; "a_version")]
    #[test_case("The WIP branch.", true ; "a_status")]
    #[test_case("Run make check before a commit.", false ; "a_lasting_rule")]
    #[test_case("The deadbeef sentinel.", false ; "a_hex_word")]
    fn volatile_notes(body: &str, expected: bool) {
        assert_eq!(volatile(body), expected);
    }

    #[test_case("The fix is unpushed.", true ; "unpushed")]
    #[test_case("The rework is merged into main.", true ; "merged")]
    #[test_case("It sits uncommitted in the tree.", true ; "uncommitted")]
    #[test_case("The work is on branch `cache-warm`.", true ; "a_branch")]
    #[test_case("Commit 1a2b3c4 holds the fix.", true ; "a_hash")]
    #[test_case("A pull request waits for review.", true ; "a_pull_request")]
    #[test_case("Release v0.3.0 shipped.", false ; "a_version")]
    #[test_case("Run make check before a commit.", false ; "a_lasting_rule")]
    fn git_status_claims(text: &str, expected: bool) {
        assert_eq!(git_status(text), expected);
    }
}
