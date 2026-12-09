//! What a document holds: its pages, metadata, encryption, outline, and each page's fonts and
//! whether it looks scanned.

use std::collections::{HashMap, HashSet};

use hayro_font::FontCache;
use hayro_interpret::font::GlyphRun;
use hayro_interpret::hayro_syntax::object::{
    Array, DateTime, Dict, FromBytes, Name, ObjRef, Object, ObjectIdentifier, String as PdfString,
};
use hayro_interpret::hayro_syntax::page::Rotation;
use hayro_interpret::hayro_syntax::{LoadPdfError, Pdf, PdfVersion};
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, SoftMask, interpret_page,
};
use kurbo::{BezPath, Rect};
use serde::{Deserialize, Serialize};
use workcell_pdf_text::{CROSS_REFERENCE_TABLE, decode_text, displayed, last_cross_reference};

use crate::fonts::{FontInfo, listed, page_fonts};
use crate::{PdfError, open, round};

/// A page with fewer visible characters than this can be a scan.
const SCANNED_MAX_CHARS: usize = 32;
/// A page whose largest image covers at least this share of it can be a scan.
const SCANNED_MIN_IMAGE_SHARE: f64 = 0.5;
/// The most outline entries listed.
const MAX_OUTLINE_ENTRIES: usize = 2_000;
/// How deep the outline listed nests.
const MAX_OUTLINE_DEPTH: usize = 32;
/// The most name-tree nodes one named destination's lookup visits.
const MAX_NAME_TREE_NODES: usize = 4_096;
const ENCRYPT_KEY: &[u8] = b"Encrypt";
const TRAILER: &[u8] = b"trailer";
const DICTIONARY_START: &[u8] = b"<<";
/// A password no PDF's owner chose, which opens only a PDF that is not encrypted.
const PROBE_PASSWORD: &str = "\u{0}caudra-probe\u{0}";
const GO_TO: &str = "GoTo";
const AES_128: &str = "AESV2";
const AES_256: &str = "AESV3";
const DEFAULT_KEY_BITS: u32 = 40;

/// What a PDF holds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Info {
    pub page_count: usize,
    /// The version its header names, such as `1.7`.
    pub version: String,
    pub metadata: Metadata,
    /// The encryption it uses, such as `AES 256-bit`, or none when it is not encrypted. An
    /// encrypted PDF that opens has an empty user password.
    pub encryption: Option<String>,
    /// Its bookmarks, depth first.
    pub outline: Vec<OutlineEntry>,
    /// Whether the outline holds more than [`MAX_OUTLINE_ENTRIES`] entries or nests deeper than
    /// [`MAX_OUTLINE_DEPTH`], which are left out.
    pub outline_cut: bool,
    pub pages: Vec<PageInfo>,
}

/// The document information dictionary's text entries and dates, in ISO 8601.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Metadata {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
    pub created: Option<String>,
    pub modified: Option<String>,
}

/// A bookmark: its title, how deep it nests from 0, and the page it opens when it names one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutlineEntry {
    pub title: String,
    pub level: usize,
    pub page: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageInfo {
    pub page: usize,
    /// The size as displayed, after rotation, in points.
    pub width: f64,
    pub height: f64,
    /// Clockwise degrees: 0, 90, 180, or 270.
    pub rotation: u32,
    pub fonts: Vec<FontInfo>,
    /// The characters the page draws visibly.
    pub chars: usize,
    /// The share of the page its largest image covers.
    pub image_coverage: f64,
    /// Little or no visible text over an image that covers most of the page: likely a scan,
    /// whose words only the image shows.
    pub scanned: bool,
}

/// What `bytes` holds.
pub fn info(bytes: Vec<u8>) -> Result<Info, PdfError> {
    let pdf = open(bytes)?;
    let cache = InterpreterCache::new();
    let fonts = FontCache::new();
    let settings = workcell_pdf_text::settings();
    let pages = pdf
        .pages()
        .iter()
        .enumerate()
        .map(|(index, page)| {
            let (transform, bounds) = displayed(page);
            let mut context =
                Context::new(transform, bounds, &cache, page.xref(), settings.clone());
            let mut survey = Survey {
                bounds,
                chars: 0,
                largest_image: 0.0,
            };
            interpret_page(page, &mut context, &mut survey);
            let area = bounds.area();
            let image_coverage = match area > 0.0 {
                true => (survey.largest_image / area).min(1.0),
                false => 0.0,
            };
            PageInfo {
                page: index + 1,
                width: round(bounds.width()),
                height: round(bounds.height()),
                rotation: degrees(page.rotation()),
                fonts: listed(&page_fonts(page, &fonts, &settings)),
                chars: survey.chars,
                image_coverage: round(image_coverage),
                scanned: survey.chars < SCANNED_MAX_CHARS
                    && image_coverage >= SCANNED_MIN_IMAGE_SHARE,
            }
        })
        .collect();
    let (outline, outline_cut) = outline(&pdf);
    Ok(Info {
        page_count: pdf.pages().len(),
        version: version(pdf.version()).to_owned(),
        metadata: metadata(&pdf),
        encryption: encryption(&pdf),
        outline,
        outline_cut,
        pages,
    })
}

