//! The fonts a page's resources name, found again by the key of the font program hayro draws
//! glyphs with, so a run of text finds its font's name and style.

use std::collections::{HashMap, HashSet};

use hayro_font::{CharCode, FontCache, FontGlyph, GlyphId};
use hayro_interpret::hayro_syntax::object::{Array, Dict, Name, Stream};
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::{CacheKey, InterpreterSettings};
use serde::{Deserialize, Serialize};

/// How deep form XObjects nest that the search for fonts follows.
const MAX_FORM_DEPTH: usize = 8;
/// The most form XObjects one page's search for fonts opens.
const MAX_FORMS: usize = 256;
/// The most fonts one page lists.
const MAX_PAGE_FONTS: usize = 256;
/// The length of the tag a subset font's name starts with, before its `+`.
const SUBSET_TAG: usize = 6;
const FLAG_ITALIC: u32 = 1 << 6;
const FLAG_FORCE_BOLD: u32 = 1 << 18;
/// The lowest `/FontWeight` that counts as bold.
const BOLD_WEIGHT: u32 = 600;
const BOLD_WORDS: &[&str] = &["bold", "black", "heavy", "semibold", "demi"];
const ITALIC_WORDS: &[&str] = &["italic", "oblique"];
const TYPE3: &str = "Type3";
const FORM: &str = "Form";
const FONT_FILES: [&[u8]; 3] = [b"FontFile", b"FontFile2", b"FontFile3"];

/// A font a page uses.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FontInfo {
    /// The base font name, without a subset's `ABCDEF+` tag.
    pub name: String,
    /// The PDF font type: `Type1`, `TrueType`, `Type0`, `Type3`, or `MMType1`.
    pub kind: String,
    /// Whether the PDF carries the font's program.
    pub embedded: bool,
    pub bold: bool,
    pub italic: bool,
}

/// A page's fonts, one per font dictionary.
#[derive(Default)]
pub(crate) struct FontTable {
    fonts: HashMap<u128, FontInfo>,
    /// The dictionary of each font program, by the key a glyph run reports its font with.
    programs: HashMap<u128, u128>,
}

impl FontTable {
    /// The font whose program a glyph's `font_key` names. Dictionaries that share a program,
    /// such as two unembedded fonts hayro substitutes with one standard font, give the first.
    pub(crate) fn get(&self, font_key: &u128) -> Option<&FontInfo> {
        self.programs
            .get(font_key)
            .and_then(|dict| self.fonts.get(dict))
    }
}

/// The fonts `page` names in its resources, its own or those it inherits from the page tree,
/// and those of the forms it draws.
pub(crate) fn page_fonts<'a>(
    page: &Page<'a>,
    cache: &FontCache<'a>,
    settings: &InterpreterSettings,
) -> FontTable {
    let mut search = Search {
        cache,
        settings,
        table: FontTable::default(),
        forms: HashSet::new(),
    };
    let resources = page.resources();
    search.resources(resources.fonts.clone(), resources.x_objects.clone(), 0);
    search.table
}

struct Search<'s, 'a> {
    cache: &'s FontCache<'a>,
    settings: &'s InterpreterSettings,
    table: FontTable,
    forms: HashSet<u128>,
}

impl<'a> Search<'_, 'a> {
    fn resources(&mut self, fonts: Dict<'a>, x_objects: Dict<'a>, depth: usize) {
        for key in fonts.keys() {
            if self.table.fonts.len() >= MAX_PAGE_FONTS {
                return;
            }
            let Some(font) = fonts.get::<Dict<'a>>(key.as_ref()) else {
                continue;
            };
            let dict_key = font.cache_key();
            if self.table.fonts.contains_key(&dict_key) {
                continue;
            }
            if let Some(program) = self.program_key(&font) {
                self.table.programs.entry(program).or_insert(dict_key);
            }
            self.table.fonts.insert(dict_key, font_info(&font));
        }
        if depth >= MAX_FORM_DEPTH {
            return;
        }
        for key in x_objects.keys() {
            let Some(form) = x_objects.get::<Stream<'a>>(key.as_ref()) else {
                continue;
            };
            let dict = form.dict();
            if name(dict, b"Subtype").as_deref() != Some(FORM)
                || self.forms.len() >= MAX_FORMS
                || !self.forms.insert(form.cache_key())
            {
                continue;
            }
            if let Some(inner) = dict.get::<Dict<'a>>(b"Resources") {
                let inner_fonts = inner.get::<Dict<'a>>(b"Font").unwrap_or_default();
                let inner_forms = inner.get::<Dict<'a>>(b"XObject").unwrap_or_default();
                self.resources(inner_fonts, inner_forms, depth + 1);
            }
        }
    }

    /// The key hayro gives the glyphs of `font`, which loads it as text extraction does.
    fn program_key(&self, font: &Dict<'a>) -> Option<u128> {
        let font = self.cache.font(
            font,
            &self.settings.font_resolver,
            &self.settings.cmap_resolver,
        )?;
        match font.glyph(GlyphId::NOTDEF, CharCode::default()) {
            FontGlyph::Outline(glyph) => Some(glyph.identifier().font_key()),
            FontGlyph::Type3(_) => None,
        }
    }
}

fn font_info(font: &Dict<'_>) -> FontInfo {
    let kind = name(font, b"Subtype").unwrap_or_default();
    let base = name(font, b"BaseFont")
        .or_else(|| name(font, b"Name"))
        .unwrap_or_default();
    let name = strip_subset_tag(&base).to_owned();
    let descriptor = font
        .get::<Array<'_>>(b"DescendantFonts")
        .and_then(|fonts| fonts.iter::<Dict<'_>>().next())
        .unwrap_or_else(|| font.clone())
        .get::<Dict<'_>>(b"FontDescriptor")
        .unwrap_or_default();
    let flags = descriptor.get::<u32>(b"Flags").unwrap_or_default();
    let weight = descriptor.get::<u32>(b"FontWeight").unwrap_or_default();
    let italic_angle = descriptor.get::<f32>(b"ItalicAngle").unwrap_or_default();
    let lower = name.to_lowercase();
    let named = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    FontInfo {
        embedded: kind == TYPE3 || FONT_FILES.iter().any(|key| descriptor.contains_key(key)),
        bold: flags & FLAG_FORCE_BOLD != 0 || weight >= BOLD_WEIGHT || named(BOLD_WORDS),
        italic: flags & FLAG_ITALIC != 0 || italic_angle != 0.0 || named(ITALIC_WORDS),
        kind,
        name,
    }
}

fn name(dict: &Dict<'_>, key: &[u8]) -> Option<String> {
    dict.get::<Name<'_>>(key)
        .map(|name| name.as_str().to_owned())
}

/// `name` without the six capital letters and `+` a subset font's name starts with.
pub(crate) fn strip_subset_tag(name: &str) -> &str {
    match name.split_once('+') {
        Some((tag, rest))
            if tag.len() == SUBSET_TAG && tag.bytes().all(|byte| byte.is_ascii_uppercase()) =>
        {
            rest
        }
        _ => name,
    }
}

/// The fonts of `table` in name order, each once.
pub(crate) fn listed(table: &FontTable) -> Vec<FontInfo> {
    let mut fonts: Vec<FontInfo> = table.fonts.values().cloned().collect();
    fonts.sort_by(|a, b| (&a.name, &a.kind).cmp(&(&b.name, &b.kind)));
    fonts.dedup();
    fonts
}
