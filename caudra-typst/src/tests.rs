use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use test_case::test_case;

use super::*;

const MAIN: &str = "main.typ";
const PDF_MAGIC: &[u8] = b"%PDF-";
const PNG_MAGIC: &[u8] = b"\x89PNG";
const SVG_START: &[u8] = b"<svg";
const HELLO: &str = "= Hello\nSome *text* and $x^2$.\n";
const SECRET: &str = "outside the project";
const OUTSIDE: &str = "outside.txt";
const MISSING_PACKAGE: &str = "@preview/caudra-not-a-package:0.1.0";
const UNKNOWN_VARIABLE: &str = "unknown variable: nonexistent";
const UNKNOWN_FONT: &str = "unknown font family: caudra-no-such-font";
/// 2024-01-01T23:30:00Z, which is already January 2nd an hour east of UTC.
const LATE_ON_NEW_YEARS_DAY: i64 = 1_704_151_800;
const ONE_HOUR_EAST: i32 = 3600;
/// Fewer bytes than any document's output.
const TINY_OUTPUT: usize = 16;

struct Project {
    directory: TempDir,
}

impl Project {
    fn new(main: &str) -> Self {
        let directory = TempDir::new().unwrap();
        fs::create_dir(directory.path().join("project")).unwrap();
        let project = Self { directory };
        project.write(MAIN, main);
        project
    }

