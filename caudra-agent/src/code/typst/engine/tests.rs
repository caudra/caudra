use std::env;
use std::fs;
use std::process::Command;
use std::time::Instant;

#[cfg(target_os = "linux")]
use caudra_typst::embedded_font_file;
use caudra_typst::{Format, Severity, packages};
use tempfile::TempDir;
use test_case::test_case;

use super::*;
use crate::code::typst::skill::{package_block, page_package_blocks};
use crate::engine::testing;

/// The environment variable that has [`the_typst_engine_process`] run the engine.
const ENTRY_MARKER: &str = "CAUDRA_TEST_TYPST_ENGINE";
const ENTRY_TEST: &str = "the_typst_engine_process";
const RUN: &str = "run";
const MAIN: &str = "main.typ";
const HELLO: &str = "= Hello\nOne\n#pagebreak()\nTwo\n";
const PDF_MAGIC: &[u8] = b"%PDF-";
const PNG_MAGIC: &[u8] = b"\x89PNG";
/// Loops nested three deep over 10,000 items each: far more iterations than any machine runs in
/// [`SHORT`], in little memory. Typst bounds `while` loops, but not `for` loops over a range.
const ENDLESS: &str =
    "#for i in range(10000) { for j in range(10000) { for k in range(10000) {} } }\n";
/// An array of a billion integers: past [`SMALL`] the moment Typst allocates it.
#[cfg(any(target_os = "linux", windows))]
const HUGE: &str = "#let huge = range(1000000000)\n#huge.len()\n";
const UNKNOWN_VARIABLE: &str = "unknown variable: nonexistent";
/// Blocks nested past Typst's layout depth limit, which pages lay out on the layout threads.
const DEEP: &str = "#let deep(n) = if n == 0 [x] else { deep(n - 1) }\n#let nest(n) = if n == 0 { context deep(75) } else { block(nest(n - 1)) }\n#nest(70)\n#let nested = [x]\n#for _ in range(200) { nested = block(nested) }\n#nested\n";
const LAYOUT_DEPTH_EXCEEDED: &str = "maximum layout depth exceeded";
const CETZ: &str = "@preview/cetz:0.5.3";
/// The package CeTZ imports for number formatting.
const OXIFMT: &str = "@preview/oxifmt:1.0.0";
/// A built-in family, and a name of the same length no system has, which a copy of its font
/// takes.
#[cfg(target_os = "linux")]
const BUILT_IN_FAMILY: &str = "DejaVu Sans Mono";
#[cfg(target_os = "linux")]
const USER_FAMILY: &str = "Caudra Sans Mono";
#[cfg(target_os = "linux")]
const USER_FONT: &str = "#set text(font: \"Caudra Sans Mono\")\nHi\n";
/// Where fontconfig and fontdb look for a user's fonts below their home folder.
#[cfg(target_os = "linux")]
const USER_FONTS: &str = ".local/share/fonts";
#[cfg(target_os = "linux")]
const HOME: &str = "HOME";
const SHORT: Limits = Limits {
    time: Duration::from_secs(1),
    memory: LIMITS.memory,
};
#[cfg(any(target_os = "linux", windows))]
const SMALL_MEBIBYTES: u64 = 256;
#[cfg(any(target_os = "linux", windows))]
const SMALL: Limits = Limits {
    time: LIMITS.time,
    memory: SMALL_MEBIBYTES * MEBIBYTE,
};
/// How long a compilation stopped while it runs may take to end, its start included: far less
/// than [`LIMITS`] allow, even on a busy machine.
const PROMPTLY: Duration = Duration::from_secs(10);

/// The command that runs [`the_typst_engine_process`] in this test binary as the engine.
pub(super) fn entry_command() -> Command {
    let module = module_path!()
        .split_once("::")
        .map_or(module_path!(), |(_, module)| module);
    testing::entry_command(&format!("{module}::{ENTRY_TEST}"), ENTRY_MARKER, RUN)
}

/// The engine's process when this test binary runs as one, and otherwise nothing.
#[test]
fn the_typst_engine_process() {
    testing::run_entry::<Typst>(ENTRY_MARKER);
}

struct Project {
    directory: TempDir,
}

impl Project {
    fn new(main: &str) -> Self {
        let directory = TempDir::new().unwrap();
        fs::write(directory.path().join(MAIN), main).unwrap();
        Self { directory }
    }

    fn request(&self, format: Format) -> Request {
        Request {
            root: self.directory.path().to_owned(),
            main: MAIN.to_owned(),
            inputs: BTreeMap::new(),
            now: Now::current(),
            output: OutputOptions {
                format,
                ..OutputOptions::default()
            },
            packages: PackageDirs {
                cache: self.directory.path().join("cache"),
                data: None,
            },
            system_fonts: false,
        }
    }
}

