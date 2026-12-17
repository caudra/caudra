use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use syntect::dumps::from_uncompressed_data;
use syntect::highlighting::{
    FontStyle, HighlightIterator, HighlightState, Highlighter as SynHighlighter, Style as SynStyle,
    Theme,
};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};
use syntect::util::LinesWithEndings;

use heredoc::Embedding;
pub use shell_format::format_shell;

mod heredoc;
mod shell_format;

const TOKEN_ALIASES: &[(&str, &str)] = &[("jsx", "js")];
/// two-face's syntaxes with the bundled Rhai, TLA+, PlusCal, and TLC config
/// grammars, linked by build.rs.
const SYNTAX_DUMP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/syntaxes.packdump"));
/// Every shell grammar's scope starts with this, and only shell lines can
/// hand a heredoc body to another language.
const SHELL_SCOPE: &str = "source.shell";
pub const TAB_SPACES: &str = "  ";

type Rgb = (u8, u8, u8);

static SYNTAX_SET: OnceLock<SyntaxSet> = OnceLock::new();
static THEME: OnceLock<RwLock<Arc<Theme>>> = OnceLock::new();
static UI_COLORS: OnceLock<RwLock<HashMap<String, Rgb>>> = OnceLock::new();

fn theme_lock() -> &'static RwLock<Arc<Theme>> {
    THEME.get_or_init(|| RwLock::new(Arc::new(Theme::default())))
}

pub fn warmup() {
    syntax_set();
    theme_lock();
    let mut hl = Highlighter::for_token("bash");
    hl.highlight_line("x");
}

pub fn is_ready() -> bool {
    SYNTAX_SET.get().is_some()
}

pub fn set_theme(theme: Theme) {
    *theme_lock().write().unwrap_or_else(|e| e.into_inner()) = Arc::new(theme);
}

pub fn theme() -> Arc<Theme> {
    theme_lock()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

fn ui_colors_lock() -> &'static RwLock<HashMap<String, Rgb>> {
    UI_COLORS.get_or_init(RwLock::default)
}

pub fn set_ui_colors(colors: HashMap<String, Rgb>) {
    *ui_colors_lock().write().unwrap_or_else(|e| e.into_inner()) = colors;
}

pub fn theme_color(name: &str) -> Option<Rgb> {
    if let Some(&c) = ui_colors_lock()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(name)
    {
        return Some(c);
    }
    let settings = &theme().settings;
    let map = serde_json::to_value(settings).ok()?;
    let obj = map.as_object()?;
    let val = obj.get(name)?;
    let obj = val.as_object()?;
    let r = obj.get("r")?.as_u64()? as u8;
    let g = obj.get("g")?.as_u64()? as u8;
    let b = obj.get("b")?.as_u64()? as u8;
    Some((r, g, b))
}

pub fn syntax_set() -> &'static SyntaxSet {
    SYNTAX_SET.get_or_init(|| {
        from_uncompressed_data(SYNTAX_DUMP).unwrap_or_else(|error| {
            tracing::error!(%error, "Failed to load the bundled syntax set");
            two_face::syntax::extra_newlines()
        })
    })
}

pub fn normalize_text(text: &str) -> String {
    text.trim_end_matches('\n').replace('\t', TAB_SPACES)
}

pub fn syntax_for_path(path: &str) -> &'static SyntaxReference {
    syntax_set()
        .find_syntax_for_file(path)
        .ok()
        .flatten()
        .unwrap_or_else(|| {
            let ext = path.rsplit('.').next().unwrap_or(path);
            syntax_for_token(ext)
        })
}

pub fn syntax_for_token(lang: &str) -> &'static SyntaxReference {
    let ss = syntax_set();
    ss.find_syntax_by_token(lang)
        .or_else(|| {
            TOKEN_ALIASES
                .iter()
                .find(|(from, _)| *from == lang)
                .and_then(|(_, to)| ss.find_syntax_by_token(to))
        })
        .unwrap_or_else(|| ss.find_syntax_plain_text())
}

pub struct Highlighter {
    theme: Arc<Theme>,
    state: HighlighterState,
}

/// Everything a highlighter carries from one line to the next.
#[derive(Clone)]
pub struct HighlighterState {
    parse: ParseState,
    highlight: HighlightState,
    /// `None` outside the shell grammars, the only ones that hand lines to
    /// another language.
    embedding: Option<Embedding>,
}

impl HighlighterState {
    /// One line through its grammar. Inside a heredoc body written in another
    /// language the colours come from that language, but the shell grammar
    /// still reads the line, so it is where it should be when the body ends.
    fn raw_highlight_line<'a>(
        &mut self,
        syn_hl: &SynHighlighter,
        text: &'a str,
    ) -> Result<Vec<(SynStyle, &'a str)>, syntect::Error> {
        let set = syntax_set();
        let ops = self.parse.parse_line(text, set)?;
        let ranges = HighlightIterator::new(&mut self.highlight, &ops, text, syn_hl);
        let Some(embedding) = &mut self.embedding else {
            return Ok(ranges.collect());
        };
        if let Embedding::Heredoc(heredoc) = embedding
            && !heredoc.closed_by(text)
        {
            let Some((parse, highlight)) = &mut heredoc.body else {
                return Ok(ranges.collect());
            };
            ranges.for_each(drop);
            let ops = parse.parse_line(text, set)?;
            return Ok(HighlightIterator::new(highlight, &ops, text, syn_hl).collect());
        }
        let ranges = ranges.collect();
        *embedding = Embedding::after(text, syn_hl);
        Ok(ranges)
    }

    fn segments(&mut self, syn_hl: &SynHighlighter, text: &str) -> Vec<StyledSegment> {
        match self.raw_highlight_line(syn_hl, text) {
            Ok(ranges) => ranges
                .into_iter()
                .map(|(style, text)| StyledSegment::from_syntect(style, normalize_text(text)))
                .collect(),
            Err(_) => vec![StyledSegment::fallback(normalize_text(text))],
        }
    }
}

