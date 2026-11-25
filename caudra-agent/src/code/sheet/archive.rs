//! What an `.xlsx` archive holds before IronCalc reads it: every part unpacked once under a byte
//! bound, the features IronCalc would drop on save, and formulas within Excel's limits.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt::Display;
use std::io::{self, BufReader, Cursor, Read};

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use zip::ZipArchive;

use super::address::Address;
use super::{MAX_CELLS, MAX_FILE_BYTES, MAX_PARTS, MAX_UNPACKED_BYTES, SheetError, formula};

const TABLES: &str = "tables";
const DATA_VALIDATION: &str = "data validation";
/// Parts whose feature IronCalc does not write back, by path prefix.
const DROPPED_PARTS: &[(&str, &str)] = &[
    ("xl/charts/", "charts"),
    ("xl/chartsheets/", "chart sheets"),
    ("xl/drawings/", "drawings and images"),
    ("xl/media/", "images"),
    ("xl/pivotTables/", "pivot tables"),
    ("xl/pivotCache/", "pivot tables"),
    ("xl/vbaProject.bin", "macros"),
    ("xl/externalLinks/", "external links"),
    ("xl/comments", "comments"),
    ("xl/threadedComments/", "comments"),
    ("xl/slicers/", "slicers"),
    ("xl/slicerCaches/", "slicers"),
    ("xl/timelines/", "timelines"),
    ("xl/ctrlProps/", "form controls"),
    ("xl/activeX/", "ActiveX controls"),
    ("xl/embeddings/", "embedded objects"),
    ("xl/queryTables/", "queries"),
    ("xl/connections.xml", "data connections"),
    ("xl/tables/", TABLES),
    ("xl/richData/", "images in cells and data types"),
    ("xl/model/", "a data model"),
    ("xl/featurePropertyBag/", "checkboxes"),
];
const WORKSHEET_PREFIX: &str = "xl/worksheets/";
/// The part that holds the workbook's defined names.
const WORKBOOK_PART: &str = "xl/workbook.xml";
/// The part that names the parts IronCalc loads the worksheets from.
const WORKBOOK_RELATIONSHIPS: &str = "xl/_rels/workbook.xml.rels";
const RELATIONSHIP: &str = "Relationship";
const RELATIONSHIP_TYPE: &str = "Type";
const RELATIONSHIP_TARGET: &str = "Target";
/// The end of the type of a relationship IronCalc loads a worksheet from.
const WORKSHEET_TYPE: &str = "worksheet";
/// Where a relationship's target is found unless it starts at the archive's root.
const TARGET_BASE: &str = "xl/";
const ROOT: char = '/';
/// Elements of a worksheet whose feature IronCalc does not write back, by local name under any
/// namespace prefix, so an extension's form such as `x14:dataValidations` counts too.
const DROPPED_SHEET_ELEMENTS: &[(&str, &str)] = &[
    ("tableParts", TABLES),
    ("autoFilter", "filters"),
    ("dataValidations", DATA_VALIDATION),
    ("sparklineGroups", "sparklines"),
    ("sheetProtection", "sheet protection"),
    ("protectedRanges", "protected ranges"),
    ("scenarios", "scenarios"),
];
/// Elements of the workbook part whose feature IronCalc does not write back.
const DROPPED_BOOK_ELEMENTS: &[(&str, &str)] = &[
    ("workbookProtection", "workbook protection"),
    ("fileSharing", "write protection"),
];
/// Settings of the workbook part that IronCalc neither reads nor writes back, by element and
/// attribute: once set, each changes what the cells compute or show.
const DROPPED_BOOK_SETTINGS: &[(&str, &str, &str)] = &[
    ("workbookPr", "date1904", "the 1904 date system"),
    ("calcPr", "iterate", "iterative calculation"),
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
/// each once, in the order first met. A formula of a worksheet or a defined name past Excel's
/// limits refuses the workbook, as do worksheets holding more than [`MAX_CELLS`] cells, before
/// IronCalc makes any of them. Runs in the engine's process only: another asks
/// [`Engine::inspect`](super::engine::Engine::inspect).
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
    let mut dropped = Vec::new();
    let mut unpacked = 0u64;
    let mut cells = 0u64;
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
        let worksheet = name.starts_with(WORKSHEET_PREFIX) || worksheets.contains(&name);
        let size = match worksheet || name == WORKBOOK_PART {
            true => {
                let mut markup = Vec::new();
                limited.read_to_end(&mut markup)?;
                formula::check_part(&name, &markup, |element| {
                    if worksheet {
                        cells = cells.saturating_add(cells_of(element));
                    }
                    note_element(&mut dropped, element, worksheet);
                })?;
                if cells > MAX_CELLS as u64 {
                    return Err(SheetError::TooManyCells);
                }
                markup.len() as u64
            }
            false => io::copy(&mut limited, &mut io::sink())?,
        };
        unpacked += size;
        if unpacked > MAX_UNPACKED_BYTES {
            return Err(SheetError::Unpacked);
        }
        for (prefix, feature) in DROPPED_PARTS {
            if name.starts_with(prefix) {
                note(&mut dropped, feature);
            }
        }
    }
    Ok(dropped)
}

