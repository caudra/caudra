use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use async_lock::OnceCell;
use test_case::test_case;

use super::{Call, SourceMap, TYPESCRIPT_SNAPSHOT, lock, typescript_image};
use crate::engine::{Origin, initialized};
use crate::{
    Category, Checker, Diagnostic, Error, Image, Limits, Location, ModuleEmit, Phase, PhaseSink,
    RunOptions, Runtime, State, Stop,
};

const API: &str = include_str!("test_api.d.ts");
const SNIPPET: &str = include_str!("test_snippet.ts");
const PRELUDE: &str = include_str!("../test_prelude.js");
const ASSIGNABILITY: u32 = 2322;
const ARGUMENT: u32 = 2345;
const CANNOT_FIND_NAME: u32 = 2304;
const TYPE_EXPECTED: u32 = 1110;
const STATEMENT_EXPECTED: u32 = 1128;
/// The two errors [`SNIPPET`] makes against [`API`], as code, line and column.
const SNIPPET_ERRORS: [(u32, u32, u32); 2] = [(ASSIGNABILITY, 36, 7), (ARGUMENT, 37, 38)];
const EXCESSIVELY_DEEP: u32 = 2589;
const STACK_EXHAUSTED: &str = "RangeError: Maximum call stack size exceeded";
const NESTING: usize = 400;
const TIMING_SAMPLES: usize = 5;
/// Far longer than a warm check, so only a check held up behind the cold prepare reaches it.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(60);
const OTHER_DECLARATIONS: &str = "declare const other: number;";

const CLEAN: &str = r#"
const page = await history.search("replay", { limit: 3 });
const texts: string[] = page.matches.map((match) => match.text.trim().toLowerCase());
const counts = new Map<string, number>();
for (const text of texts) counts.set(text, (counts.get(text) ?? 0) + 1);
const unique = [...new Set(texts)].sort((a, b) => a.localeCompare(b));
const entries = Object.entries({ a: 1, b: 2 }).filter(([, value]) => value > 1);
const parsed = JSON.parse('{"x":1}') as { x: number };
const when = new Date(Date.UTC(2026, 0, 1)).toISOString();
const max = Math.max(...[1, 2, 3].flatMap((n) => [n, n * 2]));
const settled = await Promise.allSettled([Promise.resolve(1), Promise.reject(new TypeError("no", { cause: 1 }))]);
const fulfilled = settled
  .filter((result): result is PromiseFulfilledResult<number> => result.status === "fulfilled")
  .map((result) => result.value);
const words = [...when.matchAll(/(?<word>\w+)/g)].map((match) => match.groups?.word ?? "");
async function* numbers() { yield 1; yield 2; }
let total = 0n;
for await (const n of numbers()) total += BigInt(n);
const picked: Pick<{ a: number; b: string }, "a"> = { a: 1 };
const partial: Partial<Record<"x" | "y", number>> = { x: parsed.x };
const padded = "abc".padStart(5, "-").replaceAll("-", "_").at(-1);
let failure: string | undefined;
try { throw new RangeError("no"); } catch (error) { if (error instanceof Error) failure = error.message; }
return { unique, entries, when, max, fulfilled, words, total: String(total), picked, partial, padded, failure, size: counts.size };
"#;

const TYPED: &str = r#"
interface Point { x: number; y: number }
const points: Point[] = [{ x: 1, y: 2 }, { x: 3, y: 4 }];
const sum = (point: Point): number => point.x + point.y;
const total = await Promise.resolve(points.map(sum).reduce((a, b) => a + b, 0));
const strict = (function (this: unknown) { return this === undefined; })();
return { total, strict };
"#;
const TYPED_RESULT: &str = r#"{"total":10,"strict":true}"#;

static CHECKER: LazyLock<Checker> = LazyLock::new(|| Checker::new().expect("compile the checker"));

#[derive(Default)]
struct Recorder(Mutex<Vec<Phase>>);

