//! Keep note names distinct on both case-sensitive and case-insensitive disks.

use std::collections::HashSet;
use std::io;

use caudra_storage::anchored::{AnchoredDir, Child};
use tracing::warn;

/// What a case-only rename parks an entry under, followed by the name it
/// goes to, so the next pass finishes a rename cut short.
const CASE_STAGE: &str = ".caudra-case-";
const HIDDEN_PREFIX: char = '.';
const FOLDER_SEPARATOR: char = '/';
const EXTENSION_SEPARATOR: char = '.';
/// Whether `name` is its own lowercase form, as [`str::to_lowercase`] reads
/// it.
pub(super) fn is_lowercase(name: &str) -> bool {
    name.chars().all(|char| char.to_lowercase().eq([char]))
}

/// Sort siblings so two machines with the same files assign the same suffixes.
pub(super) fn lowercase_tree(dir: &AnchoredDir) -> io::Result<usize> {
    let mut renamed = 0;
    let mut folders = vec![String::new()];
    while let Some(folder) = folders.pop() {
        let mut children = match dir.children(&folder) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                continue;
            }
            children => children?,
        };
        children.sort_by(|a, b| a.name.cmp(&b.name));
        let mut taken: HashSet<String> = children.iter().map(|child| child.name.clone()).collect();
        for child in children {
            let target = match child.name.strip_prefix(CASE_STAGE) {
                Some(target)
                    if !target.is_empty()
                        && !target.starts_with(HIDDEN_PREFIX)
                        && is_lowercase(target) =>
                {
                    target.to_owned()
                }
                Some(_) => continue,
                None if child.name.starts_with(HIDDEN_PREFIX) => continue,
                None => child.name.to_lowercase(),
            };
            let name = if target == child.name {
                child.name
            } else {
                let name = rename(dir, &folder, &child, &target, &mut taken)?;
                renamed += 1;
                name
            };
            if child.folder {
                folders.push(joined(&folder, &name));
            }
        }
    }
    Ok(renamed)
}

