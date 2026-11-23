//! Adapted from Laya's `laya-rust/src/language_detection.rs` (Apache-2.0, commit 54c72865).
//! Bounded, best-effort detection for prose interleaved with code. No model or I/O.

mod tables;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::{Captures, Match, Regex};
use tables::{
    NON_EN_DIACRITICS, NORDIC_OVERLAP_WORDS, SCRIPT_RANGES, SHORT_SWEDISH_WORDS, STOP_LISTS,
};

const MAX_CHARS: usize = 4_000;
const MIN_PROSE_WORDS: usize = 4;
const MIN_STOPWORDS: usize = 2;
const NON_EN_DIACRITIC_RATE: f64 = 0.02;
const ENGLISH_RESCUE_DIACRITIC_RATE: f64 = 0.06;
const NON_LATIN_FRACTION: f64 = 0.2;
const NON_LATIN_MIN_FRACTION: f64 = 0.1;
const NON_LATIN_MIN_LETTERS: usize = 10;
const SHOUTED_MIN_STOPWORD: usize = 4;
const SHOUTED_MIN_WORD: usize = 5;

const ENGLISH: usize = 0;
const SWEDISH: usize = 7;
const ENGLISH_OPENERS: &[&str] = &[
    "add", "build", "check", "drop", "explain", "fix", "keep", "move", "remove", "rename", "run",
    "use",
];
const COLLISIONS: &[&str] = &["come", "son", "do", "care", "todo", "im", "per", "plus"];
// Agent requests often consist of an imperative, or "can you", plus one code noun. Do not lower
// the stopword threshold for all short text ("do test", "per test", and "commit" are English).
const COMMAND_OPENERS: &[&str] = &[
    "repariere",
    "behebe",
    "entferne",
    "füge",
    "benenne",
    "prüfe",
    "verschiebe",
    "corrige",
    "ajoute",
    "supprime",
    "renomme",
    "déplace",
    "arregla",
    "añade",
    "agrega",
    "elimina",
    "renombra",
    "mueve",
    "puedes",
    "corrija",
    "adicione",
    "remova",
    "renomeie",
    "mova",
    "correggi",
    "sistema",
    "aggiungi",
    "rimuovi",
    "rinomina",
    "sposta",
    "puoi",
    "herstel",
    "repareer",
    "voeg",
    "verwijder",
    "hernoem",
    "verplaats",
    "napraw",
    "dodaj",
    "usuń",
    "zmień",
    "przenieś",
    "możesz",
];
const COMMAND_PHRASES: &[(&str, &str)] = &[
    ("kannst", "du"),
    ("kun", "je"),
    ("kunt", "je"),
    ("kunt", "u"),
];

static STOP_INDEX: LazyLock<HashMap<&str, Vec<usize>>> = LazyLock::new(|| {
    let mut index: HashMap<_, Vec<_>> = HashMap::new();
    for (lang, (_, list)) in STOP_LISTS.iter().enumerate() {
        for &word in *list {
            index.entry(word).or_default().push(lang);
        }
    }
    index
});

// In unaccented ASCII every route to a foreign verdict needs at least one of these
// words. Most English turns need neither identifier cleanup nor a second pass per line.
static ASCII_SIGNALS: LazyLock<HashSet<&str>> = LazyLock::new(|| {
    STOP_INDEX
        .iter()
        .filter_map(|(&word, langs)| match langs.as_slice() {
            [lang] if *lang != ENGLISH => Some(word),
            _ => None,
        })
        .chain(SHORT_SWEDISH_WORDS.iter().copied())
        .chain(NORDIC_OVERLAP_WORDS.iter().copied())
        .chain(COMMAND_OPENERS.iter().copied())
        .chain(COMMAND_PHRASES.iter().map(|&(first, _)| first))
        .filter(|word| word.is_ascii())
        .collect()
});

