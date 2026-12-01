use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use tempfile::TempDir;
use test_case::test_case;

use super::*;
use crate::{Now, OutputOptions, PackageDirs, Request, compile};

const BUILTIN_NAMES: [&str; 7] = [
    "cv", "invoice", "letter", "math", "paper", "report", "slides",
];
const LETTER: &str = "letter";
const MAIN: &str = "letters/okafor.typ";
const NEW_YEAR_2026: i64 = 1_767_225_600;
const OWN_DESCRIPTION: &str = "our own letter";
const PROJECT_DESCRIPTION: &str = "the project's letter";
const OWN_TEXT: &str = "= Our letter\n";
const NO_TEMPLATE_SECTION: &str = "has no [template] section";
const NO_SUCH_TEMPLATE: &str = "memo";

fn manifest(name: &str, description: &str) -> String {
    format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nentrypoint = \"lib.typ\"\ndescription = \"{description}\"\n\n[template]\npath = \"template\"\nentrypoint = \"main.typ\"\n"
    )
}

/// Writes a template `name` below `folder` whose starter file holds `text`, with `extra` beside it.
fn write_template(
    folder: &Path,
    name: &str,
    description: &str,
    text: &str,
    extra: &[(&str, &str)],
) {
    let package = folder.join(name);
    fs::create_dir_all(package.join("template")).unwrap();
    fs::write(package.join(MANIFEST_FILE), manifest(name, description)).unwrap();
    fs::write(package.join("template/main.typ"), text).unwrap();
    for (path, contents) in extra {
        let path = package.join("template").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
}

fn project() -> TempDir {
    TempDir::new().unwrap()
}

fn summary<'a>(summaries: &'a [Summary], name: &str) -> &'a Summary {
    summaries
        .iter()
        .find(|summary| summary.name == name)
        .unwrap()
}

#[test]
fn the_builtin_templates_are_listed_by_name_with_descriptions() {
    let catalog = Catalog::from_dirs(None, None);
    let summaries = catalog.summaries();
    let names: Vec<&str> = summaries
        .iter()
        .map(|summary| summary.name.as_str())
        .collect();
    assert_eq!(names, BUILTIN_NAMES);
    assert!(catalog.skipped.is_empty(), "{:?}", catalog.skipped);
    for summary in &summaries {
        assert_eq!(summary.source, Source::Builtin);
        assert!(!summary.description.is_empty(), "{}", summary.name);
    }
}

#[test_case("cv")]
#[test_case("invoice")]
#[test_case("letter")]
#[test_case("math")]
#[test_case("paper")]
#[test_case("report")]
#[test_case("slides")]
fn a_document_started_from_a_builtin_template_compiles_without_diagnostics(name: &str) {
    let project = project();
    let main = format!("documents/{name}.typ");
    let plan = Catalog::from_dirs(None, None)
        .plan(name, project.path(), &main)
        .unwrap();
    assert_eq!(plan.create().unwrap(), std::slice::from_ref(&main));
    let compiled = compile(&Request {
        root: project.path().to_path_buf(),
        main,
        inputs: BTreeMap::new(),
        now: Now {
            unix_seconds: NEW_YEAR_2026,
            local_offset_seconds: 0,
        },
        output: OutputOptions {
            layout_only: true,
            ..OutputOptions::default()
        },
        packages: PackageDirs {
            cache: project.path().join(".cache"),
            data: None,
        },
        system_fonts: false,
    })
    .unwrap();
    assert!(compiled.page_count > 0);
    assert!(
        compiled.diagnostics.is_empty(),
        "{name}: {:#?}",
        compiled.diagnostics
    );
}

#[test]
fn a_project_template_overrides_the_users_which_overrides_the_builtin_one() {
    let (user, project_folder) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    write_template(user.path(), LETTER, OWN_DESCRIPTION, OWN_TEXT, &[]);
    write_template(user.path(), "memo", OWN_DESCRIPTION, OWN_TEXT, &[]);
    let users = Catalog::from_dirs(Some(user.path()), None).summaries();
    assert_eq!(summary(&users, LETTER).source, Source::User);
    assert_eq!(summary(&users, LETTER).description, OWN_DESCRIPTION);
    assert_eq!(summary(&users, "memo").source, Source::User);

    write_template(
        project_folder.path(),
        LETTER,
        PROJECT_DESCRIPTION,
        OWN_TEXT,
        &[],
    );
    let both = Catalog::from_dirs(Some(user.path()), Some(project_folder.path())).summaries();
    assert_eq!(summary(&both, LETTER).source, Source::Project);
    assert_eq!(summary(&both, LETTER).description, PROJECT_DESCRIPTION);
    assert_eq!(summary(&both, "cv").source, Source::Builtin);
    assert_eq!(both.len(), BUILTIN_NAMES.len() + 1);
}

