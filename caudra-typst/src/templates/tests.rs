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
const MEMO: &str = "memo";
const NESTED_MAIN: &str = "letters/src/okafor.typ";
const SECOND_MAIN: &str = "letters/second.typ";
const THIRD_MAIN: &str = "letters/third.typ";
const LOGO: &str = "logo.svg";
const LOGO_TEXT: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"/>";
const WITHHELD: &str = "a rule denies reading it";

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

/// Asserts that the document `main` of the project at `project` lays out without diagnostics.
fn compiles_cleanly(project: &Path, main: &str) {
    let compiled = compile(&Request {
        root: project.to_path_buf(),
        main: main.to_owned(),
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
            cache: project.join(".cache"),
            data: None,
        },
        system_fonts: false,
    })
    .unwrap();
    assert!(compiled.page_count > 0);
    assert!(
        compiled.diagnostics.is_empty(),
        "{main}: {:#?}",
        compiled.diagnostics
    );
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
    compiles_cleanly(project.path(), &main);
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
    fs::create_dir(user.path().join(".hidden")).unwrap();
    write_template(user.path(), "memo", OWN_DESCRIPTION, OWN_TEXT, &[]);
    let catalog = Catalog::from_dirs(Some(user.path()), None);
    assert_eq!(catalog.skipped.len(), 1, "{:?}", catalog.skipped);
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

#[cfg(unix)]
#[test_case(PROJECT_DIR, "" ; "the_caudra_folder")]
#[test_case(".caudra/typst-templates", TEMPLATES_SUBDIR ; "the_templates_folder")]
fn a_project_templates_folder_that_links_out_of_the_project_is_skipped(link: &str, target: &str) {
    use std::os::unix::fs::symlink;

    let (project, outside) = (project(), TempDir::new().unwrap());
    let outside_templates = outside.path().join(TEMPLATES_SUBDIR);
    write_template(&outside_templates, MEMO, OWN_DESCRIPTION, OWN_TEXT, &[]);
    let link = project.path().join(link);
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(outside.path().join(target), &link).unwrap();
    let catalog = Catalog::below(None, project.path());
    assert_eq!(catalog.skipped.len(), 1, "{:?}", catalog.skipped);
    assert_eq!(catalog.summaries().len(), BUILTIN_NAMES.len());
}

#[cfg(unix)]
#[test]
fn a_project_templates_folder_linked_inside_the_project_is_read() {
    use std::os::unix::fs::symlink;

    let project = project();
    let shared = project.path().join("shared");
    write_template(&shared, MEMO, OWN_DESCRIPTION, OWN_TEXT, &[]);
    fs::create_dir(project.path().join(PROJECT_DIR)).unwrap();
    symlink(&shared, project_dir(project.path())).unwrap();
    let catalog = Catalog::below(None, project.path());
    assert!(catalog.skipped.is_empty(), "{:?}", catalog.skipped);
    assert_eq!(summary(&catalog.summaries(), MEMO).source, Source::Project);
}

#[cfg(unix)]
#[test]
fn a_user_templates_folder_that_links_out_of_the_config_folder_is_skipped() {
    use std::os::unix::fs::symlink;

    let (config, outside, project) = (TempDir::new().unwrap(), TempDir::new().unwrap(), project());
    write_template(outside.path(), MEMO, OWN_DESCRIPTION, OWN_TEXT, &[]);
    symlink(outside.path(), config.path().join(TEMPLATES_SUBDIR)).unwrap();
    let catalog = Catalog::below(Some(config.path()), project.path());
    assert_eq!(catalog.skipped.len(), 1, "{:?}", catalog.skipped);
    assert_eq!(catalog.summaries().len(), BUILTIN_NAMES.len());
}

#[test]
fn a_nested_starting_file_keeps_its_folder_so_its_imports_work() {
    let (user, project) = (TempDir::new().unwrap(), project());
    let package = user.path().join(MEMO);
    fs::create_dir_all(package.join("template/src")).unwrap();
    fs::write(
        package.join(MANIFEST_FILE),
        manifest(MEMO, OWN_DESCRIPTION).replace("\"main.typ\"", "\"src/main.typ\""),
    )
    .unwrap();
    fs::write(
        package.join("template/src/main.typ"),
        "#import \"util.typ\": greet\n#greet()\n",
    )
    .unwrap();
    fs::write(
        package.join("template/src/util.typ"),
        "#let greet() = [Hello]\n",
    )
    .unwrap();
    let plan = Catalog::from_dirs(Some(user.path()), None)
        .plan(MEMO, project.path(), MAIN)
        .unwrap();
    assert_eq!(plan.main(), NESTED_MAIN);
    plan.create().unwrap();
    compiles_cleanly(project.path(), NESTED_MAIN);
}

#[test]
fn a_file_already_there_with_the_same_bytes_is_shared() {
    let (user, project) = (TempDir::new().unwrap(), project());
    write_template(
        user.path(),
        MEMO,
        OWN_DESCRIPTION,
        OWN_TEXT,
        &[(LOGO, LOGO_TEXT)],
    );
    let catalog = Catalog::from_dirs(Some(user.path()), None);
    catalog
        .plan(MEMO, project.path(), MAIN)
        .unwrap()
        .create()
        .unwrap();
    let second = catalog
        .plan(MEMO, project.path(), SECOND_MAIN)
        .unwrap()
        .create()
        .unwrap();
    assert_eq!(second, [SECOND_MAIN]);

    fs::write(project.path().join("letters").join(LOGO), OWN_TEXT).unwrap();
    let refused = catalog
        .plan(MEMO, project.path(), THIRD_MAIN)
        .err()
        .unwrap();
    assert_eq!(
        refused,
        TemplateError::Exists(vec![format!("letters/{LOGO}")])
    );
}