macro_rules! pattern {
    ($expr:literal) => {
        LazyLock::new(|| Regex::new($expr).expect(concat!("invalid static pattern: ", $expr)))
    };
}

static WORD: LazyLock<Regex> = pattern!(r"[\pL\p{Nl}\p{No}]+");
static LETTER: LazyLock<Regex> = pattern!(r"\pL");
static MARKS: LazyLock<Regex> = pattern!(r"^\pM+$");
static CODE_LINE: LazyLock<Regex> = pattern!(r"[=;{}\[\]]|[\pL\pN_]\(");
static IDENT: LazyLock<Regex> = pattern!(r"[\pL\pN_-]*(?:[.@][\pL\pN_-]+)+");
static JOINED: LazyLock<Regex> = pattern!(r"[\pL\pN][._/\\][\pL\pN]");
static INLINE_CODE: LazyLock<Regex> = pattern!(r"`[^`\n]+`");
static FENCED_CODE: LazyLock<Regex> =
    pattern!(r"(?ms)^[ \t]*```[^\n]*\n.*?(?:^[ \t]*```[ \t]*\r?$|\z)");
static CAPS: LazyLock<Regex> = pattern!(r"[\pL\p{Nl}\p{No}]{2,}");
static QUOTED: LazyLock<Regex> = pattern!(
    r#"(?m)(?<before>^|[ \t(\[])(?<open>["'“‘])(?<inner>[^"'“”‘’\n]+)(?<close>["'”’])(?<after>$|[ \t.,;:!?)\]])"#
);
static SPANISH_OPENING_MARK: LazyLock<Regex> = pattern!(r"[¿¡]\pL");

/// Letter blocks distinguished by this detector. `Other` covers unlisted scripts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Script {
    Latin,
    Greek,
    Cyrillic,
    Armenian,
    Hebrew,
    Arabic,
    Devanagari,
    Bengali,
    Gurmukhi,
    Gujarati,
    Oriya,
    Tamil,
    Telugu,
    Kannada,
    Malayalam,
    Sinhala,
    Thai,
    Lao,
    Tibetan,
    Myanmar,
    Georgian,
    Ethiopic,
    Khmer,
    Hangul,
    Kana,
    Han,
    Other,
}

/// Languages for which the detector has lexical evidence; a script alone never names a language.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Language {
    English,
    French,
    German,
    Spanish,
    Portuguese,
    Italian,
    Dutch,
    Swedish,
    Romanian,
    Bengali,
    Azerbaijani,
}

impl Language {
    /// Two-letter ISO 639-1 code.
    pub const fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::French => "fr",
            Self::German => "de",
            Self::Spanish => "es",
            Self::Portuguese => "pt",
            Self::Italian => "it",
            Self::Dutch => "nl",
            Self::Swedish => "sv",
            Self::Romanian => "ro",
            Self::Bengali => "bn",
            Self::Azerbaijani => "az",
        }
    }
}

/// A best-effort reading of the first 4,000 Unicode scalar values.
#[derive(Debug, Clone, PartialEq)]
pub struct Analysis {
    /// Dominant prose script, promoted when a substantial non-Latin minority carries a word.
    pub script: Option<Script>,
    /// Named language, if the lexical evidence is distinctive enough.
    pub language: Option<Language>,
    /// Defaults to true for empty input and text with no positive non-English signal.
    pub is_english: bool,
    /// Fraction of prose letters outside Latin, excluding inline code.
    pub non_latin_fraction: f64,
}

struct ScriptProfile {
    dominant: Option<Script>,
    effective: Option<Script>,
    fraction: f64,
    substantial_minority: bool,
    has_word: bool,
}

fn is_latin(cp: u32) -> bool {
    cp < 0x02b0 || matches!(cp, 0x1e00..=0x1eff | 0xff21..=0xff3a | 0xff41..=0xff5a)
}

