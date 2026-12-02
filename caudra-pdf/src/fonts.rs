//! The fonts a page's resources name, keyed as hayro keys the fonts it draws glyphs with, so a run
//! of text finds its font's name and style.

use std::collections::{HashMap, HashSet};

use hayro_interpret::CacheKey;
use hayro_interpret::hayro_syntax::object::{Array, Dict, Name, Stream};
use hayro_interpret::hayro_syntax::page::Page;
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

/// A page's fonts by hayro's cache key.
pub(crate) type FontTable = HashMap<u128, FontInfo>;

/// The fonts `page` names in its resources, those of the page tree above it, and those of the
/// forms it draws.
pub(crate) fn page_fonts(page: &Page<'_>) -> FontTable {
    let mut search = Search::default();
    let mut resources = Some(page.resources());
    while let Some(level) = resources {
        search.resources(level.fonts.clone(), level.x_objects.clone(), 0);
        resources = level.parent();
    }
    search.fonts
}

#[derive(Default)]
struct Search {
    fonts: FontTable,
    forms: HashSet<u128>,
}

impl Search {
    fn resources(&mut self, fonts: Dict<'_>, x_objects: Dict<'_>, depth: usize) {
        for key in fonts.keys() {
            if self.fonts.len() >= MAX_PAGE_FONTS {
                return;
            }
            if let Some(font) = fonts.get::<Dict<'_>>(key.as_ref()) {
                self.fonts
                    .entry(font.cache_key())
                    .or_insert_with(|| font_info(&font));
            }
        }
        if depth >= MAX_FORM_DEPTH {
            return;
        }
        for key in x_objects.keys() {
            let Some(form) = x_objects.get::<Stream<'_>>(key.as_ref()) else {
                continue;
            };
            let dict = form.dict();
            if name(dict, b"Subtype").as_deref() != Some(FORM)
                || self.forms.len() >= MAX_FORMS
                || !self.forms.insert(form.cache_key())
            {
                continue;
            }
            if let Some(inner) = dict.get::<Dict<'_>>(b"Resources") {
                let inner_fonts = inner.get::<Dict<'_>>(b"Font").unwrap_or_default();
                let inner_forms = inner.get::<Dict<'_>>(b"XObject").unwrap_or_default();
                self.resources(inner_fonts, inner_forms, depth + 1);
            }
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
    let mut fonts: Vec<FontInfo> = table.values().cloned().collect();
    fonts.sort_by(|a, b| (&a.name, &a.kind).cmp(&(&b.name, &b.kind)));
    fonts.dedup();
    fonts
}
