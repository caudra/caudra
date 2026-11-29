//! Text sizes the way Excalidraw's canvas measures them, from per-family advance and kerning tables
//! measured in Chromium from the fonts the pinned package ships (`text-metrics.json`, written by
//! `caudra-serve/web/scripts/drawing/metrics.ts`, which sizes text with the same rules in
//! `text-metrics.ts`).

use std::collections::HashMap;
use std::sync::LazyLock;

use serde::Deserialize;

use super::DrawingError;

const TABLES: &str = include_str!("text-metrics.json");
/// Sizes every family without a table of its own, Helvetica among them, which it is
/// metric-compatible with, and every character a family's own fonts lack.
const SANS_SERIF_PROXY: &str = "Liberation Sans";
/// CJK, kana, Hangul, fullwidth forms, and emoji: the system fonts that draw them use full-width
/// (1 em) glyphs.
const WIDE_RANGES: [(u32, u32); 15] = [
    (0x1100, 0x115f),
    (0x2e80, 0x303e),
    (0x3041, 0x33ff),
    (0x3400, 0x4dbf),
    (0x4e00, 0x9fff),
    (0xa000, 0xa4cf),
    (0xac00, 0xd7a3),
    (0xf900, 0xfaff),
    (0xfe30, 0xfe4f),
    (0xff00, 0xff60),
    (0xffe0, 0xffe6),
    (0x1f300, 0x1f64f),
    (0x1f900, 0x1f9ff),
    (0x20000, 0x2fffd),
    (0x30000, 0x3fffd),
];
/// `FONT_FAMILY` and each family's `lineHeight` in `FONT_METADATA`.
const FAMILIES: [(f64, &str, f64); 9] = [
    (1.0, "Virgil", 1.25),
    (2.0, "Helvetica", 1.15),
    (3.0, "Cascadia", 1.2),
    (5.0, "Excalifont", 1.25),
    (6.0, "Nunito", 1.25),
    (7.0, "Lilita One", 1.15),
    (8.0, "Comic Shanns", 1.25),
    (9.0, "Liberation Sans", 1.15),
    (10.0, "Assistant", 1.25),
];
/// Excalifont's, which `getLineHeight` falls back to.
const DEFAULT_LINE_HEIGHT: f64 = 1.25;
pub const DEFAULT_FONT_FAMILY: f64 = 5.0;
pub const DEFAULT_FONT_SIZE: f64 = 20.0;
const TAB_SPACES: &str = "        ";

static METRICS: LazyLock<Result<Metrics, String>> = LazyLock::new(|| Metrics::parse(TABLES));

/// The embedded tables, parsed once.
pub fn metrics() -> Result<&'static Metrics, DrawingError> {
    METRICS
        .as_ref()
        .map_err(|error| DrawingError::Metrics(error.clone()))
}

/// A text element's `fontFamily` and `fontSize`, which its font string names.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Font {
    pub family: f64,
    pub size: f64,
}

/// `getLineHeight`: the unitless line height Excalidraw gives a family's new text.
pub fn line_height(family: f64) -> f64 {
    FAMILIES
        .iter()
        .find(|(id, _, _)| *id == family)
        .map_or(DEFAULT_LINE_HEIGHT, |(_, _, height)| *height)
}

/// `normalizeText`: line breaks as `\n`, and tabs as eight spaces.
pub fn normalize_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', TAB_SPACES)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TablesFile {
    package: String,
    families: Vec<FamilyFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FamilyFile {
    name: String,
    units_per_em: f64,
    advances: Vec<Vec<i64>>,
    left_classes: Vec<Vec<u32>>,
    right_classes: Vec<Vec<u32>>,
    kerning: Vec<Vec<i64>>,
}

struct Table {
    units_per_em: f64,
    advances: HashMap<u32, i64>,
    left_class: HashMap<u32, usize>,
    right_class: HashMap<u32, usize>,
    kerning: Vec<HashMap<usize, i64>>,
}