fn script(text: &str) -> ScriptProfile {
    if text.is_ascii() {
        let dominant = text
            .bytes()
            .any(|b| b.is_ascii_alphabetic())
            .then_some(Script::Latin);
        return ScriptProfile {
            dominant,
            effective: dominant,
            fraction: 0.0,
            substantial_minority: false,
            has_word: false,
        };
    }
    let mut counts = [0; SCRIPT_RANGES.len() + 1]; // final bucket: unlisted scripts
    let mut first_seen = [usize::MAX; SCRIPT_RANGES.len() + 1];
    let mut latin = 0;
    let mut previous = None;
    let mut has_word = false;
    for letter in LETTER.find_iter(text) {
        let ch = letter
            .as_str()
            .chars()
            .next()
            .expect("letter match is nonempty");
        let cp = ch as u32;
        if is_latin(cp) {
            latin += 1;
            previous = None;
            continue;
        }
        let bucket = SCRIPT_RANGES
            .iter()
            .position(|(_, ranges)| ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&cp)));
        let index = bucket.unwrap_or(SCRIPT_RANGES.len());
        if counts[index] == 0 {
            first_seen[index] = letter.start();
        }
        counts[index] += 1;
        // Two adjacent letters of one named script are a word, unless capitalized like a name.
        // Combining marks in the gap don't start a new word.
        let continuation = previous.is_some_and(|(script, end, _)| {
            script == bucket
                && (end == letter.start() || MARKS.is_match(&text[end..letter.start()]))
        });
        let starts_lower = if continuation {
            previous.is_some_and(|(_, _, lower)| lower)
        } else {
            !ch.is_uppercase()
        };
        has_word |= bucket.is_some() && continuation && starts_lower;
        previous = Some((bucket, letter.end(), starts_lower));
    }
    let foreign: usize = counts.iter().sum();
    let fraction = foreign as f64 / (latin + foreign).max(1) as f64;
    let substantial_minority = fraction >= NON_LATIN_FRACTION
        || (fraction >= NON_LATIN_MIN_FRACTION && foreign >= NON_LATIN_MIN_LETTERS);
    let strongest = counts
        .iter()
        .copied()
        .enumerate()
        .filter(|&(_, n)| n != 0)
        .max_by_key(|&(i, n)| (n, usize::MAX - first_seen[i]));
    let named = strongest.map(|(i, _)| {
        SCRIPT_RANGES
            .get(i)
            .map_or(Script::Other, |&(script, _)| script)
    });
    let dominant = if strongest.is_some_and(|(_, n)| n >= latin) {
        named
    } else {
        (latin > 0).then_some(Script::Latin)
    };
    let effective = if substantial_minority && has_word {
        named
    } else {
        dominant
    };
    ScriptProfile {
        dominant,
        effective,
        fraction,
        substantial_minority,
        has_word,
    }
}

struct Evidence {
    named: Option<usize>,
    fallback_foreign: bool,
    distinct_hits: usize,
    accented: bool,
}

fn has_diacritic(word: &str) -> bool {
    word.chars()
        .flat_map(char::to_lowercase)
        .any(|c| !c.is_ascii() && NON_EN_DIACRITICS.contains(c))
}

// A capitalised word after another word is a name (`Ask José`, `the Göteborg office`).
// A sentence-initial one may be an imperative (`Öffne`), so it still counts.
fn is_mid_sentence_name(text: &str, word: &Match) -> bool {
    let mut chars = word.as_str().chars();
    let before = &text[..word.start()];
    let gap_start = before.trim_end_matches([' ', '\t']);
    chars.next().is_some_and(char::is_uppercase)
        && chars.any(char::is_lowercase)
        && has_diacritic(word.as_str())
        && gap_start.len() < before.len()
        && gap_start.ends_with(|c: char| c.is_alphanumeric() || c == ',')
}

