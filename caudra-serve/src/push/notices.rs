//! Notifications about apps: the ones their trigger handlers push, and the server's own when an
//! app starts to fail or to need setup. [`AppNotices`] hands each to the notifier, which pushes
//! it to every device that takes pushes, without sound in the device's quiet hours. A tap opens
//! the app's page.

use std::ops::Not;

use serde::Serialize;
use tokio::sync::mpsc::{self, Receiver, Sender};

use super::ledger::Stamp;
use super::triggers::Alert;

/// The notifications that may wait for the notifier at once.
const MAX_WAITING: usize = 32;
const ID_PREFIX: &str = "app:";
const ID_SEPARATOR: char = ':';
const URL_PREFIX: &str = "caudra://app/";
const TITLE_SEPARATOR: &str = " · ";

/// A notification about an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AppNotice {
    pub app: String,
    pub title: NoticeTitle,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NoticeTitle {
    /// What the app's handler titled it, which shows after the app's name.
    Handler(Option<String>),
    /// The server's own, which shows as it is.
    Server(String),
}

/// Where trigger handlers hand their notifications to the notifier.
#[derive(Clone)]
pub(crate) struct AppNotices(Sender<AppNotice>);

/// Too many notifications wait for the notifier.
#[derive(Debug)]
pub(crate) struct NoticesBusy;

impl AppNotices {
    pub(crate) fn channel() -> (Self, Receiver<AppNotice>) {
        let (sender, receiver) = mpsc::channel(MAX_WAITING);
        (Self(sender), receiver)
    }

    pub(crate) fn send(&self, notice: AppNotice) -> Result<(), NoticesBusy> {
        self.0.try_send(notice).map_err(|_| NoticesBusy)
    }
}

impl AppNotice {
    /// The key of the `number`th notification the notifier pushed, which no other shares.
    pub(super) fn key(&self, number: u64) -> String {
        format!("{ID_PREFIX}{}{ID_SEPARATOR}{number}", self.app)
    }
}

#[derive(Serialize)]
struct Payload<'a> {
    id: &'a str,
    title: String,
    body: &'a str,
    url: String,
    #[serde(skip_serializing_if = "Not::not")]
    quiet: bool,
    seq: u64,
    at: i64,
    alert: Alert,
}

/// The JSON the push of `notice` under `key` carries, shown without sound when `quiet`. The
/// app's name leads its title, so no app passes for another or for a session.
pub(super) fn payload(
    notice: &AppNotice,
    key: &str,
    stamp: &Stamp,
    quiet: bool,
) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(&Payload {
        id: key,
        title: match &notice.title {
            NoticeTitle::Handler(Some(title)) => format!("{}{TITLE_SEPARATOR}{title}", notice.app),
            NoticeTitle::Handler(None) => notice.app.clone(),
            NoticeTitle::Server(title) => title.clone(),
        },
        body: &notice.text,
        url: format!("{URL_PREFIX}{}", notice.app),
        quiet,
        seq: stamp.seq,
        at: stamp.at,
        alert: Alert::App,
    })
}

#[cfg(test)]
mod tests {
    use caudra_apps::meta::MAX_NAME_BYTES;
    use caudra_apps::notify::{MAX_NOTIFICATION_BYTES, MAX_TITLE_BYTES};

    use super::{AppNotice, NoticeTitle, payload};
    use crate::push::ledger::Stamp;
    use crate::push::live::LIVE_BUDGET_BYTES;

    const ESCAPED: &str = "\"";

    #[test]
    fn the_largest_notice_fits_a_push() {
        let notice = AppNotice {
            app: "a".repeat(MAX_NAME_BYTES),
            title: NoticeTitle::Handler(Some(ESCAPED.repeat(MAX_TITLE_BYTES))),
            text: ESCAPED.repeat(MAX_NOTIFICATION_BYTES),
        };
        let stamp = Stamp {
            seq: u64::MAX,
            at: i64::MIN,
        };

        let pushed = payload(&notice, &notice.key(u64::MAX), &stamp, true).unwrap();

        assert!(pushed.len() <= LIVE_BUDGET_BYTES, "{}", pushed.len());
    }
}