fn never() -> bool {
    false
}

#[test_case(Format::Pdf, &[PDF_MAGIC] ; "pdf")]
#[test_case(Format::Png, &[PNG_MAGIC, PNG_MAGIC] ; "png")]
fn a_document_compiles_in_the_engine_process(format: Format, starts: &[&[u8]]) {
    let project = Project::new(HELLO);
    let compiled = Engine::Entry(LIMITS)
        .compile(project.request(format), &never)
        .unwrap();
    assert!(compiled.succeeded(), "{:?}", compiled.diagnostics);
    assert_eq!(compiled.page_count, 2);
    assert_eq!(compiled.output.len(), starts.len());
    for (file, start) in compiled.output.iter().zip(starts) {
        assert!(file.starts_with(start));
    }
}

#[test]
fn an_error_in_the_document_crosses_as_a_diagnostic() {
    let project = Project::new("#nonexistent\n");
    let compiled = Engine::Entry(LIMITS)
        .compile(project.request(Format::Pdf), &never)
        .unwrap();
    let [error] = compiled.diagnostics.as_slice() else {
        panic!("{:?}", compiled.diagnostics);
    };
    assert_eq!(error.severity, Severity::Error);
    assert_eq!(error.message, UNKNOWN_VARIABLE);
    assert_eq!(error.location.as_ref().unwrap().start.line, 1);
}

#[test]
fn a_document_compiling_past_the_time_limit_is_refused() {
    let project = Project::new(ENDLESS);
    assert_eq!(
        Engine::Entry(SHORT).compile(project.request(Format::Pdf), &never),
        Err(TypstError::TimeLimit(SHORT.time.as_secs()))
    );
}

/// This test binary allocates with the system's allocator, so the arena that caps the engine on
/// macOS holds nothing here.
#[cfg(any(target_os = "linux", windows))]
#[test]
fn a_document_allocating_past_the_memory_cap_is_refused() {
    let project = Project::new(HUGE);
    assert_eq!(
        Engine::Entry(SMALL).compile(project.request(Format::Pdf), &never),
        Err(TypstError::MemoryLimit(SMALL_MEBIBYTES))
    );
}

/// A compilation stopped while it runs a document that would take its whole time limit ends at
/// once.
#[test]
fn a_stopped_compilation_ends_at_once() {
    let project = Project::new(ENDLESS);
    let started = Instant::now();
    assert_eq!(
        Engine::Entry(LIMITS).compile(project.request(Format::Pdf), &|| true),
        Err(TypstError::Cancelled)
    );
    assert!(started.elapsed() < PROMPTLY, "{:?}", started.elapsed());
}

#[test]
fn a_request_past_the_bounds_is_refused_in_the_engine_process() {
    let project = Project::new(HELLO);
    let mut request = project.request(Format::Png);
    request.output.ppi = Some(0.0);
    assert_eq!(
        Engine::Entry(LIMITS).compile(request, &never),
        Err(TypstError::Compile(CompileError::Ppi(0.0)))
    );
}

#[test]
fn a_compilation_in_process_gives_what_the_engine_process_gives() {
    let project = Project::new(HELLO);
    let request = project.request(Format::Png);
    let mut own = Engine::InProcess.compile(request.clone(), &never).unwrap();
    let mut child = Engine::Entry(LIMITS).compile(request, &never).unwrap();
    assert_eq!(own.output, child.output);
    own.output.clear();
    child.output.clear();
    assert_eq!(own, child);
}

/// Pages lay out on Typst's own threads, which get the job's stack, so a document nested past
/// Typst's limits fails with Typst's error rather than ending the engine.
#[test]
fn a_document_nested_past_the_layout_limit_fails_with_typst_s_error() {
    let project = Project::new(DEEP);
    let compiled = Engine::Entry(LIMITS)
        .compile(project.request(Format::Pdf), &never)
        .unwrap();
    assert!(
        compiled
            .diagnostics
            .iter()
            .any(|error| error.message == LAYOUT_DEPTH_EXCEEDED),
        "{:?}",
        compiled.diagnostics
    );
}

#[test]
fn the_engine_keeps_what_the_font_search_reads_of_the_environment() {
    let command = process::engine_command::<Typst>(ENGINE_NAME);
    let kept: Vec<_> = command.get_envs().collect();
    for name in FONT_ENVIRONMENT {
        let value = env::var_os(name);
        assert_eq!(
            kept.iter()
                .find(|(kept, _)| kept == name)
                .and_then(|(_, value)| value.map(ToOwned::to_owned)),
            value,
            "{name}"
        );
    }
}

