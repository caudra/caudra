//! The sessions `/attach` can open, grouped under the node that runs each, as the hubs this
//! process links to list them.

use caudra_agent::native::{WireDirectory, WireDirectorySession};
use caudra_grab::grab_scope;
use caudra_terminal_host::status::{BlockKind, PaneState};
use crossterm::event::{KeyEvent, MouseEvent};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};

use crate::SessionAddress;
use crate::components::Overlay;
use crate::components::list_picker::{ListPicker, PickerAction, PickerItem};
use crate::components::tooltip::Tip;
use crate::repaint::Cadence;

const TITLE: &str = " Attach a session ";
const MAX_VISIBLE: u16 = 15;
const NOTHING_TO_ATTACH: &str = "No sessions to attach to";
const UNTITLED: &str = "Untitled session";

pub enum AttachPickerAction {
    Consumed,
    Select(SessionAddress),
    Closed,
    Copy(String),
}

struct AttachRow {
    address: SessionAddress,
    node: String,
    title: String,
    state: Option<&'static str>,
    search: String,
}

impl PickerItem for AttachRow {
    fn label(&self) -> &str {
        &self.title
    }

    fn search_text(&self) -> &str {
        &self.search
    }

    fn detail(&self) -> Option<&str> {
        self.state
    }

    fn section(&self) -> Option<&str> {
        Some(&self.node)
    }
}

/// What a session does, in words, `None` where its node does not say.
pub(crate) fn state_words(state: Option<PaneState>) -> Option<&'static str> {
    Some(match state? {
        PaneState::Idle => "Ready",
        PaneState::Working => "Working",
        PaneState::Blocked(None) => "Waiting for input",
        PaneState::Blocked(Some(BlockKind::Permission)) => "Waiting for permission",
        PaneState::Blocked(Some(BlockKind::Question)) => "Waiting for an answer",
        PaneState::Blocked(Some(BlockKind::Auth)) => "Needs sign-in",
        PaneState::Blocked(Some(BlockKind::Plan)) => "Plan ready",
        PaneState::Blocked(Some(BlockKind::Secret)) => "Waiting for a secret",
        PaneState::Blocked(Some(BlockKind::Provider)) => "Model provider not answering",
        PaneState::Done => "Done",
        PaneState::Error => "Failed",
    })
}

/// A session's title, or [`UNTITLED`] while its store saved none.
pub(crate) fn title_or_untitled(session: &WireDirectorySession) -> &str {
    match session.title.as_str() {
        "" => UNTITLED,
        title => title,
    }
}

pub struct AttachPicker {
    picker: ListPicker<AttachRow>,
}

impl AttachPicker {
    pub fn new() -> Self {
        let mut picker = ListPicker::new().with_max_visible(MAX_VISIBLE);
        picker.set_empty_text(NOTHING_TO_ATTACH);
        Self { picker }
    }

    /// Lists every session `directory` names, under the label of the node that runs it.
    pub fn open(&mut self, directory: &WireDirectory) {
        let rows = directory
            .nodes
            .iter()
            .flat_map(|node| {
                let label = node.label.as_deref().unwrap_or(&node.node);
                node.sessions.iter().map(move |session| {
                    let address = SessionAddress {
                        node: node.node.clone(),
                        session: session.session,
                    };
                    let title = title_or_untitled(session).to_owned();
                    AttachRow {
                        search: format!("{label} {title} {address}"),
                        address,
                        node: label.to_owned(),
                        title,
                        state: state_words(session.state.map(PaneState::from)),
                    }
                })
            })
            .collect();
        self.picker.open(rows, TITLE);
    }

    pub fn is_open(&self) -> bool {
        self.picker.is_open()
    }

    pub fn close(&mut self) {
        self.picker.close();
    }

    pub fn contains(&self, pos: Position) -> bool {
        self.picker.contains(pos)
    }