fn latin_evidence(text: &str) -> Evidence {
    let without_names = if text.is_ascii() {
        Cow::Borrowed(text)
    } else {
        blank(
            text,
            WORD.find_iter(text)
                .filter(|word| is_mid_sentence_name(text, word)),
        )
    };
    let cased = IDENT.replace_all(&without_names, " ");
    // Unicode lowercasing inserts a combining dot after İ, splitting off a false English “I”.
    let cleaned = if cased.contains('İ') {
        cased.replace('İ', "i").to_lowercase()
    } else {
        cased.to_lowercase()
    };
    let rate = if cleaned.is_ascii() {
        0.0
    } else {
        cleaned
            .chars()
            .filter(|&c| !c.is_ascii() && NON_EN_DIACRITICS.contains(c))
            .count() as f64
            / cleaned.chars().count() as f64
    };
    let accented = rate >= NON_EN_DIACRITIC_RATE;
    let mut seen = HashSet::new();
    let mut hits = [0; STOP_LISTS.len()];
    let mut distinct = [0; STOP_LISTS.len()];
    let mut distinctive = [0; STOP_LISTS.len()];
    let mut total = 0;
    let mut first = "";
    for word in WORD.find_iter(&cleaned).map(|m| m.as_str()) {
        if total == 0 {
            first = word;
        }
        total += 1;
        let fresh = seen.insert(word);
        if let Some(langs) = STOP_INDEX.get(word) {
            for &lang in langs {
                if fresh || !COLLISIONS.contains(&word) {
                    hits[lang] += 1;
                }
                if fresh {
                    distinct[lang] += 1;
                    if langs.len() == 1 && !NORDIC_OVERLAP_WORDS.contains(&word) {
                        distinctive[lang] += 1;
                    }
                }
            }
        }
    }
    let nordic = distinctive[ENGLISH] == 0 && NORDIC_OVERLAP_WORDS.iter().any(|w| seen.contains(w));
    let mut named = None;
    if total < MIN_PROSE_WORDS {
        if total > 1 && SHORT_SWEDISH_WORDS.iter().any(|w| seen.contains(w)) {
            named = Some(SWEDISH);
        }
    } else {
        let best = (1..STOP_LISTS.len())
            .rev()
            .filter(|&lang| distinctive[lang] > 0)
            .max_by_key(|&lang| hits[lang]);
        if let Some(lang) = best
            && (hits[lang] >= hits[ENGLISH] + MIN_STOPWORDS
                || (accented && hits[lang] >= MIN_STOPWORDS.max(hits[ENGLISH]))
                || (lang == SWEDISH
                    && matches!(first, "kan" | "jag" | "vi")
                    && seen.contains("inte")
                    && seen.contains("kan")
                    && hits[ENGLISH] <= 1))
        {
            named = best;
        } else if hits[ENGLISH] > 0
            && (!accented
                || (rate < ENGLISH_RESCUE_DIACRITIC_RATE
                    && distinctive[ENGLISH] + usize::from(ENGLISH_OPENERS.contains(&first))
                        >= MIN_STOPWORDS
                    && WORD
                        .find_iter(&cased)
                        .map(|m| m.as_str())
                        .filter(|w| !w.starts_with(char::is_uppercase) && has_diacritic(w))
                        .collect::<HashSet<_>>()
                        .len()
                        <= 1))
        {
            named = Some(ENGLISH);
        }
    }
    Evidence {
        named,
        distinct_hits: named.map_or(0, |lang| distinct[lang]),
        fallback_foreign: accented || nordic,
        accented,
    }
}

fn shouted(text: &str) -> bool {
    text.chars().any(char::is_uppercase) && !text.chars().any(char::is_lowercase)
}

fn shouted_evidence(text: &str, lang: usize, accented: bool) -> bool {
    WORD.find_iter(text)
        .any(|w| w.as_str().chars().count() >= SHOUTED_MIN_WORD)
        && (accented
            || WORD.find_iter(text).any(|w| {
                w.as_str().chars().count() >= SHOUTED_MIN_STOPWORD
                    && STOP_LISTS[lang]
                        .1
                        .contains(&w.as_str().to_lowercase().as_str())
            }))
}