impl Recorder {
    fn take(&self) -> Vec<Phase> {
        std::mem::take(&mut self.0.lock().expect("phases lock"))
    }
}

impl PhaseSink for Recorder {
    fn publish(&self, phase: Phase) {
        self.0.lock().expect("phases lock").push(phase);
    }
}

fn quiet() -> Arc<dyn PhaseSink> {
    Arc::new(|_: Phase| {})
}

fn located(diagnostics: &[Diagnostic]) -> Vec<(u32, u32, u32)> {
    diagnostics
        .iter()
        .map(|diagnostic| {
            let Location { line, column } = diagnostic.location.clone().expect("a location");
            (diagnostic.code, line, column)
        })
        .collect()
}

fn check(declarations: &str, snippet: &str) -> Vec<Diagnostic> {
    CHECKER
        .check(declarations, snippet, &quiet())
        .expect("check the snippet")
}

#[test]
fn the_spike_snippet_reports_its_two_errors_at_user_lines() {
    assert_eq!(located(&check(API, SNIPPET)), SNIPPET_ERRORS);
}

#[test]
fn a_clean_snippet_has_no_diagnostics() {
    assert_eq!(check(API, CLEAN), []);
}

#[test_case("return await Promise.resolve(1);" ; "await_in_return")]
#[test_case("const page = await history.search(\"a\");\nreturn page.total;" ; "await_a_declared_call")]
#[test_case("if (Math.random() > 1) return;\nawait 0;" ; "early_bare_return")]
#[test_case("for await (const n of (async function* () { yield 1; })()) return n;\nreturn 0;" ; "for_await")]
fn top_level_await_and_return_are_accepted(snippet: &str) {
    assert_eq!(check(API, snippet), []);
}

#[test_case("const rows: any[] = JSON.parse(\"[]\");\nreturn rows.map((row) => row.title);" ; "callback_over_untyped_json")]
#[test_case("function title(row) { return row.title; }\nreturn title({});" ; "unannotated_parameter")]
#[test_case("try { JSON.parse(\"\"); } catch (error) { return error.message; }" ; "catch_binding")]
fn untyped_values_need_no_annotations(snippet: &str) {
    assert_eq!(check(API, snippet), []);
}

#[test]
fn null_checks_stay_strict() {
    let diagnostics = check(API, "const value: string = null;");
    assert_eq!(located(&diagnostics), [(ASSIGNABILITY, 1, 7)]);
}

#[test_case("const s = \"\u{1F600}\"; const n: number = s;", ASSIGNABILITY, 1, 22 ; "columns_count_code_points")]
#[test_case("const a = 1;\n\nconst b: string = a;", ASSIGNABILITY, 3, 7 ; "blank_lines_count")]
#[test_case("if (true) {\n  return 1;", STATEMENT_EXPECTED, 2, 12 ; "wrapper_positions_clamp_to_the_end")]
fn locations_are_relative_to_the_snippet(snippet: &str, code: u32, line: u32, column: u32) {
    assert_eq!(
        located(&check(API, snippet)).first(),
        Some(&(code, line, column))
    );
}

#[test]
fn stripped_javascript_runs_in_the_runtime() {
    let checked = CHECKER
        .check_and_strip("", TYPED, &quiet())
        .expect("check and strip");
    assert_eq!(checked.diagnostics, []);
    let javascript = checked.javascript.expect("javascript");
    let stripped = CHECKER.strip(TYPED, &quiet()).expect("strip");
    assert_eq!(stripped.javascript.as_deref(), Some(javascript.as_str()));

    let runtime = smol::block_on(Runtime::shared()).expect("compile the JavaScript guest");
    let image = Image::prepare(&runtime, PRELUDE, Limits::default()).expect("prepare");
    let options = RunOptions {
        seed: 0,
        start_unix_ms: 0,
    };
    let refuse = |name: &str, _: &str| -> Result<String, Stop> {
        Err(Stop {
            reason: name.to_owned(),
        })
    };
    let mut run = image.instantiate(options, refuse).expect("instantiate");
    let progress = run.start(&javascript).expect("run the stripped snippet");
    assert_eq!(
        progress.state,
        State::Fulfilled(Some(TYPED_RESULT.to_owned()))
    );
}