impl Highlighter {
    fn new(syntax: &SyntaxReference, theme: Arc<Theme>) -> Self {
        let syn_hl = SynHighlighter::new(&theme);
        Self {
            state: HighlighterState {
                parse: ParseState::new(syntax),
                highlight: HighlightState::new(&syn_hl, ScopeStack::new()),
                embedding: syntax
                    .scope
                    .build_string()
                    .starts_with(SHELL_SCOPE)
                    .then_some(Embedding::Shell),
            },
            theme,
        }
    }

    /// Resumes mid-file from a state captured earlier. Syntect's parse state is
    /// a running fold over the lines before it, so this is the only way to
    /// highlight line N without walking 0..N again.
    pub fn from_state(theme: Arc<Theme>, state: HighlighterState) -> Self {
        Self { theme, state }
    }

    pub fn for_path(path: &str) -> Self {
        Self::new(syntax_for_path(path), theme())
    }

    pub fn for_syntax(syntax: &'static SyntaxReference) -> Self {
        Self::new(syntax, theme())
    }

    pub fn for_token(lang: &str) -> Self {
        Self::new(syntax_for_token(lang), theme())
    }

    pub fn highlight_line(&mut self, text: &str) -> Vec<StyledSegment> {
        let syn_hl = SynHighlighter::new(&self.theme);
        self.state.segments(&syn_hl, text)
    }