impl Table {
    fn new(family: FamilyFile) -> Result<Self, String> {
        let mut advances = HashMap::new();
        for run in &family.advances {
            let (first, widths) = run
                .split_first()
                .ok_or_else(|| format!("{} has an empty advance run", family.name))?;
            let first = u32::try_from(*first).map_err(|error| error.to_string())?;
            for (offset, width) in (0u32..).zip(widths) {
                advances.insert(first + offset, *width);
            }
        }
        let class_of = |classes: &[Vec<u32>]| {
            classes
                .iter()
                .enumerate()
                .flat_map(|(class, members)| {
                    members.iter().map(move |&codepoint| (codepoint, class))
                })
                .collect::<HashMap<_, _>>()
        };
        let kerning = family
            .kerning
            .iter()
            .map(|row| {
                row.as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&[class, adjustment]| {
                        usize::try_from(class).map(|class| (class, adjustment))
                    })
                    .collect::<Result<HashMap<_, _>, _>>()
                    .map_err(|error| error.to_string())
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            units_per_em: family.units_per_em,
            left_class: class_of(&family.left_classes),
            right_class: class_of(&family.right_classes),
            advances,
            kerning,
        })
    }

    fn adjustment(&self, left: u32, right: u32) -> i64 {
        match (self.left_class.get(&left), self.right_class.get(&right)) {
            (Some(&left), Some(right)) => self
                .kerning
                .get(left)
                .and_then(|row| row.get(right))
                .copied()
                .unwrap_or(0),
            _ => 0,
        }
    }
}

pub struct Metrics {
    package: String,
    tables: HashMap<String, Table>,
}

impl Metrics {
    fn parse(source: &str) -> Result<Self, String> {
        let file: TablesFile = serde_json::from_str(source).map_err(|error| error.to_string())?;
        let tables = file
            .families
            .into_iter()
            .map(|family| Ok((family.name.clone(), Table::new(family)?)))
            .collect::<Result<HashMap<_, _>, String>>()?;
        if !tables.contains_key(SANS_SERIF_PROXY) {
            return Err(format!("the text metrics have no {SANS_SERIF_PROXY} table"));
        }
        Ok(Self {
            package: file.package,
            tables,
        })
    }

    /// The package and version the tables were measured from.
    pub fn package(&self) -> &str {
        &self.package
    }

    fn sans_serif(&self) -> &Table {
        &self.tables[SANS_SERIF_PROXY]
    }

    fn table(&self, family: f64) -> &Table {
        FAMILIES
            .iter()
            .find(|(id, _, _)| *id == family)
            .and_then(|(_, name, _)| self.tables.get(*name))
            .unwrap_or_else(|| self.sans_serif())
    }

    /// `getLineWidth`: one line's width in pixels, as canvas `measureText` reports it.
    pub fn line_width(&self, text: &str, font: Font) -> f64 {
        let own = self.table(font.family);
        let sans_serif = self.sans_serif();
        let mut width = 0.0;
        let mut previous = None;
        for character in text.chars() {
            let codepoint = u32::from(character);
            if let Some(&advance) = own.advances.get(&codepoint) {
                let kerning = previous.map_or(0, |left| own.adjustment(left, codepoint));
                width += ((advance + kerning) as f64 * font.size) / own.units_per_em;
                previous = Some(codepoint);
                continue;
            }
            previous = None;
            width += match sans_serif.advances.get(&codepoint) {
                Some(&fallback) if !is_wide(codepoint) => {
                    (fallback as f64 * font.size) / sans_serif.units_per_em
                }
                _ => font.size,
            };
        }
        width
    }

    /// `measureText`: the width of the widest line and the height of all of them.
    pub fn measure(&self, text: &str, font: Font, line_height: f64) -> [f64; 2] {
        let spaced = text
            .split('\n')
            .map(|line| if line.is_empty() { " " } else { line })
            .collect::<Vec<_>>()
            .join("\n");
        let normalized = normalize_text(&spaced);
        let lines = normalized.split('\n');
        let height = font.size * line_height * lines.clone().count() as f64;
        let width = lines.fold(0.0_f64, |width, line| {
            width.max(self.line_width(line, font))
        });
        [width, height]
    }
}