fn blank<'t>(text: &'t str, spans: impl Iterator<Item = Match<'t>>) -> Cow<'t, str> {
    let mut spans = spans.peekable();
    if spans.peek().is_none() {
        return Cow::Borrowed(text);
    }
    let mut prose = String::with_capacity(text.len());
    let mut end = 0;
    for span in spans {
        prose.push_str(&text[end..span.start()]);
        prose.extend(span.as_str().chars().map(|_| ' '));
        end = span.end();
    }
    prose.push_str(&text[end..]);
    Cow::Owned(prose)
}

fn blank_caps(text: &str) -> Cow<'_, str> {
    blank(text, CAPS.find_iter(text).filter(|m| shouted(m.as_str())))
}

// A short quoted span beside other prose on its line is a literal (`the greeting 'Hola, ¿qué
// tal?'`). A quoted line or a quoted passage is still prose.
fn blank_quoted_literals(text: &str) -> Cow<'_, str> {
    QUOTED.replace_all(text, |caps: &Captures| {
        let span = caps.get(0).expect("group 0 always participates");
        let line_start = text[..span.start()].rfind('\n').map_or(0, |i| i + 1);
        let line_end = text[span.end()..]
            .find('\n')
            .map_or(text.len(), |i| span.end() + i);
        let paired = matches!(
            (&caps["open"], &caps["close"]),
            ("\"", "\"") | ("'", "'") | ("“", "”") | ("‘", "’")
        );
        let inline = LETTER.is_match(&text[line_start..span.start()])
            || LETTER.is_match(&text[span.end()..line_end]);
        let short = WORD.find_iter(&caps["inner"]).take(MIN_PROSE_WORDS).count() < MIN_PROSE_WORDS;
        if paired && inline && short {
            format!("{} {}", &caps["before"], &caps["after"])
        } else {
            span.as_str().to_owned()
        }
    })
}

fn short_command(text: &str) -> bool {
    let mut words = text.split_whitespace();
    let (Some(first), Some(second)) = (words.next(), words.next()) else {
        return false;
    };
    let first = first.to_lowercase();
    COMMAND_OPENERS.contains(&first.as_str())
        || COMMAND_PHRASES
            .iter()
            .any(|&(opener, next)| first == opener && second.eq_ignore_ascii_case(next))
}

enum Reading {
    Named(Language),
    UnknownEnglish,
    UnknownForeign,
}

impl Reading {
    fn is_english(&self) -> bool {
        matches!(self, Self::Named(Language::English) | Self::UnknownEnglish)
    }
}

fn prose_words(line: &str) -> impl Iterator<Item = &str> {
    line.split_whitespace().filter(|tok| !JOINED.is_match(tok))
}

// A non-Latin question above a pasted English error: once code lines and paths are set aside,
// the non-Latin script carries the prose. A name (`Дмитрий`) or a symbol (`α`) does not.
fn non_latin_prose(text: &str) -> bool {
    let prose = text
        .lines()
        .filter(|line| !CODE_LINE.is_match(line))
        .flat_map(prose_words)
        .collect::<Vec<_>>()
        .join(" ");
    let profile = script(&prose);
    profile.has_word && profile.dominant.is_some_and(|s| s != Script::Latin)
}

