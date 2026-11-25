//! What an `.xlsx` archive holds before IronCalc reads it: every part unpacked once under a byte
//! bound, the features IronCalc would drop on save, and formulas within Excel's limits.

use std::io::{self, Cursor, Read};

use zip::ZipArchive;

use super::{MAX_FILE_BYTES, MAX_PARTS, MAX_UNPACKED_BYTES, SheetError, formula};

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
];
const WORKSHEET_PREFIX: &str = "xl/worksheets/";
/// The part that holds the workbook's defined names.
const WORKBOOK_PART: &str = "xl/workbook.xml";
/// Markup inside a worksheet whose feature IronCalc does not write back.
const DROPPED_MARKUP: &[(&[u8], &str)] = &[(b"<dataValidations", "data validation")];

/// Unpacks every part of `bytes` under the bounds and names the features a save would drop,
/// each once, in the order first met. A formula of a worksheet or a defined name past Excel's
/// limits refuses the workbook.
pub fn inspect(bytes: &[u8]) -> Result<Vec<&'static str>, SheetError> {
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
    let mut dropped = Vec::new();
    let mut unpacked = 0u64;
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
        let worksheet = name.starts_with(WORKSHEET_PREFIX);
        let size = match worksheet || name == WORKBOOK_PART {
            true => {
                let mut markup = Vec::new();
                limited.read_to_end(&mut markup)?;
                formula::check_part(&name, &markup)?;
                for (marker, feature) in DROPPED_MARKUP.iter().filter(|_| worksheet) {
                    if contains(&markup, marker) {
                        note(&mut dropped, feature);
                    }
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

fn note(dropped: &mut Vec<&'static str>, feature: &'static str) {
    if !dropped.contains(&feature) {
        dropped.push(feature);
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::Write;

    use test_case::test_case;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;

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

    #[test_case(&[("xl/workbook.xml", b"<workbook/>")], &[] ; "plain")]
    #[test_case(&[("xl/charts/chart1.xml", b"<c/>"), ("xl/drawings/drawing1.xml", b"<d/>")], &["charts", "drawings and images"] ; "chart")]
    #[test_case(&[("xl/vbaProject.bin", b"\0")], &["macros"] ; "macros")]
    #[test_case(&[("xl/pivotTables/p1.xml", b"<p/>"), ("xl/pivotCache/c1.xml", b"<c/>")], &["pivot tables"] ; "pivot_named_once")]
    #[test_case(&[("xl/worksheets/sheet1.xml", b"<worksheet><dataValidations count=\"1\"/></worksheet>")], &["data validation"] ; "validation")]
    fn inspection_names_what_a_save_would_drop(parts: &[(&str, &[u8])], expected: &[&str]) {
        assert_eq!(inspect(&archive(parts)).unwrap(), expected);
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
