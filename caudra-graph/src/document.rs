//! A whole `.cgraph` file: the lenient reader, the bounds, and the canonical writer.

use std::collections::{HashMap, HashSet};
use std::str;

use crate::error::{DuplicateId, LimitError, LineError, ParseError, Reason, Warning};
use crate::json;
use crate::record::{Kind, Record, normalise_top_level, record_order};
use crate::temporal::{TimelineCache, TimelineIndex};
use crate::value::{Fields, Value};

pub const FORMAT_VERSION: i64 = 0;
pub const SIZE_WARNING_BYTES: usize = 10_000_000;
pub const SIZE_CAP_BYTES: usize = 20_000_000;
pub const MAX_RECORDS: usize = 200_000;
/// A reader stops collecting line errors after this many.
pub const MAX_LINE_ERRORS: usize = 100;
const MANIFEST_KEY: &str = "cgraph";
const MANIFEST_ID: &str = "id";
pub(crate) const MANIFEST_SET_FIELDS: [&str; 1] = ["blocking"];
const BOM: &[u8] = b"\xEF\xBB\xBF";
const ESTIMATED_LINE_BYTES: usize = 256;

/// `Normal` refuses `conflict` records, so nothing downstream sees an unresolved merge.
/// `Inspect` accepts them, for listing and resolving conflicts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Inspect,
}

/// The first line of a file. `cgraph` is implied: it is always [`FORMAT_VERSION`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Manifest {
    fields: Fields,
}

impl Manifest {
    pub fn new(mut fields: Fields) -> Result<Self, Reason> {
        if fields.contains_key(MANIFEST_KEY) {
            return Err(Reason::ReservedField(MANIFEST_KEY.to_owned()));
        }
        fields.values_mut().try_for_each(Value::normalise)?;
        normalise_top_level(&mut fields, |field| MANIFEST_SET_FIELDS.contains(&field));
        Ok(Self { fields })
    }

    pub fn fields(&self) -> &Fields {
        &self.fields
    }

    pub fn field(&self, name: &str) -> Option<&Value> {
        self.fields.get(name)
    }

    pub fn id(&self) -> Option<&str> {
        self.field(MANIFEST_ID).and_then(Value::as_str)
    }

    fn from_line(mut fields: Fields) -> Result<Self, Reason> {
        match fields.remove(MANIFEST_KEY) {
            Some(Value::Int(FORMAT_VERSION)) => Self::new(fields),
            Some(Value::Int(version)) => Err(Reason::UnsupportedVersion(version)),
            _ => Err(Reason::NotManifest),
        }
    }

    fn write(&self, out: &mut String) {
        out.push_str("{\"");
        out.push_str(MANIFEST_KEY);
        out.push_str("\":");
        json::write_value(out, &Value::Int(FORMAT_VERSION));
        json::write_fields(out, &self.fields, true);
        out.push('}');
    }
}

/// A graph document: its manifest and its records in file order, every id unique.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Document {
    manifest: Manifest,
    records: Vec<Record>,
    timeline: TimelineCache,
}

/// A document and what the reader noticed without refusing it.
#[derive(Clone, Debug, PartialEq)]
pub struct Parsed {
    pub document: Document,
    pub warnings: Vec<Warning>,
}

impl Document {
    pub fn new(manifest: Manifest, mut records: Vec<Record>) -> Result<Self, DuplicateId> {
        let mut seen = HashSet::with_capacity(records.len());
        if let Some(duplicate) = records.iter().find(|record| !seen.insert(record.id())) {
            return Err(DuplicateId(duplicate.id().to_owned()));
        }
        records.sort_by(record_order);
        Ok(Self {
            manifest,
            records,
            timeline: TimelineCache::default(),
        })
    }

    /// This document's manifest with no records.
    pub fn emptied(&self) -> Self {
        Self {
            manifest: self.manifest.clone(),
            records: Vec::new(),
            timeline: TimelineCache::default(),
        }
    }

    /// Reads a file in [`Mode::Normal`].
    pub fn parse(bytes: &[u8]) -> Result<Parsed, ParseError> {
        Self::parse_with(bytes, Mode::Normal)
    }

