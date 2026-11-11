//! The workbench keymap.
//!
//! `caudra-ui` dispatches overlays before its own global binds, so these chords
//! are free to look like an editor's even where the transcript spends the same
//! key on something else. Two exceptions are deliberate and live in
//! [`crate::Workbench::handle_key`]: [`LEADER`] always, and `Ctrl+C` with
//! nothing selected, pass through, so the leader prefix and quitting never
//! disappear behind an open workbench.
//!
//! The editing chords are read by [`crate::text_field::decode`] rather than
//! matched against the binds below, so the buffer and every field over it
//! edit alike, and whichever has focus spends them.
//!
//! [`LEADER_BINDS`] are the second halves of `Ctrl+X` chords, matched by
//! [`crate::Workbench::handle_leader`] against the key that follows the prefix.
//! They carry no modifiers of their own and never meet a bare key event, which
//! is why a letter here may repeat one used by a direct chord.
//!
//! `caudra-ui`'s `KEYBINDS` table quotes the `label` fields below, so the help
//! modal and the generated docs cannot drift from what is dispatched here.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

/// Spelled out here because a `concat!` label needs a literal. `caudra-ui` owns
/// the prefix and asserts the two agree.
pub const LEADER_LABEL: &str = "Ctrl+X";

macro_rules! bind {
    ($code:expr, $modifiers:expr, $label:literal) => {
        Bind {
            code: $code,
            modifiers: $modifiers,
            label: $label,
        }
    };
}

