//! An app's optional web UI: `ui/index.tsx`, whose default export is a React component, and its
//! sibling modules under `ui/`. Each compiles on its own to an ES2022 module with Workcell's
//! embedded TypeScript, so the browser loads them as they are, under a strict policy, with no
//! bundler, compiler or `eval` in the frame.
//!
//! A UI module may import only its own modules, by explicit relative `.js` specifiers, and the
//! packages the frame's import map provides. Compiling checks syntax, not types, and is bounded
//! in files, bytes in and out, and time. A published revision's modules are compiled once per
//! [`abi`] and kept beside it.

use std::collections::BTreeMap;
use std::str;
use std::time::{Duration, Instant};

use workcell_js_runtime::{Category, Error as RuntimeError, ModuleEmit, Termination, sha256_hex};

use crate::bundle::{Bundle, SEPARATOR, UI_DIR};
use crate::engine::{EngineError, checker, no_progress, unavailable};
use crate::validate::Diagnostic;

/// The module the frame mounts.
pub const UI_ENTRY: &str = "ui/index.tsx";
/// What [`UI_ENTRY`] compiles to.
pub const UI_ENTRY_MODULE: &str = "ui/index.js";
/// Changes whenever compiled modules would load differently in the frame: the packages its
/// import map names, the JSX runtime or the compiler options.
pub const UI_ABI: &str = "caudra-app-ui/1";
/// The packages a UI module may import by name, which the frame's import map provides.
pub const UI_PACKAGES: [&str; 3] = ["react", "react/jsx-runtime", "@caudra/app-ui"];
pub const NO_ENTRY: &str = "a UI needs ui/index.tsx, whose default export is the app's component";
pub const NO_DEFAULT_EXPORT: &str =
    "ui/index.tsx needs a default export: the React component the frame mounts";
pub const NOT_SOURCE: &str = "a UI holds only .ts and .tsx files";
pub const NOT_CANONICAL: &str =
    "a UI path holds only letters, digits, '-', '_' and '.', and no part of it starts with '.'";
pub const COMPUTED_IMPORT: &str = "a dynamic import needs a literal specifier";
pub const FOREIGN_IMPORT: &str = "a UI module imports only react, react/jsx-runtime, \
     @caudra/app-ui and its own modules as ./name.js or ../name.js";
pub const MISSING_IMPORT: &str = "no UI file compiles to";
pub const TOO_MANY_FILES: &str = "the UI holds too many files";
pub const FILE_TOO_LARGE: &str = "the UI file is too large";
pub const SOURCE_TOO_LARGE: &str = "the UI's files are too large together";
pub const MODULE_TOO_LARGE: &str = "the compiled module is too large";
pub const OUTPUT_TOO_LARGE: &str = "the compiled modules are too large together";
pub const TOO_SLOW: &str = "compiling the UI took too long";
pub const NOT_UTF8: &str = "the UI file is not UTF-8";
const SOURCE_EXTENSIONS: [&str; 2] = [".tsx", ".ts"];
const MODULE_EXTENSION: &str = ".js";
const CURRENT: &str = "./";
const PARENT: &str = "../";
const NAME_MARKS: [char; 3] = ['-', '_', '.'];
const HIDDEN: char = '.';
const FIELD_SEPARATOR: &[u8] = b"\0";
const MAX_FILES: usize = 64;
const MAX_FILE_BYTES: usize = 128 * 1024;
const MAX_SOURCE_BYTES: usize = 512 * 1024;
const MAX_MODULE_BYTES: usize = 256 * 1024;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const MAX_COMPILE_TIME: Duration = Duration::from_secs(60);

/// Compiled modules by path, as `ui/<name>.js`.
pub type UiModules = BTreeMap<String, Vec<u8>>;

/// What compiling a UI may take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiLimits {
    pub files: usize,
    pub file_bytes: usize,
    pub source_bytes: usize,
    pub module_bytes: usize,
    pub output_bytes: usize,
    pub compile_time: Duration,
}

