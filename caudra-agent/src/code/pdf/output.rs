//! What a `pdf` call reports: the structured output a card, the web's live view and a session
//! replay read, kept serde-stable because sessions store it.
//!
//! `ToolOutput::Pdf` carries one [`PdfOutput`]. Its JSON is
//! `{ action, path, other?, pages, changed_pages?, written?, media?, shown?, previews?,
//! changed_ratio?, text }`: `path` is the PDF read, and for a diff the first one, with `other` the
//! second. `pages` counts the pages the call read, rendered or compared, and `changed_pages` the
//! pairs a diff found changed. `written` names the image files `images` wrote and `media` their
//! versions in the media store, in the same order. `shown` names the pages a render drew, and
//! `previews` holds their images, kept in the media store, which the model sees after the call's
//! result. `changed_ratio` is a diff's share of the area that changed.

use caudra_providers::ImageSource;
use caudra_storage::media::StoredMedia;
use serde::{Deserialize, Serialize};

use crate::code::typst::output::{PAGE_NOUN, counted};

pub(crate) const IMAGE_NOUN: (&str, &str) = ("image", "images");
const PERCENT: f64 = 100.0;
/// The smallest share [`share`] writes as a number; a smaller one that is not zero reads as
/// under it.
const SMALLEST_SHOWN_SHARE: f64 = 0.001;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PdfAction {
    Info,
    Text,
    Render,
    Images,
    Diff,
}

impl PdfAction {
    pub const ALL: [Self; 5] = [
        Self::Info,
        Self::Text,
        Self::Render,
        Self::Images,
        Self::Diff,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Text => "text",
            Self::Render => "render",
            Self::Images => "images",
            Self::Diff => "diff",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.name() == name)
    }

    /// Whether the call writes files.
    pub fn writes(self) -> bool {
        self == Self::Images
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PdfOutput {
    pub action: PdfAction,
    /// The canonical path of the PDF read, the first one of a diff.
    pub path: String,
    /// The canonical path of a diff's second PDF.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other: Option<String>,
    pub pages: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_pages: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub written: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media: Vec<StoredMedia>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shown: Vec<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previews: Vec<ImageSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_ratio: Option<f64>,
    /// What the model read.
    pub text: String,
}

impl PdfOutput {
    /// What a card's header says: the pages read or drawn, the images written, or how much of a
    /// diff changed. A diff changed when it found changed pages, however small their share, or,
    /// as sessions from before it counted them tell, when its share is above zero.
    pub fn annotation(&self) -> String {
        let changed = match self.changed_pages {
            Some(pages) => pages > 0,
            None => self.changed_ratio.is_some_and(|ratio| ratio > 0.0),
        };
        match self.action {
            PdfAction::Images => counted(self.written.len(), IMAGE_NOUN),
            PdfAction::Diff if changed => {
                format!("{} changed", share(self.changed_ratio.unwrap_or_default()))
            }
            PdfAction::Diff => "no change".to_owned(),
            _ => counted(self.pages, PAGE_NOUN),
        }
    }
}

/// `ratio`, a share from 0 to 1, as a percentage, with a share too small to write as one tenth
/// of a percent written as under it.
pub(crate) fn share(ratio: f64) -> String {
    match ratio > 0.0 && ratio < SMALLEST_SHOWN_SHARE {
        true => format!("under {:.1}%", SMALLEST_SHOWN_SHARE * PERCENT),
        false => format!("{:.1}%", ratio * PERCENT),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;

    const HASH: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    fn output(fields: Value) -> PdfOutput {
        let mut wire =
            json!({"action": "info", "path": "/project/report.pdf", "pages": 6, "text": ""});
        wire.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        serde_json::from_value(wire).unwrap()
    }

    #[test]
    fn an_output_keeps_its_wire_shape() {
        let wire = json!({
            "action": "render",
            "path": "/project/report.pdf",
            "pages": 2,
            "shown": [1, 2],
            "previews": [{"type": "media", "media_type": "image/png", "sha256": HASH, "bytes": 5, "width": 2, "height": 1}],
            "text": "Showing pages 1, 2 of report.pdf",
        });
        let output: PdfOutput = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&output).unwrap(), wire);
    }

    #[test_case(json!({}), "6 pages" ; "pages_read")]
    #[test_case(json!({"action": "images", "pages": 0, "written": ["/p/a.png", "/p/b.jpg"]}), "2 images" ; "images_written")]
    #[test_case(json!({"action": "diff", "other": "/p/b.pdf", "changed_ratio": 0.125}), "12.5% changed" ; "a_diff_that_changed")]
    #[test_case(json!({"action": "diff", "other": "/p/b.pdf", "changed_ratio": 0.0}), "no change" ; "a_diff_without_change")]
    #[test_case(json!({"action": "diff", "other": "/p/b.pdf", "changed_pages": 1, "changed_ratio": 0.0002}), "under 0.1% changed" ; "a_diff_with_a_small_change")]
    #[test_case(json!({"action": "diff", "other": "/p/b.pdf", "changed_pages": 1, "changed_ratio": 0.0}), "0.0% changed" ; "a_diff_whose_only_change_is_its_words")]
    #[test_case(json!({"action": "diff", "other": "/p/b.pdf", "changed_pages": 0, "changed_ratio": 0.0}), "no change" ; "a_diff_that_found_no_changed_page")]
    fn a_card_header_counts_what_the_call_did(fields: Value, annotation: &str) {
        assert_eq!(output(fields).annotation(), annotation);
    }

    #[test_case(PdfAction::Info, false ; "info")]
    #[test_case(PdfAction::Text, false ; "text")]
    #[test_case(PdfAction::Render, false ; "render")]
    #[test_case(PdfAction::Images, true ; "images")]
    #[test_case(PdfAction::Diff, false ; "diff")]
    fn only_images_writes(action: PdfAction, writes: bool) {
        assert_eq!(action.writes(), writes);
        assert_eq!(PdfAction::parse(action.name()), Some(action));
    }
}
