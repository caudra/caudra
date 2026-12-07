//! The apps pstack ships as sources. `apps.checkout("pstack/<name>")` writes one into a draft
//! directory, where the agent fills in the user's directories and sessions, tests it, and
//! publishes it as the user's own app.

use include_dir::{Dir, include_dir};

static APPS: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/apps");

/// The names of the bundled apps, sorted.
pub fn app_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = APPS.dirs().filter_map(|dir| dir.path().to_str()).collect();
    names.sort_unstable();
    names
}

/// Every file of the bundled app `name` by its `/`-separated path in the app's directory, or
/// `None` when pstack ships no app of that name.
pub fn app_files(name: &str) -> Option<Vec<(String, Vec<u8>)>> {
    let dir = APPS.dirs().find(|dir| dir.path().to_str() == Some(name))?;
    let mut files = Vec::new();
    collect(dir, dir, &mut files);
    Some(files)
}

fn collect(root: &Dir<'static>, dir: &Dir<'static>, files: &mut Vec<(String, Vec<u8>)>) {
    for file in dir.files() {
        if let Ok(relative) = file.path().strip_prefix(root.path()) {
            let path: Vec<_> = relative.iter().filter_map(|part| part.to_str()).collect();
            files.push((path.join("/"), file.contents().to_vec()));
        }
    }
    for child in dir.dirs() {
        collect(root, child, files);
    }
}

#[cfg(test)]
mod tests {
    use caudra_apps::{Bundle, run_tests, validate};
    use test_case::test_case;

    use super::*;

    const APP_SOURCE: &str = "app.ts";
    const TEST_FILE: &str = "tests/poll_with_nothing_watched.json";

    #[test]
    fn pstack_ships_benny_and_watch_pr() {
        assert_eq!(app_names(), ["benny", "watch_pr"]);
    }

    #[test]
    fn an_apps_files_are_relative_to_its_directory() {
        let files = app_files("watch_pr").unwrap();
        let paths: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
        assert!(paths.contains(&APP_SOURCE));
        assert!(paths.contains(&TEST_FILE));
    }

    #[test]
    fn an_unknown_app_has_no_files() {
        assert!(app_files("nope").is_none());
    }

    #[test_case("benny" ; "benny")]
    #[test_case("watch_pr" ; "watch_pr")]
    fn a_bundled_app_validates_and_passes_its_tests(name: &str) {
        let bundle = Bundle::new(app_files(name).unwrap()).unwrap();
        let report = validate(&bundle).unwrap();
        assert!(report.is_ok(), "{:#?}", report.diagnostics);
        assert_eq!(
            report.meta.as_ref().map(|meta| meta.name.as_str()),
            Some(name)
        );
        let results = run_tests(&bundle).unwrap();
        assert!(!results.is_empty());
        let failed: Vec<_> = results.iter().filter(|result| !result.passed()).collect();
        assert!(failed.is_empty(), "{failed:#?}");
    }
}