impl Default for UiLimits {
    fn default() -> Self {
        Self {
            files: MAX_FILES,
            file_bytes: MAX_FILE_BYTES,
            source_bytes: MAX_SOURCE_BYTES,
            module_bytes: MAX_MODULE_BYTES,
            output_bytes: MAX_OUTPUT_BYTES,
            compile_time: MAX_COMPILE_TIME,
        }
    }
}

/// Whether `bundle` has a UI: any file under `ui/`.
pub fn has_ui(bundle: &Bundle) -> bool {
    bundle.files().iter().any(|(path, _)| under_ui(path))
}

/// Identifies the compiler and the frame contract: compiled modules keyed by another ABI are
/// compiled again before they are served. Loads the compiler on first use.
pub fn abi() -> Result<String, EngineError> {
    let digest = checker()?.compiler_digest().to_owned();
    Ok(sha256_hex(&[[UI_ABI.as_bytes(), digest.as_bytes()]
        .join(FIELD_SEPARATOR)
        .as_slice()]))
}

/// Compiles the UI of `bundle`, every module or none: the modules, or why the UI is refused.
/// A bundle without a UI compiles to no modules. Blocks while the compiler runs; fails only when
/// the compiler is unavailable.
pub fn compile(
    bundle: &Bundle,
    limits: &UiLimits,
) -> Result<Result<UiModules, Vec<Diagnostic>>, EngineError> {
    let sources = match sources(bundle, limits) {
        Ok(sources) => sources,
        Err(diagnostics) => return Ok(Err(diagnostics)),
    };
    if sources.is_empty() {
        return Ok(Ok(UiModules::new()));
    }
    let checker = checker()?;
    let progress = no_progress();
    let started = Instant::now();
    let mut diagnostics = Vec::new();
    let mut modules = UiModules::new();
    let mut output_bytes = 0;
    for source in &sources {
        let remaining = limits.compile_time.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            diagnostics.push(Diagnostic::new("", TOO_SLOW));
            break;
        }
        let emit = match checker.transpile_tsx(source.path, source.text, remaining, &progress) {
            Ok(emit) => emit,
            Err(RuntimeError::CheckerStopped(Termination::WallTime)) => {
                diagnostics.push(Diagnostic::new("", TOO_SLOW));
                break;
            }
            Err(error) => return Err(unavailable(error)),
        };
        diagnostics.extend(problems(source, &emit, &sources));
        let Some(javascript) = emit.javascript else {
            continue;
        };
        if javascript.len() > limits.module_bytes {
            diagnostics.push(Diagnostic::new(source.path, MODULE_TOO_LARGE));
            continue;
        }
        output_bytes += javascript.len();
        if output_bytes > limits.output_bytes {
            diagnostics.push(Diagnostic::new("", OUTPUT_TOO_LARGE));
            break;
        }
        modules.insert(source.module.clone(), javascript.into_bytes());
    }
    Ok(match diagnostics.is_empty() {
        true => Ok(modules),
        false => Err(diagnostics),
    })
}

/// One UI file, ready to compile.
struct Source<'a> {
    path: &'a str,
    text: &'a str,
    /// What it compiles to.
    module: String,
}