    fn root(&self) -> PathBuf {
        self.directory.path().join("project")
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.root().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn request(&self, output: OutputOptions) -> Request {
        Request {
            root: self.root(),
            main: MAIN.to_owned(),
            inputs: BTreeMap::new(),
            now: Now {
                unix_seconds: LATE_ON_NEW_YEARS_DAY,
                local_offset_seconds: 0,
            },
            output,
            packages: PackageDirs {
                cache: self.directory.path().join("cache"),
                data: None,
            },
            system_fonts: false,
        }
    }

    fn compile(&self, output: OutputOptions) -> Result<Compiled, CompileError> {
        compile(&self.request(output))
    }

    fn compile_as(&self, format: Format) -> Compiled {
        self.compile(OutputOptions {
            format,
            ..OutputOptions::default()
        })
        .unwrap()
    }
}

fn pages(first: usize, last: usize) -> Option<Vec<PageRange>> {
    Some(vec![PageRange {
        first: NonZeroUsize::new(first),
        last: NonZeroUsize::new(last),
    }])
}

fn errors(compiled: &Compiled) -> Vec<&str> {
    compiled
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .map(|diagnostic| diagnostic.message.as_str())
        .collect()
}

#[test]
fn the_version_is_the_one_compiled_with() {
    let version = typst::utils::version();
    assert_eq!(
        format!(
            "{}.{}.{}",
            version.major(),
            version.minor(),
            version.patch()
        ),
        TYPST_VERSION
    );
}

#[test_case(Format::Pdf, PDF_MAGIC ; "pdf")]
#[test_case(Format::Png, PNG_MAGIC ; "png")]
#[test_case(Format::Svg, SVG_START ; "svg")]
fn a_document_compiles_to_each_format(format: Format, start: &[u8]) {
    let compiled = Project::new(HELLO).compile_as(format);
    assert!(compiled.succeeded(), "{:?}", compiled.diagnostics);
    assert_eq!(compiled.page_count, 1);
    assert_eq!(compiled.output.len(), 1);
    assert!(compiled.output[0].starts_with(start));
    assert_eq!(compiled.files, [MAIN]);
}

#[test]
fn an_error_points_at_its_line_and_columns() {
    let compiled = Project::new("Hello\n  #nonexistent\n").compile_as(Format::Pdf);
    assert!(compiled.output.is_empty());
    let [error] = compiled.diagnostics.as_slice() else {
        panic!("{:?}", compiled.diagnostics);
    };
    assert_eq!(error.severity, Severity::Error);
    assert_eq!(error.message, UNKNOWN_VARIABLE);
    assert_eq!(
        error.location,
        Some(Location {
            file: MAIN.to_owned(),
            start: Position { line: 2, column: 4 },
            end: Position {
                line: 2,
                column: 15
            },
        })
    );
}

#[test]
fn an_error_in_an_included_file_names_that_file_and_the_import_in_its_trace() {
    let project = Project::new("#import \"chapter.typ\": f\n#f()\n");
    project.write("chapter.typ", "#let f() = nonexistent\n");
    let compiled = project.compile_as(Format::Pdf);
    let error = &compiled.diagnostics[0];
    assert_eq!(error.message, UNKNOWN_VARIABLE);
    assert_eq!(error.location.as_ref().unwrap().file, "chapter.typ");
    assert!(
        error
            .trace
            .iter()
            .any(|entry| entry.location.as_ref().is_some_and(|at| at.file == MAIN)),
        "{:?}",
        error.trace
    );
}

#[test]
fn a_warning_leaves_the_output() {
    let compiled =
        Project::new("#set text(font: \"caudra-no-such-font\")\nHi\n").compile_as(Format::Pdf);
    assert!(compiled.succeeded());
    assert_eq!(compiled.output.len(), 1);
    let warning = &compiled.diagnostics[0];
    assert_eq!(warning.severity, Severity::Warning);
    assert_eq!(warning.message, UNKNOWN_FONT);
    assert_eq!(warning.location.as_ref().unwrap().start.line, 1);
}

#[test]
fn the_files_a_compilation_asked_for_are_listed_missing_ones_too() {
    let project = Project::new(
        "#include \"chapter.typ\"\n#read(\"data.csv\")\n#if false { read(\"later.txt\") }\n#let maybe = read(\"absent.txt\")\n",
    );
    project.write("chapter.typ", "Chapter\n");
    project.write("data.csv", "a,b\n");
    let compiled = project.compile_as(Format::Pdf);
    assert_eq!(
        compiled.files,
        ["absent.txt", "chapter.typ", "data.csv", MAIN]
    );
}

#[test]
fn the_files_a_compilation_opened_are_named_where_their_links_led() {
    let project = Project::new("#read(\"link.csv\")\n#let maybe = read(\"absent.txt\")\n");
    project.write("data/real.csv", "a,b\n");
    symlink(
        &project.root().join("data/real.csv"),
        &project.root().join("link.csv"),
    );
    let compiled = project.compile_as(Format::Pdf);
    let root = project.root().canonicalize().unwrap();
    assert_eq!(
        compiled.opened,
        [root.join("data/real.csv"), root.join(MAIN)]
    );
}

#[test_case("../outside.txt" ; "a_parent_path")]
#[test_case("link.txt" ; "a_link_that_leads_out")]
#[test_case("folder/link.txt" ; "a_link_in_a_folder_that_leads_out")]
fn a_file_outside_the_project_is_refused(path: &str) {
    let project = Project::new(&format!("#read(\"{path}\")\n"));
    fs::write(project.directory.path().join(OUTSIDE), SECRET).unwrap();
    for link in ["link.txt", "folder/link.txt"] {
        let link = project.root().join(link);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&project.directory.path().join(OUTSIDE), &link);
    }
    let compiled = project.compile_as(Format::Svg);
    assert!(!compiled.succeeded(), "{:?}", compiled.diagnostics);
    assert!(compiled.output.is_empty());
}

/// Typst reads an absolute path from the project root, so it never names a file elsewhere.
#[test]
fn an_absolute_path_stays_in_the_project() {
    let project = Project::new("");
    let outside = project.directory.path().join(OUTSIDE);
    fs::write(&outside, SECRET).unwrap();
    project.write(MAIN, &format!("#read(\"{}\")\n", outside.display()));
    let compiled = project.compile_as(Format::Pdf);
    assert!(!compiled.succeeded());
    assert!(
        errors(&compiled)[0].starts_with("file not found"),
        "{:?}",
        compiled.diagnostics
    );
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(windows)]
fn symlink(target: &Path, link: &Path) {
    std::os::windows::fs::symlink_file(target, link).unwrap();
}

#[test]
fn a_missing_package_is_named_without_a_download() {
    let project = Project::new(&format!("#import \"{MISSING_PACKAGE}\": *\n"));
    let compiled = project.compile_as(Format::Pdf);
    assert!(!compiled.succeeded());
    assert!(compiled.needs_packages());
    assert_eq!(
        compiled
            .missing_packages
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [MISSING_PACKAGE]
    );
    assert!(!project.directory.path().join("cache").exists());
}