const THROWN_LATE: &str = r#"type Pair = {
  left: number;
  right: number;
};
const pair: Pair = { left: 1, right: 2 };
await Promise.resolve();
if (pair.left < pair.right) {
  throw new TypeError("bad");
}"#;
const THROWN_IN_A_FUNCTION: &str = r#"interface Named { name: string }
function fail(named: Named): never {
  throw new RangeError(named.name);
}
const named: Named = { name: "x" };
fail(named);"#;
/// Frames on emitted line 2, column 30: snippet line 1 under the guest's wrapper line.
const PUBLISH_FRAME: &str = "    at publish (prelude:4:1)\n    at <anonymous> (source:2:30)";
const NOTIFY_FRAME: &str = "    at notify (native)\n    at <anonymous> (source:2:30)";
const SCRIPT_FRAME: &str = "Error: x\n    at <anonymous> (source:2:30)";
const THROWN_BY_A_CALL: &str = "const value = 1;\nconst parsed = JSON.parse(`${[value].join()}x`);";
const THROWN_FROM_A_SAVED_SITE: &str = r#"const site: string | undefined = new Error().stack;
await Promise.resolve();
const late = new Error("late");
late.stack = site;
throw late;"#;

#[test_case(THROWN_LATE, true, 8, 13 ; "after_an_await")]
#[test_case(THROWN_LATE, false, 8, 13 ; "after_an_await_stripped_only")]
#[test_case(THROWN_IN_A_FUNCTION, true, 3, 24 ; "innermost_frame")]
#[test_case(THROWN_FROM_A_SAVED_SITE, true, 1, 38 ; "saved_site")]
#[test_case(THROWN_BY_A_CALL, true, 2, 16 ; "the_call_that_threw")]
fn a_rejection_locates_in_the_snippet(snippet: &str, check: bool, line: u32, column: u32) {
    let checked = match check {
        true => CHECKER.check_and_strip("", snippet, &quiet()),
        false => CHECKER.strip(snippet, &quiet()),
    }
    .expect("strip");
    let runtime = smol::block_on(Runtime::shared()).expect("compile the JavaScript guest");
    let image = Image::prepare(&runtime, PRELUDE, Limits::default()).expect("prepare");
    let options = RunOptions {
        seed: 0,
        start_unix_ms: 0,
    };
    let refuse = |name: &str, _: &str| -> Result<String, Stop> {
        Err(Stop {
            reason: name.to_owned(),
        })
    };
    let mut run = image.instantiate(options, refuse).expect("instantiate");
    let javascript = checked.javascript.expect("javascript");
    let State::Rejected(thrown) = run.start(&javascript).expect("run").state else {
        panic!("expected a rejection");
    };
    assert_eq!(
        checked.source_map.locate(&thrown),
        Some(Location { line, column }),
        "{thrown}\n{javascript}"
    );
}

#[test_case(2, 1 => Some((3, 1)) ; "before_the_first_mark")]
#[test_case(2, 10 => Some((3, 7)) ; "nearest_mark_before")]
#[test_case(3, 1 => None ; "unmapped_line")]
fn a_position_maps_to_its_nearest_mark(line: u32, column: u32) -> Option<(u32, u32)> {
    SourceMap {
        marks: vec![[2, 5, 3, 1], [2, 9, 3, 7], [4, 1, 6, 1]],
        calls: Vec::new(),
    }
    .original(line, column)
    .map(|location| (location.line, location.column))
}

