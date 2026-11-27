//! What an `.xlsx` archive holds before IronCalc reads it: every part unpacked once under a byte
//! bound, the features IronCalc would drop on save, and formulas within Excel's limits.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt::Display;
use std::io::{self, BufRead, BufReader, Cursor, Read};
use std::mem;

use quick_xml::errors::IllFormedError;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{NamespaceError, NamespaceResolver, ResolveResult};
use quick_xml::{NsReader, XmlVersion};
use thiserror::Error;
use zip::ZipArchive;

use super::address::Address;
use super::{MAX_CELLS, MAX_FILE_BYTES, MAX_PARTS, MAX_UNPACKED_BYTES, SheetError, formula};

const TABLES: &str = "tables";
const DATA_VALIDATION: &str = "data validation";
const WORKBOOK_PROTECTION: &str = "workbook protection";
/// What a relationships part or the content types part whose markup does not read counts as. A
/// save writes neither back, and what either says of the other parts is unknown.
const UNREADABLE_PARTS: &str = "unreadable parts";

/// A feature IronCalc does not write back that lives in parts of its own: found by the path
/// prefixes its parts usually have, and wherever they live by the relationship types and content
/// types ECMA-376 and [MS-XLSX] give them, which compare without case.
struct DroppedPart {
    feature: &'static str,
    prefixes: &'static [&'static str],
    types: &'static [&'static str],
}

const DROPPED_PARTS: &[DroppedPart] = &[
    DroppedPart {
        feature: "charts",
        prefixes: &["xl/charts/"],
        types: &[
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart",
            "application/vnd.openxmlformats-officedocument.drawingml.chart+xml",
            "http://schemas.microsoft.com/office/2014/relationships/chartEx",
            "application/vnd.ms-office.chartex+xml",
        ],
    },
    DroppedPart {
        feature: "chart sheets",
        prefixes: &["xl/chartsheets/"],
        types: &[
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/chartsheet",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.chartsheet+xml",
        ],
    },
    DroppedPart {
        feature: "images",
        prefixes: &["xl/media/"],
        types: &["http://schemas.openxmlformats.org/officeDocument/2006/relationships/image"],
    },
    DroppedPart {
        feature: "pivot tables",
        prefixes: &["xl/pivotTables/", "xl/pivotCache/"],
        types: &[
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/pivotTable",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.pivotTable+xml",
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/pivotCacheDefinition",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.pivotCacheDefinition+xml",
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/pivotCacheRecords",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.pivotCacheRecords+xml",
        ],
    },
    DroppedPart {
        feature: "macros",
        prefixes: &["xl/vbaProject.bin"],
        types: &[
            "http://schemas.microsoft.com/office/2006/relationships/vbaProject",
            "application/vnd.ms-office.vbaProject",
        ],
    },
    DroppedPart {
        feature: "external links",
        prefixes: &["xl/externalLinks/"],
        types: &[
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/externalLink",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.externalLink+xml",
        ],
    },
    DroppedPart {
        feature: "comments",
        prefixes: &["xl/comments", "xl/threadedComments/"],
        types: &[
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.comments+xml",
            "http://schemas.microsoft.com/office/2017/10/relationships/threadedComment",
            "application/vnd.ms-excel.threadedcomments+xml",
        ],
    },
    DroppedPart {
        feature: "slicers",
        prefixes: &["xl/slicers/", "xl/slicerCaches/"],
        types: &[
            "http://schemas.microsoft.com/office/2007/relationships/slicer",
            "application/vnd.ms-excel.slicer+xml",
            "http://schemas.microsoft.com/office/2007/relationships/slicerCache",
            "application/vnd.ms-excel.slicerCache+xml",
        ],
    },
    DroppedPart {
        feature: "timelines",
        prefixes: &["xl/timelines/"],
        types: &[
            "http://schemas.microsoft.com/office/2011/relationships/timeline",
            "http://schemas.microsoft.com/office/2010/relationships/Timeline",
            "application/vnd.ms-excel.timeline+xml",
            "http://schemas.microsoft.com/office/2011/relationships/timelineCache",
            "http://schemas.microsoft.com/office/2010/relationships/TimelineCache",
            "application/vnd.ms-excel.timelineCache+xml",
        ],
    },
    DroppedPart {
        feature: "form controls",
        prefixes: &["xl/ctrlProps/"],
        types: &[
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/ctrlProp",
            "application/vnd.ms-excel.controlproperties+xml",
        ],
    },
    DroppedPart {
        feature: "ActiveX controls",
        prefixes: &["xl/activeX/"],
        types: &[
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/control",
            "http://schemas.microsoft.com/office/2006/relationships/activeXControlBinary",
            "application/vnd.ms-office.activeX+xml",
            "application/vnd.ms-office.activeX",
        ],
    },
    DroppedPart {
        feature: "embedded objects",
        prefixes: &["xl/embeddings/"],
        types: &[
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/oleObject",
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/package",
            "application/vnd.openxmlformats-officedocument.oleObject",
        ],
    },
    DroppedPart {
        feature: "queries",
        prefixes: &["xl/queryTables/"],
        types: &[
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/queryTable",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.queryTable+xml",
        ],
    },
    DroppedPart {
        feature: "data connections",
        prefixes: &["xl/connections.xml"],
        types: &[
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/connections",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.connections+xml",
        ],
    },
    DroppedPart {
        feature: TABLES,
        prefixes: &["xl/tables/"],
        types: &[
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/table",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.table+xml",
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/tableSingleCells",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.tableSingleCells+xml",
        ],
    },
    DroppedPart {
        feature: "images in cells and data types",
        prefixes: &["xl/richData/"],
        types: &[
            "http://schemas.microsoft.com/office/2017/06/relationships/rdRichValue",
            "application/vnd.ms-excel.rdrichvalue+xml",
            "http://schemas.microsoft.com/office/2017/06/relationships/rdRichValueStructure",
            "application/vnd.ms-excel.rdrichvaluestructure+xml",
            "http://schemas.microsoft.com/office/2017/06/relationships/rdArray",
            "application/vnd.ms-excel.rdarray+xml",
            "http://schemas.microsoft.com/office/2017/06/relationships/richStyles",
            "application/vnd.ms-excel.richstyles+xml",
            "http://schemas.microsoft.com/office/2017/06/relationships/rdSupportingPropertyBag",
            "application/vnd.ms-excel.rdsupportingpropertybag+xml",
            "http://schemas.microsoft.com/office/2017/06/relationships/rdSupportingPropertyBagStructure",
            "application/vnd.ms-excel.rdsupportingpropertybagstructure+xml",
            "http://schemas.microsoft.com/office/2017/06/relationships/rdRichValueTypes",
            "application/vnd.ms-excel.rdrichvaluetypes+xml",
            "http://schemas.microsoft.com/office/2020/07/relationships/rdRichValueWebImage",
            "application/vnd.ms-excel.rdrichvaluewebimage+xml",
            "http://schemas.microsoft.com/office/2022/10/relationships/richValueRel",
            "application/vnd.ms-excel.richvaluerel+xml",
        ],
    },
    DroppedPart {
        feature: "a data model",
        prefixes: &["xl/model/"],
        types: &[
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/powerPivotData",
            "application/vnd.openxmlformats-officedocument.model+data",
        ],
    },
    DroppedPart {
        feature: "checkboxes",
        prefixes: &["xl/featurePropertyBag/"],
        types: &[
            "http://schemas.microsoft.com/office/2022/11/relationships/FeaturePropertyBag",
            "application/vnd.ms-excel.featurepropertybag+xml",
        ],
    },
];
/// Drawings, found as the parts above are. They count only once a part of theirs places
/// something on a sheet, since a program may write an empty drawing part for every sheet.
const DRAWINGS: DroppedPart = DroppedPart {
    feature: "drawings and images",
    prefixes: &["xl/drawings/"],
    types: &[
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/drawing",
        "application/vnd.openxmlformats-officedocument.drawing+xml",
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/vmlDrawing",
        "application/vnd.openxmlformats-officedocument.vmlDrawing",
    ],
};
/// The elements of a drawing part that place something on a sheet: DrawingML's anchors,
/// including those of a chart's drawing, and VML's shapes.
const DRAWN: &[&str] = &[
    "twoCellAnchor",
    "oneCellAnchor",
    "absoluteAnchor",
    "relSizeAnchor",
    "absSizeAnchor",
    "shape",
    "rect",
    "roundrect",
    "oval",
    "line",
    "polyline",
    "curve",
    "arc",
    "image",
    "group",
];
/// The part that gives every other part its content type, by its name or by its extension.
const CONTENT_TYPES_PART: &str = "[Content_Types].xml";
/// The extension of the parts that list the relationships of another.
const RELATIONSHIPS_EXTENSION: &str = "rels";
const EXTENSION_SEPARATOR: char = '.';
/// The element giving the content type of the part it names, and its attribute naming the part.
const OVERRIDE: &str = "Override";
const PART_NAME: &str = "PartName";
/// The element giving the content type of the parts with an extension that no override names,
/// and its attribute naming the extension.
const DEFAULT: &str = "Default";
const EXTENSION: &str = "Extension";
const CONTENT_TYPE: &str = "ContentType";
const WORKSHEET_PREFIX: &str = "xl/worksheets/";
/// The part that holds the workbook's defined names and its sheets.
const WORKBOOK_PART: &str = "xl/workbook.xml";
/// The element of the workbook part for a sheet, and the local name of its attribute naming the
/// relationship to the part IronCalc loads the sheet from.
const SHEET: &str = "sheet";
const SHEET_RELATIONSHIP: &str = "id";
/// Why a part two sheets load from refuses the workbook: IronCalc would read it once for each.
const SHARED_SHEET_PART: &str = "two sheets are read from this one part";
/// The part that names the parts IronCalc loads the worksheets from.
const WORKBOOK_RELATIONSHIPS: &str = "xl/_rels/workbook.xml.rels";
const RELATIONSHIP: &str = "Relationship";
const RELATIONSHIP_ID: &str = "Id";
const RELATIONSHIP_TYPE: &str = "Type";
const RELATIONSHIP_TARGET: &str = "Target";
/// The end of the type of a relationship IronCalc loads a worksheet from.
const WORKSHEET_TYPE: &str = "worksheet";
/// Where a relationship's target is found unless it starts at the archive's root.
const TARGET_BASE: &str = "xl/";
const ROOT: char = '/';
const SEPARATOR: &str = "/";
/// The folder holding the relationships of the parts in the folder above it, and the segments of
/// a path naming the folder they are in and the one above.
const RELATIONSHIPS_FOLDER: &str = "_rels/";
const CURRENT_FOLDER: &str = ".";
const PARENT_FOLDER: &str = "..";
/// Elements of a worksheet whose feature IronCalc does not write back, by local name under any
/// namespace prefix, so an extension's form such as `x14:dataValidations` counts too.
const DROPPED_SHEET_ELEMENTS: &[(&str, &str)] = &[
    ("tableParts", TABLES),
    ("autoFilter", "filters"),
    ("dataValidations", DATA_VALIDATION),
    ("sparklineGroups", "sparklines"),
    ("protectedRanges", "protected ranges"),
    ("scenarios", "scenarios"),
];
/// Settings of a worksheet that IronCalc does not write back, by element and attribute. A sheet
/// is protected only once its protection sets `sheet`.
const DROPPED_SHEET_SETTINGS: &[(&str, &str, &str)] =
    &[("sheetProtection", "sheet", "sheet protection")];