    /// Lenient in layout (a BOM, CRLF, blank lines, no final line feed, any record or key order,
    /// any number or escape spelling), strict in content. Reports up to [`MAX_LINE_ERRORS`]
    /// line errors at once.
    pub fn parse_with(bytes: &[u8], mode: Mode) -> Result<Parsed, ParseError> {
        let warnings = check_limits(bytes.len(), 0)?.into_iter().collect();
        let bytes = bytes.strip_prefix(BOM).unwrap_or(bytes);
        let text = str::from_utf8(bytes).map_err(|error| utf8_error(bytes, error.valid_up_to()))?;
        let mut lines = text
            .split('\n')
            .enumerate()
            .map(|(index, line)| (index + 1, line.strip_suffix('\r').unwrap_or(line)))
            .filter(|(_, line)| !line.trim_ascii().is_empty());
        let Some((manifest_line, manifest_text)) = lines.next() else {
            return Err(line_errors(1, 1, None, Reason::MissingManifest));
        };
        let body: Vec<(usize, &str)> = lines.collect();
        check_limits(bytes.len(), body.len())?;

        let manifest = object_line(manifest_text)
            .and_then(|fields| Manifest::from_line(fields).map_err(|reason| (1, reason)))
            .map_err(|(column, reason)| line_errors(manifest_line, column, None, reason))?;

        let mut errors = Vec::new();
        let mut records = Vec::with_capacity(body.len());
        for (line, text) in body {
            if errors.len() >= MAX_LINE_ERRORS {
                break;
            }
            match record_line(text, mode) {
                Ok(record) => records.push((line, record)),
                Err((column, id, reason)) => errors.push(LineError {
                    line,
                    column,
                    id,
                    reason,
                }),
            }
        }
        let mut first_lines = HashMap::with_capacity(records.len());
        for (line, record) in &records {
            if let Some(&first_line) = first_lines.get(record.id()) {
                errors.push(LineError {
                    line: *line,
                    column: 1,
                    id: Some(record.id().to_owned()),
                    reason: Reason::DuplicateId { first_line },
                });
            } else {
                first_lines.insert(record.id(), *line);
            }
        }
        if !errors.is_empty() {
            errors.sort_by_key(|error| error.line);
            errors.truncate(MAX_LINE_ERRORS);
            return Err(ParseError::Lines(errors));
        }
        let mut records: Vec<Record> = records.into_iter().map(|(_, record)| record).collect();
        records.sort_by(record_order);
        Ok(Parsed {
            document: Self {
                manifest,
                records,
                timeline: TimelineCache::default(),
            },
            warnings,
        })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Records in file order: by kind, then by id in byte order.
    pub fn records(&self) -> &[Record] {
        &self.records
    }

    /// The indexes [`crate::Timeline`] reads, built on first use and kept with this document.
    pub(crate) fn timeline_index(&self) -> &TimelineIndex {
        self.timeline.get(self)
    }

    /// The records of one kind, in id order.
    pub fn records_of(&self, kind: &Kind) -> &[Record] {
        let start = self.records.partition_point(|record| record.kind() < kind);
        let end = self.records.partition_point(|record| record.kind() <= kind);
        &self.records[start..end]
    }

    /// The canonical file: LF line endings, a final LF, manifest first, records in file order,
    /// keys in byte order after `kind` and `id`.
    pub fn to_canonical(&self) -> Vec<u8> {
        let mut out = String::with_capacity((self.records.len() + 1) * ESTIMATED_LINE_BYTES);
        self.manifest.write(&mut out);
        out.push('\n');
        for record in &self.records {
            record.write(&mut out);
            out.push('\n');
        }
        out.into_bytes()
    }
}

/// Checks a file of `bytes` bytes holding `records` records against the v1 bounds. Writers
/// call it on the canonical bytes before they write.
pub fn check_limits(bytes: usize, records: usize) -> Result<Option<Warning>, LimitError> {
    if bytes > SIZE_CAP_BYTES {
        return Err(LimitError::TooLarge { bytes });
    }
    if records > MAX_RECORDS {
        return Err(LimitError::TooManyRecords { records });
    }
    Ok((bytes > SIZE_WARNING_BYTES).then_some(Warning::LargeFile { bytes }))
}

fn line_errors(line: usize, column: usize, id: Option<String>, reason: Reason) -> ParseError {
    ParseError::Lines(vec![LineError {
        line,
        column,
        id,
        reason,
    }])
}

fn utf8_error(bytes: &[u8], valid_up_to: usize) -> ParseError {
    let before = &bytes[..valid_up_to];
    let line_start = before
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |newline| newline + 1);
    let line = before.iter().filter(|byte| **byte == b'\n').count() + 1;
    let column = before[line_start..]
        .iter()
        .filter(|byte| **byte & 0xC0 != 0x80)
        .count()
        + 1;
    line_errors(line, column, None, Reason::NotUtf8)
}