fn is_wide(codepoint: u32) -> bool {
    WIDE_RANGES
        .iter()
        .any(|&(first, last)| (first..=last).contains(&codepoint))
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    use test_case::test_case;

    use super::*;

    const CORPUS: &str = include_str!("testdata/metrics-corpus.json");
    const PACKAGE_JSON: &str = include_str!("../../../../caudra-serve/web/package.json");
    const PACKAGE: &str = "@excalidraw/excalidraw";
    const LIBERATION_FILE: &str = "caudra-serve/web/fonts/Liberation/LiberationSans-Regular.woff2";
    const LIBERATION: &[u8] = include_bytes!(
        "../../../../caudra-serve/web/fonts/Liberation/LiberationSans-Regular.woff2"
    );
    /// The most a corpus string's width may differ from Chromium's, relative to it.
    const MAX_RELATIVE_ERROR: f64 = 0.005;

    #[derive(Deserialize)]
    struct Corpus {
        sizes: Vec<f64>,
        texts: Vec<String>,
        families: Vec<CorpusFamily>,
    }

    /// Chromium's widths, one row per size, one width per text.
    #[derive(Deserialize)]
    struct CorpusFamily {
        name: String,
        widths: Vec<Vec<f64>>,
    }

    fn family_id(name: &str) -> f64 {
        FAMILIES
            .iter()
            .find(|(_, family, _)| *family == name)
            .map(|(id, _, _)| *id)
            .unwrap()
    }

    #[test]
    fn the_tables_are_stamped_with_the_pinned_package() {
        let manifest: serde_json::Value = serde_json::from_str(PACKAGE_JSON).unwrap();
        let pinned = manifest["dependencies"][PACKAGE].as_str().unwrap();
        assert_eq!(metrics().unwrap().package(), format!("{PACKAGE}@{pinned}"));
    }

    #[test]
    fn the_vendored_font_is_the_one_its_table_was_measured_from() {
        let tables: Value = serde_json::from_str(TABLES).unwrap();
        let stamped = tables["families"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|family| family["fonts"].as_array().into_iter().flatten())
            .find(|font| font["file"] == LIBERATION_FILE)
            .and_then(|font| font["sha256"].as_str());
        let digest: String = Sha256::digest(LIBERATION)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(stamped, Some(digest.as_str()));
    }

    #[test]
    fn covered_corpus_widths_match_chromium() {
        let metrics = metrics().unwrap();
        let corpus: Corpus = serde_json::from_str(CORPUS).unwrap();
        let mut compared = 0;
        for family in &corpus.families {
            let table = &metrics.tables[&family.name];
            for (&size, row) in corpus.sizes.iter().zip(&family.widths) {
                for (text, &expected) in corpus.texts.iter().zip(row) {
                    if !text
                        .chars()
                        .all(|character| table.advances.contains_key(&u32::from(character)))
                    {
                        continue;
                    }
                    let font = Font {
                        family: family_id(&family.name),
                        size,
                    };
                    let error = (metrics.line_width(text, font) - expected).abs() / expected;
                    assert!(
                        error <= MAX_RELATIVE_ERROR,
                        "{} at {size}px is off by {error} on {text:?}",
                        family.name
                    );
                    compared += 1;
                }
            }
        }
        assert!(compared > corpus.texts.len());
    }

    #[test_case(2.0; "helvetica")]
    #[test_case(42.0; "unknown_family")]
    fn families_without_a_table_measure_as_the_sans_serif_proxy(family: f64) {
        let metrics = metrics().unwrap();
        let text = "Quick brown fox";
        let proxy = Font {
            family: 9.0,
            size: 20.0,
        };
        assert_eq!(
            metrics.line_width(text, Font { family, size: 20.0 }),
            metrics.line_width(text, proxy)
        );
    }

    #[test]
    fn cjk_is_one_em_wide() {
        let font = Font {
            family: 5.0,
            size: 20.0,
        };
        assert_eq!(metrics().unwrap().line_width("你好", font), 40.0);
    }

    #[test]
    fn empty_lines_still_take_their_height() {
        let font = Font {
            family: 5.0,
            size: 20.0,
        };
        let [_, height] = metrics().unwrap().measure("a\n\nb", font, 1.25);
        assert_eq!(height, 75.0);
    }
}
