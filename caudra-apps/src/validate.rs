//! Checks a draft before it is published: its files, its header, the type check of `app.ts`
//! against the `ctx` declarations, the shape of its fixture tests, and its UI, which it compiles.

use std::fmt;
use std::path::Path;

use serde::Serialize;
use workcell_js_runtime::Location;

use crate::bundle::{APP_SOURCE, Bundle, TESTS_DIR};
use crate::engine::{EngineError, check};
use crate::meta::{AppMeta, parse_app};
use crate::testing::parse_test;
use crate::ui::{self, UiLimits, UiModules};

const TEST_EXTENSION: &str = ".json";

/// What validation found. The draft may be published only when `diagnostics` is empty.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    /// Present once the header is valid.
    pub meta: Option<AppMeta>,
    pub diagnostics: Vec<Diagnostic>,
    /// The compiled UI, empty when the draft has none or it does not compile.
    #[serde(skip)]
    pub ui: UiModules,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    /// Relative to the draft; empty for the draft as a whole.
    pub file: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub message: String,
}

impl Report {
    pub fn is_ok(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

impl Diagnostic {
    pub(crate) fn new(file: &str, message: impl fmt::Display) -> Self {
        Self {
            file: file.to_owned(),
            line: None,
            column: None,
            message: message.to_string(),
        }
    }

    pub(crate) fn at(file: &str, location: Option<&Location>, message: impl fmt::Display) -> Self {
        Self {
            line: location.map(|location| location.line),
            column: location.map(|location| location.column),
            ..Self::new(file, message)
        }
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.file.is_empty() {
            write!(formatter, "{}", self.file)?;
            if let Some(line) = self.line {
                write!(formatter, ":{line}")?;
            }
            if let Some(column) = self.column {
                write!(formatter, ":{column}")?;
            }
            write!(formatter, ": ")?;
        }
        write!(formatter, "{}", self.message)
    }
}

/// Reads the draft in `dir` and validates it; a draft that does not read is one diagnostic.
pub fn validate_dir(dir: &Path) -> Result<Report, EngineError> {
    match Bundle::read(dir) {
        Ok(bundle) => validate(&bundle),
        Err(error) => Ok(invalid(Diagnostic::new("", error))),
    }
}

/// Validates `bundle`. Blocks while the type checker runs; fails only when the checker itself
/// is unavailable.
pub fn validate(bundle: &Bundle) -> Result<Report, EngineError> {
    let source = match bundle.source() {
        Ok(source) => source,
        Err(error) => return Ok(invalid(Diagnostic::new(APP_SOURCE, error))),
    };
    let meta = match parse_app(source) {
        Ok(parsed) => parsed.meta,
        Err(error) => return Ok(invalid(Diagnostic::new(APP_SOURCE, error))),
    };
    let mut diagnostics: Vec<Diagnostic> = check(source)?
        .into_iter()
        .map(|diagnostic| Diagnostic {
            file: APP_SOURCE.to_owned(),
            line: diagnostic.location.as_ref().map(|location| location.line),
            column: diagnostic.location.as_ref().map(|location| location.column),
            message: format!("TS{}: {}", diagnostic.code, diagnostic.message),
        })
        .collect();
    let ui = match ui::compile(bundle, &UiLimits::default())? {
        Ok(modules) => modules,
        Err(refusals) => {
            diagnostics.extend(refusals);
            UiModules::new()
        }
    };
    for (name, content) in bundle.tests() {
        let file = format!("{TESTS_DIR}/{name}{TEST_EXTENSION}");
        match parse_test(content) {
            Ok(test) if meta.tool(&test.tool).is_none() => diagnostics.push(Diagnostic::new(
                &file,
                format!("meta.tools has no tool {}", test.tool),
            )),
            Ok(_) => {}
            Err(error) => diagnostics.push(Diagnostic::new(&file, error)),
        }
    }
    Ok(Report {
        meta: Some(meta),
        diagnostics,
        ui,
    })
}

fn invalid(diagnostic: Diagnostic) -> Report {
    Report {
        meta: None,
        diagnostics: vec![diagnostic],
        ui: UiModules::new(),
    }
}