fn foreign_segment(line: &str) -> Option<Reading> {
    if CODE_LINE.is_match(line) {
        return None;
    }
    let prose = prose_words(line).collect::<Vec<_>>().join(" ");
    if short_command(&prose) {
        return Some(Reading::UnknownForeign);
    }
    if !prose.is_ascii()
        && script(&prose).effective.is_some_and(|s| s != Script::Latin)
        && LETTER.find_iter(&prose).take(NON_LATIN_MIN_LETTERS).count() >= NON_LATIN_MIN_LETTERS
    {
        return Some(Reading::UnknownForeign);
    }
    if WORD.find_iter(&prose).take(MIN_PROSE_WORDS).count() < MIN_PROSE_WORDS {
        return None;
    }
    let is_shouted = shouted(&prose);
    let prose = if is_shouted {
        Cow::Borrowed(prose.as_str())
    } else {
        blank_caps(&prose)
    };
    let evidence = latin_evidence(&prose);
    match evidence.named {
        Some(lang)
            if lang != ENGLISH
                && evidence.distinct_hits >= MIN_STOPWORDS
                && (!is_shouted || shouted_evidence(&prose, lang, evidence.accented)) =>
        {
            Some(Reading::Named(STOP_LISTS[lang].0))
        }
        None if evidence.accented => Some(Reading::UnknownForeign),
        _ => None,
    }
}

fn sample(text: &str) -> &str {
    text.char_indices()
        .nth(MAX_CHARS)
        .map_or(text, |(end, _)| &text[..end])
}

/// Dominant script by letter count, before code masking or minority promotion.
/// Returns `None` if the first 4,000 characters contain no letters.
pub fn detect_script(text: &str) -> Option<Script> {
    script(sample(text)).dominant
}

/// Whether the first 4,000 characters read as English. Equivalent to `analyse(text).is_english`.
pub fn is_english(text: &str) -> bool {
    let text = sample(text);
    if text.is_ascii()
        && !text
            .to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphabetic())
            .any(|word| ASCII_SIGNALS.contains(word))
    {
        return true;
    }
    analyse_sample(text).is_english
}

/// Read prose, ignoring backticked code. A foreign line can outweigh a longer English context.
pub fn analyse(text: &str) -> Analysis {
    analyse_sample(sample(text))
}

fn analyse_sample(text: &str) -> Analysis {
    let without_fences = FENCED_CODE.replace_all(text, "\n");
    let without_code = INLINE_CODE.replace_all(&without_fences, " ");
    let text = blank_quoted_literals(&without_code);
    let profile = script(&text);
    let mut reading = match profile.effective {
        None => Reading::UnknownEnglish,
        Some(Script::Latin) => latin_reading(&text, profile.substantial_minority),
        Some(_) => Reading::UnknownForeign,
    };
    if reading.is_english()
        && text.contains('\n')
        && let Some(segment) = text.lines().find_map(foreign_segment)
    {
        reading = segment;
    }
    if reading.is_english() && profile.fraction > 0.0 && non_latin_prose(&text) {
        reading = Reading::UnknownForeign;
    }
    Analysis {
        script: profile.effective,
        language: match reading {
            Reading::Named(lang) => Some(lang),
            _ => None,
        },
        is_english: reading.is_english(),
        non_latin_fraction: profile.fraction,
    }
}