#[test]
fn a_cached_package_is_imported() {
    let project = Project::new("#import \"@preview/greeting:0.1.0\": greet\n#greet()\n");
    let package = project
        .directory
        .path()
        .join("cache/preview/greeting/0.1.0");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        package.join("typst.toml"),
        "[package]\nname = \"greeting\"\nversion = \"0.1.0\"\nentrypoint = \"lib.typ\"\n",
    )
    .unwrap();
    fs::write(package.join("lib.typ"), "#let greet() = [Hello]\n").unwrap();
    let compiled = project.compile_as(Format::Pdf);
    assert!(compiled.succeeded(), "{:?}", compiled.diagnostics);
    assert!(!compiled.needs_packages());
    assert_eq!(compiled.files, [MAIN]);
}

#[test]
fn an_error_in_a_package_names_the_package_file() {
    let project = Project::new("#import \"@preview/broken:0.1.0\": f\n#f()\n");
    let package = project.directory.path().join("cache/preview/broken/0.1.0");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        package.join("typst.toml"),
        "[package]\nname = \"broken\"\nversion = \"0.1.0\"\nentrypoint = \"lib.typ\"\n",
    )
    .unwrap();
    fs::write(package.join("lib.typ"), "#let f() = nonexistent\n").unwrap();
    let compiled = project.compile_as(Format::Pdf);
    assert_eq!(
        compiled.diagnostics[0].location.as_ref().unwrap().file,
        "@preview/broken:0.1.0/lib.typ"
    );
}

#[test]
fn inputs_and_today_come_from_the_request() {
    let project = Project::new(
        "#assert.eq(sys.inputs.name, \"Ada\")\n#assert.eq(datetime.today(), datetime(year: 2024, month: 1, day: 2))\n#assert.eq(datetime.today(offset: 0), datetime(year: 2024, month: 1, day: 1))\n",
    );
    let mut request = project.request(OutputOptions::default());
    request.inputs.insert("name".to_owned(), "Ada".to_owned());
    request.now.local_offset_seconds = ONE_HOUR_EAST;
    let compiled = compile(&request).unwrap();
    assert!(compiled.succeeded(), "{:?}", compiled.diagnostics);
}

#[test_case(Format::Png ; "png")]
#[test_case(Format::Svg ; "svg")]
fn only_the_selected_pages_are_rendered(format: Format) {
    let project = Project::new("One\n#pagebreak()\nTwo\n#pagebreak()\nThree\n");
    let compiled = project
        .compile(OutputOptions {
            format,
            pages: pages(2, 0),
            ..OutputOptions::default()
        })
        .unwrap();
    assert_eq!(compiled.page_count, 3);
    assert_eq!(compiled.pages, [2, 3]);
    assert_eq!(compiled.output.len(), 2);
}

#[test]
fn a_selection_of_a_pdf_holds_only_those_pages() {
    let project = Project::new("One\n#pagebreak()\nTwo\n");
    let whole = project.compile_as(Format::Pdf);
    let first = project
        .compile(OutputOptions {
            pages: pages(1, 1),
            ..OutputOptions::default()
        })
        .unwrap();
    assert!(first.output[0].len() < whole.output[0].len());
}

#[test]
fn a_pdf_conforms_to_the_standard_asked_for() {
    let compiled = Project::new(HELLO)
        .compile(OutputOptions {
            pdf_standards: vec![PdfStandard::A_2b],
            ..OutputOptions::default()
        })
        .unwrap();
    assert!(compiled.succeeded(), "{:?}", compiled.diagnostics);
    assert!(compiled.output[0].starts_with(PDF_MAGIC));
}

#[test]
fn an_accessible_standard_refuses_a_page_selection() {
    let refused = Project::new(HELLO).compile(OutputOptions {
        pages: pages(1, 1),
        pdf_standards: vec![PdfStandard::Ua_1],
        ..OutputOptions::default()
    });
    assert!(
        matches!(refused, Err(CompileError::PdfStandards(_))),
        "{refused:?}"
    );
}

