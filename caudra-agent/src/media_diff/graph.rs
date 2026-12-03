//! Two versions of a graph document compared record by record, by the semantic diff
//! (`adr/graph-documents.md` §6): records pair by id, a new id is an addition and never a rename,
//! and each side's labels and link endpoints come from that side's own document.

use caudra_graph::{Diff, Document};

use super::{GraphCounts, summary};

/// The document `bytes` hold, or why they hold none.
pub(super) fn parsed(bytes: &[u8]) -> Result<Document, String> {
    Document::parse(bytes)
        .map(|parsed| parsed.document)
        .map_err(|error| error.to_string())
}

/// What changed from `old` to `new`, as a summary's text and counts. A side the file is absent
/// from has the other side's manifest and no records, so only records count as added or removed.
pub fn summary(old: Option<&Document>, new: Option<&Document>) -> (String, GraphCounts) {
    let absent = new
        .or(old)
        .map_or_else(Document::default, Document::emptied);
    summary::graph(&Diff::new(old.unwrap_or(&absent), new.unwrap_or(&absent)))
}

/// How many records and manifest fields changed from `old` to `new`.
pub fn counts(old: &Document, new: &Document) -> GraphCounts {
    summary::graph_counts(&Diff::new(old, new))
}