/// The parts IronCalc loads worksheets from: the target of each worksheet relationship of the
/// workbook, from the archive's root when it starts with `/` and from `xl/` otherwise.
fn worksheet_parts(archive: &mut ZipArchive<Cursor<&[u8]>>) -> Result<HashSet<String>, SheetError> {
    let Ok(part) = archive.by_name(WORKBOOK_RELATIONSHIPS) else {
        return Ok(HashSet::new());
    };
    let unreadable =
        |error: &dyn Display| SheetError::Archive(format!("{WORKBOOK_RELATIONSHIPS}: {error}"));
    let mut reader = Reader::from_reader(BufReader::new(part.take(MAX_UNPACKED_BYTES)));
    let mut buffer = Vec::new();
    let mut parts = HashSet::new();
    loop {
        buffer.clear();
        let element = match reader
            .read_event_into(&mut buffer)
            .map_err(|error| unreadable(&error))?
        {
            Event::Eof => return Ok(parts),
            Event::Start(element) | Event::Empty(element) => element,
            _ => continue,
        };
        if element.local_name().as_ref() != RELATIONSHIP {
            continue;
        }
        let attribute = |key| -> Result<Option<Cow<str>>, SheetError> {
            element
                .try_get_attribute(key)
                .map_err(|error| unreadable(&error))?
                .map(|value| {
                    value
                        .normalized_value(XmlVersion::Implicit1_0)
                        .map_err(|error| unreadable(&error))
                })
                .transpose()
        };
        if !attribute(RELATIONSHIP_TYPE)?.is_some_and(|kind| kind.ends_with(WORKSHEET_TYPE)) {
            continue;
        }
        if let Some(target) = attribute(RELATIONSHIP_TARGET)? {
            parts.insert(match target.strip_prefix(ROOT) {
                Some(path) => path.to_owned(),
                None => format!("{TARGET_BASE}{target}"),
            });
        }
    }
}