fn rename(
    dir: &AnchoredDir,
    folder: &str,
    child: &Child,
    target: &str,
    taken: &mut HashSet<String>,
) -> io::Result<String> {
    let from = joined(folder, &child.name);
    let mut source = from.clone();
    // Some case-insensitive volumes reject a case-only rename, others
    // report success but keep the original spelling in the listing.
    if !child.name.starts_with(CASE_STAGE) && !taken.contains(target) {
        match dir.rename_free(&from, target) {
            Ok(())
                if dir
                    .children(folder)?
                    .iter()
                    .any(|entry| entry.name == target) =>
            {
                taken.insert(target.to_owned());
                return Ok(target.to_owned());
            }
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let parked = format!("{CASE_STAGE}{target}");
        dir.rename_free(&from, &parked)?;
        source = joined(folder, &parked);
    }
    let mut count = 1;
    loop {
        let name = suffixed(target, child.folder, count);
        if !taken.contains(&name) {
            match dir.rename_free(&source, &name) {
                Ok(()) => {
                    if name != target {
                        warn!(%from, taken = %joined(folder, target), to = %joined(folder, &name), "the lowercase name was taken, so Caudra added a number");
                    }
                    taken.insert(name.clone());
                    return Ok(name);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        count += 1;
    }
}

/// `name` for `count` 1, and otherwise `name` with `-<count>` before the
/// extension of a file.
fn suffixed(name: &str, is_folder: bool, count: usize) -> String {
    if count == 1 {
        return name.to_owned();
    }
    match name.rsplit_once(EXTENSION_SEPARATOR) {
        Some((stem, extension)) if !is_folder && !stem.is_empty() => {
            format!("{stem}-{count}{EXTENSION_SEPARATOR}{extension}")
        }
        _ => format!("{name}-{count}"),
    }
}

fn joined(folder: &str, name: &str) -> String {
    match folder.is_empty() {
        true => name.to_owned(),
        false => format!("{folder}{FOLDER_SEPARATOR}{name}"),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use caudra_storage::anchored::AnchoredDir;
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{CASE_STAGE, is_lowercase, lowercase_tree, suffixed};

    const NOTES: &str = "memories";
    const BODY: &str = "Ship from main.";
    const OTHER_BODY: &str = "Ship from a tag.";
    const THIRD_BODY: &str = "Ship on Fridays.";

    fn notes(files: &[(&str, &str)]) -> (TempDir, AnchoredDir) {
        let root = tempdir().unwrap();
        let dir = AnchoredDir::new(root.path().to_path_buf(), NOTES.into());
        for (name, body) in files {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        (root, dir)
    }

    fn listed(dir: &AnchoredDir) -> Vec<(String, String)> {
        dir.list()
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|stat| {
                let body = fs::read_to_string(dir.path().join(&stat.name)).unwrap();
                (stat.name, body)
            })
            .collect()
    }

    fn owned(files: &[(&str, &str)]) -> Vec<(String, String)> {
        files
            .iter()
            .map(|(name, body)| ((*name).to_owned(), (*body).to_owned()))
            .collect()
    }

    #[test_case("release.md", true ; "lowercase")]
    #[test_case("Release.md", false ; "ascii_uppercase")]
    #[test_case("ärger.md", true ; "lowercase_umlaut")]
    #[test_case("Ärger.md", false ; "uppercase_umlaut")]
    #[test_case("ǅ.md", false ; "titlecase")]
    fn a_name_is_lowercase_when_lowercasing_keeps_it(name: &str, lowercase: bool) {
        assert_eq!(is_lowercase(name), lowercase);
        assert_eq!(name.to_lowercase() == name, lowercase);
    }

    #[test_case("release.md", false, 2, "release-2.md" ; "a_file")]
    #[test_case("notes", false, 3, "notes-3" ; "a_file_without_extension")]
    #[test_case("v1.2", true, 2, "v1.2-2" ; "a_folder")]
    #[test_case("release.md", false, 1, "release.md" ; "the_first")]
    fn a_suffix_goes_before_the_extension(name: &str, folder: bool, count: usize, expected: &str) {
        assert_eq!(suffixed(name, folder, count), expected);
    }

    #[test_case(&[("Release.md", BODY)], &[("release.md", BODY)] ; "a_note")]
    #[test_case(&[("Ops/Deploy/Release.md", BODY), ("Ops/notes.md", OTHER_BODY)], &[("ops/deploy/release.md", BODY), ("ops/notes.md", OTHER_BODY)] ; "nested_folders")]
    #[test_case(&[("Ärger.md", BODY)], &[("ärger.md", BODY)] ; "a_non_ascii_name")]
    #[test_case(&[("Release.md", BODY), ("release.md", OTHER_BODY)], &[("release-2.md", BODY), ("release.md", OTHER_BODY)] ; "a_taken_name")]
    #[test_case(&[("RELEASE.md", THIRD_BODY), ("Release.md", BODY), ("release.md", OTHER_BODY)], &[("release-2.md", THIRD_BODY), ("release-3.md", BODY), ("release.md", OTHER_BODY)] ; "two_taken_names")]
    #[test_case(&[("Ops/a.md", BODY), ("ops/a.md", OTHER_BODY)], &[("ops-2/a.md", BODY), ("ops/a.md", OTHER_BODY)] ; "a_taken_folder")]
    fn every_name_becomes_lowercase(files: &[(&str, &str)], expected: &[(&str, &str)]) {
        let (_root, dir) = notes(files);

        // A case-insensitive volume cannot hold the collision fixtures.
        if listed(&dir).len() != files.len() {
            return;
        }
        let renamed = lowercase_tree(&dir).unwrap();

        assert!(renamed > 0);
        assert_eq!(listed(&dir), owned(expected));
        assert_eq!(lowercase_tree(&dir).unwrap(), 0);
        assert_eq!(listed(&dir), owned(expected));
    }

    #[test]
    fn a_rename_cut_short_is_finished() {
        let parked = format!("{CASE_STAGE}release.md");
        let (_root, dir) = notes(&[(&parked, BODY), ("ops.md", OTHER_BODY)]);

        assert_eq!(lowercase_tree(&dir).unwrap(), 1);

        assert_eq!(
            listed(&dir),
            owned(&[("ops.md", OTHER_BODY), ("release.md", BODY)])
        );
    }

    #[test]
    fn a_rename_cut_short_never_replaces_a_note() {
        let parked = format!("{CASE_STAGE}release.md");
        let (_root, dir) = notes(&[(&parked, BODY), ("release.md", OTHER_BODY)]);

        lowercase_tree(&dir).unwrap();

        assert_eq!(
            listed(&dir),
            owned(&[("release-2.md", BODY), ("release.md", OTHER_BODY)])
        );
    }

    #[test]
    fn a_missing_folder_renames_nothing() {
        let (_root, dir) = notes(&[]);
        assert_eq!(lowercase_tree(&dir).unwrap(), 0);
    }
}