#[test_case(PUBLISH_FRAME => Some((1, 7)) ; "the_call_of_the_callee")]
#[test_case(NOTIFY_FRAME => Some((1, 30)) ; "no_call_of_the_callee")]
#[test_case(SCRIPT_FRAME => Some((1, 30)) ; "no_callee")]
fn a_calling_frame_locates_at_its_call(stack: &str) -> Option<(u32, u32)> {
    SourceMap {
        marks: vec![[1, 1, 1, 1], [1, 30, 1, 30]],
        calls: vec![
            Call("publish".to_owned(), 1, 7, 1, 40),
            Call("get".to_owned(), 1, 25, 1, 35),
        ],
    }
    .locate(stack)
    .map(|location| (location.line, location.column))
}

#[test_case("Error: x\n    at helper (eval_script:9:1)\n    at <anonymous> (source:4:2)" => Some((3, 2)) ; "prelude_frames_skipped")]
#[test_case("Error: at f (source:4:2)" => None ; "message_is_not_a_frame")]
fn the_script_frame_is_found(stack: &str) -> Option<(u32, u32)> {
    crate::run::script_position(stack)
}

#[test]
fn a_type_error_skips_stripping() {
    let checked = CHECKER
        .check_and_strip("", "const n: number = \"one\";", &quiet())
        .expect("check and strip");
    assert_eq!(located(&checked.diagnostics), [(ASSIGNABILITY, 1, 7)]);
    assert_eq!(checked.javascript, None);
}

#[test_case("declare const broken: Missing;", CANNOT_FIND_NAME, 1, 23 ; "unknown_type")]
#[test_case("declare const value: ;", TYPE_EXPECTED, 1, 22 ; "syntax_error")]
fn bad_declarations_are_a_declarations_error(
    declarations: &str,
    code: u32,
    line: u32,
    column: u32,
) {
    match CHECKER.check(declarations, "return 1;", &quiet()) {
        Err(Error::Declarations(diagnostics)) => {
            assert_eq!(located(&diagnostics).first(), Some(&(code, line, column)));
            assert!(diagnostics.iter().all(|d| d.category == Category::Error));
        }
        other => panic!("expected a declarations error, got {other:?}"),
    }
}

#[test]
fn a_restored_or_rebuilt_snapshot_gives_identical_diagnostics() {
    let checker = Checker::new().expect("compile the checker");
    let recorder = Arc::new(Recorder::default());
    let progress: Arc<dyn PhaseSink> = recorder.clone();
    let mut runs = Vec::new();
    for _ in 0..2 {
        runs.push(checker.check(API, SNIPPET, &progress).expect("check"));
    }
    for other in 0..super::MAX_PREPARED {
        checker
            .check(
                &format!("declare const other{other}: number;"),
                "",
                &progress,
            )
            .expect("check against other declarations");
    }
    recorder.take();
    runs.push(checker.check(API, SNIPPET, &progress).expect("check"));
    assert_eq!(
        recorder.take(),
        [Phase::LoadingChecker, Phase::TypeChecking],
        "the first snapshot was evicted and rebuilt"
    );
    assert_eq!(runs[0], runs[1]);
    assert_eq!(runs[0], runs[2]);
    assert_eq!(runs[0].len(), 2);
}

/// A checker whose TypeScript snapshot came from `snapshot`, and where that snapshot came from.
fn checker_from(snapshot: &[u8]) -> (Checker, Origin) {
    let checker = Checker::new().expect("compile the checker");
    let (image, origin) =
        typescript_image(&checker.runtime, snapshot).expect("the TypeScript snapshot");
    *lock(&checker.typescript) = Some(image);
    (checker, origin)
}

#[test]
fn the_embedded_snapshot_is_the_one_the_checker_would_prepare() {
    let (embedded, origin) = checker_from(TYPESCRIPT_SNAPSHOT);
    assert_eq!(origin, Origin::Embedded);
    let (prepared, _) = checker_from(&[]);
    let memory = |checker: &Checker| {
        checker
            .typescript(None)
            .expect("snapshot")
            .memory()
            .to_vec()
    };
    assert!(
        memory(&embedded) == memory(&prepared),
        "the build prepared different guest memory"
    );
    let diagnostics = check_with(&embedded, API, SNIPPET);
    assert_eq!(diagnostics, check_with(&prepared, API, SNIPPET));
    assert_eq!(located(&diagnostics), SNIPPET_ERRORS);
}

