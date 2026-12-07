//! `ctx.notify` for trigger handlers. [`check`] holds the guest's notification to the run's
//! limits, and [`perform`] hands it to the host, which pushes it to the user's devices.

use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::engine::{Effect, ErrorKind};
use crate::host::{AppHost, NotifyRequest, Redactor};
use crate::http::{Performed, Refusal, failed};

/// The most notifications one run may push.
pub const MAX_NOTIFICATIONS: u32 = 3;
pub const MAX_NOTIFICATION_BYTES: usize = 1024;
pub const MAX_TITLE_BYTES: usize = 100;
pub const NOT_A_HANDLER: &str = "ctx.notify is available to trigger handlers only";
pub const UNDECLARED_NOTIFY: &str = "ctx.notify needs `notify: true` in meta.uses";
pub const TOO_MANY_NOTIFICATIONS: &str = "a run pushes at most";
pub const BLANK_NOTIFICATION: &str = "the notification's text must not be blank";
pub const NOTIFICATION_TOO_LARGE: &str = "the notification's text is over its limit of";
pub const BLANK_TITLE: &str = "the notification's title must not be blank";
pub const TITLE_TOO_LARGE: &str = "the notification's title is over its limit of";
/// What `ctx.notify` answers once the host took the notification to push.
pub const QUEUED: &str = "queued";
/// What `ctx.notify` answers when the server pushes nothing.
pub const PUSH_OFF: &str = "off";
pub const UNSHOWABLE: &str = "a notification's title is one line, and neither it nor its text may hold control, format or invisible characters";
const LINE_BREAK: char = '\n';

/// What a device must not show from an app: controls, and characters that reorder or hide text.
static UNSHOWABLE_CHARACTERS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}]")
        .expect("Unicode display categories")
});

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuestNotification {
    text: String,
    title: Option<String>,
}

/// The notification the guest asked to push, refused when the call may not push one or its
/// text does not hold.
pub(crate) fn check(
    args: Value,
    declared: bool,
    handler: bool,
    sent: u32,
) -> Result<NotifyRequest, Refusal> {
    if !handler {
        return Err(Refusal::Stop(
            ErrorKind::Capability,
            NOT_A_HANDLER.to_owned(),
        ));
    }
    if !declared {
        return Err(Refusal::Stop(
            ErrorKind::Capability,
            UNDECLARED_NOTIFY.to_owned(),
        ));
    }
    if sent >= MAX_NOTIFICATIONS {
        return Err(Refusal::Stop(
            ErrorKind::Limit,
            format!("{TOO_MANY_NOTIFICATIONS} {MAX_NOTIFICATIONS} notifications"),
        ));
    }
    let guest: GuestNotification =
        serde_json::from_value(args).map_err(|error| Refusal::Invalid(error.to_string()))?;
    if guest.text.trim().is_empty() {
        return Err(Refusal::Invalid(BLANK_NOTIFICATION.to_owned()));
    }
    if guest.text.len() > MAX_NOTIFICATION_BYTES {
        return Err(Refusal::Invalid(format!(
            "{NOTIFICATION_TOO_LARGE} {MAX_NOTIFICATION_BYTES} bytes"
        )));
    }
    if let Some(title) = &guest.title {
        if title.trim().is_empty() {
            return Err(Refusal::Invalid(BLANK_TITLE.to_owned()));
        }
        if title.len() > MAX_TITLE_BYTES {
            return Err(Refusal::Invalid(format!(
                "{TITLE_TOO_LARGE} {MAX_TITLE_BYTES} bytes"
            )));
        }
    }
    let shows = |text: &str| !UNSHOWABLE_CHARACTERS.is_match(text);
    let title_shows = guest.title.as_deref().is_none_or(shows);
    if !title_shows || !guest.text.split(LINE_BREAK).all(shows) {
        return Err(Refusal::Invalid(UNSHOWABLE.to_owned()));
    }
    Ok(NotifyRequest {
        title: guest.title,
        text: guest.text,
    })
}

