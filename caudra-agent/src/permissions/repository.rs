//! What git reads when it runs in a folder, told from the files it finds there.
//! They can name folders anywhere, so whoever lets an agent run git has to ask
//! about each. Its settings can also name programs.

use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use caudra_storage::paths::normalize_path;
use gix::bstr::ByteSlice;
use gix::config::{File as ConfigFile, Source};
use gix::odb::alternate;
use gix::path::env::{var, xdg_config};
use thiserror::Error;

use super::walls::entered_process;
use crate::projects::GIT_MARKER;

const GITDIR_PREFIX: &str = "gitdir: ";
/// Leads from the git directory of a linked checkout to the one it shares.
const COMMONDIR_FILE: &str = "commondir";
const HEAD_FILE: &str = "HEAD";
const REF_PREFIX: &str = "ref: refs/";
/// The hexadecimal digits of the shortest commit id.
const COMMIT_DIGITS: usize = 40;
const REFS_DIR: &str = "refs";
const OBJECTS_DIR: &str = "objects";
const ALTERNATES_FILE: &str = "info/alternates";
const CONFIG_FILE: &str = "config";
/// The configuration of one checkout among several of its repository.
const CHECKOUT_CONFIG_FILE: &str = "config.worktree";
const WORKTREE_KEY: &str = "core.worktree";
const MODULES_FILE: &str = ".gitmodules";
const STARTS_A_PROGRAM: &str = "name a program that git starts";
const INCLUDES_A_FILE: &str = "include another file";
const ENTERS_A_SUBMODULE: &str = "have git look into a submodule";
const IS_A_LINK: &str = "are a link to another file";
/// The sections and keys that have git do more than read a repository, and what
/// they do.
const REFUSED_SETTINGS: [(&str, &str, &str); 8] = [
    ("diff", "command", STARTS_A_PROGRAM),
    ("diff", "external", STARTS_A_PROGRAM),
    ("diff", "textconv", STARTS_A_PROGRAM),
    ("filter", "clean", STARTS_A_PROGRAM),
    ("filter", "process", STARTS_A_PROGRAM),
    ("filter", "smudge", STARTS_A_PROGRAM),
    ("include", "path", INCLUDES_A_FILE),
    ("includeif", "path", INCLUDES_A_FILE),
];
/// Tells how far git looks into a submodule, which has settings of its own.
const IGNORE_KEY: &str = "ignore";
const IGNORE_SETTING: &str = "submodule.<name>.ignore";
/// The values that keep git out of it.
const IGNORED: [&str; 2] = ["all", "dirty"];
/// What git needs of the settings of its user to work at all. None of these
/// names a program.
const NEEDED_SETTINGS: [&str; 4] = [
    "safe.directory",
    "core.autocrlf",
    "core.eol",
    "core.longpaths",
];
/// What else git reads in a repository, wherever a link leads it. `hooks` is
/// absent: many people link it to a folder of their own.
const LINKABLE: [&str; 9] = [
    "index",
    "info",
    "info/exclude",
    "logs",
    "logs/HEAD",
    "objects/pack",
    "packed-refs",
    REFS_DIR,
    "shallow",
];
/// Where git looks for a remote that its settings do not name, in a file of
/// that name. It prints the address it finds there.
const REMOTE_DIRS: [&str; 2] = ["branches", "remotes"];
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// A setting of a repository that has git do more than read it.
#[derive(Debug, Error)]
#[error("The settings of this repository {does} ({name}), so git does not run here.")]
pub struct RefusedSetting {
    does: &'static str,
    name: String,
}

/// Every folder git reads when it runs in `folder`, none outside a repository,
/// and the first setting there that has it do more. `None` when git may read
/// another repository.
pub fn opened_by_git(folder: &Path) -> Option<(Vec<PathBuf>, Option<RefusedSetting>)> {
    let folder = match folder.canonicalize().map_err(|error| error.kind()) {
        Ok(folder) => folder,
        // No command runs in a folder that isn't there.
        Err(ErrorKind::NotFound | ErrorKind::NotADirectory) => return Some((Vec::new(), None)),
        Err(_) => return None,
    };
    for root in folder.ancestors() {
        let marker = root.join(GIT_MARKER);
        if marker.symlink_metadata().is_ok() {
            return opened_through(&marker, root);
        }
        if may_be_bare(root) {
            return None;
        }
    }
    Some((Vec::new(), None))
}