#[test]
fn a_skipped_template_hides_the_builtin_one_of_its_name() {
    let project_folder = TempDir::new().unwrap();
    let broken = project_folder.path().join(LETTER);
    fs::create_dir(&broken).unwrap();
    fs::write(
        broken.join(MANIFEST_FILE),
        "[package]\nname = \"letter\"\nversion = \"0.1.0\"\nentrypoint = \"lib.typ\"\n",
    )
    .unwrap();
    let catalog = Catalog::from_dirs(None, Some(project_folder.path()));
    assert!(
        catalog
            .summaries()
            .iter()
            .all(|template| template.name != LETTER)
    );
    let refused = catalog.plan(LETTER, project().path(), MAIN).err().unwrap();
    assert!(
        matches!(refused, TemplateError::Malformed { ref why, .. } if why.contains(NO_TEMPLATE_SECTION)),
        "{refused}"
    );
}

#[test]
fn a_withheld_template_cannot_be_used() {
    let user = TempDir::new().unwrap();
    write_template(user.path(), LETTER, OWN_DESCRIPTION, OWN_TEXT, &[]);
    let mut catalog = Catalog::from_dirs(Some(user.path()), None);
    let manifests = catalog.manifests(Source::User);
    assert_eq!(manifests.len(), 1);
    assert_eq!(
        manifests[0].1,
        user.path()
            .join(LETTER)
            .join(MANIFEST_FILE)
            .canonicalize()
            .unwrap()
    );
    catalog.withhold(LETTER, WITHHELD);
    let refused = catalog.plan(LETTER, project().path(), MAIN).err().unwrap();
    assert!(
        matches!(refused, TemplateError::Malformed { ref why, .. } if why.contains(WITHHELD)),
        "{refused}"
    );
}

#[test]
fn a_plan_names_the_files_it_copies_from() {
    let (user, project) = (TempDir::new().unwrap(), project());
    write_template(
        user.path(),
        MEMO,
        OWN_DESCRIPTION,
        OWN_TEXT,
        &[(LOGO, LOGO_TEXT)],
    );
    let catalog = Catalog::from_dirs(Some(user.path()), None);
    let mut sources = catalog
        .plan(MEMO, project.path(), MAIN)
        .unwrap()
        .sources()
        .to_vec();
    sources.sort();
    let template = user
        .path()
        .join(MEMO)
        .join("template")
        .canonicalize()
        .unwrap();
    assert_eq!(sources, [template.join(LOGO), template.join("main.typ")]);
    assert!(
        catalog
            .plan(LETTER, project.path(), MAIN)
            .unwrap()
            .sources()
            .is_empty()
    );
}

#[test]
fn a_manifest_past_its_bound_is_skipped() {
    let user = TempDir::new().unwrap();
    write_template(user.path(), MEMO, OWN_DESCRIPTION, OWN_TEXT, &[]);
    let manifest_path = user.path().join(MEMO).join(MANIFEST_FILE);
    let mut text = fs::read_to_string(&manifest_path).unwrap();
    text.push_str(&format!("# {}\n", "x".repeat(MAX_MANIFEST_BYTES as usize)));
    fs::write(&manifest_path, text).unwrap();
    let catalog = Catalog::from_dirs(Some(user.path()), None);
    assert_eq!(catalog.skipped.len(), 1, "{:?}", catalog.skipped);
    assert_eq!(catalog.summaries().len(), BUILTIN_NAMES.len());
}

#[test]
fn descriptions_are_held_to_the_catalog_text_bound() {
    let user = TempDir::new().unwrap();
    let long = "d".repeat(MAX_CATALOG_TEXT_BYTES / 2);
    for name in ["alpha", "beta", "gamma"] {
        write_template(user.path(), name, &long, OWN_TEXT, &[]);
    }
    let summaries = Catalog::from_dirs(Some(user.path()), None).summaries();
    let held: usize = summaries
        .iter()
        .map(|template| template.description.len())
        .sum();
    assert!(held <= MAX_CATALOG_TEXT_BYTES, "{held}");
    assert_eq!(summaries.len(), BUILTIN_NAMES.len() + 3);
}

#[cfg(unix)]
#[test]
fn a_folder_that_leads_elsewhere_after_planning_is_refused() {
    use std::os::unix::fs::symlink;

    let (user, project) = (TempDir::new().unwrap(), project());
    write_template(user.path(), MEMO, OWN_DESCRIPTION, OWN_TEXT, &[]);
    let plan = Catalog::from_dirs(Some(user.path()), None)
        .plan(MEMO, project.path(), MAIN)
        .unwrap();
    let elsewhere = project.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    symlink(&elsewhere, project.path().join("letters")).unwrap();
    let refused = plan.create().err().unwrap();
    assert!(
        matches!(refused, TemplateError::Write { ref why, .. } if why == FOLDER_CHANGED),
        "{refused}"
    );
    assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
}