/// Hands the notification to the host; the guest gets `{ status }` or the host's refusal.
pub(crate) fn perform(
    request: NotifyRequest,
    host: &dyn AppHost,
    redactor: &Redactor,
) -> Performed {
    let answer = host.notify(request);
    Performed {
        effect: Effect::Notify {
            status: answer.as_ref().ok().cloned(),
            error: answer.as_ref().err().map(|failure| failure.kind),
        },
        settlement: match &answer {
            Ok(status) => Ok(json!({ "status": status }).to_string()),
            Err(failure) => Err(failed(failure, redactor)),
        },
        halt: None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::{
        BLANK_NOTIFICATION, BLANK_TITLE, MAX_NOTIFICATION_BYTES, MAX_NOTIFICATIONS,
        MAX_TITLE_BYTES, NOT_A_HANDLER, NOTIFICATION_TOO_LARGE, TITLE_TOO_LARGE,
        TOO_MANY_NOTIFICATIONS, UNDECLARED_NOTIFY, UNSHOWABLE, check,
    };
    use crate::engine::ErrorKind;
    use crate::http::Refusal;

    const TEXT: &str = "PR #12 is green";

    fn reason(refusal: Refusal) -> String {
        match refusal {
            Refusal::Invalid(reason) | Refusal::Stop(_, reason) => reason,
        }
    }

    #[test_case(json!({ "text": " \n" }), BLANK_NOTIFICATION ; "blank_text")]
    #[test_case(json!({ "text": "x".repeat(MAX_NOTIFICATION_BYTES + 1) }), NOTIFICATION_TOO_LARGE ; "long_text")]
    #[test_case(json!({ "text": TEXT, "title": " " }), BLANK_TITLE ; "blank_title")]
    #[test_case(json!({ "text": TEXT, "title": "x".repeat(MAX_TITLE_BYTES + 1) }), TITLE_TOO_LARGE ; "long_title")]
    #[test_case(json!({ "text": TEXT, "title": "two\nlines" }), UNSHOWABLE ; "title_line_break")]
    #[test_case(json!({ "text": "bell\u{7}" }), UNSHOWABLE ; "control_in_text")]
    #[test_case(json!({ "text": "invoice\u{202e}fdp.exe" }), UNSHOWABLE ; "reordering_text")]
    #[test_case(json!({ "text": TEXT, "title": "zero\u{200b}width" }), UNSHOWABLE ; "invisible_in_title")]
    fn a_notification_that_does_not_hold_is_refused(args: serde_json::Value, wanted: &str) {
        let refusal = check(args, true, true, 0).unwrap_err();

        assert!(matches!(refusal, Refusal::Invalid(_)));
        assert!(reason(refusal).starts_with(wanted));
    }

    #[test_case(true, false, 0, ErrorKind::Capability, NOT_A_HANDLER ; "a_tool")]
    #[test_case(false, true, 0, ErrorKind::Capability, UNDECLARED_NOTIFY ; "undeclared")]
    #[test_case(true, true, MAX_NOTIFICATIONS, ErrorKind::Limit, TOO_MANY_NOTIFICATIONS ; "past_the_limit")]
    fn a_notification_the_run_may_not_push_stops_it(
        declared: bool,
        handler: bool,
        sent: u32,
        kind: ErrorKind,
        wanted: &str,
    ) {
        let refusal = check(json!({ "text": TEXT }), declared, handler, sent).unwrap_err();

        assert!(matches!(&refusal, Refusal::Stop(stopped, _) if *stopped == kind));
        assert!(reason(refusal).starts_with(wanted));
    }

    #[test]
    fn a_text_keeps_its_line_breaks() {
        let text = "two\nlines";

        let Ok(request) = check(json!({ "text": text, "title": "CI" }), true, true, 0) else {
            panic!("a text with line breaks must hold");
        };

        assert_eq!(
            (request.title.as_deref(), request.text.as_str()),
            (Some("CI"), text)
        );
    }
}