/// The files and the folder where git finds the settings of its user.
pub(super) fn global_settings() -> impl Iterator<Item = PathBuf> {
    [Source::User, Source::Git]
        .map(|source| source.storage_location(&mut var))
        .into_iter()
        .chain([xdg_config("", &mut var)])
        .flatten()
}

/// What git needs of the settings of its user and of the machine, in the order
/// it reads them, when it runs with the environment that `variable` tells.
pub fn needed_settings(
    mut variable: impl FnMut(&str) -> Option<OsString>,
) -> Vec<(&'static str, OsString)> {
    [Source::System, Source::Git, Source::User]
        .into_iter()
        .filter_map(|source| {
            let file = source.storage_location(&mut variable)?;
            ConfigFile::from_path_no_includes(file, source).ok()
        })
        .flat_map(|settings| {
            NEEDED_SETTINGS.map(|key| {
                let values = settings.strings(key).unwrap_or_default().into_iter();
                values.filter_map(move |value| Some((key, value.to_os_str().ok()?.to_owned())))
            })
        })
        .flatten()
        .collect()
}

/// Whether git may take `folder` itself for a repository without a checkout.
pub(super) fn may_be_bare(folder: &Path) -> bool {
    let holds = |entry: &str| folder.join(entry).symlink_metadata().is_ok();
    holds(HEAD_FILE) && (holds(COMMONDIR_FILE) || (holds(OBJECTS_DIR) && holds(REFS_DIR)))
}

/// What git reads through the `.git` at `marker` in the checkout `root`.
fn opened_through(marker: &Path, root: &Path) -> Option<(Vec<PathBuf>, Option<RefusedSetting>)> {
    let git_dir = if marker.is_dir() {
        followed(marker)?
    } else {
        recorded(marker, GITDIR_PREFIX)?
    };
    let shared = git_dir.join(COMMONDIR_FILE);
    let common = if shared.symlink_metadata().is_ok() {
        recorded(&shared, "")?
    } else {
        git_dir.clone()
    };
    // Git looks further up when it does not take this one for a repository.
    let enters = |folder: &str| common.join(folder).join(Component::CurDir).is_dir();
    if !is_head(&git_dir.join(HEAD_FILE)) || !enters(REFS_DIR) || !enters(OBJECTS_DIR) {
        return None;
    }
    let mut checkouts = vec![root.to_path_buf()];
    let mut refused = None;
    for file in [common.join(CONFIG_FILE), git_dir.join(CHECKOUT_CONFIG_FILE)] {
        let text = optional_contents(&file)?;
        let settings: ConfigFile = text.parse().ok()?;
        checkouts.extend(worktrees(&settings, &git_dir)?);
        refused = refused
            .or_else(|| refused_setting(&file, &settings))
            .or_else(|| submodule_setting(&text));
    }
    for checkout in &checkouts {
        let modules = optional_contents(&checkout.join(MODULES_FILE))?;
        refused = refused.or_else(|| submodule_setting(&modules));
    }
    let mut opened = checkouts;
    opened.extend([git_dir.clone(), common.clone()]);
    for folder in [&git_dir, &common] {
        let entries = LINKABLE.iter().map(|entry| folder.join(entry));
        opened.extend(entries.filter(|entry| entry.is_symlink()));
    }
    for folder in REMOTE_DIRS.map(|folder| common.join(folder)) {
        let files = fs::read_dir(&folder).into_iter().flatten().flatten();
        let entries = files.map(|file| file.path()).chain([folder]);
        opened.extend(entries.filter(|entry| entry.is_symlink()));
    }
    opened.extend(object_stores(&common.join(OBJECTS_DIR))?);
    Some((opened, refused))
}

/// The first of the `settings` in `file` that has git do more than read. An
/// agent could change them all where a link leads out of the git directory.
fn refused_setting(file: &Path, settings: &ConfigFile) -> Option<RefusedSetting> {
    if file.is_symlink() {
        let name = file.file_name()?.to_string_lossy().into_owned();
        return Some(RefusedSetting {
            does: IS_A_LINK,
            name,
        });
    }
    settings.sections().find_map(|section| {
        let header = section.header();
        let mut name = header.name().to_string().to_ascii_lowercase();
        if let Some(subsection) = header.subsection_name() {
            name = format!("{name}.{subsection}");
        }
        // Git reads `[filter.own "x"]` as the filter `own.x`.
        let (_, key, does) = REFUSED_SETTINGS.into_iter().find(|(start, key, _)| {
            name.split('.').next() == Some(start) && section.contains_value_name(key)
        })?;
        let name = format!("{name}.{key}");
        Some(RefusedSetting { does, name })
    })
}