/// Elements of the workbook part whose feature IronCalc does not write back.
const DROPPED_BOOK_ELEMENTS: &[(&str, &str)] = &[("fileSharing", "write protection")];
/// Settings of the workbook part that IronCalc neither reads nor writes back, by element and
/// attribute: once set, each changes what the cells compute or show, or locks the workbook.
/// LibreOffice writes a `workbookProtection` that sets none of its locks into every workbook.
const DROPPED_BOOK_SETTINGS: &[(&str, &str, &str)] = &[
    ("workbookPr", "date1904", "the 1904 date system"),
    ("calcPr", "iterate", "iterative calculation"),
    ("workbookProtection", "lockStructure", WORKBOOK_PROTECTION),
    ("workbookProtection", "lockWindows", WORKBOOK_PROTECTION),
    ("workbookProtection", "lockRevision", WORKBOOK_PROTECTION),
];
/// The values that set a boolean attribute.
const SET: &[&str] = &["1", "true"];
const CELL: &str = "c";
const FORMULA: &str = "f";
const FORMULA_KIND: &str = "t";
const ARRAY_FORMULA: &str = "array";
/// The attribute naming the cells an array formula spills into.
const SPILL_RANGE: &str = "ref";

/// Unpacks every part of `bytes` under the bounds and names the features a save would drop,
/// each once, in the order first met, drawings last. A relationships part or the content types
/// part whose markup does not read counts as [`UNREADABLE_PARTS`], beside what it declared
/// before that, unless it is the workbook's relationships, which refuse the workbook. A formula
/// of a worksheet or a defined name past Excel's limits refuses the workbook before IronCalc
/// makes any of them, as do markup there or in the workbook's relationships that IronCalc reads
/// otherwise than its names say (see [`Markup`]), two sheets loaded from one part, and worksheets
/// holding more than [`MAX_CELLS`] cells or array formulas filling more. Runs in the engine's
/// process only: another asks [`Engine::inspect`](super::engine::Engine::inspect).
pub(super) fn inspect(bytes: &[u8]) -> Result<Vec<&'static str>, SheetError> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(SheetError::TooLarge {
            what: "the workbook".into(),
            size: bytes.len() as u64,
            limit: MAX_FILE_BYTES,
        });
    }
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| SheetError::Archive(error.to_string()))?;
    if archive.len() > MAX_PARTS {
        return Err(SheetError::TooManyParts);
    }
    let worksheets = worksheet_parts(&mut archive)?;
    let sheet_parts: HashSet<&str> = worksheets.values().map(String::as_str).collect();
    let mut loaded = HashSet::new();
    let mut dropped = Vec::new();
    let mut drawings = HashSet::new();
    let mut names = Vec::with_capacity(archive.len());
    let mut content_types = ContentTypes::default();
    let mut unpacked = 0u64;
    let mut cells = 0u64;
    let mut filled = 0u64;
    for index in 0..archive.len() {
        let mut part = archive
            .by_index(index)
            .map_err(|error| SheetError::Archive(error.to_string()))?;
        let name = part
            .name()
            .map_err(|error| SheetError::Archive(error.to_string()))?
            .into_owned();
        let remaining = MAX_UNPACKED_BYTES - unpacked;
        let mut limited = (&mut part).take(remaining + 1);
        let relationships = extension(&name)
            .is_some_and(|found| found.eq_ignore_ascii_case(RELATIONSHIPS_EXTENSION));
        let worksheet = sheet_parts.contains(name.as_str())
            || (name.starts_with(WORKSHEET_PREFIX) && !relationships);
        let formulas = worksheet || name == WORKBOOK_PART;
        let types = name.eq_ignore_ascii_case(CONTENT_TYPES_PART);
        let size = match formulas || relationships || types {
            true => {
                let mut markup = Vec::new();
                limited.read_to_end(&mut markup)?;
                if formulas {
                    let mut shared = None;
                    formula::check_part(&name, &markup, |element| {
                        let local = element.local_name();
                        match (worksheet, local.as_ref()) {
                            (true, CELL) => cells += 1,
                            (true, FORMULA) => filled = filled.saturating_add(filled_by(element)),
                            (false, SHEET) => {
                                shared = shared.or(loaded_again(element, &worksheets, &mut loaded));
                            }
                            _ => {}
                        }
                        note_element(&mut dropped, element, worksheet);
                    })?;
                    if let Some(part) = shared {
                        return Err(unreadable(part, &SHARED_SHEET_PART));
                    }
                    if cells.max(filled) > MAX_CELLS as u64 {
                        return Err(SheetError::TooManyCells);
                    }
                }
                if relationships {
                    let read = each_element(&name, markup.as_slice(), |element| {
                        if element.local_name().as_ref() != RELATIONSHIP {
                            return Ok(());
                        }
                        match attribute(&name, element, RELATIONSHIP_TYPE)? {
                            Some(kind) if DRAWINGS.declares(&kind) => {
                                let target = attribute(&name, element, RELATIONSHIP_TARGET)?;
                                drawings.insert(target_part(&name, &target.unwrap_or_default()));
                            }
                            Some(kind) => note_type(&mut dropped, &kind),
                            None => {}
                        }
                        Ok(())
                    });
                    if read.is_err() {
                        note(&mut dropped, UNREADABLE_PARTS);
                    }
                }
                if types && content_types.add(&name, &markup).is_err() {
                    note(&mut dropped, UNREADABLE_PARTS);
                }
                markup.len() as u64
            }
            false => io::copy(&mut limited, &mut io::sink())?,
        };
        unpacked += size;
        if unpacked > MAX_UNPACKED_BYTES {
            return Err(SheetError::Unpacked);
        }
        if DRAWINGS.holds(&name) && !relationships {
            drawings.insert(name.to_ascii_lowercase());
        }
        for held in DROPPED_PARTS.iter().filter(|held| held.holds(&name)) {
            note(&mut dropped, held.feature);
        }
        names.push(name);
    }
    for name in &names {
        match content_types.of(name) {
            Some(kind) if DRAWINGS.declares(kind) => {
                drawings.insert(name.to_ascii_lowercase());
            }
            Some(kind) => note_type(&mut dropped, kind),
            None => {}
        }
    }
    if !drawings.is_empty() && anything_drawn(&mut archive, &names, &drawings)? {
        note(&mut dropped, DRAWINGS.feature);
    }
    Ok(dropped)
}

impl DroppedPart {
    /// Whether the part named `name` is where this feature's parts usually are.
    fn holds(&self, name: &str) -> bool {
        self.prefixes.iter().any(|prefix| name.starts_with(prefix))
    }

    /// Whether `kind` is a relationship type or a content type of this feature's parts.
    fn declares(&self, kind: &str) -> bool {
        self.types
            .iter()
            .any(|known| known.eq_ignore_ascii_case(kind))
    }
}

/// The content types `[Content_Types].xml` gives parts: by name, else by extension. Both are
/// kept in ASCII lowercase, as names and extensions compare without case.
#[derive(Default)]
struct ContentTypes {
    overrides: HashMap<String, String>,
    defaults: HashMap<String, String>,
}

impl ContentTypes {
    /// Adds what the content types part `part` holding `markup` gives.
    fn add(&mut self, part: &str, markup: &[u8]) -> Result<(), SheetError> {
        each_element(part, markup, |element| {
            let (given, key) = match element.local_name().as_ref() {
                OVERRIDE => (&mut self.overrides, PART_NAME),
                DEFAULT => (&mut self.defaults, EXTENSION),
                _ => return Ok(()),
            };
            if let (Some(key), Some(kind)) = (
                attribute(part, element, key)?,
                attribute(part, element, CONTENT_TYPE)?,
            ) {
                given.insert(
                    key.trim_start_matches(ROOT).to_ascii_lowercase(),
                    kind.into_owned(),
                );
            }
            Ok(())
        })
    }

    /// The content type of the part named `name`.
    fn of(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.overrides
            .get(&name)
            .or_else(|| self.defaults.get(extension(&name)?))
            .map(String::as_str)
    }
}

/// What follows the last `.` of a part's name.
fn extension(name: &str) -> Option<&str> {
    name.rsplit_once(EXTENSION_SEPARATOR)
        .map(|(_, extension)| extension)
}

/// Notes the feature whose parts have the relationship or content type `kind`.
fn note_type(dropped: &mut Vec<&'static str>, kind: &str) {
    if let Some(held) = DROPPED_PARTS.iter().find(|held| held.declares(kind)) {
        note(dropped, held.feature);
    }
}

