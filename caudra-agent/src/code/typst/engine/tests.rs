use std::fs;
use std::process::Command;
use std::time::Instant;

use caudra_typst::{Format, Severity};
use tempfile::TempDir;
use test_case::test_case;

use super::*;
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
const HUGE: &str = "#let huge = range(1000000000)\n#huge.len()\n";
const UNKNOWN_VARIABLE: &str = "unknown variable: nonexistent";
const SHORT: Limits = Limits {
    time: Duration::from_secs(1),
    memory: LIMITS.memory,
};
const SMALL_MEBIBYTES: u64 = 256;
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
