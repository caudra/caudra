//! Each installed app's health as the server last assessed it. It is assessed again when the
//! app's clocks move, and every app's when what apps depend on may have changed: the stamp of
//! their dependencies moved, or [`RECHECK_EVERY`] passed for what the stamp does not watch. Each
//! change of an app's health or reasons moves its health clock, which the events stream tells, so
//! a page reads the app again. An app that starts to fail or to need setup, from neither, is
//! pushed to the user's devices once, while push is on; it is pushed again only after it left
//! both. What the server first assesses after it starts, and a newly installed app, push nothing.

use std::collections::BTreeMap;
use std::mem;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use caudra_agent::apps::health::{Dependencies, DependencyStamp, assessments};
use caudra_apps::health::{Assessment, Health, Reason};
use caudra_apps::notify::MAX_NOTIFICATION_BYTES;
use caudra_apps::{AppClock, Apps, InvokeError};
use caudra_storage::StateDir;

use crate::app_triggers::now_ms;
use crate::push::{AppNotice, AppNotices, NoticeTitle};

/// How long the dependencies the stamp does not watch, such as the active decision endpoint, go
/// without being read.
const RECHECK_EVERY: Duration = Duration::from_secs(60);
const NEEDS_SETUP_TITLE: &str = "needs setup";
const FAILING_TITLE: &str = "is failing";

pub(crate) struct HealthWatch {
    state_dir: StateDir,
    /// `None` while the server pushes nothing.
    notices: Option<AppNotices>,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    stamp: Option<DependencyStamp>,
    read_at: Option<Instant>,
    apps: BTreeMap<String, Kept>,
}

struct Kept {
    clock: AppClock,
    health: Health,
    reasons: Vec<Reason>,
    /// Moves each time `health` or `reasons` change.
    health_clock: u64,
}

impl HealthWatch {
    pub(crate) fn new(state_dir: StateDir, notices: Option<AppNotices>) -> Self {
        Self {
            state_dir,
            notices,
            seen: Mutex::default(),
        }
    }

    /// Each app of `clocks` by name with its health clock, once the apps whose clocks moved, or
    /// every app when its dependencies may have changed, were assessed again. Blocks.
    pub(crate) fn check(&self, apps: &Apps, clocks: &[AppClock]) -> BTreeMap<String, u64> {
        let mut seen = lock(&self.seen);
        if clocks.is_empty() {
            seen.apps.clear();
            return BTreeMap::new();
        }
        let stamp = DependencyStamp::read(&self.state_dir);
        let now = Instant::now();
        let stale = seen.stamp.as_ref() != Some(&stamp)
            || seen
                .read_at
                .is_none_or(|read_at| now.duration_since(read_at) >= RECHECK_EVERY);
        let moved = seen.apps.len() != clocks.len()
            || clocks.iter().any(|clock| {
                seen.apps
                    .get(&clock.name)
                    .is_none_or(|kept| kept.clock != *clock)
            });
        if stale || moved {
            match self.assess(apps) {
                Ok(assessed) => {
                    for notice in seen.observe(clocks, &assessed) {
                        self.push(notice);
                    }
                    seen.stamp = Some(stamp);
                    seen.read_at = Some(now);
                }
                Err(error) => tracing::warn!(%error, "could not assess the apps' health"),
            }
        }
        seen.apps
            .iter()
            .map(|(name, kept)| (name.clone(), kept.health_clock))
            .collect()
    }

    fn assess(&self, apps: &Apps) -> Result<BTreeMap<String, Assessment>, InvokeError> {
        let installed = apps.installed()?;
        let dependencies = Dependencies::read(&self.state_dir);
        assessments(apps, &installed, &dependencies, now_ms())
    }

    fn push(&self, notice: AppNotice) {
        let Some(notices) = &self.notices else {
            return;
        };
        if notices.send(notice).is_err() {
            tracing::warn!("dropped an app's health notification: too many wait to be pushed");
        }
    }
}