fn another_key() -> Vec<u8> {
    let mut snapshot = TYPESCRIPT_SNAPSHOT.to_vec();
    snapshot[0] ^= 1;
    snapshot
}

fn truncated() -> Vec<u8> {
    TYPESCRIPT_SNAPSHOT[..TYPESCRIPT_SNAPSHOT.len() / 2].to_vec()
}

#[test_case(Vec::new() ; "missing")]
#[test_case(another_key() ; "prepared_from_other_inputs")]
#[test_case(truncated() ; "corrupt")]
fn a_refused_snapshot_falls_back_to_preparing_typescript(snapshot: Vec<u8>) {
    let (checker, origin) = checker_from(&snapshot);
    assert_eq!(origin, Origin::Fallback);
    assert_eq!(located(&check_with(&checker, API, SNIPPET)), SNIPPET_ERRORS);
}

#[test]
fn a_cold_prepare_never_holds_up_a_check_against_other_declarations() {
    let checker = Checker::new().expect("compile the checker");
    checker
        .check(API, CLEAN, &quiet())
        .expect("warm the first set");
    let (loading, loading_seen) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    let in_time = Arc::new(AtomicBool::new(false));
    let held = Arc::clone(&in_time);
    let blocking: Arc<dyn PhaseSink> = Arc::new(move |phase: Phase| {
        if phase == Phase::LoadingChecker {
            loading.send(()).expect("the test waits for the prepare");
            let signal = released
                .lock()
                .expect("release lock")
                .recv_timeout(RELEASE_TIMEOUT);
            held.store(signal.is_ok(), Ordering::SeqCst);
        }
    });
    thread::scope(|scope| {
        let cold = scope.spawn(|| checker.check(OTHER_DECLARATIONS, "return other;", &blocking));
        loading_seen.recv().expect("the cold prepare starts");
        assert_eq!(check_with(&checker, API, CLEAN), []);
        release.send(()).expect("release the cold prepare");
        assert_eq!(cold.join().expect("cold check").expect("check"), []);
    });
    assert!(
        in_time.load(Ordering::SeqCst),
        "the warm check finished while the cold prepare was under way"
    );
}

fn check_with(checker: &Checker, declarations: &str, snippet: &str) -> Vec<Diagnostic> {
    checker
        .check(declarations, snippet, &quiet())
        .expect("check the snippet")
}

#[test]
fn declaration_fingerprints_are_kept_apart() {
    let returns_string = "declare function pick(): string;";
    let returns_number = "declare function pick(): number;";
    let snippet = "const picked: string = pick();\nreturn picked;";
    assert_ne!(
        CHECKER.fingerprint(returns_string),
        CHECKER.fingerprint(returns_number)
    );
    assert_eq!(check(returns_string, snippet), []);
    assert_eq!(
        located(&check(returns_number, snippet)),
        [(ASSIGNABILITY, 1, 7)]
    );
    assert_eq!(check(returns_string, snippet), []);
}

#[test]
fn phases_arrive_in_order_cold_and_skip_loading_warm() {
    let cell = OnceCell::new();
    let recorder = Arc::new(Recorder::default());
    let progress: Arc<dyn PhaseSink> = recorder.clone();
    let mut phases = Vec::new();
    for _ in 0..2 {
        let checker = smol::block_on(initialized(&cell, progress.as_ref(), Checker::new))
            .expect("compile the checker");
        checker
            .check_and_strip(API, CLEAN, &progress)
            .expect("check and strip");
        phases.push(recorder.take());
    }
    assert_eq!(
        phases,
        [
            vec![
                Phase::InitializingRuntime,
                Phase::LoadingChecker,
                Phase::TypeChecking,
                Phase::StrippingTypes,
            ],
            vec![Phase::TypeChecking, Phase::StrippingTypes],
        ]
    );
}