    pub fn scroll(&mut self, delta: i32) {
        self.picker.scroll(delta);
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> AttachPickerAction {
        Self::map_action(self.picker.handle_key(key))
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) -> AttachPickerAction {
        Self::map_action(self.picker.handle_mouse(event))
    }

    pub fn handle_paste(&mut self, text: &str) -> bool {
        self.handle_text(text, true)
    }

    pub fn handle_text(&mut self, text: &str, paste: bool) -> bool {
        self.picker.handle_text(text, paste)
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        grab_scope!("attach_picker", area);
        self.picker.view(frame, area)
    }

    fn map_action(action: PickerAction<AttachRow>) -> AttachPickerAction {
        match action {
            PickerAction::Consumed | PickerAction::Toggle(..) | PickerAction::Key(_) => {
                AttachPickerAction::Consumed
            }
            PickerAction::Select(row) => AttachPickerAction::Select(row.address),
            PickerAction::Close => AttachPickerAction::Closed,
            PickerAction::Copy(text) => AttachPickerAction::Copy(text),
        }
    }
}

impl Overlay for AttachPicker {
    fn is_open(&self) -> bool {
        self.is_open()
    }

    fn close(&mut self) {
        self.close();
    }

    fn cadence(&self) -> Cadence {
        self.picker.cadence()
    }

    fn tooltip(&self) -> Option<Tip> {
        self.picker.tooltip()
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::native::{
        WireDirectory, WireDirectoryNode, WireDirectorySession, WirePaneState,
    };
    use caudra_storage::id::SessionId;
    use crossterm::event::KeyCode;
    use test_case::test_case;

    use super::{AttachPicker, AttachPickerAction, UNTITLED};
    use crate::SessionAddress;
    use crate::components::key;

    const HUB: &str = "hub-key";
    const LAPTOP: &str = "laptop-key";
    const LAPTOP_LABEL: &str = "laptop";
    const TITLE: &str = "Fix the parser";

    fn directory(hub: SessionId, laptop: SessionId) -> WireDirectory {
        WireDirectory {
            nodes: vec![
                WireDirectoryNode {
                    node: HUB.to_owned(),
                    label: None,
                    sessions: vec![WireDirectorySession {
                        session: hub,
                        title: TITLE.to_owned(),
                        state: Some(WirePaneState::Working),
                    }],
                },
                WireDirectoryNode {
                    node: LAPTOP.to_owned(),
                    label: Some(LAPTOP_LABEL.to_owned()),
                    sessions: vec![WireDirectorySession {
                        session: laptop,
                        title: String::new(),
                        state: None,
                    }],
                },
            ],
        }
    }

    fn picked(picker: &mut AttachPicker, keys: &[KeyCode]) -> Option<SessionAddress> {
        for &code in keys {
            picker.handle_key(key(code));
        }
        match picker.handle_key(key(KeyCode::Enter)) {
            AttachPickerAction::Select(address) => Some(address),
            _ => None,
        }
    }

    #[test_case(&[], HUB, 0 ; "the_first_row_is_the_first_nodes_session")]
    #[test_case(&[KeyCode::Down], LAPTOP, 1 ; "the_next_row_is_the_next_nodes_session")]
    fn choosing_a_row_answers_its_sessions_address(keys: &[KeyCode], node: &str, row: usize) {
        let sessions = [SessionId::generate(), SessionId::generate()];
        let mut picker = AttachPicker::new();
        picker.open(&directory(sessions[0], sessions[1]));

        let address = picked(&mut picker, keys);

        assert_eq!(
            address,
            Some(SessionAddress {
                node: node.to_owned(),
                session: sessions[row],
            })
        );
        assert!(!picker.is_open());
    }

    #[test_case(LAPTOP_LABEL ; "by_its_nodes_label")]
    #[test_case(UNTITLED ; "by_its_title")]
    fn typing_finds_a_session(typed: &str) {
        let laptop = SessionId::generate();
        let mut picker = AttachPicker::new();
        picker.open(&directory(SessionId::generate(), laptop));

        picker.handle_text(typed, false);

        assert_eq!(
            picked(&mut picker, &[]).map(|address| address.session),
            Some(laptop)
        );
    }

    #[test]
    fn a_directory_listing_nothing_opens_with_nothing_to_choose() {
        let mut picker = AttachPicker::new();

        picker.open(&WireDirectory::default());

        assert!(picker.is_open());
        assert_eq!(picked(&mut picker, &[]), None);
    }
}