    /// Highlights a run of lines in one pass.
    ///
    /// [`SynHighlighter::new`] folds every scope in the theme into a selector
    /// table and sorts it, so building one per line costs about as much as the
    /// parsing it feeds. Here it is built once for the whole run. Syntect wants
    /// each line to carry its newline, which is added in a buffer the run
    /// reuses rather than a `String` per line.
    pub fn highlight_lines<'a>(
        &mut self,
        lines: impl IntoIterator<Item = &'a str>,
    ) -> Vec<Vec<StyledSegment>> {
        let syn_hl = SynHighlighter::new(&self.theme);
        let mut buffer = String::new();
        let mut out = Vec::new();
        for line in lines {
            buffer.clear();
            buffer.push_str(line);
            if !buffer.ends_with('\n') {
                buffer.push('\n');
            }
            out.push(self.state.segments(&syn_hl, &buffer));
        }
        out
    }

    pub fn advance(&mut self, text: &str) {
        let syn_hl = SynHighlighter::new(&self.theme);
        let _ = self.state.raw_highlight_line(&syn_hl, text);
    }

    pub fn state(self) -> HighlighterState {
        self.state
    }

    /// [`Self::state`] without giving up the highlighter, for a caller laying
    /// down checkpoints as it walks a file it is still walking.
    pub fn snapshot(&self) -> HighlighterState {
        self.state.clone()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StyledSegment {
    pub text: String,
    pub fg: (u8, u8, u8),
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

impl StyledSegment {
    fn from_syntect(style: SynStyle, text: String) -> Self {
        let f = style.foreground;
        Self {
            text,
            fg: (f.r, f.g, f.b),
            bold: style.font_style.contains(FontStyle::BOLD),
            italic: style.font_style.contains(FontStyle::ITALIC),
            underline: style.font_style.contains(FontStyle::UNDERLINE),
        }
    }

    fn fallback(text: String) -> Self {
        Self {
            text,
            fg: (204, 204, 204),
            bold: false,
            italic: false,
            underline: false,
        }
    }
}

pub fn highlight_code(lang: &str, code: &str, prefix: &str) -> Vec<Vec<StyledSegment>> {
    let mut hl = Highlighter::for_token(lang);
    if !prefix.is_empty() {
        for line in LinesWithEndings::from(prefix) {
            hl.advance(line);
        }
    }
    LinesWithEndings::from(code)
        .map(|raw| hl.highlight_line(raw))
        .collect()
}

pub fn highlight_lines_independent(lang: &str, code: &str) -> Vec<Vec<StyledSegment>> {
    let syntax = syntax_for_token(lang);
    LinesWithEndings::from(code)
        .map(|raw| Highlighter::for_syntax(syntax).highlight_line(raw))
        .collect()
}

pub struct CodeHighlighter {
    checkpoint: HighlighterState,
    completed_lines: usize,
    cached_segments: Vec<Vec<StyledSegment>>,
}

impl CodeHighlighter {
    pub fn new(lang: &str) -> Self {
        Self {
            checkpoint: Highlighter::for_token(lang).state(),
            completed_lines: 0,
            cached_segments: Vec::new(),
        }
    }

    fn set_or_push(&mut self, index: usize, segments: Vec<StyledSegment>) {
        if index < self.cached_segments.len() {
            self.cached_segments[index] = segments;
        } else {
            self.cached_segments.push(segments);
        }
    }

    pub fn update(&mut self, code: &str) -> &[Vec<StyledSegment>] {
        let raw_lines: Vec<&str> = LinesWithEndings::from(code).collect();
        let total = raw_lines.len();
        if total == 0 {
            self.cached_segments.clear();
            self.completed_lines = 0;
            return &[];
        }

        let new_completed = if code.ends_with('\n') {
            total
        } else {
            total - 1
        };

        if new_completed > self.completed_lines {
            let mut hl = Highlighter::from_state(theme(), self.checkpoint.clone());

            for raw in &raw_lines[self.completed_lines..new_completed] {
                self.set_or_push(self.completed_lines, hl.highlight_line(raw));
                self.completed_lines += 1;
            }

            self.checkpoint = hl.state();
        }

        let line_count = new_completed + usize::from(new_completed < total);
        self.cached_segments.truncate(line_count);

        if new_completed < total {
            let mut hl = Highlighter::from_state(theme(), self.checkpoint.clone());
            self.set_or_push(new_completed, hl.highlight_line(raw_lines[new_completed]));
        }

        &self.cached_segments
    }
}

#[cfg(test)]
mod tests {
    use std::ptr;
    use std::str::FromStr;

    use super::*;
    use syntect::easy::ScopeRegionIterator;
    use syntect::highlighting::{Color, ScopeSelectors, StyleModifier, ThemeItem};
    use syntect::parsing::Scope;
    use test_case::test_case;

    const RHAI_NAME: &str = "Rhai";
    const RHAI_SCOPE: &str = "source.rhai";
    const RHAI_TOKEN: &str = "rhai";
    const TWO_FACE_TOKEN: &str = "rust";
    const TLA_NAME: &str = "TLA+";
    const TLA_TOKEN: &str = "tla";
    const PLUSCAL_NAME: &str = "PlusCal";
    const PLUSCAL_TOKEN: &str = "pluscal";
    const TLA_CONFIG_NAME: &str = "TLA+ Config";
    const TLA_CONFIG_TOKEN: &str = "tlacfg";
    const TLA_CONFIG_CONSTANTS: &str = "CONSTANTS\n  Size = 3\n";
    const INI_NAME: &str = "INI";
    const TYPST_NAME: &str = "Typst";
    const TYPST_TOKEN: &str = "typst";
    const TLA_PATH: &str = "specs/Counter.tla";
    const PLUSCAL_SPEC: &str = "---- MODULE Counter ----\n(* --algorithm Counter\nvariables x = 0;\nbegin\n  Inc: x := x + 1;\nend algorithm; *)\nInit == x = 0\n====\n";

    const PYTHON_BODY: &str = "import os\nprint(os.getcwd())\n";
    const RHAI_SCRIPT: &str = "let meta = #{ name: \"café\", enabled: true };\n/* outer\n/* nested */ still a comment\n*/\nlet report = `status:\n${if meta.enabled { \"ready\" } else { \"waiting\" }}`;\n";
    const KEYWORD: Color = Color {
        r: 200,
        g: 0,
        b: 0,
        a: 255,
    };
    const STRING: Color = Color {
        r: 0,
        g: 200,
        b: 0,
        a: 255,
    };

    fn segments_text(segs: &[StyledSegment]) -> String {
        segs.iter().map(|s| s.text.as_str()).collect()
    }

    fn lines_text(lines: &[Vec<StyledSegment>]) -> Vec<String> {
        lines.iter().map(|l| segments_text(l)).collect()
    }

    #[test]
    fn highlight_code_line_handling() {
        warmup();
        let single = highlight_code("rust", "fn main() {}\n", "");
        assert_eq!(single.len(), 1);
        assert_eq!(segments_text(&single[0]), "fn main() {}");

        let no_newline = highlight_code("rust", "let x = 1;", "");
        assert_eq!(no_newline.len(), 1);
        assert_eq!(segments_text(&no_newline[0]), "let x = 1;");

        let trailing = highlight_code("rust", "let x = 1;\n\n\n", "");
        assert_eq!(trailing.len(), 3);
        assert_eq!(segments_text(&trailing[1]), "");
    }

    #[test]
    fn highlight_lines_independent_ignores_cross_line_state() {
        warmup();
        let context_line = "/* start of block comment\n";
        let target_line = "let x = 42;\n";
        let combined = format!("{context_line}{target_line}");

        let stateful = highlight_code("rust", &combined, "");
        let independent = highlight_lines_independent("rust", &combined);

        assert_eq!(
            stateful.len(),
            independent.len(),
            "both should produce the same number of lines"
        );
        assert_ne!(
            stateful[1], independent[1],
            "inside a block comment the stateful highlighter should parse \
             `let x = 42;` differently than a fresh independent highlighter"
        );
    }

    #[test_case(TYPST_TOKEN => TYPST_NAME; "typst_name")]
    #[test_case("typ" => TYPST_NAME; "typst_extension")]
    #[test_case("make" => "Makefile"; "make_alias")]
    #[test_case("makefile" => "Makefile"; "makefile_name")]
    #[test_case("mk" => "Makefile"; "makefile_extension")]
    fn syntax_for_token_resolves(token: &str) -> String {
        warmup();
        syntax_for_token(token).name.to_string()
    }

    #[test]
    fn syntax_for_token_fallback() {
        warmup();
        let plain = syntax_set().find_syntax_plain_text();
        assert_eq!(
            syntax_for_token("nonexistent_language_xyz").name,
            plain.name
        );
    }

    #[test]
    fn set_theme_applies_without_panic() {
        warmup();
        for _ in 0..3 {
            set_theme(Theme::default());
        }
        let mut hl = Highlighter::for_token("rust");
        assert!(!hl.highlight_line("let x = 1;\n").is_empty());
    }

    #[test]
    fn code_highlighter_streaming_consistency() {
        warmup();
        let full_code = "fn main() {\n    let x = 42;\n    println!(\"{}\", x);\n}\n";
        let full = highlight_code("rust", full_code, "");

        let mut ch = CodeHighlighter::new("rust");
        ch.update("fn main() {\n");
        ch.update("fn main() {\n    let x = 42;\n");
        let result = ch.update(full_code);

        assert_eq!(lines_text(&full), lines_text(result));
    }

    #[test]
    fn code_highlighter_partial_line() {
        warmup();
        let mut ch = CodeHighlighter::new("rust");

        ch.update("let x");
        let text1 = segments_text(&ch.update("let x")[0]);

        let text2 = segments_text(&ch.update("let x = 42")[0]);
        assert_ne!(
            text1, text2,
            "partial line should be re-highlighted as content changes"
        );
    }

    #[test]
    fn code_highlighter_shrinks() {
        warmup();
        let mut ch = CodeHighlighter::new("rust");
        ch.update("let a = 1;\nlet b = 2;\nlet c = 3;\n");
        let segs = ch.update("let a = 1;\n");
        assert_eq!(segs.len(), 1);
    }

    #[test]
    fn normalize_text_tabs_and_newlines() {
        assert_eq!(normalize_text("\t\t"), format!("{TAB_SPACES}{TAB_SPACES}"));
        assert_eq!(normalize_text("hello\n"), "hello");
        assert_eq!(normalize_text("a\tb"), format!("a{TAB_SPACES}b"));
        assert_eq!(normalize_text("hello world"), "hello world");
        assert_eq!(normalize_text(""), "");
    }

    #[test_case("test.rs" => "Rust"; "rust_extension")]
    #[test_case("test.py" => "Python"; "python_extension")]
    #[test_case("test.go" => "Go"; "go_extension")]
    #[test_case("script.rhai" => "Rhai"; "rhai_extension")]
    #[test_case("missing/directory/script.rhai" => "Rhai"; "rhai_without_local_file")]
    #[test_case("Makefile" => "Makefile"; "makefile_no_ext")]
    #[test_case("build/GNUmakefile" => "Makefile"; "gnu_makefile")]
    #[test_case("build/rules.mk" => "Makefile"; "makefile_mk")]
    #[test_case("build/rules.mak" => "Makefile"; "makefile_mak")]
    #[test_case("Cargo.toml" => "TOML"; "toml_extension")]
    #[test_case(TLA_PATH => TLA_NAME; "tla_extension")]
    #[test_case("specs/Counter.cfg" => INI_NAME; "cfg_stays_ini")]
    #[test_case("paper/report.typ" => TYPST_NAME; "typst_extension")]
    fn syntax_for_path_resolves(path: &str) -> String {
        warmup();
        syntax_for_path(path).name.to_string()
    }

    #[test]
    fn syntax_for_path_unknown_falls_back() {
        warmup();
        let plain = syntax_set().find_syntax_plain_text();
        assert_eq!(syntax_for_path("file.totally_unknown_xyz").name, plain.name);
    }

    #[test]
    fn highlighter_advance_and_state_roundtrip() {
        warmup();
        let mut hl = Highlighter::for_token("rust");
        hl.advance("fn main() {\n");

        let mut from_state = Highlighter::from_state(theme(), hl.state());
        let seg_from_state = from_state.highlight_line("    let x = 1;\n");

        let mut fresh = Highlighter::for_token("rust");
        fresh.advance("fn main() {\n");
        let seg_fresh = fresh.highlight_line("    let x = 1;\n");

        assert_eq!(seg_from_state, seg_fresh);
    }

    #[test_case("jsx", "js"; "jsx_alias")]
    fn token_alias_resolves(alias: &str, canonical: &str) {
        warmup();
        let aliased = syntax_for_token(alias);
        let canonical_syntax = syntax_set().find_syntax_by_token(canonical).unwrap();
        assert_eq!(aliased.name, canonical_syntax.name);
    }

    /// The default theme colours every scope alike, which would make any two
    /// grammars agree.
    fn scoped_theme() -> Arc<Theme> {
        let item = |selector: &str, color| ThemeItem {
            scope: ScopeSelectors::from_str(selector).expect("selector"),
            style: StyleModifier {
                foreground: Some(color),
                background: None,
                font_style: None,
            },
        };
        Arc::new(Theme {
            scopes: vec![item("keyword", KEYWORD), item("string", STRING)],
            ..Theme::default()
        })
    }

    fn coloured(token: &str, embedding: bool, code: &str) -> Vec<Vec<StyledSegment>> {
        warmup();
        let mut highlighter = Highlighter::new(syntax_for_token(token), scoped_theme());
        if !embedding {
            highlighter.state.embedding = None;
        }
        highlighter.highlight_lines(code.lines())
    }

    #[test]
    fn a_heredoc_body_is_coloured_in_the_language_it_feeds() {
        let code = format!("python3 - <<'PY'\n{PYTHON_BODY}PY\necho done\n");
        let shell = coloured("bash", true, &code);

        assert_eq!(shell[1..3], coloured("python", true, PYTHON_BODY)[..]);
        assert_ne!(shell[1..3], coloured("bash", false, &code)[1..3]);
    }

    #[test]
    fn the_delimiter_line_returns_to_shell() {
        let code = format!("python3 - <<'PY'\n{PYTHON_BODY}PY\necho done\n");

        assert_eq!(
            coloured("bash", true, &code)[3..],
            coloured("bash", false, &code)[3..]
        );
    }

    /// The body leaves the shell grammar inside a substitution, so the lines
    /// after it keep the colours only a grammar that read the body gives.
    #[test]
    fn the_shell_reads_the_body_it_does_not_colour() {
        let code = "python3 - <<PY\nx = \"$(date\nPY\n)\"\necho done\n";

        assert_eq!(
            coloured("bash", true, code)[2..],
            coloured("bash", false, code)[2..]
        );
    }

    #[test]
    fn a_tab_stripped_delimiter_ends_the_body() {
        let code = "python3 - <<-PY\n\timport os\n\tPY\necho done\n";
        let shell = coloured("bash", true, code);

        assert_eq!(shell[1], coloured("python", true, "\timport os\n")[0]);
        assert_eq!(shell[2..], coloured("bash", false, code)[2..]);
    }

    #[test_case("cat <<EOF\nimport os\nEOF\n"; "a_command_with_no_language")]
    #[test_case("cat <<EOF\npython3 - <<PY\nimport os\nPY\nEOF\n"; "a_heredoc_written_inside_one")]
    #[test_case("python3 - <<<'import os'\nimport os\n"; "a_here_string")]
    fn a_body_with_no_language_stays_shell(code: &str) {
        assert_eq!(coloured("bash", true, code), coloured("bash", false, code));
    }

    #[test]
    fn a_resumed_state_keeps_the_heredoc_it_was_in() {
        warmup();
        let mut first = Highlighter::new(syntax_for_token("bash"), scoped_theme());
        first.highlight_line("python3 - <<'PY'\n");
        let mut resumed = Highlighter::from_state(scoped_theme(), first.snapshot());

        assert_eq!(
            resumed.highlight_line("import os\n"),
            coloured("python", true, "import os\n")[0]
        );
    }

    #[test]
    fn the_bundled_set_links_rhai_into_two_face() {
        let rhai = syntax_set().find_syntax_by_scope(Scope::new(RHAI_SCOPE).unwrap());
        assert_eq!(rhai.map(|syntax| syntax.name.as_str()), Some(RHAI_NAME));
        assert!(syntax_set().find_syntax_by_token(TWO_FACE_TOKEN).is_some());
    }

    #[test_case("rhai"; "extension_token")]
    #[test_case("Rhai"; "language_name")]
    fn rhai_tokens_resolve(token: &str) {
        assert_eq!(syntax_for_token(token).name, "Rhai");
        assert!(ptr::eq(
            syntax_for_token(token),
            syntax_for_path("script.rhai")
        ));
    }

    fn scopes(lang: &str, code: &str) -> Vec<(String, ScopeStack)> {
        let mut parser = ParseState::new(syntax_for_token(lang));
        let mut stack = ScopeStack::new();
        let mut regions = Vec::new();
        for line in LinesWithEndings::from(code) {
            let operations = parser.parse_line(line, syntax_set()).unwrap();
            for (text, operation) in ScopeRegionIterator::new(&operations, line) {
                stack.apply(operation).unwrap();
                if !text.is_empty() {
                    regions.push((text.to_owned(), stack.clone()));
                }
            }
        }
        assert_eq!(
            regions
                .iter()
                .map(|(text, _)| text.as_str())
                .collect::<String>(),
            code
        );
        regions
    }

    #[test_case("let x = 42;", "let", "storage.type"; "binding")]
    #[test_case("if ready { return true; }", "return", "keyword.control"; "keyword")]
    #[test_case("let x = false;", "false", "constant.language.boolean"; "boolean")]
    #[test_case("let x = 0x2a;", "0x2a", "constant.numeric"; "number")]
    #[test_case("fn check(x) { x }", "check", "entity.name.function"; "function")]
    #[test_case("run(event);", "run", "entity.name.function"; "call")]
    #[test_case("let x = #{ ready: true };", "#{", "meta.brace.curly"; "map")]
    #[test_case("let x = #{ ready: true };", "ready", "string.unquoted.label"; "map_key")]
    #[test_case("let f = |value| value + 1;", "value", "variable.parameter.function"; "closure")]
    #[test_case("items.map(|value| value + 1);", "value", "variable.parameter.function"; "inline_closure")]
    #[test_case("let f = || 42;", "||", "meta.function.closure"; "empty_closure")]
    #[test_case("let x = a || b;", "||", "keyword.operator.logical"; "logical_or")]
    #[test_case("let x = a | b | c;", "|", "keyword.operator.bitwise"; "bitwise_or")]
    #[test_case("x |= 2;", "|=", "keyword.operator.assignment"; "or_assignment")]
    #[test_case("for x in 0..10 {}", "..", "keyword.operator.range"; "range")]
    #[test_case("for x in 0..=10 {}", "..=", "keyword.operator.range"; "inclusive_range")]
    #[test_case("let x = value ?? 42;", "??", "keyword.operator.logical"; "coalesce")]
    #[test_case("let x = value?.field;", "?.", "keyword.operator.accessor"; "optional_access")]
    #[test_case(r#"let s = "say \"hi\"";"#, r#"\""#, "constant.character.escape"; "quote_escape")]
    #[test_case(r"let c = '\u0041';", r"'\u0041'", "string.quoted.single"; "unicode_character")]
    #[test_case("/* outer\n/* inner */ still outer\n*/ let x = 1;", "still outer", "comment.block"; "nested_comment")]
    #[test_case("/* // */ let x = 1;", "let", "storage.type"; "line_marker_in_block_comment")]
    #[test_case("let s = `hello\n${if ready { 1 } else { 0 }}`;", "if", "keyword.control"; "interpolation")]
    #[test_case(r"let s = `C:\path\file`;", r"\path", "string.interpolated"; "verbatim_template")]
    #[test_case(r###"let s = ##"raw "# text"##;"###, "text", "string.quoted.double.raw"; "raw_string")]
    fn rhai_token_has_scope(code: &str, token: &str, scope: &str) {
        assert_token_scope(RHAI_TOKEN, code, token, scope);
    }

    #[test_case("echo", "source.shell"; "recipe_shell")]
    #[test_case("CC", "variable"; "make_variable")]
    fn makefile_token_has_scope(token: &str, scope: &str) {
        assert_token_scope("makefile", "build:\n\techo $(CC)\n", token, scope);
    }

    fn assert_token_scope(lang: &str, code: &str, token: &str, scope: &str) {
        let selector = ScopeSelectors::from_str(scope).unwrap();
        let start = code.find(token).unwrap();
        let end = start + token.len();
        let mut offset = 0;
        for (text, stack) in scopes(lang, code) {
            let next = offset + text.len();
            if offset < end && next > start {
                assert!(
                    selector.does_match(&stack.scopes).is_some(),
                    "{text:?}: {stack:?}"
                );
            }
            offset = next;
        }
    }

    fn assert_no_invalid_scopes(lang: &str, code: &str) {
        let invalid = ScopeSelectors::from_str("invalid").unwrap();
        for (text, stack) in scopes(lang, code) {
            assert!(
                invalid.does_match(&stack.scopes).is_none(),
                "{text:?}: {stack:?}"
            );
        }
    }

    #[test]
    fn rhai_scripts_parse_without_invalid_scopes() {
        assert_no_invalid_scopes(RHAI_TOKEN, RHAI_SCRIPT);
    }

    #[test]
    fn rhai_uses_theme_scopes() {
        let mut highlighter = Highlighter::new(syntax_for_token("rhai"), scoped_theme());
        let segments = highlighter.highlight_line("return \"ready\";\n");
        assert!(
            segments.iter().any(|segment| segment.text == "return"
                && segment.fg == (KEYWORD.r, KEYWORD.g, KEYWORD.b))
        );
        assert!(segments.iter().any(|segment| segment.text.contains("ready")
            && segment.fg == (STRING.r, STRING.g, STRING.b)));
        assert_eq!(segments_text(&segments), "return \"ready\";");
    }

    #[test]
    fn typst_uses_theme_scopes() {
        warmup();
        let mut highlighter = Highlighter::new(syntax_for_token(TYPST_TOKEN), scoped_theme());
        let segments = highlighter.highlight_line("#let title = \"Report\"\n");
        let coloured = |text: &str, colour: Color| {
            segments.iter().any(|segment| {
                segment.text.contains(text) && segment.fg == (colour.r, colour.g, colour.b)
            })
        };
        assert!(coloured("let", KEYWORD));
        assert!(coloured("Report", STRING));
    }

    #[test]
    fn rhai_streaming_preserves_multiline_styles_and_text() {
        let mut streaming = CodeHighlighter::new("rhai");
        for (offset, _) in RHAI_SCRIPT.char_indices().skip(1) {
            streaming.update(&RHAI_SCRIPT[..offset]);
        }
        assert_eq!(
            streaming.update(RHAI_SCRIPT),
            highlight_code("rhai", RHAI_SCRIPT, "")
        );
    }

    #[test_case("source.tlaplus", TLA_NAME; "tlaplus")]
    #[test_case("source.tlaplus.pluscal", PLUSCAL_NAME; "pluscal")]
    #[test_case("source.tlaplus.cfg", TLA_CONFIG_NAME; "tlc_config")]
    fn the_bundled_set_links_tlaplus_into_two_face(scope: &str, name: &str) {
        let syntax = syntax_set().find_syntax_by_scope(Scope::new(scope).unwrap());
        assert_eq!(syntax.map(|syntax| syntax.name.as_str()), Some(name));
    }

    #[test_case(TLA_TOKEN, TLA_NAME; "tla")]
    #[test_case("tlaplus", TLA_NAME; "tlaplus")]
    #[test_case("tla+", TLA_NAME; "tla_plus_sign")]
    #[test_case(PLUSCAL_TOKEN, PLUSCAL_NAME; "pluscal")]
    #[test_case(TLA_CONFIG_TOKEN, TLA_CONFIG_NAME; "tlacfg")]
    #[test_case("tla-cfg", TLA_CONFIG_NAME; "tla_cfg")]
    #[test_case("cfg", INI_NAME; "cfg_stays_ini")]
    fn tlaplus_tokens_resolve(token: &str, name: &str) {
        assert_eq!(syntax_for_token(token).name, name);
    }

    #[test]
    fn tla_path_and_token_share_a_syntax() {
        assert!(ptr::eq(
            syntax_for_token(TLA_TOKEN),
            syntax_for_path(TLA_PATH)
        ));
    }

    #[test_case(TLA_TOKEN, "Init == x = 0", "==", "keyword.operator.definition"; "definition_operator")]
    #[test_case(TLA_TOKEN, "Init == x = 0", "Init", "entity.name.function"; "definition_name")]
    #[test_case(TLA_TOKEN, "Op(a, b) == a", "Op", "entity.name.function"; "operator_definition")]
    #[test_case(TLA_TOKEN, r"Next == a /\ b", r"/\", "keyword.operator.logic"; "conjunction")]
    #[test_case(TLA_TOKEN, r"Next == a \/ b", r"\/", "keyword.operator.logic"; "disjunction")]
    #[test_case(TLA_TOKEN, "Next == UNCHANGED <<x, y>>", "UNCHANGED", "keyword.other"; "unchanged")]
    #[test_case(TLA_TOKEN, "Next == UNCHANGED <<x, y>>", "<<", "punctuation.definition.sequence"; "tuple")]
    #[test_case(TLA_TOKEN, "g == [f EXCEPT ![1] = @ + 1]", "EXCEPT", "keyword.other"; "except")]
    #[test_case(TLA_TOKEN, "g == [f EXCEPT ![1] = @ + 1]", "!", "variable.name"; "except_path")]
    #[test_case(TLA_TOKEN, "g == [f EXCEPT ![1] = @ + 1]", "@", "variable.name"; "except_at")]
    #[test_case(TLA_TOKEN, r"Inv == x \in S", r"\in", "keyword.operator.set"; "membership")]
    #[test_case(TLA_TOKEN, "Next == x' = x + 1", "x'", "variable.name"; "primed_variable")]
    #[test_case(TLA_TOKEN, r"x = 1 \* note", "note", "comment.line"; "line_comment")]
    #[test_case(TLA_TOKEN, "(* note *) x = 1", "note", "comment.block"; "block_comment")]
    #[test_case(TLA_TOKEN, "(* outer (* inner *) still *) x", "still", "comment.block"; "nested_block_comment")]
    #[test_case(TLA_TOKEN, r#"s == "say \"hi\"""#, "say", "string.quoted.double"; "string")]
    #[test_case(TLA_TOKEN, r#"s == "say \"hi\"""#, r#"\""#, "constant.character.escape"; "string_escape")]
    #[test_case(TLA_TOKEN, "n == 42", "42", "constant.numeric"; "number")]
    #[test_case(TLA_TOKEN, "b == TRUE", "TRUE", "constant.language.boolean"; "boolean")]
    #[test_case(TLA_TOKEN, "VARIABLES x, y", "VARIABLES", "keyword.other"; "variables")]
    #[test_case(TLA_TOKEN, "n == IF x THEN 1 ELSE 2", "THEN", "keyword.control"; "conditional")]
    #[test_case(TLA_TOKEN, "Spec == Init /\\ [][Next]_vars", "[]", "keyword.operator.temporal"; "always")]
    #[test_case(TLA_TOKEN, "Spec == Init /\\ [][Next]_vars", "]_", "keyword.operator.temporal"; "action_subscript")]
    #[test_case(TLA_TOKEN, "Live == WF_vars(Next)", "WF_", "keyword.other"; "fairness")]
    #[test_case(TLA_TOKEN, "r == [a |-> 1]", "|->", "keyword.operator.function"; "maps_to")]
    #[test_case(TLA_TOKEN, "---- MODULE Spec ----\nx == 1\n====\n", "----", "comment.line"; "module_rule")]
    #[test_case(TLA_TOKEN, "---- MODULE Spec ----\nx == 1\n====\n", "MODULE", "keyword.other"; "module_keyword")]
    #[test_case(TLA_TOKEN, "---- MODULE Spec ----\nx == 1\n====\n", "Spec", "entity.name.class"; "module_name")]
    #[test_case(TLA_TOKEN, "---- MODULE Spec ----\nx == 1\n====\n", "====", "comment.line"; "module_end")]
    #[test_case(TLA_TOKEN, PLUSCAL_SPEC, "algorithm", "keyword.other.pluscal"; "algorithm_header")]
    #[test_case(TLA_TOKEN, PLUSCAL_SPEC, "variables", "keyword.other.pluscal"; "algorithm_variables")]
    #[test_case(TLA_TOKEN, PLUSCAL_SPEC, "Inc:", "entity.name.label"; "algorithm_label")]
    #[test_case(TLA_TOKEN, PLUSCAL_SPEC, ":=", "keyword.operator.assignment"; "algorithm_assignment")]
    #[test_case(TLA_TOKEN, PLUSCAL_SPEC, "end algorithm", "keyword.other.pluscal"; "algorithm_end")]
    #[test_case(TLA_TOKEN, PLUSCAL_SPEC, "Init", "entity.name.function"; "definition_after_algorithm")]
    #[test_case(TLA_TOKEN, "(***\n--fair algorithm A {\n  { skip }\n} ***)\nInit == 1\n", "Init", "entity.name.function"; "multiline_algorithm_comment")]
    #[test_case(PLUSCAL_TOKEN, "--algorithm A {\n  variables x = 0;\n  { x := x + 1 }\n}\n", "variables", "keyword.other.pluscal"; "pluscal_fence")]
    #[test_case(TLA_CONFIG_TOKEN, "SPECIFICATION Spec", "SPECIFICATION", "keyword.control"; "config_keyword")]
    #[test_case(TLA_CONFIG_TOKEN, TLA_CONFIG_CONSTANTS, "Size", "support.constant"; "config_constant")]
    #[test_case(TLA_CONFIG_TOKEN, TLA_CONFIG_CONSTANTS, "=", "keyword.operator.assignment"; "config_assignment")]
    #[test_case(TLA_CONFIG_TOKEN, TLA_CONFIG_CONSTANTS, "3", "constant.numeric"; "config_number")]
    #[test_case(TLA_CONFIG_TOKEN, "CONSTANT Procs = {p1, p2}", "p1", "constant.other.model-value"; "config_model_value_set")]
    #[test_case(TLA_CONFIG_TOKEN, "CONSTANT Nil = none", "none", "constant.other.model-value"; "config_model_value")]
    #[test_case(TLA_CONFIG_TOKEN, "CONSTANT N <- MyN", "<-", "keyword.operator.substitution"; "config_substitution")]
    #[test_case(TLA_CONFIG_TOKEN, "CONSTANT N = 3 INVARIANT Inv", "INVARIANT", "keyword.control"; "config_keyword_after_value")]
    #[test_case(TLA_CONFIG_TOKEN, "CHECK_DEADLOCK FALSE", "FALSE", "constant.language.boolean"; "config_boolean")]
    #[test_case(TLA_CONFIG_TOKEN, "\\* note\nINIT Init", "note", "comment.line"; "config_line_comment")]
    #[test_case(TLA_CONFIG_TOKEN, "(* note *) NEXT Next", "note", "comment.block"; "config_block_comment")]
    fn tlaplus_token_has_scope(lang: &str, code: &str, token: &str, scope: &str) {
        assert_token_scope(lang, code, token, scope);
    }

    #[test_case(TLA_TOKEN, "x' = x + 1"; "primed_variable")]
    #[test_case(TLA_TOKEN, "Init == 1"; "definition")]
    #[test_case(TLA_TOKEN, "IF x THEN y ELSE z"; "conditional")]
    #[test_case(TLA_TOKEN, "f[n \\in Nat] == n"; "function_definition")]
    fn tla_fences_without_a_module_are_highlighted(lang: &str, code: &str) {
        assert!(scopes(lang, code).iter().any(|(_, stack)| stack.len() > 1));
    }

    #[test_case(TLA_TOKEN, PLUSCAL_SPEC; "pluscal_spec")]
    #[test_case(TLA_TOKEN, include_str!("../../caudra-pstack/testdata/statechart/OutputFolder.tla"); "output_folder_spec")]
    #[test_case(TLA_CONFIG_TOKEN, include_str!("../../caudra-pstack/testdata/statechart/OutputFolder.cfg"); "output_folder_config")]
    fn tlaplus_sources_parse_without_invalid_scopes(lang: &str, code: &str) {
        assert_no_invalid_scopes(lang, code);
    }

    #[test]
    fn tla_spec_ends_its_module() {
        let spec = include_str!("../../caudra-pstack/testdata/statechart/OutputFolder.tla");
        let module_end = ScopeSelectors::from_str("comment.line").unwrap();
        let regions = scopes(TLA_TOKEN, spec);
        let (text, stack) = regions
            .iter()
            .rev()
            .find(|(text, _)| !text.trim().is_empty())
            .unwrap();
        assert!(text.starts_with("===="), "{text:?}");
        assert!(module_end.does_match(&stack.scopes).is_some(), "{stack:?}");
        assert_eq!(stack.len(), 2, "{stack:?}");
    }

    #[test]
    fn rhai_checkpoint_restores_multiline_state() {
        let mut highlighter = Highlighter::new(syntax_for_token("rhai"), scoped_theme());
        let mut lines = RHAI_SCRIPT.lines();
        for line in lines.by_ref().take(2) {
            highlighter.highlight_lines([line]);
        }
        let mut resumed = Highlighter::from_state(scoped_theme(), highlighter.snapshot());
        assert_eq!(
            resumed.highlight_lines(lines.clone()),
            highlighter.highlight_lines(lines)
        );
    }
}