/// The cells IronCalc makes or marks for a worksheet's `element`: one for a cell, and for an
/// array formula, each cell its range spills into.
fn cells_of(element: &BytesStart) -> u64 {
    let value = |key| {
        let attribute = element.try_get_attribute(key).ok().flatten()?;
        attribute
            .normalized_value(XmlVersion::Implicit1_0)
            .ok()
            .map(Cow::into_owned)
    };
    match element.local_name().as_ref() {
        CELL => 1,
        FORMULA if value(FORMULA_KIND).as_deref() == Some(ARRAY_FORMULA) => value(SPILL_RANGE)
            .and_then(|range| Address::parse(&range).ok()?.rect)
            .map_or(0, |rect| rect.cells()),
        _ => 0,
    }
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
    let elements = match worksheet {
        true => DROPPED_SHEET_ELEMENTS,
        false => DROPPED_BOOK_ELEMENTS,
    };
    if let Some((_, feature)) = elements.iter().find(|(name, _)| *name == local) {
        note(dropped, feature);
    }
    for (_, setting, feature) in DROPPED_BOOK_SETTINGS
        .iter()
        .filter(|(owner, _, _)| !worksheet && *owner == local)
    {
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
    use crate::code::sheet::formula::MAX_FORMULA_NESTING;

    const SHEET_PART: &str = "xl/worksheets/sheet1.xml";
    const SHEET_END: &str = "</worksheet>";
    const EMPTY_CELL: &str = "<c r=\"A1\"/>";
    const SHEET_DATA_END: &str = "</sheetData>";
    const WORKSHEET_RELATIONSHIP: &str =
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet";
    /// Where a worksheet outside `xl/worksheets/` is, as its relationship names it and as a part.
    const MOVED_SHEET_TARGET: &str = "data/q1.xml";
    const MOVED_SHEET_PART: &str = "xl/data/q1.xml";
    const BOOK_END: &str = "</workbook>";
    /// The namespaces of Excel's extensions to a worksheet.
    const EXTENSIONS: &str = "xmlns:x14=\"http://schemas.microsoft.com/office/spreadsheetml/2009/9/main\" xmlns:xm=\"http://schemas.microsoft.com/office/excel/2006/main\"";
    const NAME: &str = "workbook";
    const LOCALE: &str = "en";
    const TIMEZONE: &str = "UTC";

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

    /// The workbook's relationships, naming one worksheet at `target`.
    fn relationships(target: &str) -> String {
        format!(
            "<Relationships><Relationship Id=\"rId1\" Type=\"{WORKSHEET_RELATIONSHIP}\" Target=\"{target}\"/></Relationships>"
        )
    }

    #[test_case(MOVED_SHEET_TARGET, MOVED_SHEET_PART ; "from_xl")]
    #[test_case("/data/q1.xml", "data/q1.xml" ; "from_the_root")]
    fn a_formula_is_checked_where_its_sheet_relationship_points(target: &str, part: &str) {
        let sheet = format!(
            "<worksheet><sheetData><row r=\"3\"><c r=\"B3\"><f>{}1</f></c></row></sheetData></worksheet>",
            "(".repeat(MAX_FORMULA_NESTING + 1)
        );
        let xlsx = archive(&[
            (WORKBOOK_RELATIONSHIPS, relationships(target).as_bytes()),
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
    #[test_case(&[("xl/charts/chart1.xml", b"<c/>"), ("xl/drawings/drawing1.xml", b"<d/>")], &["charts", "drawings and images"] ; "chart")]
    #[test_case(&[("xl/vbaProject.bin", b"\0")], &["macros"] ; "macros")]
    #[test_case(&[("xl/pivotTables/p1.xml", b"<p/>"), ("xl/pivotCache/c1.xml", b"<c/>")], &["pivot tables"] ; "pivot_named_once")]
    #[test_case(&[("xl/tables/table1.xml", b"<table/>")], &[TABLES] ; "a_table")]
    #[test_case(&[(SHEET_PART, b"<worksheet><tableParts count=\"1\"/></worksheet>")], &[TABLES] ; "a_sheet_holding_a_table")]
    #[test_case(&[(SHEET_PART, b"<worksheet><autoFilter ref=\"A1:B3\"/></worksheet>")], &["filters"] ; "a_filter")]
    #[test_case(&[(SHEET_PART, b"<worksheet><dataValidations count=\"1\"/></worksheet>")], &[DATA_VALIDATION] ; "validation")]
    #[test_case(&[(SHEET_PART, b"<worksheet><extLst><ext><x14:dataValidations count=\"1\"/></ext></extLst></worksheet>")], &[DATA_VALIDATION] ; "validation_in_an_extension")]
    #[test_case(&[(SHEET_PART, b"<x:worksheet><x:dataValidations count=\"1\"/></x:worksheet>")], &[DATA_VALIDATION] ; "validation_under_a_prefix")]
    #[test_case(&[(SHEET_PART, b"<worksheet><extLst><ext><x14:sparklineGroups/></ext></extLst></worksheet>")], &["sparklines"] ; "sparklines")]
    #[test_case(&[(SHEET_PART, b"<worksheet><sheetProtection sheet=\"1\"/></worksheet>")], &["sheet protection"] ; "a_protected_sheet")]
    #[test_case(&[(SHEET_PART, b"<worksheet><protectedRanges><protectedRange sqref=\"A1\"/></protectedRanges></worksheet>")], &["protected ranges"] ; "a_protected_range")]
    #[test_case(&[(SHEET_PART, b"<worksheet><scenarios/></worksheet>")], &["scenarios"] ; "scenarios")]
    #[test_case(&[("xl/richData/rdrichvalue.xml", b"<rvData/>")], &["images in cells and data types"] ; "rich_values")]
    #[test_case(&[("xl/model/item.data", b"\0")], &["a data model"] ; "a_data_model")]
    #[test_case(&[("xl/featurePropertyBag/featurePropertyBag.xml", b"<FeaturePropertyBags/>")], &["checkboxes"] ; "checkboxes")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><workbookProtection lockStructure=\"1\"/></workbook>")], &["workbook protection"] ; "a_protected_workbook")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><fileSharing readOnlyRecommended=\"1\"/></workbook>")], &["write protection"] ; "write_protection")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><workbookPr date1904=\" true \"/></workbook>")], &["the 1904 date system"] ; "dates_from_1904")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><workbookPr date1904=\"0\"/></workbook>")], &[] ; "dates_from_1900")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><calcPr iterate=\"1\"/></workbook>")], &["iterative calculation"] ; "iterative_calculation")]
    #[test_case(&[(WORKBOOK_PART, b"<workbook><sheetProtection sheet=\"1\"/></workbook>")], &[] ; "a_worksheet_element_elsewhere")]
    #[test_case(&[(SHEET_PART, b"<worksheet><sheetPr><tabColor rgb=\"FFFF0000\"/></sheetPr><pageMargins left=\"0.7\"/></worksheet>")], &[] ; "layout_and_look")]
    #[test_case(&[(WORKBOOK_RELATIONSHIPS, relationships(MOVED_SHEET_TARGET).as_bytes()), (MOVED_SHEET_PART, b"<worksheet><autoFilter ref=\"A1:B3\"/></worksheet>")], &["filters"] ; "a_sheet_where_its_relationship_points")]
    #[test_case(&[(MOVED_SHEET_PART, b"<worksheet><autoFilter ref=\"A1:B3\"/></worksheet>")], &[] ; "a_part_no_relationship_points_to")]
    fn inspection_names_what_a_save_would_drop(parts: &[(&str, &[u8])], expected: &[&str]) {
        assert_eq!(inspect(&archive(parts)).unwrap(), expected);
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
        /// A part of its own, named by the marker.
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
            files.push((marker.to_owned(), markup.as_bytes().to_vec()));
        }
        let parts: Vec<(&str, &[u8])> = files
            .iter()
            .map(|(name, contents)| (name.as_str(), contents.as_slice()))
            .collect();
        archive(&parts)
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

    /// A worksheet holding `cells`.
    fn sheet_with(cells: &str) -> Vec<u8> {
        archive(&[(
            SHEET_PART,
            format!("<worksheet><sheetData><row r=\"1\">{cells}</row></sheetData></worksheet>")
                .as_bytes(),
        )])
    }

    #[test_case(&EMPTY_CELL.repeat(MAX_CELLS), Ok(Vec::new()) ; "at_the_bound")]
    #[test_case(&EMPTY_CELL.repeat(MAX_CELLS + 1), Err(SheetError::TooManyCells) ; "past_the_bound")]
    #[test_case("<c r=\"A1\"><f t=\"array\" ref=\"A1:XFD1048576\">1</f></c>", Err(SheetError::TooManyCells) ; "an_array_formula_spilling_past_the_bound")]
    fn inspection_counts_the_cells_ironcalc_would_make(
        cells: &str,
        expected: Result<Vec<&str>, SheetError>,
    ) {
        assert_eq!(inspect(&sheet_with(cells)), expected);
    }

    #[test]
    fn a_part_that_unpacks_past_the_bound_is_refused() {
        let zeros = vec![0u8; usize::try_from(MAX_UNPACKED_BYTES).unwrap() + 1];
        let bomb = archive(&[("xl/sharedStrings.xml", &zeros)]);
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