#[test]
fn a_recursive_conditional_type_ends_in_a_diagnostic() {
    let snippet = "type Deep<T> = T extends [] ? never : Deep<[T]>;\nconst deep: Deep<1> = null!;";
    let codes: Vec<u32> = check("", snippet).iter().map(|d| d.code).collect();
    assert_eq!(codes, [EXCESSIVELY_DEEP]);
}

#[test]
fn deep_nesting_ends_in_a_stack_error() {
    let snippet = format!(
        "const deep = {}1{};",
        "(".repeat(NESTING),
        ")".repeat(NESTING)
    );
    match CHECKER.check("", &snippet, &quiet()) {
        Err(Error::Checker(message)) => assert!(message.starts_with(STACK_EXHAUSTED)),
        other => panic!("expected a stack error, got {other:?}"),
    }
}

fn sample(mut measure: impl FnMut()) -> Duration {
    let mut samples: Vec<Duration> = (0..TIMING_SAMPLES)
        .map(|_| {
            let started = Instant::now();
            measure();
            started.elapsed()
        })
        .collect();
    samples.sort();
    samples[samples.len() / 2]
}

#[test]
#[ignore = "timing smoke; run with --ignored --nocapture"]
fn timing_smoke() {
    let progress = quiet();
    let fixed = SNIPPET
        .replace("number = \"two\"", "number = 2")
        .replace("search(42", "search(\"42\"");
    let started = Instant::now();
    let checker = Checker::new().expect("compile the checker");
    let compile = started.elapsed();
    let started = Instant::now();
    checker.check(API, SNIPPET, &progress).expect("cold check");
    let cold = started.elapsed();
    let check = sample(|| {
        checker.check(API, SNIPPET, &progress).expect("check");
    });
    let check_and_strip = sample(|| {
        let checked = checker
            .check_and_strip(API, &fixed, &progress)
            .expect("check and strip");
        assert!(checked.javascript.is_some());
    });
    let strip = sample(|| {
        checker.strip(&fixed, &progress).expect("strip");
    });
    let clean = sample(|| {
        checker
            .check_and_strip(API, CLEAN, &progress)
            .expect("check and strip");
    });
    println!(
        "compile {compile:?}; cold load + prepare + first check {cold:?}; \
         restore + check {check:?}; restore + check + strip {check_and_strip:?}; \
         restore + strip {strip:?}; restore + check + strip (lib-heavy snippet) {clean:?}"
    );
}

const GREETING_TSX: &str = r#"import { Button } from "@caudra/app-ui";
import { useState } from "react";
import type { Props } from "./types.js";
import { label } from "./label.js";
export { shout } from "../shout.js";
export type { Other } from "./other.js";

export default function Greeting({ name }: Props) {
  const [count, setCount] = useState<number>(0);
  return <Button onClick={() => setCount(count + 1)}>{label(name)} {count}</Button>;
}
"#;
const LAZY_TSX: &str = "const page = \"./page.js\";\nexport const load = () => import(page);\nexport const known = () => import(\"./known.js\");\n";
const PRAGMA_TSX: &str =
    "/** @jsxImportSource preact */\nexport default function App() { return <div />; }\n";
const JSX_RUNTIME: &str = "react/jsx-runtime";
const UNCLOSED_ELEMENT: u32 = 17008;
const TOKEN_EXPECTED: u32 = 1005;
/// Far past any one module, so only the deadline a test sets stops one.
const COMPILE_TIME: Duration = Duration::from_secs(60);

/// An import's specifier, when it names one, and its line and column, when the source has it.
type Specifier<'a> = (Option<&'a str>, Option<(u32, u32)>);

fn transpile(path: &str, source: &str) -> ModuleEmit {
    CHECKER
        .transpile_tsx(path, source, COMPILE_TIME, &quiet())
        .expect("transpile the module")
}