/// `the_engine_keeps_what_the_font_search_reads_of_the_environment` checks the engine gets the
/// home folder; this checks a font installed below it is found.
#[cfg(target_os = "linux")]
#[test_case(true ; "installed")]
#[test_case(false ; "not_installed")]
fn a_font_the_user_installed_is_found(installed: bool) {
    let project = Project::new(USER_FONT);
    let home = project.directory.path().join("home");
    let fonts = home.join(USER_FONTS);
    fs::create_dir_all(&fonts).unwrap();
    if installed {
        let renamed = renamed(&embedded_font_file(BUILT_IN_FAMILY).unwrap());
        fs::write(fonts.join("caudra.ttf"), renamed).unwrap();
    }
    let mut command = entry_command();
    command.env(HOME, &home);
    let mut request = project.request(Format::Pdf);
    request.system_fonts = true;
    let (compiled, _) = process::run::<Typst>(command, &LIMITS, request, &[], &never).unwrap();
    assert_eq!(
        compiled.diagnostics.is_empty(),
        installed,
        "{:?}",
        compiled.diagnostics
    );
}

/// The skill's CeTZ diagram misses CeTZ, then the package CeTZ imports, and compiles once both
/// are downloaded, running CeTZ's wasm plugin in the engine process within its limits.
#[test]
#[ignore = "downloads @preview/cetz:0.5.3 from Typst Universe"]
fn a_downloaded_universe_package_compiles_in_the_engine_process() {
    let project = Project::new(&package_block());
    let request = project.request(Format::Pdf);
    let mut missed = Vec::new();
    let compiled = loop {
        let started = Instant::now();
        let compiled = Engine::Entry(LIMITS)
            .compile(request.clone(), &never)
            .unwrap();
        eprintln!("compiled in {:?}", started.elapsed());
        let [package] = compiled.missing_packages.as_slice() else {
            break compiled;
        };
        let started = Instant::now();
        packages::download(package, &request.packages).unwrap();
        eprintln!("downloaded {package} in {:?}", started.elapsed());
        assert!(request.packages.find(&package.0).unwrap().is_some());
        assert!(!missed.contains(&package.to_string()), "{package}");
        missed.push(package.to_string());
    };
    assert_eq!(missed, [CETZ, OXIFMT]);
    assert!(
        compiled.diagnostics.is_empty(),
        "{:?}",
        compiled.diagnostics
    );
    assert!(compiled.missing_packages.is_empty());
    assert!(compiled.output[0].starts_with(PDF_MAGIC));
}

/// Every CeTZ block of the skill's pages compiles once the packages it imports are downloaded.
#[test]
#[ignore = "downloads @preview/cetz:0.5.3 from Typst Universe"]
fn every_cetz_block_of_the_skill_pages_compiles_once_downloaded() {
    let blocks = page_package_blocks();
    assert!(!blocks.is_empty());
    for block in blocks {
        assert!(block.contains(CETZ), "{block}");
        let project = Project::new(&block);
        let request = project.request(Format::Pdf);
        let mut downloaded = Vec::new();
        let compiled = loop {
            let compiled = Engine::Entry(LIMITS)
                .compile(request.clone(), &never)
                .unwrap();
            let [package] = compiled.missing_packages.as_slice() else {
                break compiled;
            };
            assert!(!downloaded.contains(package), "{package}");
            packages::download(package, &request.packages).unwrap();
            downloaded.push(package.clone());
        };
        assert!(
            compiled.diagnostics.is_empty(),
            "{block}\n{:?}",
            compiled.diagnostics
        );
        assert!(compiled.output[0].starts_with(PDF_MAGIC));
    }
}

/// `font` with every [`BUILT_IN_FAMILY`] in its names, in ASCII and in UTF-16, made
/// [`USER_FAMILY`].
#[cfg(target_os = "linux")]
fn renamed(font: &[u8]) -> Vec<u8> {
    let utf16 =
        |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_be_bytes).collect() };
    let mut renamed = font.to_vec();
    for (from, to) in [
        (
            BUILT_IN_FAMILY.as_bytes().to_vec(),
            USER_FAMILY.as_bytes().to_vec(),
        ),
        (utf16(BUILT_IN_FAMILY), utf16(USER_FAMILY)),
    ] {
        let mut at = 0;
        while let Some(found) = renamed[at..]
            .windows(from.len())
            .position(|window| window == from)
        {
            renamed[at + found..at + found + to.len()].copy_from_slice(&to);
            at += found + to.len();
        }
    }
    renamed
}