/// The setting in `text` that has git look into a submodule. An agent may write
/// `.gitmodules`, and gix and git do not read every text alike, so this takes
/// whatever could be one.
fn submodule_setting(text: &str) -> Option<RefusedSetting> {
    let enters = text
        .lines()
        .flat_map(|line| line.split(']'))
        .filter_map(|setting| setting.split_once('='))
        .any(|(key, value)| {
            key.trim().eq_ignore_ascii_case(IGNORE_KEY) && !IGNORED.contains(&value.trim())
        });
    enters.then(|| RefusedSetting {
        does: ENTERS_A_SUBMODULE,
        name: IGNORE_SETTING.to_owned(),
    })
}

/// The folder git recorded in `file` after `prefix`. It reads one that is not
/// absolute from where the file is, and only line ends do not belong to it.
fn recorded(file: &Path, prefix: &str) -> Option<PathBuf> {
    let text = contents(file)?;
    let folder = text.strip_prefix(prefix)?.trim_end_matches(['\n', '\r']);
    followed(&file.parent()?.join(folder))
}

/// `path` with its links followed, or `None` through a process, where git finds
/// something else than Caudra.
fn followed(path: &Path) -> Option<PathBuf> {
    if entered_process(path).is_some() {
        return None;
    }
    path.canonicalize().ok()
}

/// Whether git surely takes `file` for the `HEAD` of a repository. What a link
/// there leads to does not make it one.
fn is_head(file: &Path) -> bool {
    !file.is_symlink()
        && contents(file).is_some_and(|text| {
            text.starts_with(REF_PREFIX)
                || text
                    .get(..COMMIT_DIGITS)
                    .is_some_and(|id| id.bytes().all(|digit| digit.is_ascii_hexdigit()))
        })
}

/// The folder of objects at `first` and every one it borrows from. Git follows
/// a relative name from the folder that borrows, by its text.
fn object_stores(first: &Path) -> Option<Vec<PathBuf>> {
    let mut stores = vec![followed(first)?];
    let mut read = 0;
    while let Some(store) = stores.get(read).cloned() {
        read += 1;
        let alternates = optional_contents(&store.join(ALTERNATES_FILE))?;
        for named in alternate::parse(alternates.as_bytes()).ok()? {
            let borrowed = followed(&normalize_path(&store.join(named)))?;
            if !stores.contains(&borrowed) {
                stores.push(borrowed);
            }
        }
    }
    Some(stores)
}

/// The folders that `settings` name as the checkout, `None` for a name with a
/// tab or a return, which git before 2.45 reads as a space.
fn worktrees(settings: &ConfigFile, git_dir: &Path) -> Option<Vec<PathBuf>> {
    settings
        .raw_values(WORKTREE_KEY)
        .unwrap_or_default()
        .iter()
        .map(|folder| {
            let folder = folder.to_str().ok()?;
            (!folder.contains(['\t', '\r'])).then(|| git_dir.join(folder))
        })
        .collect()
}

/// [`contents`], empty when nothing is at `file`.
fn optional_contents(file: &Path) -> Option<String> {
    if file.symlink_metadata().is_err() {
        return Some(String::new());
    }
    contents(file)
}