#[test]
fn a_malformed_template_is_skipped_with_a_warning_and_the_rest_are_listed() {
    let user = TempDir::new().unwrap();
    let broken = user.path().join("broken");
    fs::create_dir(&broken).unwrap();
    fs::write(
        broken.join(MANIFEST_FILE),
        "[package]\nname = \"broken\"\nversion = \"0.1.0\"\nentrypoint = \"lib.typ\"\n",
    )
    .unwrap();
    fs::write(user.path().join("stray.txt"), "not a template").unwrap();
    write_template(user.path(), "memo", OWN_DESCRIPTION, OWN_TEXT, &[]);
    let catalog = Catalog::from_dirs(Some(user.path()), None);
    assert_eq!(catalog.skipped.len(), 2, "{:?}", catalog.skipped);
    assert!(
        catalog
            .skipped
            .iter()
            .any(|why| why.contains(NO_TEMPLATE_SECTION))
    );
    assert_eq!(catalog.summaries().len(), BUILTIN_NAMES.len() + 1);
}

#[test]
fn a_template_copies_its_folder_and_starts_at_the_named_file() {
    let (user, project) = (TempDir::new().unwrap(), project());
    write_template(
        user.path(),
        "memo",
        OWN_DESCRIPTION,
        OWN_TEXT,
        &[("parts/body.typ", "Body\n")],
    );
    let plan = Catalog::from_dirs(Some(user.path()), None)
        .plan("memo", project.path(), MAIN)
        .unwrap();
    assert_eq!(plan.main(), MAIN);
    assert_eq!(plan.paths().len(), 2);
    let mut created = plan.create().unwrap();
    created.sort();
    assert_eq!(created, ["letters/okafor.typ", "letters/parts/body.typ"]);
    assert_eq!(
        fs::read_to_string(project.path().join(MAIN)).unwrap(),
        OWN_TEXT
    );
}

#[test]
fn a_template_never_replaces_a_file() {
    let project = project();
    fs::create_dir_all(project.path().join("letters")).unwrap();
    fs::write(project.path().join(MAIN), OWN_TEXT).unwrap();
    let refused = Catalog::from_dirs(None, None)
        .plan(LETTER, project.path(), MAIN)
        .err()
        .unwrap();
    assert_eq!(refused, TemplateError::Exists(vec![MAIN.to_owned()]));
    assert_eq!(
        fs::read_to_string(project.path().join(MAIN)).unwrap(),
        OWN_TEXT
    );
}

#[test_case("../outside.typ" ; "a_parent_folder")]
#[test_case("/etc/letter.typ" ; "an_absolute_path")]
fn a_path_outside_the_project_is_refused(main: &str) {
    let project = project();
    let refused = Catalog::from_dirs(None, None)
        .plan(LETTER, project.path(), main)
        .err()
        .unwrap();
    assert_eq!(refused, TemplateError::Outside(main.to_owned()));
}

#[test]
fn a_path_that_is_not_a_typst_file_is_refused() {
    let refused = Catalog::from_dirs(None, None)
        .plan(LETTER, project().path(), "letter.md")
        .err()
        .unwrap();
    assert_eq!(refused, TemplateError::NotTypst("letter.md".to_owned()));
}

#[test]
fn an_unknown_template_names_the_known_ones() {
    let refused = Catalog::from_dirs(None, None)
        .plan(NO_SUCH_TEMPLATE, project().path(), MAIN)
        .err()
        .unwrap();
    assert!(
        refused.to_string().contains("cv, invoice, letter"),
        "{refused}"
    );
}

#[test]
fn a_template_past_the_file_bound_is_refused() {
    let user = TempDir::new().unwrap();
    let extra: Vec<(String, &str)> = (0..MAX_TEMPLATE_FILES)
        .map(|index| (format!("part-{index}.typ"), "x"))
        .collect();
    let extra: Vec<(&str, &str)> = extra
        .iter()
        .map(|(path, text)| (path.as_str(), *text))
        .collect();
    write_template(user.path(), "memo", OWN_DESCRIPTION, OWN_TEXT, &extra);
    let refused = Catalog::from_dirs(Some(user.path()), None)
        .plan("memo", project().path(), MAIN)
        .err()
        .unwrap();
    assert!(
        matches!(refused, TemplateError::Malformed { ref why, .. } if why.contains("files")),
        "{refused}"
    );
}

#[cfg(unix)]
#[test]
fn a_link_out_of_a_template_is_refused() {
    use std::os::unix::fs::symlink;

    let (user, outside) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    fs::write(outside.path().join("secret.txt"), "secret").unwrap();
    write_template(user.path(), "memo", OWN_DESCRIPTION, OWN_TEXT, &[]);
    symlink(
        outside.path().join("secret.txt"),
        user.path().join("memo/template/secret.txt"),
    )
    .unwrap();
    let project = project();
    let refused = Catalog::from_dirs(Some(user.path()), None)
        .plan("memo", project.path(), MAIN)
        .err()
        .unwrap();
    assert!(
        matches!(refused, TemplateError::Malformed { .. }),
        "{refused}"
    );
    assert!(!project.path().join("letters").exists());
}

#[cfg(unix)]
#[test]
fn a_template_folder_that_links_out_of_the_templates_folder_is_skipped() {
    use std::os::unix::fs::symlink;

    let (user, outside) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    write_template(outside.path(), "memo", OWN_DESCRIPTION, OWN_TEXT, &[]);
    symlink(outside.path().join("memo"), user.path().join("memo")).unwrap();
    let catalog = Catalog::from_dirs(Some(user.path()), None);
    assert_eq!(catalog.skipped.len(), 1, "{:?}", catalog.skipped);
    assert_eq!(catalog.summaries().len(), BUILTIN_NAMES.len());
}