impl Seen {
    /// Keeps what `assessed` says of each app of `clocks`, and answers what to push of the apps
    /// that started to fail or to need setup.
    fn observe(
        &mut self,
        clocks: &[AppClock],
        assessed: &BTreeMap<String, Assessment>,
    ) -> Vec<AppNotice> {
        let mut before = mem::take(&mut self.apps);
        let mut notices = Vec::new();
        for clock in clocks {
            let Some(assessment) = assessed.get(&clock.name) else {
                continue;
            };
            let health_clock = match before.remove(&clock.name) {
                Some(kept) => {
                    if alarming(assessment.health) && !alarming(kept.health) {
                        notices.extend(notice(&clock.name, assessment));
                    }
                    let changed =
                        kept.health != assessment.health || kept.reasons != assessment.reasons;
                    kept.health_clock + u64::from(changed)
                }
                None => 0,
            };
            self.apps.insert(
                clock.name.clone(),
                Kept {
                    clock: clock.clone(),
                    health: assessment.health,
                    reasons: assessment.reasons.clone(),
                    health_clock,
                },
            );
        }
        notices
    }
}

fn alarming(health: Health) -> bool {
    matches!(health, Health::Failing | Health::NeedsSetup)
}

/// What to push of `app` now `assessment` says it fails or needs setup: its weightiest reason.
fn notice(app: &str, assessment: &Assessment) -> Option<AppNotice> {
    let said = match assessment.health {
        Health::Failing => FAILING_TITLE,
        _ => NEEDS_SETUP_TITLE,
    };
    let mut text = assessment.reasons.first()?.to_string();
    text.truncate(text.floor_char_boundary(MAX_NOTIFICATION_BYTES));
    Some(AppNotice {
        app: app.to_owned(),
        title: NoticeTitle::Server(format!("{app} {said}")),
        text,
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use caudra_agent::apps::shared;
    use caudra_apps::Bundle;
    use caudra_apps::health::{DecisionsCause, McpGoneCause};
    use caudra_storage::apps::{AppBinding, OccurrenceStatus, RunStatus};
    use caudra_storage::integrations::{
        ConnectionRecord, StoredSource, new_connection_id, save_connections,
    };
    use tempfile::tempdir;
    use test_case::test_case;
    use tokio::sync::mpsc::error::TryRecvError;

    use super::*;

    const APP: &str = "triage";
    const REVISION: &str = "digest";
    const ROLE: &str = "issues";
    const SERVER: &str = "linear";
    const TRIGGER: &str = "hourly";
    const TOOL: &str = "poll";
    const NEEDS_SETUP: &str = "triage needs setup";
    const FAILING: &str = "triage is failing";
    const DISABLED: &str = "mcp role issues: server linear is disabled";
    const RUN_FAILED: &str = "a run of poll failed";
    const TRIAGE: &str = "../caudra-apps/tests/examples/triage";
    const TRACKER: &str = "tracker";
    const JIRA: &str = "jira";
    const JIRA_HOST: &str = "acme.atlassian.net";
    const POST: &str = "POST";

    #[derive(Clone, Copy, Debug)]
    enum State {
        Ok,
        Disabled,
        NoEngine,
        RunFailed,
    }

    fn assessment(state: State) -> Assessment {
        let reasons = match state {
            State::Ok => Vec::new(),
            State::Disabled => vec![Reason::McpServerGone {
                role: ROLE.to_owned(),
                server: SERVER.to_owned(),
                cause: McpGoneCause::Disabled,
            }],
            State::NoEngine => vec![Reason::DecisionsUnavailable {
                cause: DecisionsCause::NotConfigured,
            }],
            State::RunFailed => vec![Reason::RunFailed {
                run: String::new(),
                tool: TOOL.to_owned(),
                status: RunStatus::Failed,
                error: None,
                finished_at: None,
            }],
        };
        Assessment {
            health: reasons.first().map_or(Health::Ok, Reason::health),
            reasons,
            changes_at: None,
        }
    }

    fn clock(activity_clock: u64) -> AppClock {
        AppClock {
            name: APP.to_owned(),
            revision: REVISION.to_owned(),
            state_clock: 0,
            activity_clock,
        }
    }

    /// The notices each assessment in turn pushes, by title and text, and the last health clock.
    fn observed(states: &[State]) -> (Vec<(String, String)>, u64) {
        let mut seen = Seen::default();
        let mut pushed = Vec::new();
        for (step, state) in states.iter().enumerate() {
            let assessed = BTreeMap::from([(APP.to_owned(), assessment(*state))]);
            let clocks = [clock(u64::try_from(step).unwrap())];
            pushed.extend(seen.observe(&clocks, &assessed).into_iter().map(|notice| {
                let NoticeTitle::Server(title) = notice.title else {
                    panic!("a health notice titles itself: {notice:?}");
                };
                (title, notice.text)
            }));
        }
        (pushed, seen.apps[APP].health_clock)
    }

    fn told(title: &str, text: &str) -> (String, String) {
        (title.to_owned(), text.to_owned())
    }

    #[test_case(&[State::Disabled], &[] ; "nothing_at_startup")]
    #[test_case(&[State::Ok, State::Disabled], &[(NEEDS_SETUP, DISABLED)] ; "needing_setup")]
    #[test_case(&[State::Ok, State::RunFailed], &[(FAILING, RUN_FAILED)] ; "failing")]
    #[test_case(&[State::Ok, State::Disabled, State::Disabled, State::NoEngine], &[(NEEDS_SETUP, DISABLED)] ; "once_while_it_needs_setup")]
    #[test_case(&[State::Ok, State::Disabled, State::RunFailed], &[(NEEDS_SETUP, DISABLED)] ; "not_again_from_setup_to_failing")]
    #[test_case(&[State::Ok, State::Disabled, State::Ok, State::Disabled], &[(NEEDS_SETUP, DISABLED), (NEEDS_SETUP, DISABLED)] ; "again_once_it_recovered")]
    fn an_app_is_pushed_once_as_it_starts_to_need_the_user(
        states: &[State],
        expected: &[(&str, &str)],
    ) {
        let expected: Vec<(String, String)> = expected
            .iter()
            .map(|(title, text)| told(title, text))
            .collect();

        assert_eq!(observed(states).0, expected);
    }

    #[test_case(&[State::Ok, State::Ok], 0 ; "unchanged")]
    #[test_case(&[State::Ok, State::Disabled], 1 ; "changed_health")]
    #[test_case(&[State::Ok, State::Disabled, State::NoEngine], 2 ; "changed_reasons")]
    fn the_health_clock_moves_as_the_assessment_changes(states: &[State], expected: u64) {
        assert_eq!(observed(states).1, expected);
    }

    #[test]
    fn a_trigger_failed_with_a_long_detail_fits_a_push() {
        let assessment = Assessment {
            health: Health::Failing,
            reasons: vec![Reason::TriggerFailed {
                trigger: TRIGGER.to_owned(),
                status: OccurrenceStatus::Failed,
                detail: Some("é".repeat(MAX_NOTIFICATION_BYTES)),
                at: 0,
            }],
            changes_at: None,
        };

        let pushed = notice(APP, &assessment).unwrap();

        assert!(pushed.text.len() <= MAX_NOTIFICATION_BYTES);
    }

    fn connection(id: &str) -> ConnectionRecord {
        ConnectionRecord {
            id: id.to_owned(),
            integration: JIRA.to_owned(),
            host: JIRA_HOST.to_owned(),
            source: StoredSource::Token,
            account: None,
            fields: BTreeMap::new(),
        }
    }

    #[test]
    fn a_dependency_changed_moves_the_health_clock_and_pushes_once() {
        let temp = tempdir().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let id = new_connection_id();
        save_connections(&state, &[connection(&id)]).unwrap();
        let apps = shared(&state).unwrap();
        let triage = Bundle::read(&Path::new(env!("CARGO_MANIFEST_DIR")).join(TRIAGE)).unwrap();
        apps.publish(
            &triage,
            None,
            &[AppBinding {
                role: TRACKER.to_owned(),
                service: JIRA.to_owned(),
                connection: id.clone(),
                label: id.clone(),
                identity: String::new(),
                methods: vec![POST.to_owned()],
                revision: String::new(),
                granted_at: 0,
            }],
        )
        .unwrap();
        let (notices, mut pushed) = AppNotices::channel();
        let watch = HealthWatch::new(state.clone(), Some(notices));
        let check = || watch.check(&apps, &apps.clocks().unwrap())[APP];

        let seeded = check();
        save_connections(&state, &[]).unwrap();
        let removed = check();
        let again = check();

        assert_eq!((seeded, removed, again), (0, 1, 1));
        let notice = pushed.try_recv().unwrap();
        assert_eq!(notice.title, NoticeTitle::Server(NEEDS_SETUP.to_owned()));
        assert!(notice.text.contains(TRACKER), "{notice:?}");
        assert_eq!(pushed.try_recv().unwrap_err(), TryRecvError::Empty);
    }
}