/// The text of `file`, unless it is longer than any git itself writes there or
/// holds a zero byte, where git ends a name.
fn contents(file: &Path) -> Option<String> {
    let found = file.metadata().ok()?;
    if !found.is_file() || found.len() > MAX_FILE_BYTES {
        return None;
    }
    let text = fs::read_to_string(file).ok()?;
    (!text.contains('\0')).then_some(text)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const CONFIG: &str = ".git/config";
    const CHECKOUT_CONFIG: &str = ".git/config.worktree";

    fn repository() -> TempDir {
        let root = TempDir::new().unwrap();
        let git_dir = root.path().join(GIT_MARKER);
        for folder in [OBJECTS_DIR, REFS_DIR] {
            fs::create_dir_all(git_dir.join(folder)).unwrap();
        }
        fs::write(git_dir.join(HEAD_FILE), "ref: refs/heads/main").unwrap();
        root
    }

    fn refusal(root: &TempDir) -> Option<String> {
        let (_, refused) = opened_by_git(root.path()).unwrap();
        refused.map(|setting| setting.to_string())
    }

    fn named(does: &str, name: &str) -> Option<String> {
        Some(format!(
            "The settings of this repository {does} ({name}), so git does not run here."
        ))
    }

    #[test_case(CONFIG, "[diff]\n\texternal = x" => named(STARTS_A_PROGRAM, "diff.external"); "a_diff")]
    #[test_case(CONFIG, "[diff \"own\"]\n\tcommand = x" => named(STARTS_A_PROGRAM, "diff.own.command"); "a_diff_of_some_files")]
    #[test_case(CONFIG, "[diff \"own\"]\n\ttextconv = x" => named(STARTS_A_PROGRAM, "diff.own.textconv"); "a_conversion_to_text")]
    #[test_case(CONFIG, "[filter \"own\"]\n\tclean = x" => named(STARTS_A_PROGRAM, "filter.own.clean"); "a_filter_into_the_repository")]
    #[test_case(CONFIG, "[filter \"own\"]\n\tsmudge = x" => named(STARTS_A_PROGRAM, "filter.own.smudge"); "a_filter_out_of_it")]
    #[test_case(CONFIG, "[filter \"own\"]\n\tprocess = x" => named(STARTS_A_PROGRAM, "filter.own.process"); "a_filter_for_both")]
    #[test_case(CONFIG, "[FILTER \"own\"] Clean = x" => named(STARTS_A_PROGRAM, "filter.own.clean"); "a_filter_in_other_letters")]
    #[test_case(CONFIG, "[filter.own]\n\tclean = x" => named(STARTS_A_PROGRAM, "filter.own.clean"); "a_filter_in_the_old_way")]
    #[test_case(CONFIG, "[filter.own \"x\"]\n\tclean = x" => named(STARTS_A_PROGRAM, "filter.own.x.clean"); "a_filter_in_both_ways")]
    #[test_case(CONFIG, "[filter. \"x\"]\n\tclean = x" => named(STARTS_A_PROGRAM, "filter..x.clean"); "a_filter_with_a_dot_in_front")]
    #[test_case(CONFIG, "[diff.own \"x\"]\n\tcommand = x" => named(STARTS_A_PROGRAM, "diff.own.x.command"); "a_diff_in_both_ways")]
    #[test_case(CONFIG, "[diff.own \"x\"]\n\ttextconv = x" => named(STARTS_A_PROGRAM, "diff.own.x.textconv"); "a_conversion_in_both_ways")]
    #[test_case(CHECKOUT_CONFIG, "[filter \"own\"]\n\tclean = x" => named(STARTS_A_PROGRAM, "filter.own.clean"); "a_filter_of_one_checkout")]
    #[test_case(CONFIG, "[include]\n\tpath = x" => named(INCLUDES_A_FILE, "include.path"); "another_file")]
    #[test_case(CONFIG, "[includeIf \"gitdir:x\"]\n\tpath = x" => named(INCLUDES_A_FILE, "includeif.gitdir:x.path"); "another_file_for_some_folders")]
    #[test_case(CONFIG, "[submodule \"own\"]\n\tignore = none" => named(ENTERS_A_SUBMODULE, IGNORE_SETTING); "a_submodule")]
    #[test_case(CHECKOUT_CONFIG, "[submodule \"own\"]\n\tignore = none" => named(ENTERS_A_SUBMODULE, IGNORE_SETTING); "a_submodule_of_one_checkout")]
    #[test_case(CONFIG, "[core]\n\tignorecase = true\n\thooksPath = x\n[diff \"own\"]\n\tbinary = true\n[filter \"own\"]\n\trequired = true\n[merge \"own\"]\n\tdriver = x\n[submodule \"own\"]\n\tactive = true\n\tignore = dirty\n[remote \"origin\"]\n\turl = x\n[branch \"main\"]\n\tremote = origin" => None; "nothing_that_matters")]
    fn a_repository_is_refused_for_the_first_setting_that_does_more_than_read(
        file: &str,
        text: &str,
    ) -> Option<String> {
        let root = repository();
        fs::write(root.path().join(file), text).unwrap();
        refusal(&root)
    }

    /// Git takes the last of several values, and a file that it can't read hands
    /// on nothing here.
    #[test_case("[core]\n\tautocrlf = input\n\tpager = x", &["input"]; "of_a_file")]
    #[test_case("[core", &[]; "of_a_broken_one")]
    fn git_gets_what_it_needs_of_the_settings_of_its_user(text: &str, expected: &[&str]) {
        let home = TempDir::new().unwrap();
        let machine = home.path().join("machine");
        fs::create_dir_all(home.path().join(".config/git")).unwrap();
        for (file, text) in [
            (
                "machine",
                "[safe]\n\tdirectory = a\n\tdirectory = b\n[diff]\n\texternal = x",
            ),
            (".config/git/config", text),
            (
                ".gitconfig",
                "[core]\n\tautocrlf = true\n\teol = lf\n\tlongpaths = true",
            ),
        ] {
            fs::write(home.path().join(file), text).unwrap();
        }

        let needed = needed_settings(|name| match name {
            "GIT_CONFIG_SYSTEM" => Some(machine.clone().into()),
            "HOME" => Some(home.path().into()),
            _ => None,
        });

        let expected = [("safe.directory", "a"), ("safe.directory", "b")]
            .into_iter()
            .chain(expected.iter().map(|value| ("core.autocrlf", *value)))
            .chain([
                ("core.autocrlf", "true"),
                ("core.eol", "lf"),
                ("core.longpaths", "true"),
            ]);
        assert!(
            needed
                .into_iter()
                .eq(expected.map(|(key, value)| (key, value.into())))
        );
    }

    /// Git 2.43 goes into the submodule for each of the first ones.
    #[test_case("\tignore = none" => true; "none")]
    #[test_case("\tignore = untracked" => true; "untracked")]
    #[test_case("IGNORE=none" => true; "other_letters")]
    #[test_case("\tignore = \"no\"ne" => true; "quotes")]
    #[test_case("\tignore\t\t=none" => true; "tabs")]
    #[test_case("[submodule \"own\"] ignore = none" => true; "one_line")]
    #[test_case("[submodule \"a]b\"] ignore = none" => true; "a_bracket_in_the_name")]
    #[test_case("\t\rignore = none" => true; "a_return")]
    #[test_case("\tignore = none # dirty" => true; "a_comment")]
    #[test_case("\tignore = dirty\n\tignore = none" => true; "two_values")]
    #[test_case("\tignore = no\\\nne" => true; "two_lines")]
    #[test_case("\tignore = dirty" => false; "dirty")]
    #[test_case("\tignore=all" => false; "all")]
    #[test_case("\t# ignore = none" => false; "only_a_comment")]
    #[test_case("\turl = https://example.test/?ignore=none" => false; "another_value")]
    fn a_text_that_sends_git_into_a_submodule_is_told(setting: &str) -> bool {
        let root = repository();
        let text = format!("[submodule \"own\"]\n\tpath = own\n{setting}\n");
        fs::write(root.path().join(MODULES_FILE), text).unwrap();
        refusal(&root).is_some()
    }

    /// Git reads that one there, too.
    #[test]
    fn a_checkout_elsewhere_is_asked_about_its_submodules() {
        let [root, elsewhere] = [repository(), TempDir::new().unwrap()];
        let checkout = format!("[core]\n\tworktree = {:?}", elsewhere.path());
        fs::write(root.path().join(CONFIG), checkout).unwrap();
        let modules = elsewhere.path().join(MODULES_FILE);
        fs::write(modules, "[submodule \"own\"]\n\tignore = none").unwrap();
        assert_eq!(refusal(&root), named(ENTERS_A_SUBMODULE, IGNORE_SETTING));
    }

    #[test_case("a\tb"; "a_tab")]
    #[test_case("a\rb"; "a_return")]
    fn git_does_not_run_where_the_name_of_a_checkout_has(name: &str) {
        let root = repository();
        let checkout = format!("[core]\n\tworktree = {name}");
        fs::write(root.path().join(CONFIG), checkout).unwrap();
        assert!(opened_by_git(root.path()).is_none());
    }

    #[cfg(unix)]
    #[test_case(CONFIG => named(IS_A_LINK, CONFIG_FILE); "of_all_checkouts")]
    #[test_case(CHECKOUT_CONFIG => named(IS_A_LINK, CHECKOUT_CONFIG_FILE); "of_one")]
    fn settings_behind_a_link_are_refused(file: &str) -> Option<String> {
        let root = repository();
        fs::write(root.path().join("settings"), "").unwrap();
        symlink("../settings", root.path().join(file)).unwrap();
        refusal(&root)
    }
}