fn object_line(text: &str) -> Result<Fields, (usize, Reason)> {
    match json::parse(text) {
        Ok(Value::Object(fields)) => Ok(fields),
        Ok(_) => Err((1, Reason::NotAnObject)),
        Err(error) => Err((error.column, error.reason)),
    }
}

fn record_line(text: &str, mode: Mode) -> Result<Record, (usize, Option<String>, Reason)> {
    let fields = object_line(text).map_err(|(column, reason)| (column, None, reason))?;
    let record = Record::from_line(fields).map_err(|(id, reason)| (1, id, reason))?;
    if mode == Mode::Normal && *record.kind() == Kind::Conflict {
        return Err((1, Some(record.id().to_owned()), Reason::UnresolvedConflict));
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::value::Datatype;

    const CANONICAL: &str = concat!(
        "{\"cgraph\":0,\"blocking\":[\"evidence\",\"unsourced\"],\"id\":\"g\",\"presets\":[],\"title\":\"Demo\"}\n",
        "{\"kind\":\"type\",\"id\":\"t:local/Lib\",\"label\":\"Library\"}\n",
        "{\"kind\":\"link_type\",\"id\":\"lt:local/depends_on\",\"from\":[\"t:local/Lib\"],\"label\":\"depends on\"}\n",
        "{\"kind\":\"object\",\"id\":\"o_a\",\"label\":\"serde\",\"props\":{\"p:local/released\":{\"@type\":\"date\",\"@value\":\"2017-04-20\"}},\"types\":[\"t:local/Lib\"]}\n",
        "{\"kind\":\"object\",\"id\":\"o_b\",\"label\":\"serde_json\",\"tags\":[],\"types\":[\"t:local/Lib\"]}\n",
        "{\"kind\":\"link\",\"id\":\"l_a\",\"from\":\"o_b\",\"to\":\"o_a\",\"type\":\"lt:local/depends_on\"}\n",
        "{\"kind\":\"review\",\"id\":\"r_a\",\"status\":\"accepted\",\"target\":\"l_a\"}\n",
        "{\"kind\":\"note\",\"id\":\"n_a\",\"targets\":[\"o_a\"]}\n",
        "{\"kind\":\"widget\",\"id\":\"w_1\",\"size\":1.5}\n",
    );

    fn canonical(bytes: &[u8]) -> String {
        let parsed = Document::parse(bytes).unwrap();
        String::from_utf8(parsed.document.to_canonical()).unwrap()
    }

    fn errors(bytes: &[u8], mode: Mode) -> Vec<LineError> {
        match Document::parse_with(bytes, mode) {
            Err(ParseError::Lines(errors)) => errors,
            other => panic!("expected line errors, got {other:?}"),
        }
    }

    fn error(line: usize, column: usize, id: Option<&str>, reason: Reason) -> LineError {
        LineError {
            line,
            column,
            id: id.map(str::to_owned),
            reason,
        }
    }

    #[test_case(include_bytes!("../tests/fixtures/research-eu-ai-act.cgraph") ; "research fixture")]
    #[test_case(include_bytes!("../presets/blank-0.1.0.cgraph") ; "blank preset")]
    #[test_case(include_bytes!("../tests/fixtures/research-0.1.0.cgraph") ; "research preset 0.1.0")]
    #[test_case(include_bytes!("../tests/fixtures/museum.cgraph") ; "museum fixture")]
    #[test_case(include_bytes!("../presets/research-0.2.0.cgraph") ; "research preset 0.2.0")]
    #[test_case(include_bytes!("../presets/software-0.1.0.cgraph") ; "software preset")]
    #[test_case(CANONICAL.as_bytes() ; "every kind and an unknown kind")]
    fn canonical_files_round_trip_byte_identical(bytes: &[u8]) {
        let parsed = Document::parse(bytes).unwrap();
        assert_eq!(parsed.document.to_canonical(), bytes);
        assert_eq!(parsed.warnings, []);
    }

    #[test]
    fn lenient_input_is_written_canonically() {
        let messy = concat!(
            "\u{feff}{\"title\":\"Demo\",\"presets\":[],\"id\":\"g\",\"blocking\":[\"unsourced\",\"evidence\",\"unsourced\"],\"cgraph\":0}\r\n",
            "{\"kind\":\"widget\",\"size\":1.50,\"id\":\"w_1\"}\r\n",
            "\n",
            "  \t\r\n",
            "{\"kind\":\"note\",\"id\":\"n_a\",\"targets\":[\"o_a\",\"o_a\"]}\n",
            "{\"id\":\"l_a\",\"kind\":\"link\",\"type\":\"lt:local/depends_on\",\"from\":\"o_b\",\"to\":\"o_a\",\"status\":null}\n",
            "{\"kind\":\"review\",\"id\":\"r_a\",\"target\":\"l_a\",\"status\":\"accepted\"}\n",
            "{ \"kind\" : \"object\", \"id\" : \"o_b\", \"label\":\"serde\\u005fjson\",\"types\":[\"t:local/Lib\",\"t:local/Lib\"],\"aliases\":[],\"tags\":[]}\n",
            "{\"kind\":\"object\",\"id\":\"o_a\",\"label\":\"serde\",\"types\":[\"t:local/Lib\"],\"props\":{\"p:local/released\":{\"@value\":\"2017-04-20\",\"@type\":\"date\"}}}\n",
            "{\"kind\":\"link_type\",\"id\":\"lt:local/depends_on\",\"label\":\"depends on\",\"from\":[\"t:local/Lib\"],\"to\":[]}\n",
            "{\"kind\":\"type\",\"id\":\"t:local/Lib\",\"label\":\"Library\"}",
        );
        assert_eq!(canonical(messy.as_bytes()), CANONICAL);
    }

    #[test]
    fn errors_carry_lines_columns_and_ids() {
        let text = concat!(
            "{\"cgraph\":0}\n",
            "{\"kind\":\"object\",\"id\":\"o_a\"}\n",
            "{\"kind\":\"note\",\"id\":\"o_a\"}\n",
            "{\"kind\":\"object\"}\n",
            "{\"kind\":\"object\",\"id\":\"o_b\",\"Label\":1}\n",
            "{\"kind\":\"object\",\"id\":\"o_c\",\"label\":\"\\é\"}\n",
            "[1]\n",
        );
        assert_eq!(
            errors(text.as_bytes(), Mode::Normal),
            [
                error(3, 1, Some("o_a"), Reason::DuplicateId { first_line: 2 }),
                error(4, 1, None, Reason::MissingId),
                error(5, 1, Some("o_b"), Reason::InvalidFieldName("Label".into())),
                error(6, 38, None, Reason::InvalidEscape),
                error(7, 1, None, Reason::NotAnObject),
            ]
        );
    }

    #[test]
    fn duplicate_ids_across_kinds_are_refused() {
        let text = "{\"cgraph\":0}\n{\"kind\":\"type\",\"id\":\"x\"}\n{\"kind\":\"widget\",\"id\":\"x\"}\n";
        assert_eq!(
            errors(text.as_bytes(), Mode::Normal),
            [error(
                3,
                1,
                Some("x"),
                Reason::DuplicateId { first_line: 2 }
            )]
        );
    }

    #[test]
    fn conflicts_load_only_in_inspect_mode() {
        let conflicted = "{\"cgraph\":0}\n{\"kind\":\"conflict\",\"id\":\"!o_1\",\"record\":\"o_1\"}\n{\"kind\":\"object\",\"id\":\"o_1\"}\n";
        assert_eq!(
            errors(conflicted.as_bytes(), Mode::Normal),
            [error(2, 1, Some("!o_1"), Reason::UnresolvedConflict)]
        );
        let parsed = Document::parse_with(conflicted.as_bytes(), Mode::Inspect).unwrap();
        assert_eq!(parsed.document.records()[0].kind(), &Kind::Conflict);
        let reserved = "{\"cgraph\":0}\n{\"kind\":\"object\",\"id\":\"!o_1\"}\n";
        assert_eq!(
            errors(reserved.as_bytes(), Mode::Inspect),
            [error(2, 1, Some("!o_1"), Reason::ReservedIdPrefix)]
        );
    }

    #[test_case(b"", error(1, 1, None, Reason::MissingManifest) ; "empty file")]
    #[test_case(b"\n \r\n", error(1, 1, None, Reason::MissingManifest) ; "blank file")]
    #[test_case(b"\n{\"kind\":\"object\",\"id\":\"o_1\"}\n", error(2, 1, None, Reason::NotManifest) ; "record first")]
    #[test_case(b"{\"cgraph\":\"0\"}\n", error(1, 1, None, Reason::NotManifest) ; "string version")]
    #[test_case(b"{\"cgraph\":1}\n", error(1, 1, None, Reason::UnsupportedVersion(1)) ; "future version")]
    #[test_case(b"{\"cgraph\":0,\"cgraph\":0}\n", error(1, 13, None, Reason::DuplicateKey("cgraph".into())) ; "duplicate manifest key")]
    #[test_case(b"{\"cgraph\":0,\"when\":{\"@type\":\"date\",\"@value\":\"x\"}}\n", error(1, 1, None, Reason::InvalidLiteral { datatype: Datatype::Date, value: "x".into() }) ; "manifest literal validated")]
    #[test_case(b"{\"cgraph\":0}\n{\"kind\":\"note\",\"id\":\"n\xff\"}\n", error(2, 23, None, Reason::NotUtf8) ; "invalid utf8")]
    fn bad_files_are_refused(bytes: &[u8], expected: LineError) {
        assert_eq!(errors(bytes, Mode::Normal), [expected]);
    }

    #[test]
    fn line_errors_are_bounded() {
        let text = format!("{{\"cgraph\":0}}\n{}", "x\n".repeat(MAX_LINE_ERRORS * 2));
        assert_eq!(errors(text.as_bytes(), Mode::Normal).len(), MAX_LINE_ERRORS);
    }

    #[test_case(SIZE_WARNING_BYTES, 0, Ok(None) ; "at the warning size")]
    #[test_case(SIZE_WARNING_BYTES + 1, 0, Ok(Some(Warning::LargeFile { bytes: SIZE_WARNING_BYTES + 1 })) ; "over the warning size")]
    #[test_case(SIZE_CAP_BYTES + 1, 0, Err(LimitError::TooLarge { bytes: SIZE_CAP_BYTES + 1 }) ; "over the size cap")]
    #[test_case(0, MAX_RECORDS, Ok(None) ; "at the record cap")]
    #[test_case(0, MAX_RECORDS + 1, Err(LimitError::TooManyRecords { records: MAX_RECORDS + 1 }) ; "over the record cap")]
    fn limits(bytes: usize, records: usize, expected: Result<Option<Warning>, LimitError>) {
        assert_eq!(check_limits(bytes, records), expected);
    }

    #[test]
    fn oversized_files_are_refused_before_parsing() {
        let bytes = vec![b'x'; SIZE_CAP_BYTES + 1];
        assert_eq!(
            Document::parse(&bytes),
            Err(ParseError::Limit(LimitError::TooLarge {
                bytes: SIZE_CAP_BYTES + 1
            }))
        );
        let text = format!("{{\"cgraph\":0}}\n{}", "x\n".repeat(MAX_RECORDS + 1));
        assert_eq!(
            Document::parse(text.as_bytes()),
            Err(ParseError::Limit(LimitError::TooManyRecords {
                records: MAX_RECORDS + 1
            }))
        );
    }

    #[test]
    fn new_sorts_records_and_refuses_duplicate_ids() {
        let record = |kind, id: &str| Record::new(kind, id, Fields::new()).unwrap();
        let manifest = Manifest::new(Fields::new()).unwrap();
        let document = Document::new(
            manifest.clone(),
            vec![record(Kind::Note, "n_1"), record(Kind::Type, "t_1")],
        )
        .unwrap();
        let ids: Vec<&str> = document.records().iter().map(Record::id).collect();
        assert_eq!(ids, ["t_1", "n_1"]);
        assert_eq!(
            Document::new(
                manifest,
                vec![record(Kind::Note, "x"), record(Kind::Object, "x")]
            ),
            Err(DuplicateId("x".into()))
        );
    }

    #[test]
    fn manifest_refuses_the_version_key() {
        let fields = Fields::from([(MANIFEST_KEY.to_owned(), Value::Int(FORMAT_VERSION))]);
        assert_eq!(
            Manifest::new(fields),
            Err(Reason::ReservedField(MANIFEST_KEY.into()))
        );
    }
}
