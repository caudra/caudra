//! What a device's notification policy makes of an alert: sent as it is,
//! sent without sound, kept for a digest, or held back for a muted or
//! snoozed session. Asks for permission or an answer always come through
//! at once, so nothing that waits on the user waits for a digest.
//!
//! A digest is one alert per device that sums up the turns that finished
//! while it was collecting: [`DIGEST_WINDOW`] after the first, or when the
//! quiet hours that held the first end. One due inside quiet hours waits
//! for them to end. Each wake-up of the notifier works out again when a
//! digest is due, so a change of quiet hours moves or releases it at once.
//! The server keeps digests in memory only, so a restart
//! drops the one collecting, and the app's home still lists each finished
//! turn as new.

use std::collections::HashMap;
use std::mem;
use std::time::Duration;

use caudra_storage::id::SessionId;
use jiff::Timestamp;

use super::triggers::Alert;
use crate::devices::DeviceId;
use crate::notification_policy::{Completions, DevicePolicy, SessionPolicy};

/// How long a digest collects outside quiet hours.
pub(super) const DIGEST_WINDOW: Duration = Duration::from_secs(15 * 60);

/// What a device gets of one alert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    /// Sent now, `quiet` without sound or a heads-up banner.
    Send { quiet: bool },
    /// Kept for the device's digest, due no later than `until`.
    Collect { until: Timestamp },
    /// Never sent: the device mutes or snoozes the session.
    Withhold,
}

impl Verdict {
    /// Whether the alert goes out now quiet, or none when it does not go
    /// out now.
    pub(super) fn sent_quiet(self) -> Option<bool> {
        match self {
            Self::Send { quiet } => Some(quiet),
            Self::Collect { .. } | Self::Withhold => None,
        }
    }
}

/// What `alert` of a session the device set `session` for comes to under
/// `policy` at `now`.
pub(super) fn verdict(
    policy: &DevicePolicy,
    session: SessionPolicy,
    alert: Alert,
    now: Timestamp,
) -> Verdict {
    if session.holds(now) {
        return Verdict::Withhold;
    }
    if matches!(
        alert,
        Alert::Permission
            | Alert::Question
            | Alert::Plan
            | Alert::Secret
            | Alert::Provider
            | Alert::Quota
            | Alert::Browser
            | Alert::Desktop
    ) {
        return Verdict::Send { quiet: false };
    }
    if let Some(until) = policy.quiet_until(now) {
        return Verdict::Collect { until };
    }
    match (alert, policy.completions) {
        (Alert::Finished, Completions::Silent) => Verdict::Send { quiet: true },
        (Alert::Finished, Completions::Digest) => Verdict::Collect {
            until: now + DIGEST_WINDOW,
        },
        _ => Verdict::Send { quiet: false },
    }
}

/// One session's latest alert in a digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Collected {
    pub node: String,
    pub session: SessionId,
    pub alert: Alert,
}

struct Digest {
    /// When it collected its first alert.
    first: Timestamp,
    due: Timestamp,
    collected: Vec<Collected>,
}

/// Each device's digest while it collects.
#[derive(Default)]
pub(super) struct Digests(HashMap<DeviceId, Digest>);

impl Digests {
    /// Adds `alert` to `device`'s digest at `now`, due no later than
    /// `until`. A session in it already keeps its latest alert.
    pub(super) fn collect(
        &mut self,
        device: DeviceId,
        alert: Collected,
        now: Timestamp,
        until: Timestamp,
    ) {
        let digest = self.0.entry(device).or_insert_with(|| Digest {
            first: now,
            due: until,
            collected: Vec::new(),
        });
        digest.due = digest.due.min(until);
        match digest
            .collected
            .iter_mut()
            .find(|collected| collected.node == alert.node && collected.session == alert.session)
        {
            Some(collected) => collected.alert = alert.alert,
            None => digest.collected.push(alert),
        }
    }

    /// When the next digest is due.
    pub(super) fn next_due(&self) -> Option<Timestamp> {
        self.0.values().map(|digest| digest.due).min()
    }

    /// The digests due at `now`. One whose device `quiet_until` says is in
    /// quiet hours is due when they end. Any other is due
    /// [`DIGEST_WINDOW`] after its first alert at the latest, so quiet
    /// hours turned off or moved release what they held.
    pub(super) fn take_due(
        &mut self,
        now: Timestamp,
        quiet_until: impl Fn(&DeviceId) -> Option<Timestamp>,
    ) -> Vec<(DeviceId, Vec<Collected>)> {
        let mut due = Vec::new();
        self.0.retain(|device, digest| {
            digest.due = match quiet_until(device) {
                Some(end) => end,
                None => digest.due.min(digest.first + DIGEST_WINDOW),
            };
            if digest.due > now {
                return true;
            }
            due.push((device.clone(), mem::take(&mut digest.collected)));
            false
        });
        due
    }