macro_rules! leader {
    ($code:expr, $key:literal) => {
        Bind {
            code: $code,
            modifiers: NONE,
            label: concat!("Ctrl+X ", $key),
        }
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bind {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
    pub label: &'static str,
}

impl Bind {
    pub fn matches(self, key: KeyEvent) -> bool {
        key.code == self.code && key.modifiers == self.modifiers
    }

    pub const fn to_key_event(self) -> KeyEvent {
        KeyEvent {
            code: self.code,
            modifiers: self.modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }
}

const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const NONE: KeyModifiers = KeyModifiers::NONE;
const SUPER: KeyModifiers = KeyModifiers::SUPER;

/// The prefix itself. The workbench binds nothing to it and always hands it
/// back, so every chord under it stays reachable from every pane and every
/// selection state.
pub const LEADER: Bind = Bind {
    code: KeyCode::Char('x'),
    modifiers: CTRL,
    label: LEADER_LABEL,
};

pub const CLOSE: Bind = bind!(KeyCode::Esc, NONE, "Esc");
pub const IMAGE_ZOOM_IN: Bind = bind!(KeyCode::Char('+'), NONE, "+");
pub const IMAGE_ZOOM_IN_ALT: Bind = bind!(KeyCode::Char('='), NONE, "=");
pub const IMAGE_ZOOM_OUT: Bind = bind!(KeyCode::Char('-'), NONE, "-");
pub const IMAGE_FIT: Bind = bind!(KeyCode::Char('0'), NONE, "0");
pub const IMAGE_ACTUAL: Bind = bind!(KeyCode::Char('1'), NONE, "1");
pub const IMAGE_SAMPLING: Bind = bind!(KeyCode::Char('s'), NONE, "s");
pub const IMAGE_LEFT: Bind = bind!(KeyCode::Left, NONE, "←");
pub const IMAGE_RIGHT: Bind = bind!(KeyCode::Right, NONE, "→");
pub const IMAGE_UP: Bind = bind!(KeyCode::Up, NONE, "↑");
pub const IMAGE_DOWN: Bind = bind!(KeyCode::Down, NONE, "↓");
/// Takes whatever the focused pane offers: the highlighted answer, the menu
/// item, the typed name, the search. Each pane reads the key itself, so this
/// only exists for a status hint to name it and a click on that hint to press
/// it.
pub const ACCEPT: Bind = bind!(KeyCode::Enter, NONE, "Enter");
pub const FOCUS_NEXT: Bind = bind!(KeyCode::Tab, NONE, "Tab");
pub const FOCUS_PREV: Bind = bind!(KeyCode::BackTab, KeyModifiers::SHIFT, "Shift+Tab");
pub const QUICK_OPEN: Bind = bind!(KeyCode::Char('p'), CTRL, "Ctrl+P");
pub const REFRESH: Bind = bind!(KeyCode::F(5), NONE, "F5");

/// The editor convention, and reachable on every terminal, so tab stepping
/// needs no chord.
pub const PREV_TAB: Bind = bind!(KeyCode::PageUp, CTRL, "Ctrl+PageUp");
pub const NEXT_TAB: Bind = bind!(KeyCode::PageDown, CTRL, "Ctrl+PageDown");

pub const SAVE: Bind = bind!(KeyCode::Char('s'), CTRL, "Ctrl+S");
pub const REVERT: Bind = bind!(KeyCode::Char('r'), CTRL, "Ctrl+R");
pub const UNDO: Bind = bind!(KeyCode::Char('z'), CTRL, "Ctrl+Z");
pub const REDO: Bind = bind!(KeyCode::Char('y'), CTRL, "Ctrl+Y");
pub const FIND: Bind = bind!(KeyCode::Char('f'), CTRL, "Ctrl+F");
pub const FIND_NEXT: Bind = bind!(KeyCode::F(3), NONE, "F3");
pub const FIND_PREV: Bind = bind!(KeyCode::F(3), KeyModifiers::SHIFT, "Shift+F3");
pub const GOTO_LINE: Bind = bind!(KeyCode::Char('g'), CTRL, "Ctrl+G");
pub const SELECT_ALL: Bind = bind!(KeyCode::Char('a'), CTRL, "Ctrl+A");
pub const KILL_LINE: Bind = bind!(KeyCode::Char('k'), CTRL, "Ctrl+K");
/// Emacs' kill-word-backward, the one word delete a terminal always delivers:
/// `Ctrl+Backspace` is byte 0x08 without the kitty protocol, so it reaches a
/// plain terminal as an ordinary Backspace.
pub const DELETE_WORD: Bind = bind!(KeyCode::Char('w'), CTRL, "Ctrl+W");
pub const COPY: Bind = bind!(KeyCode::Char('c'), CTRL, "Ctrl+C");
/// `Ctrl+X` is the leader in every Caudra surface, so cut takes CUA's other
/// standard. `Shift+Delete` predates `Ctrl+X`, carries no control byte, and
/// arrives as an unambiguous `CSI 3;2~` without the kitty protocol.
pub const CUT: Bind = bind!(KeyCode::Delete, KeyModifiers::SHIFT, "Shift+Delete");
pub const PASTE: Bind = bind!(KeyCode::Char('v'), CTRL, "Ctrl+V");

/// The rest of the text-field keymap, spelled here so the help table quotes
/// what [`crate::text_field::decode`] reads. A test there holds each one to
/// the command it names.
pub const DELETE_WORD_BACK: Bind = bind!(KeyCode::Backspace, CTRL, "Ctrl+Backspace");
pub const DELETE_WORD_AFTER: Bind = bind!(KeyCode::Delete, CTRL, "Ctrl+Delete");
pub const KILL_TO_LINE_START: Bind = bind!(KeyCode::Backspace, SUPER, "Super+Backspace");
pub const LINE_END: Bind = bind!(KeyCode::Char('e'), CTRL, "Ctrl+E");
pub const WORD_LEFT: Bind = bind!(KeyCode::Left, CTRL, "Ctrl+←");
pub const WORD_RIGHT: Bind = bind!(KeyCode::Right, CTRL, "Ctrl+→");
pub const SUPER_HOME: Bind = bind!(KeyCode::Left, SUPER, "Super+←");
pub const SUPER_END: Bind = bind!(KeyCode::Right, SUPER, "Super+→");
pub const TEXT_START: Bind = bind!(KeyCode::Home, CTRL, "Ctrl+Home");
pub const TEXT_END: Bind = bind!(KeyCode::End, CTRL, "Ctrl+End");
pub const REDO_SHIFTED: Bind = bind!(
    KeyCode::Char('z'),
    CTRL.union(KeyModifiers::SHIFT),
    "Ctrl+Shift+Z"
);
/// A list under a one-line field takes the text-start chords for its own
/// ends, which on one line would only repeat `Home` and `End` anyway. Bare
/// `Home` and `End` reach the list too while the field is empty, since there
/// is no caret to move; see [`list_end`].
pub const LIST_FIRST: Bind = TEXT_START;
pub const LIST_LAST: Bind = TEXT_END;
pub const LIST_FIRST_UNFILTERED: Bind = bind!(KeyCode::Home, NONE, "Home");
pub const LIST_LAST_UNFILTERED: Bind = bind!(KeyCode::End, NONE, "End");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListEnd {
    First,
    Last,
}

/// The end of a list a key sends it to. `filter_empty` says the field over
/// the list holds no text, so bare `Home` and `End` have no caret to move and
/// belong to the list; once something is typed they are the field's again.
pub fn list_end(key: KeyEvent, filter_empty: bool) -> Option<ListEnd> {
    let bare = |bind: Bind| filter_empty && bind.matches(key);
    if LIST_FIRST.matches(key) || bare(LIST_FIRST_UNFILTERED) {
        Some(ListEnd::First)
    } else if LIST_LAST.matches(key) || bare(LIST_LAST_UNFILTERED) {
        Some(ListEnd::Last)
    } else {
        None
    }
}

pub const STAGE_TOGGLE: Bind = bind!(KeyCode::Char(' '), NONE, "Space");
pub const OPEN_DIFF: Bind = bind!(KeyCode::Char('d'), NONE, "D");
pub const OPEN_FILE: Bind = bind!(KeyCode::Char('o'), NONE, "O");
pub const DISCARD: Bind = bind!(KeyCode::Char('x'), NONE, "X");
pub const TOGGLE_TREE: Bind = bind!(KeyCode::Char('t'), NONE, "T");
/// Vim's search and its two steps, read anywhere in the pane and acting on
/// the graph.
pub const GRAPH_SEARCH: Bind = bind!(KeyCode::Char('/'), NONE, "/");
pub const SEARCH_NEXT: Bind = bind!(KeyCode::Char('n'), NONE, "N");
pub const SEARCH_PREVIOUS: Bind = bind!(KeyCode::Char('N'), KeyModifiers::SHIFT, "Shift+N");
pub const GRAPH_SOURCE: Bind = bind!(KeyCode::Char('b'), NONE, "B");
pub const FETCH: Bind = bind!(KeyCode::Char('f'), NONE, "F");
pub const FETCH_MORE: Bind = bind!(KeyCode::Char('F'), KeyModifiers::SHIFT, "Shift+F");
pub const PULL: Bind = bind!(KeyCode::Char('p'), NONE, "P");
pub const PUSH: Bind = bind!(KeyCode::Char('P'), KeyModifiers::SHIFT, "Shift+P");

pub const COLLAPSE_ALL: Bind = bind!(KeyCode::Char('c'), NONE, "C");

/// A conflict tab's own keys. It takes no typing, so bare characters are free
/// there, and they only have to stay clear of the editor's chords.
pub const ACCEPT_CURRENT: Bind = bind!(KeyCode::Char('c'), NONE, "C");
pub const ACCEPT_INCOMING: Bind = bind!(KeyCode::Char('i'), NONE, "I");
pub const ACCEPT_BOTH: Bind = bind!(KeyCode::Char('b'), NONE, "B");
pub const NEXT_CONFLICT: Bind = bind!(KeyCode::Char('n'), NONE, "N");
pub const PREVIOUS_CONFLICT: Bind = bind!(KeyCode::Char('N'), KeyModifiers::SHIFT, "Shift+N");
pub const MARK_RESOLVED: Bind = bind!(KeyCode::Char('m'), NONE, "M");

/// A change's diff tab acts on the hunk under the caret. It takes no typing
/// either, and `X` discards the way it does in the source control pane.
pub const STAGE_HUNK: Bind = bind!(KeyCode::Char('s'), NONE, "S");
pub const UNSTAGE_HUNK: Bind = bind!(KeyCode::Char('u'), NONE, "U");
pub const REVERT_HUNK: Bind = bind!(KeyCode::Char('x'), NONE, "X");

/// Transfer's own keys. The view takes every key while it is up, so these only
/// have to stay clear of each other and of the leader, not of the other panes.
pub const SELECT: Bind = bind!(KeyCode::Char(' '), NONE, "Space");
pub const NEXT_ROW: Bind = bind!(KeyCode::Char('j'), NONE, "j");
pub const PREVIOUS_ROW: Bind = bind!(KeyCode::Char('k'), NONE, "k");
pub const UPLOAD: Bind = bind!(KeyCode::Char('u'), NONE, "U");
pub const DOWNLOAD: Bind = bind!(KeyCode::Char('d'), NONE, "D");
pub const APPROVE: Bind = bind!(KeyCode::Char('a'), NONE, "A");
pub const COMPARE: Bind = bind!(KeyCode::Char('='), NONE, "=");
pub const INCLUDE_IGNORED: Bind = bind!(KeyCode::Char('i'), NONE, "I");
/// The dotfile toggle of file managers such as nnn and yazi.
pub const SKIP_DOTFILES: Bind = bind!(KeyCode::Char('.'), NONE, ".");
pub const CHANGES_ONLY: Bind = bind!(KeyCode::Char('f'), NONE, "F");
pub const LOCAL_ROOT: Bind = bind!(KeyCode::Char('l'), NONE, "L");
pub const SANDBOX_ROOT: Bind = bind!(KeyCode::Char('s'), NONE, "S");
pub const PREVIOUS_ROOTS: Bind = bind!(KeyCode::Backspace, NONE, "Backspace");
pub const REPORT: Bind = bind!(KeyCode::Char('o'), NONE, "O");
pub const RECONCILE: Bind = bind!(KeyCode::Char('q'), NONE, "Q");
pub const STOP: Bind = bind!(KeyCode::Char('x'), NONE, "X");
/// The shell's own line kill, for a root prompt that holds a whole path.
pub const CLEAR_ROOT: Bind = bind!(KeyCode::Char('u'), CTRL, "Ctrl+U");

/// `Ctrl+H` is byte 0x08, indistinguishable from Backspace, so the toggle
/// lives under the leader instead.
pub const TOGGLE_HIDDEN: Bind = leader!(KeyCode::Char('h'), "h");
/// Cut's chord form, for a terminal that spends `Shift+Delete` itself.
pub const CUT_CHORD: Bind = leader!(KeyCode::Char('x'), "x");
pub const VIEW_EXPLORER: Bind = leader!(KeyCode::Char('1'), "1");
pub const VIEW_SOURCE_CONTROL: Bind = leader!(KeyCode::Char('2'), "2");
pub const VIEW_SEARCH: Bind = leader!(KeyCode::Char('3'), "3");
pub const VIEW_TRANSFER: Bind = leader!(KeyCode::Char('4'), "4");
pub const SEND_TO_COMPOSER: Bind = leader!(KeyCode::Enter, "Enter");
/// `k` for emacs' kill-buffer, which leaves `w` to the search pane.
pub const CLOSE_TAB: Bind = leader!(KeyCode::Char('k'), "k");
pub const TOGGLE_WRAP: Bind = leader!(KeyCode::Char('z'), "z");
/// The transcript spends `v` on its own compact view, which is behind the
/// workbench while this answers, so the chord only shadows it here.
pub const TOGGLE_RENDERED: Bind = leader!(KeyCode::Char('v'), "v");
/// Under the leader because tmux keeps `Ctrl+B` for its prefix. The
/// transcript's own `b` is behind the workbench while this answers.
pub const TOGGLE_SIDEBAR: Bind = leader!(KeyCode::Char('b'), "b");
pub const SHRINK_SIDEBAR: Bind = leader!(KeyCode::Char('-'), "-");
pub const GROW_SIDEBAR: Bind = leader!(KeyCode::Char('='), "=");
pub const SHRINK_SECTION: Bind = leader!(KeyCode::Up, "↑");
pub const GROW_SECTION: Bind = leader!(KeyCode::Down, "↓");
/// Emacs' `C-x d`, which opens a directory.
pub const ADD_FOLDER: Bind = leader!(KeyCode::Char('d'), "d");
pub const NEXT_FIELD: Bind = leader!(KeyCode::Char('i'), "i");
/// `m` belongs to the host's model picker, which stays reachable while the
/// workbench is up.
pub const MENU: Bind = leader!(KeyCode::Char('.'), ".");
pub const TOGGLE_CASE: Bind = leader!(KeyCode::Char('c'), "c");
pub const TOGGLE_WORD: Bind = leader!(KeyCode::Char('w'), "w");
pub const TOGGLE_REGEX: Bind = leader!(KeyCode::Char('r'), "r");

/// Direct chords that must not collide, checked as a set rather than by eye.
/// Panes scope the rest: `Space` only reaches source control, and plain
/// characters only reach a pane with no text field.
#[cfg(test)]
const GLOBAL_BINDS: &[Bind] = &[
    CLOSE, FOCUS_NEXT, FOCUS_PREV, QUICK_OPEN, REFRESH, PREV_TAB, NEXT_TAB, SAVE, REVERT, FIND,
    FIND_NEXT, FIND_PREV, GOTO_LINE, PASTE,
];

/// The chords [`crate::text_field::decode`] reads, which the buffer and every
/// field take. Checked with the direct set: a direct chord on one of them would
/// take it from all of them. [`LIST_FIRST`] and [`LIST_LAST`] stay out, since
/// a list sharing the text-start chords with its field is the point of them.
#[cfg(test)]
const TEXT_BINDS: &[Bind] = &[
    UNDO,
    REDO,
    SELECT_ALL,
    KILL_LINE,
    DELETE_WORD,
    DELETE_WORD_BACK,
    DELETE_WORD_AFTER,
    KILL_TO_LINE_START,
    LINE_END,
    WORD_LEFT,
    WORD_RIGHT,
    SUPER_HOME,
    SUPER_END,
    TEXT_START,
    TEXT_END,
    COPY,
    CUT,
];

/// Binds that only reach the source control pane. They are bare characters, so
/// they are checked against the global set too: a collision there would take
/// the key away from every other pane.
#[cfg(test)]
const SOURCE_CONTROL_BINDS: &[Bind] = &[
    STAGE_TOGGLE,
    OPEN_DIFF,
    OPEN_FILE,
    DISCARD,
    TOGGLE_TREE,
    GRAPH_SEARCH,
    SEARCH_NEXT,
    SEARCH_PREVIOUS,
    GRAPH_SOURCE,
    FETCH,
    FETCH_MORE,
    PULL,
    PUSH,
];

/// Binds that only reach the explorer, checked the same way and for the same
/// reason as the source control set.
#[cfg(test)]
const EXPLORER_BINDS: &[Bind] = &[COLLAPSE_ALL];

/// Binds that only reach a conflict tab. They share letters with the source
/// control and explorer sets, which never reach the editor, so they are
/// checked against the chords the editor does read.
#[cfg(test)]
const MERGE_BINDS: &[Bind] = &[
    ACCEPT_CURRENT,
    ACCEPT_INCOMING,
    ACCEPT_BOTH,
    NEXT_CONFLICT,
    PREVIOUS_CONFLICT,
    MARK_RESOLVED,
];

/// Binds that only reach a change's diff tab, checked with the merge set
/// because both reach the editor.
#[cfg(test)]
const HUNK_BINDS: &[Bind] = &[STAGE_HUNK, UNSTAGE_HUNK, REVERT_HUNK];

/// Every key the transfer view answers to, the shared ones it reuses included.
/// Checked as a set of its own, with the leader in it because the view hands
/// that one back.
#[cfg(test)]
const TRANSFER_BINDS: &[Bind] = &[
    LEADER,
    QUICK_OPEN,
    CLOSE,
    ACCEPT,
    FOCUS_NEXT,
    FOCUS_PREV,
    REFRESH,
    COLLAPSE_ALL,
    SELECT,
    NEXT_ROW,
    PREVIOUS_ROW,
    UPLOAD,
    DOWNLOAD,
    APPROVE,
    COMPARE,
    INCLUDE_IGNORED,
    SKIP_DOTFILES,
    CHANGES_ONLY,
    LOCAL_ROOT,
    SANDBOX_ROOT,
    PREVIOUS_ROOTS,
    REPORT,
    RECONCILE,
    STOP,
    CLEAR_ROOT,
];

/// Second keys of the `Ctrl+X` chords. Checked among themselves only: the
/// prefix keeps them clear of every direct chord, whichever pane is up.
///
/// A click on a status hint reads this list to tell a chord's second half
/// from a direct key, so a leader bind missing from it would be pressed as
/// the bare key it shares.
pub const LEADER_BINDS: &[Bind] = &[
    TOGGLE_HIDDEN,
    CUT_CHORD,
    VIEW_EXPLORER,
    VIEW_SOURCE_CONTROL,
    VIEW_SEARCH,
    VIEW_TRANSFER,
    SEND_TO_COMPOSER,
    CLOSE_TAB,
    TOGGLE_WRAP,
    TOGGLE_RENDERED,
    TOGGLE_SIDEBAR,
    SHRINK_SIDEBAR,
    GROW_SIDEBAR,
    SHRINK_SECTION,
    GROW_SECTION,
    ADD_FOLDER,
    NEXT_FIELD,
    MENU,
    TOGGLE_CASE,
    TOGGLE_WORD,
    TOGGLE_REGEX,
];

#[cfg(test)]
mod tests {
    use super::{
        Bind, EXPLORER_BINDS, GLOBAL_BINDS, HUNK_BINDS, KeyCode, KeyEvent, KeyModifiers,
        LEADER_BINDS, LEADER_LABEL, LIST_FIRST, LIST_LAST, ListEnd, MERGE_BINDS, NONE,
        SOURCE_CONTROL_BINDS, STAGE_TOGGLE, TEXT_BINDS, TRANSFER_BINDS, list_end,
    };
    use test_case::test_case;

    const DUPLICATE: &str = "two workbench binds must not answer to the same chord";
    const LABEL_EMPTY: &str = "every bind must carry a label for the help modal";
    const MODIFIER_EXACT: &str = "a bind must not answer to a chord carrying extra modifiers";
    const LEADER_BARE: &str = "a leader bind carries no modifiers: the prefix already did";
    const LEADER_PREFIXED: &str = "a leader bind's label must spell the whole chord";
    const NO_ALT: &str = "Alt is dead on a default macOS terminal, so no default may depend on it";

    fn direct_binds() -> Vec<Bind> {
        GLOBAL_BINDS
            .iter()
            .chain(TEXT_BINDS)
            .chain(SOURCE_CONTROL_BINDS)
            .chain(EXPLORER_BINDS)
            .copied()
            .collect()
    }

    fn every_bind() -> Vec<Bind> {
        direct_binds()
            .into_iter()
            .chain(leader_binds())
            .chain(TRANSFER_BINDS.iter().copied())
            .chain(MERGE_BINDS.iter().copied())
            .chain(HUNK_BINDS.iter().copied())
            .collect()
    }

    fn leader_binds() -> Vec<Bind> {
        LEADER_BINDS.to_vec()
    }

    fn assert_no_shared_chord(binds: &[Bind]) {
        for (i, a) in binds.iter().enumerate() {
            for b in &binds[i + 1..] {
                assert!(
                    a.code != b.code || a.modifiers != b.modifiers,
                    "{DUPLICATE}: {} and {}",
                    a.label,
                    b.label
                );
            }
        }
    }

    #[test]
    fn no_two_direct_binds_share_a_chord() {
        assert_no_shared_chord(&direct_binds());
    }

    #[test]
    fn no_two_leader_binds_share_a_second_key() {
        assert_no_shared_chord(&leader_binds());
    }

    #[test]
    fn no_diff_tab_bind_shares_a_chord_with_the_editor() {
        let binds: Vec<Bind> = MERGE_BINDS
            .iter()
            .chain(HUNK_BINDS)
            .chain(GLOBAL_BINDS)
            .chain(TEXT_BINDS)
            .copied()
            .collect();
        assert_no_shared_chord(&binds);
    }

    #[test]
    fn no_two_transfer_binds_share_a_chord() {
        assert_no_shared_chord(TRANSFER_BINDS);
    }

    #[test]
    fn a_leader_bind_is_a_bare_key_labelled_with_its_prefix() {
        for bind in leader_binds() {
            assert_eq!(bind.modifiers, NONE, "{LEADER_BARE}: {}", bind.label);
            assert!(
                bind.label.starts_with(LEADER_LABEL),
                "{LEADER_PREFIXED}: {}",
                bind.label
            );
        }
    }

    #[test]
    fn no_bind_depends_on_alt() {
        for bind in every_bind() {
            assert!(
                !bind.modifiers.contains(KeyModifiers::ALT),
                "{NO_ALT}: {}",
                bind.label
            );
        }
    }

    #[test]
    fn every_bind_is_labelled() {
        for bind in every_bind() {
            assert!(!bind.label.is_empty(), "{LABEL_EMPTY}");
        }
    }

    #[test]
    fn a_bind_ignores_a_chord_with_extra_modifiers() {
        let loaded = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL);
        assert!(!STAGE_TOGGLE.matches(loaded), "{MODIFIER_EXACT}");
        assert!(
            STAGE_TOGGLE.matches(KeyEvent::new(KeyCode::Char(' '), NONE)),
            "the bare chord must still match"
        );
    }

    #[test_case(KeyEvent::new(KeyCode::Home, NONE), true => Some(ListEnd::First) ; "home_with_an_empty_filter")]
    #[test_case(KeyEvent::new(KeyCode::End, NONE), true => Some(ListEnd::Last) ; "end_with_an_empty_filter")]
    #[test_case(KeyEvent::new(KeyCode::Home, NONE), false => None ; "home_with_text_is_the_fields")]
    #[test_case(KeyEvent::new(KeyCode::End, NONE), false => None ; "end_with_text_is_the_fields")]
    #[test_case(LIST_FIRST.to_key_event(), false => Some(ListEnd::First) ; "ctrl_home_always_reaches_the_first_row")]
    #[test_case(LIST_LAST.to_key_event(), false => Some(ListEnd::Last) ; "ctrl_end_always_reaches_the_last_row")]
    #[test_case(KeyEvent::new(KeyCode::Home, KeyModifiers::SHIFT), true => None ; "shift_home_still_selects_in_the_field")]
    #[test_case(KeyEvent::new(KeyCode::Up, NONE), true => None ; "other_keys_reach_no_end")]
    fn list_end_reads_the_filter(key: KeyEvent, filter_empty: bool) -> Option<ListEnd> {
        list_end(key, filter_empty)
    }

    #[test]
    fn a_bind_is_copy_so_tables_can_hold_it_by_value() {
        let bind: Bind = STAGE_TOGGLE;
        let copied = bind;
        assert_eq!(bind, copied);
    }
}