fn specifiers(emit: &ModuleEmit) -> Vec<Specifier<'_>> {
    emit.imports
        .iter()
        .map(|import| {
            (
                import.specifier.as_deref(),
                import
                    .location
                    .as_ref()
                    .map(|location| (location.line, location.column)),
            )
        })
        .collect()
}

#[test]
fn tsx_compiles_to_a_module_on_the_automatic_jsx_runtime() {
    let emit = transpile("ui/index.tsx", GREETING_TSX);
    assert_eq!(emit.diagnostics, []);
    assert!(emit.default_export);
    let javascript = emit.javascript.as_deref().expect("javascript");
    assert!(
        javascript.contains(&format!("from \"{JSX_RUNTIME}\"")),
        "{javascript}"
    );
    assert!(!javascript.contains("<Button"), "{javascript}");
    assert!(!javascript.contains("./types.js"), "{javascript}");
    assert_eq!(
        specifiers(&emit),
        [
            (Some(JSX_RUNTIME), None),
            (Some("@caudra/app-ui"), Some((1, 24))),
            (Some("react"), Some((2, 26))),
            (Some("./label.js"), Some((4, 23))),
            (Some("../shout.js"), Some((5, 23))),
        ]
    );
}

#[test]
fn a_computed_dynamic_import_has_no_specifier() {
    let emit = transpile("ui/lazy.ts", LAZY_TSX);
    assert_eq!(emit.diagnostics, []);
    assert!(!emit.default_export);
    assert_eq!(
        specifiers(&emit),
        [(None, Some((2, 27))), (Some("./known.js"), Some((3, 28)))]
    );
}

#[test]
fn a_jsx_import_source_pragma_is_where_its_runtime_is_loaded() {
    let emit = transpile("ui/index.tsx", PRAGMA_TSX);
    assert_eq!(
        specifiers(&emit),
        [(Some("preact/jsx-runtime"), Some((1, 1)))]
    );
}

#[test_case("ui/broken.tsx", "export default function A() { return <div>; }", UNCLOSED_ELEMENT ; "unclosed_element")]
#[test_case("ui/plain.ts", "export default () => <div />;", TOKEN_EXPECTED ; "jsx_in_a_ts_file")]
fn a_syntax_error_stops_the_module_at_its_location(path: &str, source: &str, code: u32) {
    let emit = transpile(path, source);
    assert_eq!(emit.javascript, None);
    let first = emit.diagnostics.first().expect("a diagnostic");
    assert_eq!(first.category, Category::Error);
    assert_eq!(first.code, code, "{first}");
    assert_eq!(
        first.location.as_ref().map(|location| location.line),
        Some(1)
    );
}

#[test_case("export { Greeting as default } from \"./greeting.js\";" ; "a_re_export")]
#[test_case("export default class extends Object {}" ; "a_class")]
#[test_case("const value = 1;\nexport default value;" ; "an_expression")]
fn every_form_of_default_export_counts(source: &str) {
    assert!(transpile("ui/index.tsx", source).default_export);
}

#[test_case("export default interface Props { name: string }" ; "an_interface")]
#[test_case("type Props = { name: string };\nexport type { Props as default };" ; "a_type_re_export")]
fn a_default_export_of_a_type_only_is_none(source: &str) {
    assert!(!transpile("ui/index.tsx", source).default_export);
}

#[test]
fn an_import_the_emitted_module_drops_loads_nothing() {
    let emit = transpile(
        "ui/index.tsx",
        "import { type Props } from \"./types.js\";\nexport const name = (props: Props) => props;\n",
    );
    assert_eq!(specifiers(&emit), []);
}

#[test]
fn a_compile_past_its_deadline_stops() {
    let error = CHECKER
        .transpile_tsx("ui/index.tsx", GREETING_TSX, Duration::ZERO, &quiet())
        .unwrap_err();
    assert!(
        matches!(error, Error::CheckerStopped(crate::Termination::WallTime)),
        "{error:?}"
    );
}