#[test_case(OutputOptions { format: Format::Png, ppi: Some(MAX_PPI * 2.0), ..OutputOptions::default() }, CompileError::Ppi(MAX_PPI * 2.0) ; "a_resolution_past_the_limit")]
#[test_case(OutputOptions { format: Format::Png, ppi: Some(0.0), ..OutputOptions::default() }, CompileError::Ppi(0.0) ; "no_resolution")]
#[test_case(OutputOptions { pages: pages(3, 2), ..OutputOptions::default() }, CompileError::PageRange { first: 3, last: 2 } ; "a_backward_page_range")]
#[test_case(OutputOptions { max_bytes: Some(TINY_OUTPUT), ..OutputOptions::default() }, CompileError::OutputTooLarge { limit: TINY_OUTPUT } ; "a_pdf_past_the_bytes_asked_for")]
#[test_case(OutputOptions { format: Format::Png, max_bytes: Some(TINY_OUTPUT), ..OutputOptions::default() }, CompileError::OutputTooLarge { limit: TINY_OUTPUT } ; "images_past_the_bytes_asked_for")]
fn a_request_past_the_bounds_is_refused(output: OutputOptions, refusal: CompileError) {
    assert_eq!(Project::new(HELLO).compile(output), Err(refusal));
}

#[test]
fn more_image_pages_than_the_limit_are_refused() {
    let main = format!("#for _ in range({MAX_IMAGE_PAGES}) {{ pagebreak() }}\n");
    assert_eq!(
        Project::new(&main).compile(OutputOptions {
            format: Format::Svg,
            ..OutputOptions::default()
        }),
        Err(CompileError::TooManyPages {
            pages: MAX_IMAGE_PAGES + 1
        })
    );
}

/// A one-metre square page at 300 ppi has about 139 million pixels.
#[test]
fn a_page_past_the_pixel_limit_is_refused_before_it_renders() {
    let refused =
        Project::new("#set page(width: 100cm, height: 100cm)\nBig\n").compile(OutputOptions {
            format: Format::Png,
            ppi: Some(300.0),
            ..OutputOptions::default()
        });
    assert!(
        matches!(refused, Err(CompileError::PageTooLarge { page: 1, pixels }) if pixels > MAX_PIXELS_PER_PAGE),
        "{refused:?}"
    );
}

#[test_case("../main.typ" ; "a_parent_path")]
#[test_case("missing.typ" ; "a_missing_file")]
fn a_main_file_that_is_not_in_the_project_fails(main: &str) {
    let project = Project::new(HELLO);
    let mut request = project.request(OutputOptions::default());
    request.main = main.to_owned();
    match compile(&request) {
        Ok(compiled) => assert!(!compiled.succeeded()),
        Err(error) => assert!(matches!(error, CompileError::Main(..)), "{error}"),
    }
}

#[test]
fn a_layout_only_compilation_counts_pages_and_produces_nothing() {
    let project = Project::new("One\n#pagebreak()\nTwo\n#nonexistent\n");
    let compiled = project
        .compile(OutputOptions {
            layout_only: true,
            ..OutputOptions::default()
        })
        .unwrap();
    assert!(compiled.output.is_empty());
    assert_eq!(errors(&compiled), [UNKNOWN_VARIABLE]);
    let laid_out = Project::new("One\n#pagebreak()\nTwo\n")
        .compile(OutputOptions {
            layout_only: true,
            ..OutputOptions::default()
        })
        .unwrap();
    assert_eq!((laid_out.page_count, laid_out.output.len()), (2, 0));
}

#[test]
fn only_the_first_pages_of_a_selection_render_up_to_the_most_asked_for() {
    let main = format!("#for _ in range({MAX_IMAGE_PAGES}) {{ pagebreak() }}\n");
    let compiled = Project::new(&main)
        .compile(OutputOptions {
            format: Format::Svg,
            pages: pages(3, 0),
            max_pages: Some(2),
            ..OutputOptions::default()
        })
        .unwrap();
    assert_eq!(compiled.page_count, MAX_IMAGE_PAGES + 1);
    assert_eq!(compiled.pages, [3, 4]);
    assert_eq!(compiled.output.len(), 2);
}

#[test_case("/project", "/project/docs/report.typ", "docs/report.typ" ; "below_the_root")]
#[test_case("/project", "/project/report.typ", "report.typ" ; "at_the_root")]
fn the_main_path_is_relative_to_the_root(root: &str, source: &str, main: &str) {
    assert_eq!(main_path(Path::new(root), Path::new(source)), main);
}