/// Counts a page's visible characters and measures its largest image.
struct Survey {
    bounds: Rect,
    chars: usize,
    largest_image: f64,
}

impl<'a> Device<'a> for Survey {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, _: DrawProps<'a>, mode: &DrawMode) {
        if !matches!(mode, DrawMode::Invisible) {
            self.chars += run.glyphs().len();
        }
    }

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        let size = Rect::new(
            0.0,
            0.0,
            f64::from(image.width()),
            f64::from(image.height()),
        );
        let placed = props
            .transform
            .transform_rect_bbox(size)
            .intersect(self.bounds);
        self.largest_image = self.largest_image.max(placed.area().max(0.0));
    }
}

fn degrees(rotation: Rotation) -> u32 {
    match rotation {
        Rotation::None => 0,
        Rotation::Horizontal => 90,
        Rotation::Flipped => 180,
        Rotation::FlippedHorizontal => 270,
    }
}

fn version(version: PdfVersion) -> &'static str {
    match version {
        PdfVersion::Pdf10 => "1.0",
        PdfVersion::Pdf11 => "1.1",
        PdfVersion::Pdf12 => "1.2",
        PdfVersion::Pdf13 => "1.3",
        PdfVersion::Pdf14 => "1.4",
        PdfVersion::Pdf15 => "1.5",
        PdfVersion::Pdf16 => "1.6",
        PdfVersion::Pdf17 => "1.7",
        PdfVersion::Pdf20 => "2.0",
    }
}

fn metadata(pdf: &Pdf) -> Metadata {
    let metadata = pdf.metadata();
    let text = |value: &Option<Box<[u8]>>| value.as_deref().and_then(decode_text);
    Metadata {
        title: text(&metadata.title),
        author: text(&metadata.author),
        subject: text(&metadata.subject),
        keywords: text(&metadata.keywords),
        creator: text(&metadata.creator),
        producer: text(&metadata.producer),
        created: metadata.creation_date.map(iso_8601),
        modified: metadata.modification_date.map(iso_8601),
    }
}

fn iso_8601(date: DateTime) -> String {
    let sign = if date.utc_offset_hour < 0 { '-' } else { '+' };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
        date.year,
        date.month,
        date.day,
        date.hour,
        date.minute,
        date.second,
        date.utc_offset_hour.unsigned_abs(),
        date.utc_offset_minute,
    )
}