/// The part, in ASCII lowercase, that a relationship of the relationships part `relationships`
/// names by `target`. A target starting with `/` starts at the archive's root, and any other
/// at the folder holding the `_rels` folder of `relationships`.
fn target_part(relationships: &str, target: &str) -> String {
    let folder = match target.starts_with(ROOT) {
        true => "",
        false => relationships
            .rsplit_once(RELATIONSHIPS_FOLDER)
            .map_or("", |(folder, _)| folder),
    };
    let mut segments = Vec::new();
    for segment in folder.split(ROOT).chain(target.split(ROOT)) {
        match segment {
            "" | CURRENT_FOLDER => {}
            PARENT_FOLDER => {
                segments.pop();
            }
            segment => segments.push(segment),
        }
    }
    segments.join(SEPARATOR).to_ascii_lowercase()
}

/// Whether a part that `drawings` names, in ASCII lowercase, places something on a sheet.
/// `names` names the parts of `archive` in order. A drawing none of them names counts too, as
/// what it would draw is unknown.
fn anything_drawn(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    names: &[String],
    drawings: &HashSet<String>,
) -> Result<bool, SheetError> {
    let mut missing: HashSet<&str> = drawings.iter().map(String::as_str).collect();
    for (index, name) in names.iter().enumerate() {
        let name = name.to_ascii_lowercase();
        if !drawings.contains(&name) {
            continue;
        }
        missing.remove(name.as_str());
        let part = archive
            .by_index(index)
            .map_err(|error| SheetError::Archive(error.to_string()))?;
        if draws(BufReader::new(part.take(MAX_UNPACKED_BYTES))) {
            return Ok(true);
        }
    }
    Ok(!missing.is_empty())
}

/// Whether the drawing part holding `markup` places something on a sheet. Markup that does not
/// read counts, as what it would draw is unknown.
fn draws(markup: impl BufRead) -> bool {
    let mut markup = Markup::new(markup);
    loop {
        match markup.next_event() {
            Ok(Event::Eof) => return false,
            Ok(Event::Start(element) | Event::Empty(element))
                if DRAWN.contains(&element.local_name().as_ref()) =>
            {
                return true;
            }
            Ok(_) => {}
            Err(_) => return true,
        }
    }
}

/// The parts IronCalc loads worksheets from, by the workbook's relationship naming each: the
/// target of each worksheet relationship, from the archive's root when it starts with `/` and
/// from `xl/` otherwise. Markup that does not read refuses the workbook, since IronCalc reads
/// every attribute of this part with the same XML reader and could not load the workbook either.
fn worksheet_parts(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
) -> Result<HashMap<String, String>, SheetError> {
    let Ok(part) = archive.by_name(WORKBOOK_RELATIONSHIPS) else {
        return Ok(HashMap::new());
    };
    let mut parts = HashMap::new();
    let markup = BufReader::new(part.take(MAX_UNPACKED_BYTES));
    each_element(WORKBOOK_RELATIONSHIPS, markup, |element| {
        let value = |key| attribute(WORKBOOK_RELATIONSHIPS, element, key);
        if element.local_name().as_ref() != RELATIONSHIP
            || !value(RELATIONSHIP_TYPE)?.is_some_and(|kind| kind.ends_with(WORKSHEET_TYPE))
        {
            return Ok(());
        }
        if let (Some(id), Some(target)) = (value(RELATIONSHIP_ID)?, value(RELATIONSHIP_TARGET)?) {
            let part = match target.strip_prefix(ROOT) {
                Some(path) => path.to_owned(),
                None => format!("{TARGET_BASE}{target}"),
            };
            parts.insert(id.into_owned(), part);
        }
        Ok(())
    })?;
    Ok(parts)
}

/// The part the workbook's sheet `element` loads from, when a sheet before it loaded from that
/// part already. `loaded` holds the parts sheets before it load from.
fn loaded_again<'a>(
    element: &BytesStart,
    worksheets: &'a HashMap<String, String>,
    loaded: &mut HashSet<&'a str>,
) -> Option<&'a str> {
    let mut again = None;
    for attribute in element.attributes().flatten() {
        if attribute.key.local_name().as_ref() != SHEET_RELATIONSHIP {
            continue;
        }
        let Ok(id) = attribute.normalized_value(XmlVersion::Implicit1_0) else {
            continue;
        };
        if let Some(part) = worksheets.get(id.as_ref())
            && !loaded.insert(part.as_str())
        {
            again = Some(part.as_str());
        }
    }
    again
}

/// Hands `seen` each element the XML part `part` holding `markup` opens, in order.
fn each_element(
    part: &str,
    markup: impl BufRead,
    mut seen: impl FnMut(&BytesStart) -> Result<(), SheetError>,
) -> Result<(), SheetError> {
    let mut markup = Markup::new(markup);
    loop {
        match markup
            .next_event()
            .map_err(|error| unreadable(part, &error))?
        {
            Event::Eof => return Ok(()),
            Event::Start(element) | Event::Empty(element) => seen(&element)?,
            _ => {}
        }
    }
}

/// Why markup quick-xml reads does not read as IronCalc reads it.
#[derive(Debug, Error)]
pub(super) enum MarkupError {
    #[error(transparent)]
    Xml(#[from] quick_xml::Error),
    #[error("a second root element <{0}>, which IronCalc would skip")]
    SecondRoot(String),
}

/// The markup of an XML part, read one event at a time. quick-xml's reader answers
/// [`Event::Eof`] where markup ends inside an element as where it ends whole, so this one counts
/// the elements still open and refuses a part cut short, or one with an end tag that closes none,
/// which quick-xml's default settings refuse before it. IronCalc reads a prefix no element in
/// scope declares as no prefix at all, so an attribute `foo:val` as `val`, and keeps only the
/// first root element, so this one refuses both.
pub(super) struct Markup<R> {
    reader: NsReader<R>,
    buffer: Vec<u8>,
    open: usize,
    /// The name of the element that holds the others.
    outermost: String,
    rooted: bool,
}

impl<R: BufRead> Markup<R> {
    pub(super) fn new(markup: R) -> Self {
        Self {
            reader: NsReader::from_reader(markup),
            buffer: Vec::new(),
            open: 0,
            outermost: String::new(),
            rooted: false,
        }
    }

    pub(super) fn next_event(&mut self) -> Result<Event<'_>, MarkupError> {
        self.buffer.clear();
        let event = self.reader.read_event_into(&mut self.buffer)?;
        match &event {
            Event::Start(element) | Event::Empty(element) => {
                if self.open == 0 {
                    if mem::replace(&mut self.rooted, true) {
                        return Err(MarkupError::SecondRoot(element.name().as_ref().to_owned()));
                    }
                    self.outermost = element.name().as_ref().to_owned();
                }
                declared(self.reader.resolver(), element)?;
                if matches!(event, Event::Start(_)) {
                    self.open += 1;
                }
            }
            Event::End(element) => {
                let Some(open) = self.open.checked_sub(1) else {
                    let unmatched =
                        IllFormedError::UnmatchedEndTag(element.name().as_ref().to_owned());
                    return Err(quick_xml::Error::from(unmatched).into());
                };
                self.open = open;
            }
            Event::Eof if self.open > 0 => {
                let unclosed = IllFormedError::MissingEndTag(mem::take(&mut self.outermost));
                return Err(quick_xml::Error::from(unclosed).into());
            }
            _ => {}
        }
        Ok(event)
    }
}

/// Refuses a prefix of `element`'s name or of one of its attributes' names that no element in
/// scope declares. `xml` and `xmlns` need no declaration.
fn declared(resolver: &NamespaceResolver, element: &BytesStart) -> quick_xml::Result<()> {
    let (resolved, _) = resolver.resolve_element(element.name());
    if let ResolveResult::Unknown(prefix) = resolved {
        return Err(NamespaceError::UnknownPrefix(prefix).into());
    }
    for attribute in element.attributes() {
        if let (ResolveResult::Unknown(prefix), _) = resolver.resolve_attribute(attribute?.key) {
            return Err(NamespaceError::UnknownPrefix(prefix).into());
        }
    }
    Ok(())
}

/// The value of the attribute `key` of `element`, of the XML part `part`.
fn attribute<'a>(
    part: &str,
    element: &'a BytesStart,
    key: &str,
) -> Result<Option<Cow<'a, str>>, SheetError> {
    element
        .try_get_attribute(key)
        .map_err(|error| unreadable(part, &error))?
        .map(|value| {
            value
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(|error| unreadable(part, &error))
        })
        .transpose()
}

fn unreadable(part: &str, error: &dyn Display) -> SheetError {
    SheetError::Archive(format!("{part}: {error}"))
}

/// The cells a worksheet's formula `element` spans when it is an array formula, which IronCalc
/// marks while it reads the sheet and fills when it computes it. Excel writes a cell for each,
/// so they count apart from the sheet's cells.
fn filled_by(element: &BytesStart) -> u64 {
    let value = |key| {
        let attribute = element.try_get_attribute(key).ok().flatten()?;
        attribute
            .normalized_value(XmlVersion::Implicit1_0)
            .ok()
            .map(Cow::into_owned)
    };
    if value(FORMULA_KIND).as_deref() != Some(ARRAY_FORMULA) {
        return 0;
    }
    value(SPILL_RANGE)
        .and_then(|range| Address::parse(&range).ok()?.rect)
        .map_or(0, |rect| rect.cells())
}

fn note(dropped: &mut Vec<&'static str>, feature: &'static str) {
    if !dropped.contains(&feature) {
        dropped.push(feature);
    }
}

