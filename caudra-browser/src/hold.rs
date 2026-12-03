//! Handoff: the user holds a tab the agent was using, and the session that used it waits until
//! they hand it back, stop it, or the tab goes. The waiter hears only whether the page changed and
//! where it is now, never what the user did on it.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::tabs::now_millis;
use crate::wire::TabHold;

/// How long one `await_hand_back` call waits before it answers `waiting`, well within the
/// longest agent call a server answers.
pub const AWAIT_SLICE: Duration = Duration::from_secs(90);
pub const MAX_NOTE_CHARS: usize = 500;
const NOTE_TOO_LONG: &str = "a note to the agent takes at most";
pub const NOT_WAITER: &str = "another session waits for this tab";
pub const HANDOFF_NEEDS_SESSION: &str = "a handoff needs a session to wait for the tab";
pub const USED_MEANWHILE: &str = "The user took this tab over while your call ran, so its answer is dropped. Observe the tab again.";

/// A hold of a tab the user took from the calling session, which waits for them to end it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub tab: String,
    pub hold: String,
}

/// Where a page is, kept to tell whether it changed while the user held it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageMark {
    pub origin: String,
    pub url_hash: u64,
    pub title: String,
}

impl PageMark {
    pub(crate) fn of(url: &str, title: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        url.hash(&mut hasher);
        Self {
            origin: Url::parse(url)
                .map(|url| url.origin().ascii_serialization())
                .unwrap_or_default(),
            url_hash: hasher.finish(),
            title: title.to_owned(),
        }
    }
}

/// How a hold ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    HandedBack {
        note: Option<String>,
        after: PageMark,
    },
    /// The user keeps the tab and wants the waiter to stop using it.
    Stopped,
}

/// The user's hold of a tab, and the session that waits for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hold {
    /// Tells this hold apart from the tab's other holds, which a waiter awaits by it.
    pub id: String,
    pub waiter: String,
    /// The run that drove the tab when the user took it.
    pub run: Option<String>,
    /// Why the agent asked for the handoff, when it did.
    pub reason: Option<String>,
    /// When the user took the tab, in milliseconds since the Unix epoch.
    pub since: u64,
    pub before: PageMark,
    pub resolution: Option<Resolution>,
}

impl Hold {
    pub(crate) fn new(
        id: String,
        waiter: String,
        run: Option<String>,
        reason: Option<String>,
        before: PageMark,
    ) -> Self {
        Self {
            id,
            waiter,
            run,
            reason,
            since: u64::try_from(now_millis()).unwrap_or(u64::MAX),
            before,
            resolution: None,
        }
    }

    /// Whether the waiter still waits.
    pub fn pending(&self) -> bool {
        self.resolution.is_none()
    }

    /// The hold as the tab list shows it, before the server names the waiting session.
    pub(crate) fn summary(&self) -> TabHold {
        TabHold {
            session: self.waiter.clone(),
            title: None,
            reason: self.reason.clone(),
            since: self.since,
        }
    }

    /// Whether `session` waits for this hold now.
    pub(crate) fn waits(&self, session: Option<&str>) -> bool {
        self.pending() && session == Some(self.waiter.as_str())
    }

    /// The answer an await of this hold of tab `tab` gets, `None` while the hold is pending.
    pub(crate) fn answer(&self, tab: &str) -> Option<HandBack> {
        let resolved = match self.resolution.as_ref()? {
            Resolution::HandedBack { note, after } => HandBack {
                state: HandBackState::HandedBack,
                note: note.clone(),
                changed: *after != self.before,
                origin: Some(after.origin.clone()),
                title: Some(after.title.clone()),
                ..HandBack::waiting(tab)
            },
            Resolution::Stopped => HandBack {
                state: HandBackState::Stopped,
                ..HandBack::waiting(tab)
            },
        };
        Some(HandBack {
            run: self.run.clone(),
            ..resolved
        })
    }