    /// Drops the digests of devices no longer in `devices`.
    pub(super) fn forget_all_but(&mut self, devices: &[DeviceId]) {
        self.0.retain(|device, _| devices.contains(device));
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use caudra_storage::id::SessionId;
    use jiff::{SignedDuration, Timestamp};
    use test_case::test_case;

    use super::{Collected, DIGEST_WINDOW, Digests, Verdict, verdict};
    use crate::devices::DeviceId;
    use crate::notification_policy::{Completions, DevicePolicy, QuietHours, SessionPolicy};
    use crate::push::triggers::Alert;

    const NOW: &str = "2026-11-19T23:00:00Z";
    const MORNING: &str = "2026-11-20T07:00:00Z";
    const NIGHT_START: u16 = 22 * 60;
    const MORNING_END: u16 = 7 * 60;
    const UTC: &str = "UTC";
    const NODE: &str = "self";
    const DEVICE_BYTES: usize = 16;
    const ONE_DEVICE: u8 = 1;
    const OTHER_DEVICE: u8 = 2;
    const MINUTE: SignedDuration = SignedDuration::from_secs(60);
    const MUTED: SessionPolicy = SessionPolicy {
        muted: true,
        snoozed_until: None,
    };
    const ANY: SessionPolicy = SessionPolicy {
        muted: false,
        snoozed_until: None,
    };

    fn now() -> Timestamp {
        NOW.parse().unwrap()
    }

    fn finished(session: SessionId, alert: Alert) -> Collected {
        Collected {
            node: NODE.to_owned(),
            session,
            alert,
        }
    }

    fn device(fill: u8) -> DeviceId {
        DeviceId::try_from(URL_SAFE_NO_PAD.encode([fill; DEVICE_BYTES])).unwrap()
    }

    fn policy(quiet: bool, completions: Completions) -> DevicePolicy {
        DevicePolicy {
            quiet_hours: quiet.then(|| QuietHours {
                start: NIGHT_START,
                end: MORNING_END,
                time_zone: UTC.to_owned(),
            }),
            completions,
        }
    }

    fn snoozed_for(minutes: i32) -> SessionPolicy {
        SessionPolicy {
            muted: false,
            snoozed_until: Some(now() + MINUTE * minutes),
        }
    }

    #[test_case(policy(true, Completions::Digest), ANY, Alert::Permission, Verdict::Send { quiet: false } ; "permission_in_quiet_hours")]
    #[test_case(policy(true, Completions::Silent), ANY, Alert::Question, Verdict::Send { quiet: false } ; "question_in_quiet_hours")]
    #[test_case(policy(true, Completions::Digest), ANY, Alert::Plan, Verdict::Send { quiet: false } ; "plan_in_quiet_hours")]
    #[test_case(policy(true, Completions::Digest), ANY, Alert::Secret, Verdict::Send { quiet: false } ; "secret_in_quiet_hours")]
    #[test_case(policy(true, Completions::Sound), ANY, Alert::Finished, Verdict::Collect { until: MORNING.parse().unwrap() } ; "finished_in_quiet_hours")]
    #[test_case(policy(true, Completions::Sound), ANY, Alert::Failed, Verdict::Collect { until: MORNING.parse().unwrap() } ; "failed_in_quiet_hours")]
    #[test_case(policy(false, Completions::Silent), ANY, Alert::Finished, Verdict::Send { quiet: true } ; "finished_silently")]
    #[test_case(policy(false, Completions::Silent), ANY, Alert::Failed, Verdict::Send { quiet: false } ; "failure_is_never_routine")]
    #[test_case(policy(false, Completions::Digest), ANY, Alert::Finished, Verdict::Collect { until: now() + DIGEST_WINDOW } ; "finished_for_a_digest")]
    #[test_case(policy(false, Completions::Sound), ANY, Alert::Finished, Verdict::Send { quiet: false } ; "finished_as_any_alert")]
    #[test_case(policy(false, Completions::Sound), MUTED, Alert::Permission, Verdict::Withhold ; "muted_session")]
    #[test_case(policy(false, Completions::Sound), snoozed_for(1), Alert::Question, Verdict::Withhold ; "snoozed_session")]
    #[test_case(policy(false, Completions::Sound), snoozed_for(1), Alert::Plan, Verdict::Withhold ; "snoozed_plan")]
    #[test_case(policy(false, Completions::Sound), snoozed_for(1), Alert::Secret, Verdict::Withhold ; "snoozed_secret")]
    #[test_case(policy(false, Completions::Sound), snoozed_for(0), Alert::Finished, Verdict::Send { quiet: false } ; "snooze_expired")]
    fn policy_decides_each_alert(
        policy: DevicePolicy,
        session: SessionPolicy,
        alert: Alert,
        expected: Verdict,
    ) {
        assert_eq!(verdict(&policy, session, alert, now()), expected);
    }

    #[test]
    fn a_snooze_lets_alerts_through_once_it_ends() {
        let snoozed = snoozed_for(1);
        let policy = DevicePolicy::default();

        let during = verdict(&policy, snoozed, Alert::Permission, now());
        let after = verdict(&policy, snoozed, Alert::Permission, now() + MINUTE);

        assert_eq!(during, Verdict::Withhold);
        assert_eq!(after, Verdict::Send { quiet: false });
    }

    #[test]
    fn a_digest_sums_up_each_session_once_when_due() {
        let mut digests = Digests::default();
        let first = SessionId::generate();
        let second = SessionId::generate();
        let due = now() + DIGEST_WINDOW;
        digests.collect(
            device(ONE_DEVICE),
            finished(first, Alert::Finished),
            now(),
            due,
        );
        digests.collect(
            device(ONE_DEVICE),
            finished(second, Alert::Finished),
            now(),
            due + MINUTE,
        );
        digests.collect(
            device(ONE_DEVICE),
            finished(first, Alert::Failed),
            now(),
            due + MINUTE,
        );

        let early = digests.take_due(due - MINUTE, |_| None);
        let sent = digests.take_due(due, |_| None);

        assert!(early.is_empty());
        assert_eq!(
            sent,
            [(
                device(ONE_DEVICE),
                vec![
                    Collected {
                        node: NODE.to_owned(),
                        session: first,
                        alert: Alert::Failed
                    },
                    Collected {
                        node: NODE.to_owned(),
                        session: second,
                        alert: Alert::Finished
                    },
                ]
            )]
        );
        assert_eq!(digests.next_due(), None);
    }

    #[test]
    fn a_digest_due_in_quiet_hours_waits_for_them_to_end() {
        let mut digests = Digests::default();
        let morning: Timestamp = MORNING.parse().unwrap();
        digests.collect(
            device(ONE_DEVICE),
            finished(SessionId::generate(), Alert::Finished),
            now(),
            now(),
        );

        assert!(digests.take_due(now(), |_| Some(morning)).is_empty());
        assert_eq!(digests.next_due(), Some(morning));
        assert_eq!(digests.take_due(morning, |_| None).len(), 1);
    }

    #[test]
    fn quiet_hours_turned_off_release_a_held_digest_within_the_window() {
        let mut digests = Digests::default();
        let morning: Timestamp = MORNING.parse().unwrap();
        digests.collect(
            device(ONE_DEVICE),
            finished(SessionId::generate(), Alert::Finished),
            now(),
            morning,
        );

        assert!(digests.take_due(now() + MINUTE, |_| None).is_empty());
        assert_eq!(digests.next_due(), Some(now() + DIGEST_WINDOW));
        assert_eq!(digests.take_due(now() + DIGEST_WINDOW, |_| None).len(), 1);
    }

    #[test]
    fn quiet_hours_moved_hold_a_digest_until_their_new_end() {
        let mut digests = Digests::default();
        let morning: Timestamp = MORNING.parse().unwrap();
        let later = morning + MINUTE * 60;
        digests.collect(
            device(ONE_DEVICE),
            finished(SessionId::generate(), Alert::Finished),
            now(),
            morning,
        );

        assert!(digests.take_due(morning, |_| Some(later)).is_empty());
        assert_eq!(digests.next_due(), Some(later));
    }

    #[test]
    fn a_signed_out_device_loses_its_digest() {
        let mut digests = Digests::default();
        for fill in [ONE_DEVICE, OTHER_DEVICE] {
            digests.collect(
                device(fill),
                finished(SessionId::generate(), Alert::Finished),
                now(),
                now(),
            );
        }

        digests.forget_all_but(&[device(OTHER_DEVICE)]);

        let sent = digests.take_due(now(), |_| None);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, device(OTHER_DEVICE));
    }
}