fn latin_reading(text: &str, substantial_minority: bool) -> Reading {
    let evidence = latin_evidence(text);
    let mut named = evidence.named;
    if let Some(lang) = named
        && lang != ENGLISH
        && !substantial_minority
    {
        if shouted(text) {
            if !shouted_evidence(text, lang, evidence.accented) {
                named = None;
            }
        } else {
            let mut caps = CAPS
                .find_iter(text)
                .filter(|m| shouted(m.as_str()))
                .peekable();
            if caps.peek().is_some() && caps.all(|m| m.as_str().chars().count() < SHOUTED_MIN_WORD)
            {
                named = latin_evidence(&blank_caps(text)).named;
            }
        }
    }
    match named {
        Some(lang) if lang != ENGLISH => Reading::Named(STOP_LISTS[lang].0),
        _ if short_command(text) => Reading::UnknownForeign,
        Some(_) => Reading::Named(Language::English),
        None if SPANISH_OPENING_MARK.is_match(text) => Reading::Named(Language::Spanish),
        None if evidence.fallback_foreign => Reading::UnknownForeign,
        None => Reading::UnknownEnglish,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::hint::black_box;
    use std::time::Instant;

    use serde_json::Result;
    use test_case::test_case;

    use super::{Language, MAX_CHARS, Script, analyse, detect_script, is_english};

    const LAYA_FIXTURE: &str = include_str!("../fixtures/lang_detect.json");
    const LAYA_RUST: &str = include_str!("../fixtures/laya_rust_cases.json");
    const CORPUS: &str = include_str!("../fixtures/requests.json");
    const BENCH_REQUEST: &str = "Can you check `parse_args` in src/cli.rs? The last change broke the empty argument case.\nPlease keep the public interface as it is and add a regression test.\n";
    const BENCH_COLLISION: &str = "Can you remove the last TODO from the parser? The test suite passes locally but the runner reports a type mismatch.\nPlease check the logs in the build directory.\n";
    const FENCED_TRANSLATION: &str =
        "Fix this string literal:\n```rust\nlet msg = \"请检查程序是否正确终止并报告错误。\";\n```";
    const TYPICAL: usize = 300;
    const LONG: usize = 4096;
    const RUNS: u32 = 256;
    const LOG_BYTES: usize = 1 << 20;
    const FOREIGN: &str = "\nWarum ist der Test nicht grün?";

    const ROUNDING_TOLERANCE: f64 = 0.000_051;
    const CORPUS_MISMATCH: &str =
        "corpus misses changed; update KNOWN_CORPUS_MISSES with the reason";
    const KNOWN_CORPUS_MISSES: &[(&str, &str)] = &[
        (
            "Dlaczego ten test nie przechodzi na CI, a lokalnie działa?",
            "no Polish stopword list, and one `ł` in 58 characters is under the diacritic rate",
        ),
        (
            "ye test fix kar do yaar",
            "romanized Hindi: no stopword list and no non-English letters",
        ),
    ];
    type FixtureCase = (String, String, bool, String, String, Option<String>, f64);

    fn script_name(script: Option<Script>) -> String {
        script.map_or_else(
            || "unknown".to_owned(),
            |s| format!("{s:?}").to_ascii_lowercase(),
        )
    }

    #[test_case(LAYA_FIXTURE; "string_states")]
    fn laya_analysis(fixture: &str) -> Result<()> {
        let cases: Vec<FixtureCase> = serde_json::from_str(fixture)?;
        for (label, text, english, dominant, effective, code, fraction) in cases {
            let result = analyse(&text);
            assert_eq!(script_name(detect_script(&text)), dominant, "{label}");
            assert_eq!(script_name(result.script), effective, "{label}");
            assert_eq!(
                result.language.map(Language::code),
                code.as_deref(),
                "{label}"
            );
            assert_eq!(result.is_english, english, "{label}");
            assert_eq!(is_english(&text), english, "{label}");
            assert!(
                (result.non_latin_fraction - fraction).abs() < ROUNDING_TOLERANCE,
                "{label}"
            );
        }
        Ok(())
    }

    #[test_case(LAYA_RUST; "rust_regressions")]
    fn laya_parity(fixture: &str) -> Result<()> {
        let rows: Vec<(String, String, bool)> = serde_json::from_str(fixture)?;
        let misses: Vec<_> = rows
            .iter()
            .filter(|(_, text, expected)| is_english(text) != *expected)
            .collect();
        assert!(misses.is_empty(), "parity misses: {misses:?}");
        Ok(())
    }

    #[test_case(CORPUS; "agent_requests")]
    fn coding_requests(fixture: &str) -> Result<()> {
        let groups: BTreeMap<String, Vec<String>> = serde_json::from_str(fixture)?;
        let mut misses = BTreeSet::new();
        let (mut tp, mut fp, mut tn, mut fn_) = (0usize, 0usize, 0usize, 0usize);
        for (lang, requests) in groups {
            for request in requests {
                let expected = lang == "en";
                let english = is_english(&request);
                assert_eq!(english, analyse(&request).is_english, "{lang}: {request}");
                match (expected, english) {
                    (true, true) => tn += 1,
                    (true, false) => fp += 1,
                    (false, true) => fn_ += 1,
                    (false, false) => tp += 1,
                }
                if english != expected {
                    misses.insert(request);
                }
            }
        }
        eprintln!(
            "English kept {tn}/{}; non-English precision {tp}/{}; recall {tp}/{}",
            tn + fp,
            tp + fp,
            tp + fn_
        );
        let known: BTreeSet<String> = KNOWN_CORPUS_MISSES
            .iter()
            .map(|&(text, _)| text.to_owned())
            .collect();
        assert_eq!(misses, known, "{CORPUS_MISMATCH}");
        Ok(())
    }

    #[test_case("😀"; "multibyte_prefix")]
    #[test_case(" "; "ascii_prefix")]
    fn budget_precedes_all_line_scans(fill: &str) {
        let prefix = fill.repeat(MAX_CHARS);
        let log = FOREIGN.repeat(LOG_BYTES / FOREIGN.len());
        assert!(is_english(&format!("{prefix}{log}")));
        assert!(!is_english(&format!("{FOREIGN}{prefix}{log}")));
        assert_eq!(
            detect_script(&format!("{}漢", fill.repeat(MAX_CHARS - 1))),
            Some(Script::Han)
        );
    }

    #[test_case(FENCED_TRANSLATION; "foreign_literal_is_not_prose")]
    fn fenced_code_is_not_language_evidence(text: &str) {
        assert!(is_english(text));
        assert_eq!(analyse(text).non_latin_fraction, 0.0);
    }

    #[test_case("Translate the label\n确定按钮"; "pasted_non_latin_label")]
    #[test_case("Show 用户名 in the header"; "inline_non_latin_word")]
    #[test_case("José reported that the café menu is broken"; "sentence_initial_name")]
    #[test_case("Øyvind and Åsa want the export as CSV"; "names_in_both_positions")]
    #[test_case("Escape the ¿ character in the CSV export"; "lone_inverted_mark")]
    #[test_case("Use 'Grüße' and 'Tschüß' in the German locale"; "quoted_literals")]
    fn departures_keep_english(text: &str) {
        assert!(is_english(text));
    }

    #[test_case("为什么失败了？\nerror[E0382]: borrow of moved value\n --> src/main.rs:42:13"; "non_latin_question_above_error")]
    #[test_case("Öffne die Datei"; "sentence_initial_imperative")]
    #[test_case("\"Warum schlägt der Test fehl?\""; "quoted_line")]
    #[test_case("Customer wrote: \"Je ne peux pas me connecter à mon compte\""; "quoted_passage")]
    #[test_case("¿Lo renombras?"; "inverted_question_mark")]
    #[test_case("Kun je dit fixen?"; "dutch_can_you")]
    fn departures_read_foreign(text: &str) {
        assert!(!is_english(text));
    }

    #[test_case(BENCH_REQUEST, TYPICAL; "typical_request")]
    #[test_case(BENCH_REQUEST, LONG; "pasted_request")]
    #[test_case(BENCH_COLLISION, TYPICAL; "typical_with_stopword_collision")]
    #[test_case(BENCH_COLLISION, LONG; "pasted_with_stopword_collision")]
    fn warm_call_time(request: &str, bytes: usize) {
        let mut text = request.repeat(bytes.div_ceil(request.len()));
        text.truncate(bytes);
        assert!(is_english(&text));
        let start = Instant::now();
        for _ in 0..RUNS {
            black_box(is_english(black_box(&text)));
        }
        eprintln!(
            "{bytes} bytes, {RUNS} warm calls: {:?}/call",
            start.elapsed() / RUNS
        );
    }
}