/// Notes the feature `element` holds that a save would drop: of a worksheet, or of the workbook
/// part when not `worksheet`.
fn note_element(dropped: &mut Vec<&'static str>, element: &BytesStart, worksheet: bool) {
    let local = element.local_name();
    let local = local.as_ref();
    let (elements, settings) = match worksheet {
        true => (DROPPED_SHEET_ELEMENTS, DROPPED_SHEET_SETTINGS),
        false => (DROPPED_BOOK_ELEMENTS, DROPPED_BOOK_SETTINGS),
    };
    if let Some((_, feature)) = elements.iter().find(|(name, _)| *name == local) {
        note(dropped, feature);
    }
    for (_, setting, feature) in settings.iter().filter(|(owner, _, _)| *owner == local) {
        let set = element.attributes().flatten().any(|attribute| {
            attribute.key.local_name().as_ref() == *setting
                && attribute
                    .normalized_value(XmlVersion::Implicit1_0)
                    .is_ok_and(|value| SET.contains(&value.trim()))
        });
        if set {
            note(dropped, feature);
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::Write;

    use ironcalc::base::Model;
    use ironcalc::export::save_xlsx_to_writer;
    use ironcalc::import::load_from_xlsx_bytes;
    use test_case::test_case;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;
    use crate::code::sheet::book::{Book, CellInput};
    use crate::code::sheet::formula::{MAX_FORMULA_CHARS, MAX_FORMULA_NESTING};

    const SHEET_PART: &str = "xl/worksheets/sheet1.xml";
    const SHEET_END: &str = "</worksheet>";
    const EMPTY_CELL: &str = "<c r=\"A1\"/>";
    const SHEET_DATA_END: &str = "</sheetData>";
    const WORKSHEET_RELATIONSHIP: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet";
    /// Where a worksheet outside `xl/worksheets/` is, as its relationship names it and as a part.
    const MOVED_SHEET_TARGET: &str = "data/q1.xml";
    const MOVED_SHEET_PART: &str = "xl/data/q1.xml";
    /// Where a data model's part is outside `xl/model/`, as a relationship names it and as a part.
    const MOVED_MODEL_TARGET: &str = "other/item.data";
    const MOVED_MODEL_PART: &str = "xl/other/item.data";
    const MODEL_RELATIONSHIP: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/powerPivotData";
    const MODEL_TYPE: &str = "application/vnd.openxmlformats-officedocument.model+data";
    const MODEL_EXTENSION: &str = "data";
    /// Where a table's part is outside `xl/tables/`, as its sheet's relationship names it and as
    /// a part.
    const MOVED_TABLE_TARGET: &str = "../other/table1.xml";
    const MOVED_TABLE_PART: &str = "xl/other/table1.xml";
    const TABLE_RELATIONSHIP: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/table";
    const SHEET_RELATIONSHIPS: &str = "xl/worksheets/_rels/sheet1.xml.rels";
    /// The sheets of a workbook [`with_table`] gives: the first holds the table `T`, its name as
    /// long as a sheet name may be, and the second a formula, in its part.
    pub const TABLE_SHEET: &str = "Sales figures for the year 2026";
    pub const FORMULA_SHEET: &str = "Data";
    pub const FORMULA_SHEET_PART: &str = "xl/worksheets/sheet2.xml";
    /// The table `T` over `F1:F4`, its one column `C` headed in `F1`, and the cells below that a
    /// reference to the column covers, as a save writes them.
    const TABLE: &str = "<table id=\"1\" name=\"T\" ref=\"F1:F4\"><tableColumns count=\"1\"><tableColumn id=\"1\" name=\"C\"/></tableColumns></table>";
    pub const TABLE_COLUMN_CELLS: &str = "$F$2:$F$4";
    const TABLE_HEADER: &str = "C";
    const TABLE_HEADER_COLUMN: i32 = 6;
    /// The table parts of the sheet holding the table `T`, by its relationship.
    const TABLE_PARTS: &str = "<tableParts count=\"1\"><tablePart r:id=\"rId1\"/></tableParts>";
    const TABLE_PART: &str = "xl/tables/table1.xml";
    const TABLE_TARGET: &str = "../tables/table1.xml";
    const MOVED_TIMELINE_PART: &str = "xl/other/timeline1.xml";
    /// The content type of a timeline as [MS-XLSX] spells it, in other case than Excel writes it.
    const TIMELINE_TYPE: &str = "application/vnd.ms-excel.Timeline+xml";
    const XML_TYPE: &str = "application/xml";
    const BOOK_END: &str = "</workbook>";
    /// The namespaces of Excel's extensions to a worksheet.
    const EXTENSIONS: &str = "xmlns:x14=\"http://schemas.microsoft.com/office/spreadsheetml/2009/9/main\" xmlns:xm=\"http://schemas.microsoft.com/office/excel/2006/main\"";
    const NAME: &str = "workbook";
    const LOCALE: &str = "en";
    const TIMEZONE: &str = "UTC";
    const DRAWING_PART: &str = "xl/drawings/drawing1.xml";
    /// The drawing part as the relationship of the sheet drawn on names it, and one the archive
    /// lacks.
    const DRAWING_TARGET: &str = "../drawings/drawing1.xml";
    const LACKING_DRAWING_TARGET: &str = "../drawings/drawing9.xml";
    /// Where a drawing is outside `xl/drawings/`, as its sheet's relationship names it in another
    /// case, and as a part.
    const MOVED_DRAWING_TARGET: &str = "../other/Drawing1.xml";
    const MOVED_DRAWING_PART: &str = "xl/other/drawing1.xml";
    const DRAWING_RELATIONSHIP: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/drawing";
    const DRAWING_TYPE: &str = "application/vnd.openxmlformats-officedocument.drawing+xml";
    /// A drawing part with nothing on it, which Google Sheets may write for every sheet.
    const EMPTY_DRAWING: &str = "<xdr:wsDr xmlns:xdr=\"http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing\" xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\"/>";
    /// A drawing part placing an image over `B2`.
    const IMAGE_DRAWING: &str = "<xdr:wsDr xmlns:xdr=\"http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing\" xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><xdr:oneCellAnchor><xdr:from><xdr:col>1</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>1</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from><xdr:ext cx=\"952500\" cy=\"952500\"/><xdr:pic><xdr:nvPicPr><xdr:cNvPr id=\"2\" name=\"Picture 1\"/><xdr:cNvPicPr/></xdr:nvPicPr><xdr:blipFill><a:blip r:embed=\"rId1\"/></xdr:blipFill><xdr:spPr/></xdr:pic><xdr:clientData/></xdr:oneCellAnchor></xdr:wsDr>";
    const VML_PART: &str = "xl/drawings/vmlDrawing1.vml";
    /// A VML drawing holding its layout and the type of a note's shape, but no shape.
    const EMPTY_VML: &str = "<xml xmlns:v=\"urn:schemas-microsoft-com:vml\" xmlns:o=\"urn:schemas-microsoft-com:office:office\"><o:shapelayout v:ext=\"edit\"><o:idmap v:ext=\"edit\" data=\"1\"/></o:shapelayout><v:shapetype id=\"_x0000_t202\" coordsize=\"21600,21600\" o:spt=\"202\" path=\"m,l,21600r21600,l21600,xe\"><v:stroke joinstyle=\"miter\"/><v:path gradientshapeok=\"t\" o:connecttype=\"rect\"/></v:shapetype></xml>";
    /// A VML drawing holding the shape of a note on `A1`.
    const NOTE_VML: &str = "<xml xmlns:v=\"urn:schemas-microsoft-com:vml\" xmlns:x=\"urn:schemas-microsoft-com:office:excel\"><v:shape id=\"_x0000_s1025\" type=\"#_x0000_t202\"><x:ClientData ObjectType=\"Note\"><x:Row>0</x:Row><x:Column>0</x:Column></x:ClientData></v:shape></xml>";
    const COMMENTS_PART: &str = "xl/comments1.xml";
    const COMMENTS: &str = "comments";
    const IMAGES: &str = "images";
    /// A sheet showing the picture its relationship names as its background.
    const BACKGROUND_SHEET: &str = "<worksheet xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><picture r:id=\"rId1\"/></worksheet>";
    /// Where an image is outside `xl/media/`, as its sheet's relationship names it and as a part.
    const MOVED_IMAGE_TARGET: &str = "../other/picture1.png";
    const MOVED_IMAGE_PART: &str = "xl/other/picture1.png";
    const IMAGE_RELATIONSHIP: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";
    const PNG_EXTENSION: &str = "png";
    const PNG_TYPE: &str = "image/png";
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    /// The package's thumbnail, which a file browser shows, and the relationship of the package
    /// naming it.
    const THUMBNAIL_PART: &str = "docProps/thumbnail.jpeg";
    const PACKAGE_RELATIONSHIPS: &str = "_rels/.rels";
    const THUMBNAIL_RELATIONSHIP: &str =
        "http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail";
    const JPEG_EXTENSION: &str = "jpeg";
    const JPEG_TYPE: &str = "image/jpeg";
    const JPEG: &[u8] = b"\xff\xd8\xff";
    const DRAWING_RELATIONSHIPS: &str = "xl/drawings/_rels/drawing1.xml.rels";
    /// Markup that ends inside a tag.
    const UNREADABLE_MARKUP: &str = "<Relationships><";
    /// Markup that ends inside the element it opens.
    const CUT_SHORT_MARKUP: &str = "<Relationships>";
    const END_TAG_START: &str = "</";
    /// A reference to an entity that no part declares.
    const UNKNOWN_ENTITY: &str = "&bogus;";
    /// A prefix no element declares.
    const UNDECLARED: &str = "foo";
    const RELATIONSHIPS_ROOT: &str = "Relationships";

    /// An archive holding `parts`, each a name and its contents.
    pub fn archive(parts: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, contents) in parts {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(contents).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    /// Relationships holding one of `kind` to `target`.
    fn relationships(kind: &str, target: &str) -> String {
        format!(
            "<Relationships><Relationship Id=\"rId1\" Type=\"{kind}\" Target=\"{target}\"/></Relationships>"
        )
    }

    /// The content types part holding `entries`.
    fn content_types(entries: &str) -> String {
        format!(
            "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">{entries}</Types>"
        )
    }

    /// The entry giving the part `part` the content type `kind`.
    fn override_entry(part: &str, kind: &str) -> String {
        format!("<Override PartName=\"/{part}\" ContentType=\"{kind}\"/>")
    }

    /// The entry giving the parts with `extension` the content type `kind`.
    fn default_entry(extension: &str, kind: &str) -> String {
        format!("<Default Extension=\"{extension}\" ContentType=\"{kind}\"/>")
    }

    /// `markup` without its last end tag, as a part cut short after its last whole element.
    fn cut_short(mut markup: String) -> String {
        markup.truncate(markup.rfind(END_TAG_START).unwrap());
        markup
    }

    #[test_case(MOVED_SHEET_TARGET, MOVED_SHEET_PART ; "from_xl")]
    #[test_case("/data/q1.xml", "data/q1.xml" ; "from_the_root")]
    #[test_case("worksheets/_rels/sheet1.xml.rels", SHEET_RELATIONSHIPS ; "in_a_part_named_as_relationships")]
    fn a_formula_is_checked_where_its_sheet_relationship_points(target: &str, part: &str) {
        let sheet = format!(
            "<worksheet><sheetData><row r=\"3\"><c r=\"B3\"><f>{}1</f></c></row></sheetData></worksheet>",
            "(".repeat(MAX_FORMULA_NESTING + 1)
        );
        let xlsx = archive(&[
            (
                WORKBOOK_RELATIONSHIPS,
                relationships(WORKSHEET_RELATIONSHIP, target).as_bytes(),
            ),
            (part, sheet.as_bytes()),
        ]);
        assert_eq!(
            inspect(&xlsx),
            Err(SheetError::FormulaTooDeep(format!("cell B3 of {part}")))
        );
    }

    /// A workbook IronCalc wrote with one number, `rows` added to its first sheet.
    pub fn with_rows(rows: &str) -> Vec<u8> {
        holding(Held::Data, rows, "")
    }

    /// A workbook IronCalc wrote with one number, `markup` added at the end of its first sheet.
    pub fn with_markup(markup: &str) -> Vec<u8> {
        holding(Held::Sheet, markup, "")
    }

    /// A workbook IronCalc wrote with one number, `markup` added at the end of its workbook part.
    pub fn with_book_markup(markup: &str) -> Vec<u8> {
        holding(Held::Book, markup, "")
    }

    /// A workbook IronCalc wrote with the sheets [`TABLE_SHEET`], holding the table `T` with its
    /// header, and [`FORMULA_SHEET`], holding `formula` in A1 as another program saved it.
    pub fn with_table(formula: &str) -> Vec<u8> {
        with_table_holding(&format!("<c r=\"A1\"><f>{formula}</f></c>"), "")
    }

    /// [`with_table`] with [`FORMULA_SHEET`] holding `cells` in its first row, and `markup`
    /// after its cells.
    pub fn with_table_holding(cells: &str, markup: &str) -> Vec<u8> {
        let mut book = Book::create(&[TABLE_SHEET.to_owned(), FORMULA_SHEET.to_owned()]).unwrap();
        book.set(
            0,
            1,
            TABLE_HEADER_COLUMN,
            &CellInput::Typed(TABLE_HEADER.to_owned()),
        )
        .unwrap();
        let held = [
            (
                FORMULA_SHEET_PART,
                format!(
                    "<worksheet><sheetData><row r=\"1\">{cells}</row></sheetData>{markup}</worksheet>"
                ),
            ),
            (
                SHEET_RELATIONSHIPS,
                relationships(TABLE_RELATIONSHIP, TABLE_TARGET),
            ),
            (TABLE_PART, TABLE.to_owned()),
        ];
        let mut files = files(&book.save().unwrap());
        files.retain(|(name, _)| held.iter().all(|(part, _)| name != part));
        for (name, contents) in &mut files {
            if name == SHEET_PART {
                let sheet = String::from_utf8_lossy(contents)
                    .replace(SHEET_END, &format!("{TABLE_PARTS}{SHEET_END}"));
                *contents = sheet.into_bytes();
            }
        }
        files.extend(held.map(|(part, markup)| (part.to_owned(), markup.into_bytes())));
        packed(&files)
    }

    /// An archive holding `files`, each a name and its contents.
    fn packed(files: &[(String, Vec<u8>)]) -> Vec<u8> {
        let parts: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(name, contents)| (name.as_str(), contents.as_slice()))
            .collect();
        archive(&parts)
    }

    /// The files of an archive, each a name and its contents.
    fn files(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
        (0..archive.len())
            .filter_map(|index| {
                let mut part = archive.by_index(index).unwrap();
                let name = part.name().unwrap().into_owned();
                let mut contents = Vec::new();
                part.read_to_end(&mut contents).unwrap();
                (!part.is_dir()).then_some((name, contents))
            })
            .collect()
    }

    #[test_case(&[("xl/workbook.xml", b"<workbook/>")], &[] ; "plain")]
    #[test_case(&[("xl/charts/chart1.xml", b"<c/>"), (DRAWING_PART, b"<xdr:wsDr xmlns:xdr=\"http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing\"><xdr:twoCellAnchor/></xdr:wsDr>")], &["charts", DRAWINGS.feature] ; "chart")]
    #[test_case(&[("xl/vbaProject.bin", b"\0")], &["macros"] ; "macros")]
    #[test_case(&[("xl/pivotTables/p1.xml", b"<p/>"), ("xl/pivotCache/c1.xml", b"<c/>")], &["pivot tables"] ; "pivot_named_once")]
    #[test_case(&[("xl/tables/table1.xml", b"<table/>")], &[TABLES] ; "a_table")]
    #[test_case(&[(SHEET_PART, b"<worksheet><tableParts count=\"1\"/></worksheet>")], &[TABLES] ; "a_sheet_holding_a_table")]
    #[test_case(&[(SHEET_PART, b"<worksheet><autoFilter ref=\"A1:B3\"/></worksheet>")], &["filters"] ; "a_filter")]
    #[test_case(&[(SHEET_PART, b"<worksheet><dataValidations count=\"1\"/></worksheet>")], &[DATA_VALIDATION] ; "validation")]
    #[test_case(&[(SHEET_PART, b"<worksheet><extLst><ext xmlns:x14=\"http://schemas.microsoft.com/office/spreadsheetml/2009/9/main\"><x14:dataValidations count=\"1\"/></ext></extLst></worksheet>")], &[DATA_VALIDATION] ; "validation_in_an_extension")]
    #[test_case(&[(SHEET_PART, b"<x:worksheet xmlns:x=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><x:dataValidations count=\"1\"/></x:worksheet>")], &[DATA_VALIDATION] ; "validation_under_a_prefix")]
    #[test_case(&[(SHEET_PART, b"<worksheet><extLst><ext xmlns:x14=\"http://schemas.microsoft.com/office/spreadsheetml/2009/9/main\"><x14:sparklineGroups/></ext></extLst></worksheet>")], &["sparklines"] ; "sparklines")]
    #[test_case(&[(SHEET_PART, b"<worksheet><sheetProtection sheet=\"1\"/></worksheet>")], &["sheet protection"] ; "a_protected_sheet")]
    #[test_case(&[(SHEET_PART, b"<worksheet><sheetProtection sheet=\"true\" password=\"CC3D\" objects=\"true\"/></worksheet>")], &["sheet protection"] ; "a_sheet_libreoffice_protected")]
    #[test_case(&[(SHEET_PART, b"<worksheet><sheetProtection sheet=\"0\" objects=\"1\" scenarios=\"1\"/></worksheet>")], &[] ; "a_sheet_protection_leaving_the_sheet_unprotected")]
    #[test_case(&[(SHEET_PART, b"<worksheet><sheetProtection selectLockedCells=\"1\"/></worksheet>")], &[] ; "a_sheet_protection_without_its_switch")]
    #[test_case(&[(SHEET_PART, b"<worksheet><protectedRanges><protectedRange sqref=\"A1\"/></protectedRanges></worksheet>")], &["protected ranges"] ; "a_protected_range")]
    #[test_case(&[(SHEET_PART, b"<worksheet><scenarios/></worksheet>")], &["scenarios"] ; "scenarios")]
    #[test_case(&[("xl/richData/rdrichvalue.xml", b"<rvData/>")], &["images in cells and data types"] ; "rich_values")]
    #[test_case(&[("xl/model/item.data", b"\0")], &["a data model"] ; "a_data_model")]
    #[test_case(&[("xl/featurePropertyBag/featurePropertyBag.xml", b"<FeaturePropertyBags/>")], &["checkboxes"] ; "checkboxes")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><workbookProtection lockStructure=\"1\"/></workbook>")], &[WORKBOOK_PROTECTION] ; "a_protected_workbook")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><workbookProtection/></workbook>")], &[] ; "the_workbook_protection_libreoffice_always_writes")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><workbookProtection lockWindows=\"false\" lockStructure=\"true\" workbookPassword=\"CC3D\"/></workbook>")], &[WORKBOOK_PROTECTION] ; "a_workbook_libreoffice_protected")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><workbookProtection lockWindows=\"1\"/></workbook>")], &[WORKBOOK_PROTECTION] ; "locked_windows")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><workbookProtection lockRevision=\"1\"/></workbook>")], &[WORKBOOK_PROTECTION] ; "locked_revisions")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><workbookProtection workbookPassword=\"CC3D\" lockStructure=\"0\"/></workbook>")], &[] ; "a_password_locking_nothing")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><fileSharing readOnlyRecommended=\"1\"/></workbook>")], &["write protection"] ; "write_protection")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><workbookPr date1904=\" true \"/></workbook>")], &["the 1904 date system"] ; "dates_from_1904")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><workbookPr date1904=\"0\"/></workbook>")], &[] ; "dates_from_1900")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><calcPr iterate=\"1\"/></workbook>")], &["iterative calculation"] ; "iterative_calculation")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><sheetProtection sheet=\"1\"/></workbook>")], &[] ; "a_worksheet_element_elsewhere")]
    #[test_case(&[(SHEET_PART, b"<worksheet><sheetPr><tabColor rgb=\"FFFF0000\"/></sheetPr><pageMargins left=\"0.7\"/></worksheet>")], &[] ; "layout_and_look")]
    #[test_case(&[(WORKBOOK_RELATIONSHIPS, relationships(WORKSHEET_RELATIONSHIP, MOVED_SHEET_TARGET).as_bytes()), (MOVED_SHEET_PART, b"<worksheet><autoFilter ref=\"A1:B3\"/></worksheet>")], &["filters"] ; "a_sheet_where_its_relationship_points")]
    #[test_case(&[(MOVED_SHEET_PART, b"<worksheet><autoFilter ref=\"A1:B3\"/></worksheet>")], &[] ; "a_part_no_relationship_points_to")]
    #[test_case(&[(WORKBOOK_RELATIONSHIPS, relationships(MODEL_RELATIONSHIP, MOVED_MODEL_TARGET).as_bytes()), (MOVED_MODEL_PART, b"\0")], &["a data model"] ; "a_data_model_its_relationship_declares")]
    #[test_case(&[(SHEET_RELATIONSHIPS, relationships(TABLE_RELATIONSHIP, MOVED_TABLE_TARGET).as_bytes()), (MOVED_TABLE_PART, b"<table/>")], &[TABLES] ; "a_table_its_relationship_declares")]
    #[test_case(&[(CONTENT_TYPES_PART, content_types(&override_entry(MOVED_MODEL_PART, MODEL_TYPE)).as_bytes()), (MOVED_MODEL_PART, b"\0")], &["a data model"] ; "a_data_model_its_content_type_declares")]
    #[test_case(&[(CONTENT_TYPES_PART, content_types(&default_entry(&MODEL_EXTENSION.to_ascii_uppercase(), MODEL_TYPE)).as_bytes()), (MOVED_MODEL_PART, b"\0")], &["a data model"] ; "a_data_model_its_extension_declares")]
    #[test_case(&[(CONTENT_TYPES_PART, content_types(&override_entry(MOVED_TIMELINE_PART, TIMELINE_TYPE)).as_bytes()), (MOVED_TIMELINE_PART, b"<timelines/>")], &["timelines"] ; "a_content_type_in_another_case")]
    #[test_case(&[(CONTENT_TYPES_PART, content_types(&default_entry(MODEL_EXTENSION, MODEL_TYPE)).as_bytes())], &[] ; "an_extension_no_part_has")]
    #[test_case(&[(CONTENT_TYPES_PART, content_types(&(default_entry(MODEL_EXTENSION, MODEL_TYPE) + &override_entry(MOVED_MODEL_PART, XML_TYPE))).as_bytes()), (MOVED_MODEL_PART, b"\0")], &[] ; "a_part_its_override_gives_another_type")]
    fn inspection_names_what_a_save_would_drop(parts: &[(&str, &[u8])], expected: &[&str]) {
        assert_eq!(inspect(&archive(parts)).unwrap(), expected);
    }

    /// A drawing part counts once it places something on a sheet, however it is found: by its
    /// folder, by the relationship of the sheet drawn on, or by its content type. One the archive
    /// lacks counts, as does one whose markup does not read.
    #[test_case(&[(SHEET_RELATIONSHIPS, relationships(DRAWING_RELATIONSHIP, DRAWING_TARGET).as_bytes()), (DRAWING_PART, EMPTY_DRAWING.as_bytes())], &[] ; "an_empty_drawing_a_sheet_references")]
    #[test_case(&[(SHEET_RELATIONSHIPS, relationships(DRAWING_RELATIONSHIP, DRAWING_TARGET).as_bytes()), (DRAWING_PART, IMAGE_DRAWING.as_bytes())], &[DRAWINGS.feature] ; "an_image_a_sheet_references")]
    #[test_case(&[(SHEET_RELATIONSHIPS, relationships(DRAWING_RELATIONSHIP, MOVED_DRAWING_TARGET).as_bytes()), (MOVED_DRAWING_PART, EMPTY_DRAWING.as_bytes())], &[] ; "an_empty_drawing_only_its_relationship_declares")]
    #[test_case(&[(SHEET_RELATIONSHIPS, relationships(DRAWING_RELATIONSHIP, MOVED_DRAWING_TARGET).as_bytes()), (MOVED_DRAWING_PART, IMAGE_DRAWING.as_bytes())], &[DRAWINGS.feature] ; "an_image_only_its_relationship_declares")]
    #[test_case(&[(CONTENT_TYPES_PART, content_types(&override_entry(MOVED_DRAWING_PART, DRAWING_TYPE)).as_bytes()), (MOVED_DRAWING_PART, EMPTY_DRAWING.as_bytes())], &[] ; "an_empty_drawing_only_its_content_type_declares")]
    #[test_case(&[(CONTENT_TYPES_PART, content_types(&override_entry(MOVED_DRAWING_PART, DRAWING_TYPE)).as_bytes()), (MOVED_DRAWING_PART, IMAGE_DRAWING.as_bytes())], &[DRAWINGS.feature] ; "an_image_only_its_content_type_declares")]
    #[test_case(&[(VML_PART, EMPTY_VML.as_bytes())], &[] ; "vml_without_a_shape")]
    #[test_case(&[(COMMENTS_PART, b"<comments/>"), (VML_PART, NOTE_VML.as_bytes())], &[COMMENTS, DRAWINGS.feature] ; "the_vml_of_a_note")]
    #[test_case(&[(SHEET_RELATIONSHIPS, relationships(DRAWING_RELATIONSHIP, LACKING_DRAWING_TARGET).as_bytes()), (DRAWING_PART, EMPTY_DRAWING.as_bytes())], &[DRAWINGS.feature] ; "a_drawing_the_archive_lacks")]
    #[test_case(&[(DRAWING_PART, b"<xdr:wsDr xmlns:xdr=\"http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing\"><")], &[DRAWINGS.feature] ; "a_drawing_that_does_not_read")]
    #[test_case(&[(DRAWING_PART, b"<xdr:wsDr xmlns:xdr=\"http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing\">")], &[DRAWINGS.feature] ; "a_drawing_cut_short")]
    fn a_drawing_counts_once_it_places_something_on_a_sheet(
        parts: &[(&str, &[u8])],
        expected: &[&str],
    ) {
        assert_eq!(inspect(&archive(parts)).unwrap(), expected);
    }

    /// A save drops every picture, and a sheet shows one only through a drawing, above, or a
    /// relationship of the image type, which counts wherever its image is: here a sheet's
    /// background. An image part nothing names shows on no sheet, nor does the package's
    /// thumbnail, so neither counts, whatever content type gives it.
    #[test_case(&[(CONTENT_TYPES_PART, content_types(&default_entry(PNG_EXTENSION, PNG_TYPE)).as_bytes()), (SHEET_PART, BACKGROUND_SHEET.as_bytes()), (SHEET_RELATIONSHIPS, relationships(IMAGE_RELATIONSHIP, MOVED_IMAGE_TARGET).as_bytes()), (MOVED_IMAGE_PART, PNG)], &[IMAGES] ; "a_background_outside_the_media_folder")]
    #[test_case(&[(CONTENT_TYPES_PART, content_types(&default_entry(PNG_EXTENSION, PNG_TYPE)).as_bytes()), (MOVED_IMAGE_PART, PNG)], &[] ; "an_image_part_nothing_names")]
    #[test_case(&[(CONTENT_TYPES_PART, content_types(&default_entry(JPEG_EXTENSION, JPEG_TYPE)).as_bytes()), (PACKAGE_RELATIONSHIPS, relationships(THUMBNAIL_RELATIONSHIP, THUMBNAIL_PART).as_bytes()), (THUMBNAIL_PART, JPEG)], &[] ; "the_package_thumbnail")]
    fn a_picture_counts_once_a_sheet_shows_it(parts: &[(&str, &[u8])], expected: &[&str]) {
        assert_eq!(inspect(&archive(parts)).unwrap(), expected);
    }

    /// A relationships part or the content types part whose markup does not read, as when it
    /// ends inside a tag or an element, counts as a feature a save drops, beside what it declared
    /// before that, rather than refusing the workbook.
    #[test_case(PACKAGE_RELATIONSHIPS, UNREADABLE_MARKUP, &[UNREADABLE_PARTS] ; "relationships_ending_inside_a_tag")]
    #[test_case(PACKAGE_RELATIONSHIPS, &cut_short(relationships(THUMBNAIL_RELATIONSHIP, THUMBNAIL_PART)), &[UNREADABLE_PARTS] ; "relationships_cut_short")]
    #[test_case(PACKAGE_RELATIONSHIPS, &relationships(UNKNOWN_ENTITY, THUMBNAIL_PART), &[UNREADABLE_PARTS] ; "a_relationship_type_naming_an_unknown_entity")]
    #[test_case(DRAWING_RELATIONSHIPS, &(relationships(IMAGE_RELATIONSHIP, MOVED_IMAGE_TARGET) + "<"), &[IMAGES, UNREADABLE_PARTS] ; "relationships_declaring_an_image_first")]
    #[test_case(DRAWING_RELATIONSHIPS, &cut_short(relationships(IMAGE_RELATIONSHIP, MOVED_IMAGE_TARGET)), &[IMAGES, UNREADABLE_PARTS] ; "relationships_cut_short_after_an_image")]
    #[test_case(SHEET_RELATIONSHIPS, UNREADABLE_MARKUP, &[UNREADABLE_PARTS] ; "the_relationships_of_a_sheet")]
    #[test_case(SHEET_RELATIONSHIPS, CUT_SHORT_MARKUP, &[UNREADABLE_PARTS] ; "the_relationships_of_a_sheet_cut_short")]
    #[test_case(CONTENT_TYPES_PART, UNREADABLE_MARKUP, &[UNREADABLE_PARTS] ; "content_types_ending_inside_a_tag")]
    #[test_case(CONTENT_TYPES_PART, &cut_short(content_types(&override_entry(MOVED_MODEL_PART, MODEL_TYPE))), &[UNREADABLE_PARTS] ; "content_types_cut_short")]
    #[test_case(CONTENT_TYPES_PART, &content_types(&override_entry(MOVED_MODEL_PART, UNKNOWN_ENTITY)), &[UNREADABLE_PARTS] ; "a_content_type_naming_an_unknown_entity")]
    fn a_part_whose_markup_does_not_read_counts_as_a_feature_a_save_drops(
        part: &str,
        markup: &str,
        expected: &[&str],
    ) {
        assert_eq!(
            inspect(&archive(&[(part, markup.as_bytes())])).unwrap(),
            expected
        );
    }

    /// Where a workbook holds a feature.
    #[derive(Clone, Copy, Debug)]
    enum Held {
        /// Markup at the end of its first worksheet.
        Sheet,
        /// Rows at the end of its first worksheet's cells.
        Data,
        /// Markup at the end of its workbook part.
        Book,
        /// A part of its own, named by the marker, in place of any part of that name.
        Part,
    }

    /// What a save does with a feature a workbook holds.
    #[derive(Clone, Copy, Debug)]
    enum Saved {
        Kept,
        /// Left out, and named so nothing saves over the file.
        Named(&'static str),
        /// Left out, though it only lays out or colours the workbook, so the docs name it instead.
        Unnamed,
    }

    /// A workbook IronCalc wrote with one number, holding `markup` where `held` says: in the
    /// part `marker` names when that is a part of its own.
    fn holding(held: Held, markup: &str, marker: &str) -> Vec<u8> {
        let mut book = Book::create(&["Q1".to_owned()]).unwrap();
        book.set(0, 1, 1, &CellInput::Number(1.0)).unwrap();
        book.evaluate().unwrap();
        let mut files = files(&book.save().unwrap());
        for (name, contents) in &mut files {
            let end = match (held, name.as_str()) {
                (Held::Sheet, SHEET_PART) => SHEET_END,
                (Held::Data, SHEET_PART) => SHEET_DATA_END,
                (Held::Book, WORKBOOK_PART) => BOOK_END,
                _ => continue,
            };
            let markup = String::from_utf8_lossy(contents).replace(end, &format!("{markup}{end}"));
            *contents = markup.into_bytes();
        }
        if let Held::Part = held {
            files.retain(|(name, _)| name != marker);
            files.push((marker.to_owned(), markup.as_bytes().to_vec()));
        }
        packed(&files)
    }

    /// What IronCalc saves once it loaded `xlsx`.
    fn round_trip(xlsx: &[u8]) -> Vec<u8> {
        let workbook = load_from_xlsx_bytes(xlsx, NAME, LOCALE, TIMEZONE).unwrap();
        let mut model = Model::from_workbook(workbook, LOCALE).unwrap();
        model.evaluate();
        save_xlsx_to_writer(&model, Cursor::new(Vec::new()))
            .unwrap()
            .into_inner()
    }

    /// Settles which features a save drops by having IronCalc load and save a workbook holding
    /// each: what it writes back is never named, what it drops is named unless it is only look.
    /// `marker` is what the saved workbook holds when the feature survived: the element or
    /// attribute, or the part.
    #[test_case(Held::Sheet, "<mergeCells count=\"1\"><mergeCell ref=\"A1:B1\"/></mergeCells>", "mergeCell", Saved::Kept ; "merged_cells")]
    #[test_case(Held::Sheet, "<hyperlinks><hyperlink ref=\"A1\" location=\"Q1!B2\"/></hyperlinks>", "<hyperlink ", Saved::Kept ; "links")]
    #[test_case(Held::Sheet, "<conditionalFormatting sqref=\"A1\"><cfRule type=\"expression\" priority=\"1\"><formula>A1&gt;0</formula></cfRule></conditionalFormatting>", "conditionalFormatting", Saved::Kept ; "conditional_formats")]
    #[test_case(Held::Sheet, "<tableParts count=\"1\"><tablePart r:id=\"rId9\"/></tableParts>", "tablePart", Saved::Named(TABLES) ; "tables_in_a_sheet")]
    #[test_case(Held::Part, "<table/>", "xl/tables/table1.xml", Saved::Named(TABLES) ; "tables")]
    #[test_case(Held::Sheet, "<autoFilter ref=\"A1:A2\"/>", "autoFilter", Saved::Named("filters") ; "filters")]
    #[test_case(Held::Sheet, "<dataValidations count=\"1\"><dataValidation type=\"whole\" sqref=\"B1\"><formula1>1</formula1></dataValidation></dataValidations>", "dataValidation", Saved::Named(DATA_VALIDATION) ; "data_validation")]
    #[test_case(Held::Sheet, &format!("<extLst><ext uri=\"{{CCE6A557-97BC-4b89-ADB6-D9C93CAAB3DF}}\" {EXTENSIONS}><x14:dataValidations count=\"1\"><x14:dataValidation type=\"list\"><x14:formula1><xm:f>Q1!$A$1:$A$2</xm:f></x14:formula1><xm:sqref>B1</xm:sqref></x14:dataValidation></x14:dataValidations></ext></extLst>"), "dataValidation", Saved::Named(DATA_VALIDATION) ; "data_validation_listing_another_range")]
    #[test_case(Held::Sheet, &format!("<extLst><ext uri=\"{{05C60535-1F16-4fd2-B633-F4F36F0B64E0}}\" {EXTENSIONS}><x14:sparklineGroups><x14:sparklineGroup><x14:sparklines><x14:sparkline><xm:f>Q1!A1:A2</xm:f><xm:sqref>B1</xm:sqref></x14:sparkline></x14:sparklines></x14:sparklineGroup></x14:sparklineGroups></ext></extLst>"), "sparkline", Saved::Named("sparklines") ; "sparklines")]
    #[test_case(Held::Sheet, "<sheetProtection sheet=\"1\" objects=\"1\" scenarios=\"1\"/>", "sheetProtection", Saved::Named("sheet protection") ; "sheet_protection")]
    #[test_case(Held::Sheet, "<protectedRanges><protectedRange name=\"Inputs\" sqref=\"A1\"/></protectedRanges>", "protectedRange", Saved::Named("protected ranges") ; "protected_ranges")]
    #[test_case(Held::Sheet, "<scenarios><scenario name=\"High\" count=\"1\"><inputCells r=\"A1\" val=\"5\"/></scenario></scenarios>", "scenario", Saved::Named("scenarios") ; "scenarios")]
    #[test_case(Held::Part, "<rvData/>", "xl/richData/rdrichvalue.xml", Saved::Named("images in cells and data types") ; "rich_values")]
    #[test_case(Held::Part, "", "xl/model/item.data", Saved::Named("a data model") ; "a_data_model")]
    #[test_case(Held::Part, "<FeaturePropertyBags/>", "xl/featurePropertyBag/featurePropertyBag.xml", Saved::Named("checkboxes") ; "checkboxes")]
    #[test_case(Held::Book, "<workbookProtection lockStructure=\"1\"/>", "workbookProtection", Saved::Named("workbook protection") ; "workbook_protection")]
    #[test_case(Held::Book, "<fileSharing readOnlyRecommended=\"1\"/>", "fileSharing", Saved::Named("write protection") ; "write_protection")]
    #[test_case(Held::Book, "<workbookPr date1904=\"1\"/>", "date1904", Saved::Named("the 1904 date system") ; "dates_from_1904")]
    #[test_case(Held::Book, "<calcPr iterate=\"1\"/>", "iterate", Saved::Named("iterative calculation") ; "iterative_calculation")]
    #[test_case(Held::Sheet, "<sheetPr><tabColor rgb=\"FFFF0000\"/></sheetPr>", "tabColor", Saved::Unnamed ; "tab_colours")]
    #[test_case(Held::Sheet, "<sheetViews><sheetView zoomScale=\"150\" workbookViewId=\"0\"/></sheetViews>", "zoomScale", Saved::Unnamed ; "zoom")]
    #[test_case(Held::Sheet, "<cols><col min=\"2\" max=\"3\" width=\"9\" customWidth=\"1\" outlineLevel=\"1\"/></cols>", "outlineLevel", Saved::Unnamed ; "outline_grouping")]
    #[test_case(Held::Sheet, "<printOptions gridLines=\"1\"/>", "printOptions", Saved::Unnamed ; "print_options")]
    #[test_case(Held::Sheet, "<pageMargins left=\"0.5\" right=\"0.5\" top=\"0.5\" bottom=\"0.5\" header=\"0.3\" footer=\"0.3\"/>", "pageMargins", Saved::Unnamed ; "page_margins")]
    #[test_case(Held::Sheet, "<pageSetup orientation=\"landscape\"/>", "pageSetup", Saved::Unnamed ; "page_setup")]
    #[test_case(Held::Sheet, "<headerFooter><oddHeader>Budget</oddHeader></headerFooter>", "headerFooter", Saved::Unnamed ; "headers_and_footers")]
    #[test_case(Held::Sheet, "<rowBreaks count=\"1\" manualBreakCount=\"1\"><brk id=\"10\" max=\"16383\" man=\"1\"/></rowBreaks>", "rowBreaks", Saved::Unnamed ; "row_breaks")]
    #[test_case(Held::Sheet, "<colBreaks count=\"1\" manualBreakCount=\"1\"><brk id=\"2\" max=\"1048575\" man=\"1\"/></colBreaks>", "colBreaks", Saved::Unnamed ; "column_breaks")]
    fn a_feature_a_save_drops_is_named_unless_it_is_only_look(
        held: Held,
        markup: &str,
        marker: &str,
        saved: Saved,
    ) {
        let xlsx = holding(held, markup, marker);
        let written = files(&round_trip(&xlsx)).iter().any(|(name, contents)| {
            name == marker || String::from_utf8_lossy(contents).contains(marker)
        });
        let named = inspect(&xlsx).unwrap();
        match saved {
            Saved::Kept => assert!(written && named.is_empty(), "{named:?}"),
            Saved::Named(feature) => assert!(!written && named == [feature], "{named:?}"),
            Saved::Unnamed => assert!(!written && named.is_empty(), "{named:?}"),
        }
    }

    /// A workbook opens past a relationships part or the content types part whose markup does
    /// not read, which keeps a save from going over the file, unless IronCalc reads that part to
    /// load the workbook.
    #[test_case(PACKAGE_RELATIONSHIPS, UNREADABLE_MARKUP, true ; "the_package_relationships")]
    #[test_case(CONTENT_TYPES_PART, UNREADABLE_MARKUP, true ; "the_content_types")]
    #[test_case(DRAWING_RELATIONSHIPS, UNREADABLE_MARKUP, true ; "the_relationships_of_a_drawing")]
    #[test_case(WORKBOOK_RELATIONSHIPS, UNREADABLE_MARKUP, false ; "the_workbook_relationships")]
    #[test_case(SHEET_RELATIONSHIPS, UNREADABLE_MARKUP, false ; "the_relationships_of_a_sheet")]
    #[test_case(PACKAGE_RELATIONSHIPS, CUT_SHORT_MARKUP, true ; "the_package_relationships_cut_short")]
    #[test_case(CONTENT_TYPES_PART, CUT_SHORT_MARKUP, true ; "the_content_types_cut_short")]
    #[test_case(DRAWING_RELATIONSHIPS, CUT_SHORT_MARKUP, true ; "the_relationships_of_a_drawing_cut_short")]
    #[test_case(WORKBOOK_RELATIONSHIPS, CUT_SHORT_MARKUP, false ; "the_workbook_relationships_cut_short")]
    #[test_case(SHEET_RELATIONSHIPS, CUT_SHORT_MARKUP, false ; "the_relationships_of_a_sheet_cut_short")]
    fn a_workbook_opens_past_a_part_that_does_not_read_unless_ironcalc_reads_it(
        part: &str,
        markup: &str,
        opens: bool,
    ) {
        let xlsx = holding(Held::Part, markup, part);
        assert_eq!(
            load_from_xlsx_bytes(&xlsx, NAME, LOCALE, TIMEZONE).is_ok(),
            opens
        );
        let opened = Book::load(&xlsx).ok().map(|book| book.dropped().to_vec());
        assert_eq!(opened, opens.then_some(vec![UNREADABLE_PARTS]));
    }

    /// A worksheet holding `cells`.
    fn sheet_with(cells: &str) -> Vec<u8> {
        archive(&[(SHEET_PART, worksheet(cells).as_bytes())])
    }

    /// The markup of a worksheet holding `cells`.
    fn worksheet(cells: &str) -> String {
        format!("<worksheet><sheetData><row r=\"1\">{cells}</row></sheetData></worksheet>")
    }

    #[test_case(&EMPTY_CELL.repeat(MAX_CELLS), Ok(Vec::new()) ; "at_the_bound")]
    #[test_case(&EMPTY_CELL.repeat(MAX_CELLS + 1), Err(SheetError::TooManyCells) ; "past_the_bound")]
    #[test_case("<c r=\"A1\"><f t=\"array\" ref=\"A1:XFD1048576\">1</f></c>", Err(SheetError::TooManyCells) ; "an_array_formula_spilling_past_the_bound")]
    #[test_case(&format!("<c r=\"A1\"><f t=\"array\" ref=\"A1:A{MAX_CELLS}\">1</f></c>{}", EMPTY_CELL.repeat(MAX_CELLS - 1)), Ok(Vec::new()) ; "an_array_formula_over_cells_the_file_holds")]
    fn inspection_counts_the_cells_ironcalc_would_make(
        cells: &str,
        expected: Result<Vec<&str>, SheetError>,
    ) {
        assert_eq!(inspect(&sheet_with(cells)), expected);
    }

    /// A workbook whose sheets name the relationships `sheets`, of `relationships`, each an id
    /// and a target, with [`SHEET_PART`] holding more than half the cells the bound lets in.
    fn sheets_loading(sheets: &[&str], relationships: &[(&str, &str)]) -> Vec<u8> {
        let sheets: String = sheets
            .iter()
            .enumerate()
            .map(|(index, id)| {
                format!("<sheet name=\"S{index}\" sheetId=\"{index}\" r:id=\"{id}\"/>")
            })
            .collect();
        let book = format!(
            "<workbook xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><sheets>{sheets}</sheets></workbook>"
        );
        let relationships: String = relationships
            .iter()
            .map(|(id, target)| {
                format!("<Relationship Id=\"{id}\" Type=\"{WORKSHEET_RELATIONSHIP}\" Target=\"{target}\"/>")
            })
            .collect();
        let relationships = format!("<Relationships>{relationships}</Relationships>");
        let cells = worksheet(&EMPTY_CELL.repeat(MAX_CELLS / 2 + 1));
        archive(&[
            (WORKBOOK_PART, book.as_bytes()),
            (WORKBOOK_RELATIONSHIPS, relationships.as_bytes()),
            (SHEET_PART, cells.as_bytes()),
        ])
    }

    /// IronCalc reads a sheet's part once for each sheet that names it, so sheets sharing one
    /// would make more cells than the archive's bounds counted.
    #[test_case(&["rId1", "rId2"], &[("rId1", "worksheets/sheet1.xml"), ("rId2", "/xl/worksheets/sheet1.xml")], Err(unreadable(SHEET_PART, &SHARED_SHEET_PART)) ; "two_relationships_with_one_target")]
    #[test_case(&["rId1", "rId1"], &[("rId1", "worksheets/sheet1.xml")], Err(unreadable(SHEET_PART, &SHARED_SHEET_PART)) ; "one_relationship_named_twice")]
    #[test_case(&["rId1", "rId2"], &[("rId1", "worksheets/sheet1.xml"), ("rId2", "worksheets/sheet2.xml")], Ok(Vec::new()) ; "parts_of_their_own")]
    fn sheets_read_from_one_part_are_refused(
        sheets: &[&str],
        relationships: &[(&str, &str)],
        expected: Result<Vec<&str>, SheetError>,
    ) {
        assert_eq!(inspect(&sheets_loading(sheets, relationships)), expected);
    }

    /// A formula one character past the limit.
    fn too_long() -> String {
        format!("1{}", "+1".repeat(MAX_FORMULA_CHARS / 2))
    }

    /// IronCalc reads `foo:val` as `val` where no element declares `foo`, the first of the two in
    /// document order, so a threshold's formula would escape the check under such a prefix.
    #[test_case("<cfvo type=\"formula\" foo:val=\"{formula}\"/>" ; "its_value")]
    #[test_case("<cfvo foo:type=\"formula\" val=\"{formula}\"/>" ; "its_type")]
    #[test_case("<cfvo type=\"formula\" foo:val=\"{formula}\" val=\"1\"/>" ; "its_value_before_the_plain_one")]
    fn an_undeclared_prefix_refuses_the_workbook(threshold: &str) {
        let threshold = threshold.replace("{formula}", &too_long());
        let sheet = format!(
            "<worksheet><conditionalFormatting sqref=\"A1\"><cfRule type=\"colorScale\" priority=\"1\"><colorScale>{threshold}<cfvo type=\"max\"/><color rgb=\"FFFF0000\"/><color rgb=\"FF00FF00\"/></colorScale></cfRule></conditionalFormatting></worksheet>"
        );
        assert_eq!(
            inspect(&archive(&[(SHEET_PART, sheet.as_bytes())])),
            Err(unreadable(
                SHEET_PART,
                &NamespaceError::UnknownPrefix(UNDECLARED.into())
            ))
        );
    }

    /// The workbook's relationships name the part IronCalc loads a sheet from, here outside
    /// `xl/worksheets/` and holding a formula past the limit, in a way only IronCalc reads.
    #[test_case(&format!("<Relationships><Relationship foo:Id=\"rId1\" Type=\"{WORKSHEET_RELATIONSHIP}\" Target=\"{MOVED_SHEET_TARGET}\"/></Relationships>"), NamespaceError::UnknownPrefix(UNDECLARED.into()).to_string() ; "by_an_id_under_an_undeclared_prefix")]
    #[test_case(&format!("<Relationships><Relationship Id=\"rId1\" Type=\"{WORKSHEET_RELATIONSHIP}\" Target=\"{MOVED_SHEET_TARGET}\"/></Relationships><Relationships><Relationship Id=\"rId1\" Type=\"{WORKSHEET_RELATIONSHIP}\" Target=\"worksheets/sheet1.xml\"/></Relationships>"), MarkupError::SecondRoot(RELATIONSHIPS_ROOT.into()).to_string() ; "by_an_id_a_second_root_remaps")]
    fn workbook_relationships_ironcalc_reads_otherwise_are_refused(
        relationships: &str,
        refusal: String,
    ) {
        let sheet = worksheet(&format!("<c r=\"B3\"><f>{}</f></c>", too_long()));
        let xlsx = archive(&[
            (WORKBOOK_RELATIONSHIPS, relationships.as_bytes()),
            (MOVED_SHEET_PART, sheet.as_bytes()),
            (SHEET_PART, worksheet(EMPTY_CELL).as_bytes()),
        ]);
        assert_eq!(
            inspect(&xlsx),
            Err(unreadable(WORKBOOK_RELATIONSHIPS, &refusal))
        );
    }

    /// A part past the bound refuses the workbook whether or not the inspection reads its
    /// markup, which here, cut at the bound, does not read.
    #[test_case("xl/sharedStrings.xml" ; "a_part_only_counted")]
    #[test_case(PACKAGE_RELATIONSHIPS ; "relationships")]
    #[test_case(CONTENT_TYPES_PART ; "the_content_types")]
    fn a_part_that_unpacks_past_the_bound_is_refused(part: &str) {
        let mut markup = vec![0u8; usize::try_from(MAX_UNPACKED_BYTES).unwrap() + 1];
        markup[0] = b'<';
        let bomb = archive(&[(part, &markup)]);
        assert!((bomb.len() as u64) < MAX_FILE_BYTES);
        assert_eq!(inspect(&bomb), Err(SheetError::Unpacked));
    }

    #[test]
    fn a_file_past_the_bound_is_refused() {
        let bytes = vec![0u8; usize::try_from(MAX_FILE_BYTES).unwrap() + 1];
        assert!(matches!(inspect(&bytes), Err(SheetError::TooLarge { .. })));
    }

    #[test]
    fn bytes_that_are_no_archive_are_refused() {
        assert!(matches!(inspect(b"not a zip"), Err(SheetError::Archive(_))));
    }
}
