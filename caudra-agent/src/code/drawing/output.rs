//! What a `drawing` call reports: the structured output a card, the web's live view and a session
//! replay read, kept serde-stable because sessions store it.
//!
//! `ToolOutput::Drawing` carries one [`DrawingOutput`]. Its JSON is
//! `{ action, path, media: { sha256, bytes }, before_media?, added?, updated?, removed?, more?, camera?, text }`:
//! `media.sha256` is the drawing version the call left or read, and the media store holds those
//! bytes. `added`, `updated` and `removed` name elements by id in drawing order, at most
//! [`MAX_LISTED_IDS`] of them together, and `more` counts the rest. `camera` is the
//! `{ x, y, width, height }` a `cameraUpdate` asked to show, which the file never holds.

use caudra_storage::media::StoredMedia;
use serde::{Deserialize, Serialize};

use super::describe::capped;
use super::edit::{Camera, Change};

/// The most element ids one output lists; `more` counts the rest.
pub const MAX_LISTED_IDS: usize = 200;
const UNCHANGED: &str = "unchanged";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DrawingAction {
    Create,
    Read,
    Add,
    Update,
    Delete,
    Slides,
}

impl DrawingAction {
    pub const ALL: [Self; 6] = [
        Self::Create,
        Self::Read,
        Self::Add,
        Self::Update,
        Self::Delete,
        Self::Slides,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Read => "read",
            Self::Add => "add",
            Self::Update => "update",
            Self::Delete => "delete",
            Self::Slides => "slides",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.name() == name)
    }

    /// Whether the call changes the drawing file.
    pub fn writes(self) -> bool {
        !matches!(self, Self::Read | Self::Slides)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DrawingOutput {
    pub action: DrawingAction,
    /// The drawing's canonical path.
    pub path: String,
    /// The version the call left or read, stored in the media store.
    pub media: StoredMedia,
    /// The version an edit that changed the file started from, stored in the media store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_media: Option<StoredMedia>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updated: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
    /// Ids the call touched beyond those listed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<Camera>,
    /// What the model read.
    pub text: String,
}

impl DrawingOutput {
    /// What a call that left or read `media` at `path` reports of `change`.
    pub fn of(
        action: DrawingAction,
        path: String,
        media: StoredMedia,
        change: &Change,
        text: String,
    ) -> Self {
        let mut room = MAX_LISTED_IDS;
        let mut listed = |ids: &[String]| -> Vec<String> {
            let kept: Vec<String> = ids.iter().take(room).map(|id| capped(id)).collect();
            room -= kept.len();
            kept
        };
        let (added, updated, removed) = (
            listed(&change.added),
            listed(&change.updated),
            listed(&change.removed),
        );
        let touched = change.added.len() + change.updated.len() + change.removed.len();
        Self {
            action,
            path,
            media,
            before_media: None,
            more: touched - (added.len() + updated.len() + removed.len()),
            added,
            updated,
            removed,
            camera: change.camera.clone(),
            text,
        }
    }

    /// What a card's header says after an edit: how many elements it touched. A read has none.
    pub fn annotation(&self) -> Option<String> {
        if !self.action.writes() {
            return None;
        }
        let mut counts = tally(self.added.len(), self.updated.len(), self.removed.len());
        if self.more > 0 {
            counts.push(format!("{} more", self.more));
        }
        Some(match counts.is_empty() {
            true => UNCHANGED.to_owned(),
            false => counts.join(", "),
        })
    }
}

/// Each count that is not zero, with what happened to those elements, such as `2 added`.
pub fn tally(added: usize, updated: usize, removed: usize) -> Vec<String> {
    [(added, "added"), (updated, "updated"), (removed, "removed")]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, verb)| format!("{count} {verb}"))
        .collect()
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

#[cfg(test)]
mod tests {
    use caudra_storage::media::MediaHash;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;

    const HASH: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    #[test_case(DrawingAction::Add, true ; "add")]
    #[test_case(DrawingAction::Read, false ; "read")]
    #[test_case(DrawingAction::Slides, false ; "slides")]
    fn only_reads_leave_the_file_alone(action: DrawingAction, writes: bool) {
        assert_eq!(action.writes(), writes);
        assert_eq!(DrawingAction::parse(action.name()), Some(action));
    }

    #[test]
    fn an_output_keeps_its_wire_shape() {
        let wire = json!({
            "action": "add",
            "path": "/project/flow.excalidraw",
            "media": {"sha256": HASH, "bytes": 5},
            "before_media": {"sha256": HASH, "bytes": 4},
            "added": ["a", "a-label"],
            "updated": ["b"],
            "camera": {"x": 0.0, "y": 0.0, "width": 800.0, "height": 600.0},
            "text": "Saved flow.excalidraw",
        });
        let output: DrawingOutput = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(output.more, 0);
        assert_eq!(serde_json::to_value(&output).unwrap(), wire);
    }

    #[test_case(DrawingAction::Add, json!({"added": ["a", "a-label"], "removed": ["b"]}), Some("2 added, 1 removed") ; "an_edit")]
    #[test_case(DrawingAction::Delete, json!({"removed": ["b"], "more": 3}), Some("1 removed, 3 more") ; "past_the_bound")]
    #[test_case(DrawingAction::Update, json!({}), Some(UNCHANGED) ; "a_no_op")]
    #[test_case(DrawingAction::Read, json!({}), None ; "a_read")]
    fn a_card_header_counts_what_an_edit_touched(
        action: DrawingAction,
        lists: Value,
        annotation: Option<&str>,
    ) {
        let mut wire = json!({
            "action": action,
            "path": "/project/flow.excalidraw",
            "media": {"sha256": HASH, "bytes": 5},
            "text": "",
        });
        wire.as_object_mut()
            .unwrap()
            .extend(lists.as_object().unwrap().clone());
        let output: DrawingOutput = serde_json::from_value(wire).unwrap();
        assert_eq!(output.annotation().as_deref(), annotation);
    }

    #[test]
    fn an_output_lists_at_most_its_bound_of_ids() {
        let ids = |prefix: &str| -> Vec<String> {
            (0..MAX_LISTED_IDS)
                .map(|index| format!("{prefix}{index}"))
                .collect()
        };
        let change = Change {
            added: ids("a"),
            removed: ids("r"),
            ..Change::default()
        };
        let media = StoredMedia {
            sha256: MediaHash::of(b"drawing"),
            bytes: 7,
            width: None,
            height: None,
        };
        let output = DrawingOutput::of(
            DrawingAction::Add,
            String::new(),
            media,
            &change,
            String::new(),
        );
        assert_eq!(output.added, change.added);
        assert_eq!(output.removed, Vec::<String>::new());
        assert_eq!(output.more, MAX_LISTED_IDS);
    }
}