/// The UI files of `bundle` once their paths, sizes and entry are checked.
fn sources<'a>(bundle: &'a Bundle, limits: &UiLimits) -> Result<Vec<Source<'a>>, Vec<Diagnostic>> {
    let files: Vec<&(String, Vec<u8>)> = bundle
        .files()
        .iter()
        .filter(|(path, _)| under_ui(path))
        .collect();
    if files.is_empty() {
        return Ok(Vec::new());
    }
    if files.len() > limits.files {
        return Err(vec![Diagnostic::new("", TOO_MANY_FILES)]);
    }
    let mut diagnostics = Vec::new();
    let mut sources: Vec<Source<'a>> = Vec::with_capacity(files.len());
    let mut source_bytes = 0;
    for (path, content) in files {
        source_bytes += content.len();
        let Some(module) = module_path(path) else {
            diagnostics.push(Diagnostic::new(path, NOT_SOURCE));
            continue;
        };
        if !canonical(path) {
            diagnostics.push(Diagnostic::new(path, NOT_CANONICAL));
            continue;
        }
        if content.len() > limits.file_bytes {
            diagnostics.push(Diagnostic::new(path, FILE_TOO_LARGE));
            continue;
        }
        let Ok(text) = str::from_utf8(content) else {
            diagnostics.push(Diagnostic::new(path, NOT_UTF8));
            continue;
        };
        if let Some(other) = sources.iter().find(|source| source.module == module) {
            diagnostics.push(Diagnostic::new(
                path,
                format!("{path} and {} both compile to {module}", other.path),
            ));
            continue;
        }
        sources.push(Source { path, text, module });
    }
    if source_bytes > limits.source_bytes {
        diagnostics.push(Diagnostic::new("", SOURCE_TOO_LARGE));
    }
    if !sources.iter().any(|source| source.path == UI_ENTRY) {
        diagnostics.push(Diagnostic::new(UI_ENTRY, NO_ENTRY));
    }
    match diagnostics.is_empty() {
        true => Ok(sources),
        false => Err(diagnostics),
    }
}

/// The compiler's errors in `source`, then each import the frame could not load, then a missing
/// default export of the entry.
fn problems(source: &Source<'_>, emit: &ModuleEmit, sources: &[Source<'_>]) -> Vec<Diagnostic> {
    let mut found: Vec<Diagnostic> = emit
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.category == Category::Error)
        .map(|diagnostic| {
            Diagnostic::at(
                source.path,
                diagnostic.location.as_ref(),
                format!("TS{}: {}", diagnostic.code, diagnostic.message),
            )
        })
        .collect();
    for import in &emit.imports {
        let refusal = match import.specifier.as_deref() {
            None => Some(COMPUTED_IMPORT.to_owned()),
            Some(package) if UI_PACKAGES.contains(&package) => None,
            Some(specifier) => match resolve(source.path, specifier) {
                None => Some(format!("{specifier}: {FOREIGN_IMPORT}")),
                Some(target) if sources.iter().any(|source| source.module == target) => None,
                Some(target) => Some(format!("{specifier}: {MISSING_IMPORT} {target}")),
            },
        };
        if let Some(refusal) = refusal {
            found.push(Diagnostic::at(
                source.path,
                import.location.as_ref(),
                refusal,
            ));
        }
    }
    if source.path == UI_ENTRY && !emit.default_export {
        found.push(Diagnostic::new(source.path, NO_DEFAULT_EXPORT));
    }
    found
}

fn under_ui(path: &str) -> bool {
    path.strip_prefix(UI_DIR)
        .is_some_and(|rest| rest.starts_with(SEPARATOR))
}

/// `ui/<name>.js` for a `.tsx` or `.ts` file.
fn module_path(path: &str) -> Option<String> {
    SOURCE_EXTENSIONS
        .iter()
        .find_map(|extension| path.strip_suffix(extension))
        .filter(|stem| !stem.ends_with(SEPARATOR))
        .map(|stem| format!("{stem}{MODULE_EXTENSION}"))
}

fn canonical(path: &str) -> bool {
    path.split(SEPARATOR).all(canonical_name)
}

fn canonical_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(HIDDEN)
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || NAME_MARKS.contains(&character))
}