    /// What a handoff of tab `tab` answers while this hold is pending.
    pub(crate) fn waiting(&self, tab: &str) -> HandBack {
        HandBack {
            hold: Some(self.id.clone()),
            ..HandBack::waiting(tab)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandBackState {
    Waiting,
    HandedBack,
    Stopped,
    Closed,
    /// The user approved the op an approval asked for, which then ran or was refused.
    Approved,
    Rejected,
}

/// What an `await_hand_back` call answers, for a hold or an approval. `title` and `outcome` are
/// page text, so the answer is untrusted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandBack {
    pub tab: String,
    /// The hold a `waiting` answer to a handoff started, or that the user's takeover of a tab
    /// started in place of an approval, which the waiter awaits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<String>,
    pub state: HandBackState,
    /// What the user wrote to the agent as they handed the tab back, in their own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Whether the page is another than the one the user took.
    #[serde(default)]
    pub changed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The run to resume once the tab is back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// What the approved op did, as `perform` answers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Value>,
    /// Why the approved op did not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    pub untrusted: bool,
}

impl HandBack {
    pub fn waiting(tab: &str) -> Self {
        Self {
            tab: tab.to_owned(),
            hold: None,
            state: HandBackState::Waiting,
            note: None,
            changed: false,
            origin: None,
            title: None,
            run: None,
            outcome: None,
            refusal: None,
            untrusted: true,
        }
    }

    pub fn closed(tab: &str) -> Self {
        Self {
            state: HandBackState::Closed,
            ..Self::waiting(tab)
        }
    }
}

/// `note` as the waiter gets it: trimmed, `None` when blank, refused over [`MAX_NOTE_CHARS`].
pub(crate) fn note(note: Option<String>) -> Result<Option<String>, String> {
    let Some(note) = note.map(|note| note.trim().to_owned()) else {
        return Ok(None);
    };
    match note.chars().count() {
        0 => Ok(None),
        count if count > MAX_NOTE_CHARS => Err(note_too_long()),
        _ => Ok(Some(note)),
    }
}

/// Why a note over [`MAX_NOTE_CHARS`] is refused.
fn note_too_long() -> String {
    format!("{NOTE_TOO_LONG} {MAX_NOTE_CHARS} characters")
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const TAB: &str = "T1";
    const HOLD: &str = "hld_1";
    const WAITER: &str = "s1";
    const OTHER: &str = "s2";
    const LOGIN: &str = "https://shop.example/login";
    const ACCOUNT: &str = "https://shop.example/account";
    const NOTE: &str = "logged in";

    fn held() -> Hold {
        Hold::new(
            HOLD.to_owned(),
            WAITER.to_owned(),
            Some("brn_sign-up".to_owned()),
            None,
            PageMark::of(LOGIN, "Sign in"),
        )
    }

    #[test_case(LOGIN, "Sign in", false ; "the_same_page")]
    #[test_case(ACCOUNT, "Account", true ; "another_page")]
    #[test_case(LOGIN, "Signed in", true ; "a_new_title")]
    fn a_hand_back_tells_whether_the_page_changed(url: &str, title: &str, changed: bool) {
        let mut hold = held();
        hold.resolution = Some(Resolution::HandedBack {
            note: Some(NOTE.to_owned()),
            after: PageMark::of(url, title),
        });

        let answer = hold.answer(TAB).unwrap();

        assert_eq!(answer.state, HandBackState::HandedBack);
        assert_eq!(answer.changed, changed);
        assert_eq!(answer.note.as_deref(), Some(NOTE));
        assert_eq!(answer.origin.as_deref(), Some("https://shop.example"));
        assert_eq!(answer.title.as_deref(), Some(title));
        assert_eq!(answer.run.as_deref(), Some("brn_sign-up"));
    }

    #[test]
    fn a_pending_hold_answers_nothing_and_waits_for_its_waiter_only() {
        let hold = held();

        assert_eq!(hold.answer(TAB), None);
        assert!(hold.waits(Some(WAITER)));
        assert!(!hold.waits(Some(OTHER)));
        assert!(!hold.waits(None));
    }

    #[test]
    fn a_hold_the_user_stopped_says_so_without_a_note() {
        let mut hold = held();
        hold.resolution = Some(Resolution::Stopped);

        let answer = hold.answer(TAB).unwrap();

        assert_eq!(
            (answer.state, answer.note, answer.title),
            (HandBackState::Stopped, None, None)
        );
        assert!(!hold.waits(Some(WAITER)));
    }

    #[test_case(None, None ; "none")]
    #[test_case(Some("  "), None ; "blank")]
    #[test_case(Some(" logged in "), Some(NOTE) ; "trimmed")]
    fn a_note_reaches_the_waiter_trimmed(given: Option<&str>, expected: Option<&str>) {
        assert_eq!(
            note(given.map(str::to_owned)),
            Ok(expected.map(str::to_owned))
        );
    }

    #[test]
    fn a_note_over_the_cap_is_refused() {
        let at_cap = "x".repeat(MAX_NOTE_CHARS);

        assert_eq!(note(Some(at_cap.clone())), Ok(Some(at_cap.clone())));
        assert_eq!(note(Some(format!("{at_cap}x"))), Err(note_too_long()));
    }

    #[test]
    fn a_waiting_answer_serializes_without_what_it_lacks() {
        assert_eq!(
            serde_json::to_value(HandBack::waiting(TAB)).unwrap(),
            serde_json::json!({ "tab": TAB, "state": "waiting", "changed": false, "untrusted": true })
        );
    }
}