/// The encryption the `/Encrypt` entry of the trailer that the last `startxref` leads to
/// describes. A PDF hayro repaired has no such trailer, and only whether a wrong password opens
/// it tells whether it is encrypted.
fn encryption(pdf: &Pdf) -> Option<String> {
    let Some(trailer) = trailer(pdf) else {
        let probed = Pdf::new_with_password(pdf.data().clone(), PROBE_PASSWORD);
        return matches!(probed, Err(LoadPdfError::Decryption(_)))
            .then(|| algorithm(None, None, None));
    };
    if !trailer.contains_key(ENCRYPT_KEY) {
        return None;
    }
    let dict = trailer.get::<Dict<'_>>(ENCRYPT_KEY).or_else(|| {
        trailer
            .get_ref(ENCRYPT_KEY)
            .and_then(|reference| pdf.xref().get::<Dict<'_>>(reference.into()))
    });
    let Some(dict) = dict else {
        return Some(algorithm(None, None, None));
    };
    let method = dict
        .get::<Dict<'_>>(b"CF")
        .and_then(|filters| filters.get::<Dict<'_>>(b"StdCF"))
        .and_then(|filter| filter.get::<Name<'_>>(b"CFM"))
        .map(|method| method.as_str().to_owned());
    Some(algorithm(
        dict.get::<u32>(b"V"),
        dict.get::<u32>(b"Length"),
        method.as_deref(),
    ))
}

/// The trailer dictionary of the cross-reference table or stream the last `startxref` leads to.
fn trailer(pdf: &Pdf) -> Option<Dict<'_>> {
    let section = last_cross_reference(pdf.data().as_ref())?;
    let dictionary = match section.strip_prefix(CROSS_REFERENCE_TABLE) {
        Some(table) => &table[find(table, TRAILER)? + TRAILER.len()..],
        None => &section[find(section, DICTIONARY_START)?..],
    };
    Dict::from_bytes(dictionary.trim_ascii_start())
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn algorithm(version: Option<u32>, length: Option<u32>, method: Option<&str>) -> String {
    match (version, method) {
        (Some(1), _) => format!("RC4 {DEFAULT_KEY_BITS}-bit"),
        (Some(2 | 3), _) => format!("RC4 {}-bit", length.unwrap_or(DEFAULT_KEY_BITS)),
        (Some(4), Some(AES_128)) => "AES 128-bit".to_owned(),
        (Some(4), _) => "RC4 128-bit".to_owned(),
        (Some(5), _) | (_, Some(AES_256)) => "AES 256-bit".to_owned(),
        _ => "unknown".to_owned(),
    }
}

/// The outline as entries, depth first, and whether some were left out.
fn outline(pdf: &Pdf) -> (Vec<OutlineEntry>, bool) {
    let xref = pdf.xref();
    let Some(catalog) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return (Vec::new(), false);
    };
    let pages: HashMap<ObjectIdentifier, usize> = pdf
        .pages()
        .iter()
        .enumerate()
        .filter_map(|(index, page)| page.raw().obj_id().map(|id| (id, index + 1)))
        .collect();
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let mut cut = false;
    let first = catalog
        .get::<Dict<'_>>(b"Outlines")
        .and_then(|root| root.get_ref(b"First"));
    let mut stack: Vec<(ObjRef, usize)> = first.into_iter().map(|first| (first, 0)).collect();
    while let Some((reference, level)) = stack.pop() {
        if !seen.insert(reference) {
            continue;
        }
        let Some(item) = xref.get::<Dict<'_>>(reference.into()) else {
            continue;
        };
        if entries.len() >= MAX_OUTLINE_ENTRIES {
            cut = true;
            break;
        }
        entries.push(OutlineEntry {
            title: item
                .get::<PdfString<'_>>(b"Title")
                .and_then(|title| decode_text(title.as_bytes()))
                .unwrap_or_default(),
            level,
            page: destination(&item, &catalog)
                .and_then(|target| target.raw_iter().next())
                .and_then(|first| first.as_obj_ref())
                .and_then(|page| pages.get(&page.into()).copied()),
        });
        if let Some(next) = item.get_ref(b"Next") {
            stack.push((next, level));
        }
        match item.get_ref(b"First") {
            Some(_) if level + 1 >= MAX_OUTLINE_DEPTH => cut = true,
            Some(child) => stack.push((child, level + 1)),
            None => {}
        }
    }
    (entries, cut)
}

/// The explicit destination an outline item opens, through a `GoTo` action and named
/// destinations.
fn destination<'a>(item: &Dict<'a>, catalog: &Dict<'a>) -> Option<Array<'a>> {
    let target = item.get::<Object<'_>>(b"Dest").or_else(|| {
        item.get::<Dict<'_>>(b"A")
            .filter(|action| {
                action
                    .get::<Name<'_>>(b"S")
                    .is_some_and(|kind| kind.as_str() == GO_TO)
            })
            .and_then(|action| action.get::<Object<'_>>(b"D"))
    })?;
    match target {
        Object::Array(array) => Some(array),
        Object::Name(name) => catalog
            .get::<Dict<'_>>(b"Dests")
            .and_then(|dests| dests.get::<Object<'_>>(name.as_ref()))
            .and_then(explicit),
        Object::String(name) => {
            let tree = catalog
                .get::<Dict<'_>>(b"Names")
                .and_then(|names| names.get::<Dict<'_>>(b"Dests"))?;
            let mut budget = MAX_NAME_TREE_NODES;
            look_up(&tree, name.as_bytes(), &mut budget).and_then(explicit)
        }
        _ => None,
    }
}

/// A destination's array, given as one or inside a dictionary's `/D`.
fn explicit(target: Object<'_>) -> Option<Array<'_>> {
    match target {
        Object::Array(array) => Some(array),
        Object::Dict(dict) => dict.get::<Array<'_>>(b"D"),
        _ => None,
    }
}

/// The value of `key` in the name tree below `node`, visiting at most `budget` nodes.
fn look_up<'a>(node: &Dict<'a>, key: &[u8], budget: &mut usize) -> Option<Object<'a>> {
    *budget = budget.checked_sub(1)?;
    if let Some(names) = node.get::<Array<'_>>(b"Names") {
        let mut items = names.flex_iter();
        while let Some(name) = items.next::<PdfString<'_>>() {
            let value = items.next::<Object<'_>>()?;
            if name.as_bytes() == key {
                return Some(value);
            }
        }
        return None;
    }
    let kids = node.get::<Array<'_>>(b"Kids")?;
    kids.iter::<Dict<'_>>()
        .filter(|kid| {
            kid.get::<Array<'_>>(b"Limits").is_none_or(|limits| {
                let mut bounds = limits.iter::<PdfString<'_>>();
                match (bounds.next(), bounds.next()) {
                    (Some(low), Some(high)) => (low.as_bytes()..=high.as_bytes()).contains(&key),
                    _ => true,
                }
            })
        })
        .find_map(|kid| look_up(&kid, key, budget))
}