/// The module an explicit relative `.js` specifier of `importer` names, when it stays under
/// `ui/`: `./name.js`, or `../` once or more, then names, each canonical.
fn resolve(importer: &str, specifier: &str) -> Option<String> {
    let mut folder: Vec<&str> = importer.split(SEPARATOR).collect();
    folder.pop();
    let mut rest = specifier;
    if let Some(after) = rest.strip_prefix(CURRENT) {
        rest = after;
    } else {
        let mut climbed = false;
        while let Some(after) = rest.strip_prefix(PARENT) {
            rest = after;
            folder.pop();
            climbed = true;
        }
        if !climbed || folder.is_empty() {
            return None;
        }
    }
    if !rest.ends_with(MODULE_EXTENSION) || !rest.split(SEPARATOR).all(canonical_name) {
        return None;
    }
    folder.extend(rest.split(SEPARATOR));
    Some(folder.join(&SEPARATOR.to_string()))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::bundle::APP_SOURCE;

    const SOURCE: &str = "export const meta = {};";
    const ENTRY: &str = "import { Button } from \"@caudra/app-ui\";\nimport { label } from \"./parts/label.js\";\nexport default function App() { return <Button>{label}</Button>; }\n";
    const LABEL: &str =
        "import { shout } from \"../shout.js\";\nexport const label: string = shout(\"hi\");\n";
    const SHOUT: &str = "export const shout = (text: string) => text.toUpperCase();\n";

    fn bundle(files: &[(&str, &str)]) -> Bundle {
        Bundle::new(
            [(APP_SOURCE, SOURCE)]
                .iter()
                .chain(files)
                .map(|(path, content)| ((*path).to_owned(), content.as_bytes().to_vec()))
                .collect(),
        )
        .unwrap()
    }

    fn refusals(files: &[(&str, &str)], limits: &UiLimits) -> Vec<(String, Option<u32>, String)> {
        compile(&bundle(files), limits)
            .unwrap()
            .unwrap_err()
            .into_iter()
            .map(|diagnostic| (diagnostic.file, diagnostic.line, diagnostic.message))
            .collect()
    }

    fn refusal(files: &[(&str, &str)]) -> (String, Option<u32>, String) {
        let mut found = refusals(files, &UiLimits::default());
        assert_eq!(found.len(), 1, "{found:?}");
        found.remove(0)
    }

    #[test]
    fn every_module_compiles_to_its_js_path() {
        let modules = compile(
            &bundle(&[
                (UI_ENTRY, ENTRY),
                ("ui/parts/label.ts", LABEL),
                ("ui/shout.ts", SHOUT),
            ]),
            &UiLimits::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            modules.keys().collect::<Vec<_>>(),
            [UI_ENTRY_MODULE, "ui/parts/label.js", "ui/shout.js"]
        );
        let entry = String::from_utf8(modules[UI_ENTRY_MODULE].clone()).unwrap();
        assert!(entry.contains("react/jsx-runtime"), "{entry}");
    }

    #[test]
    fn a_bundle_without_a_ui_compiles_to_nothing() {
        let modules = compile(&bundle(&[]), &UiLimits::default())
            .unwrap()
            .unwrap();
        assert!(modules.is_empty());
    }

    #[test_case("import \"https://cdn.example/react.js\";", FOREIGN_IMPORT ; "an_absolute_url")]
    #[test_case("import \"/apps/files/x.js\";", FOREIGN_IMPORT ; "a_path_from_the_root")]
    #[test_case("import \"lodash\";", FOREIGN_IMPORT ; "another_package")]
    #[test_case("import \"react-dom/client\";", FOREIGN_IMPORT ; "the_mount_package")]
    #[test_case("import \"./shout\";", FOREIGN_IMPORT ; "no_js_extension")]
    #[test_case("import \"./shout.tsx\";", FOREIGN_IMPORT ; "a_source_extension")]
    #[test_case("import \"../app.js\";", FOREIGN_IMPORT ; "outside_the_ui")]
    #[test_case("import \"./a/../shout.js\";", FOREIGN_IMPORT ; "not_canonical")]
    #[test_case("import \"./missing.js\";", MISSING_IMPORT ; "a_missing_module")]
    #[test_case("const name = \"./shout.js\";\nimport(name);", COMPUTED_IMPORT ; "a_computed_dynamic_import")]
    fn an_import_the_frame_cannot_load_is_refused_where_it_is(import: &str, why: &str) {
        let entry = format!("{import}\nexport default function App() {{ return null; }}\n");
        let (file, line, message) = refusal(&[(UI_ENTRY, &entry), ("ui/shout.ts", SHOUT)]);
        assert_eq!(file, UI_ENTRY);
        assert!(line.is_some());
        assert!(message.contains(why), "{message}");
    }

    #[test_case(&[("ui/index.tsx", "export const App = () => null;")], NO_DEFAULT_EXPORT ; "no_default_export")]
    #[test_case(&[("ui/main.tsx", ENTRY)], NO_ENTRY ; "no_entry")]
    #[test_case(&[(UI_ENTRY, ENTRY), ("ui/style.css", "a {}")], NOT_SOURCE ; "a_stylesheet")]
    #[test_case(&[(UI_ENTRY, ENTRY), ("ui/.hidden.ts", SHOUT)], NOT_CANONICAL ; "a_hidden_file")]
    #[test_case(&[(UI_ENTRY, ENTRY), ("ui/my label.ts", SHOUT)], NOT_CANONICAL ; "a_space")]
    #[test_case(&[(UI_ENTRY, ENTRY), ("ui/shout.ts", SHOUT), ("ui/shout.tsx", SHOUT)], "both compile to ui/shout.js" ; "two_files_for_one_module")]
    fn a_ui_the_frame_cannot_mount_is_refused(files: &[(&str, &str)], why: &str) {
        let found = refusals(files, &UiLimits::default());
        assert!(
            found.iter().any(|(_, _, message)| message.contains(why)),
            "{found:?}"
        );
    }

    #[test]
    fn a_syntax_error_is_refused_at_its_line() {
        let entry = "export default function App() {\n  return <div>;\n}\n";
        let (file, line, message) = refusals(&[(UI_ENTRY, entry)], &UiLimits::default()).remove(0);
        assert_eq!((file.as_str(), line), (UI_ENTRY, Some(2)));
        assert!(message.starts_with("TS"), "{message}");
    }

    #[test_case(UiLimits { files: 1, ..UiLimits::default() }, TOO_MANY_FILES ; "files")]
    #[test_case(UiLimits { file_bytes: 64, ..UiLimits::default() }, FILE_TOO_LARGE ; "file_bytes")]
    #[test_case(UiLimits { source_bytes: 128, ..UiLimits::default() }, SOURCE_TOO_LARGE ; "source_bytes")]
    #[test_case(UiLimits { module_bytes: 64, ..UiLimits::default() }, MODULE_TOO_LARGE ; "module_bytes")]
    #[test_case(UiLimits { output_bytes: 128, ..UiLimits::default() }, OUTPUT_TOO_LARGE ; "output_bytes")]
    #[test_case(UiLimits { compile_time: Duration::ZERO, ..UiLimits::default() }, TOO_SLOW ; "compile_time")]
    fn a_ui_past_its_limits_is_refused(limits: UiLimits, why: &str) {
        let found = refusals(
            &[
                (UI_ENTRY, ENTRY),
                ("ui/parts/label.ts", LABEL),
                ("ui/shout.ts", SHOUT),
            ],
            &limits,
        );
        assert!(
            found.iter().any(|(_, _, message)| message == why),
            "{found:?}"
        );
    }

    #[test_case("ui/a/b.tsx", "../c.js" => Some("ui/c.js".to_owned()) ; "parent")]
    #[test_case("ui/a/b.tsx", "../../c.js" => None ; "above_the_ui")]
    #[test_case("ui/b.tsx", "./a/c.js" => Some("ui/a/c.js".to_owned()) ; "child")]
    #[test_case("ui/b.tsx", "./../c.js" => None ; "current_then_parent")]
    #[test_case("ui/b.tsx", "c.js" => None ; "bare")]
    fn relative_specifiers_resolve_under_the_ui(importer: &str, specifier: &str) -> Option<String> {
        resolve(importer, specifier)
    }
}
