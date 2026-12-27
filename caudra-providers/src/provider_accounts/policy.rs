//! The pure rules that pick a provider account for a request: switching thresholds,
//! billing eligibility, cache-warm stickiness, and the three strategies. Callers
//! pass what they know about each provider account and the time; nothing here reads a
//! clock or storage.

use super::quota::{QuotaWindow, WindowKind};
use super::route::{ProviderAccountTier, SwitchReason};
use crate::model::Billing;

/// Paced keeps a lineage on its provider account at a cold point unless another one is
/// this many points further under its schedule.
pub const PACE_MARGIN: f32 = 10.0;
const FULL_PERCENT: f32 = 100.0;
/// Slack this close is a tie.
const SLACK_TIE: f32 = 0.5;
const UNKNOWN_SLACK: f32 = 0.0;
/// The tiers a cold point chooses from, best first.
const OPEN_TIERS: [ProviderAccountTier; 2] =
    [ProviderAccountTier::Healthy, ProviderAccountTier::Low];
const ALL_TIERS: [ProviderAccountTier; 3] = [
    ProviderAccountTier::Healthy,
    ProviderAccountTier::Low,
    ProviderAccountTier::Spent,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Strategy {
    /// Use the provider account whose quota resets soonest, so none of it expires unused.
    #[default]
    Drain,
    /// Fail over in priority order, and return to the primary after its reset.
    Ordered,
    /// Spread load by schedule, so capacity about to reset is used first.
    Paced,
}

/// Percent left in a watched window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    /// Below this a provider account is spent, and a lineage leaves it even mid-cache.
    pub switch_below: f32,
    /// Below this a lineage leaves only once its cache is already cold.
    pub prefer_below: f32,
}

/// Why a provider account cannot take a request at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unusable {
    SignedOut,
    AuthFailed,
    ModelUnsupported,
    /// Kept for the nodes a hub lends it to.
    LendOnly,
    /// The space of the request does not allow it.
    Blocked,
}

/// One provider account of the pool as the router knows it right now.
#[derive(Debug, Clone)]
pub struct Candidate<'a> {
    pub name: &'a str,
    pub billing: Billing,
    /// A metered provider account Auto may move a subscription lineage onto once every
    /// subscription is spent.
    pub fallback: bool,
    pub unusable: Option<Unusable>,
    pub windows: &'a [QuotaWindow],
    /// Epoch milliseconds until which the provider refuses this provider account.
    pub blocked_until: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection<'a> {
    Auto,
    Pinned(&'a str),
}

/// Where a conversation lineage stands with its prompt cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lineage<'a> {
    /// No request yet. A child lineage names its session's provider account.
    New { parent: Option<&'a str> },
    /// The cache on `current` is gone, so a move costs nothing.
    Cold { current: &'a str },
    /// The cache on `current` is warm.
    Warm { current: &'a str },
}

impl<'a> Lineage<'a> {
    fn current(self) -> Option<&'a str> {
        match self {
            Self::New { .. } => None,
            Self::Cold { current } | Self::Warm { current } => Some(current),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PolicyInput<'a> {
    /// In priority order.
    pub candidates: &'a [Candidate<'a>],
    pub selection: Selection<'a>,
    pub strategy: Strategy,
    pub thresholds: Thresholds,
    /// The `switching.windows` names to watch, or every window when `None`.
    pub watched: Option<&'a [&'a str]>,
    pub model_id: &'a str,
    pub lineage: Lineage<'a>,
    pub now_ms: u64,
}

/// Where one provider account stands for one model.
#[derive(Debug, Clone, PartialEq)]
pub struct Assessment {
    pub tier: ProviderAccountTier,
    /// Percent left in the tightest counted window, `None` when none is known.
    pub left: Option<f32>,
    pub tightest: Option<WindowKind>,
    /// Percent used of the tightest window.
    pub used: Option<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// `switch` is set when the lineage moves off another account, and
    /// `exhausted` when the chosen provider account is spent and the request waits.
    Use {
        index: usize,
        switch: Option<SwitchReason>,
        exhausted: bool,
    },
    NoProviderAccount {
        reason: NoProviderAccountReason,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum NoProviderAccountReason {
    Empty,
    PinnedMissing,
    PinnedUnusable(Unusable),
    NothingUsable,
}

/// How far a provider account runs under its schedule, and when the window that
/// binds it resets.
struct Pace {
    slack: f32,
    resets_at: Option<u64>,
}

/// Unknown windows are optimistic: a provider account with none counted is healthy.
pub fn assess(
    candidate: &Candidate,
    thresholds: Thresholds,
    watched: Option<&[&str]>,
    model_id: &str,
    now_ms: u64,
) -> Assessment {
    let tightest = counted(candidate.windows, watched, model_id)
        .map(|window| (window, window.left_percent(now_ms)))
        .min_by(|(_, first), (_, second)| first.total_cmp(second));
    let left = tightest.map(|(_, left)| left);
    let tier = match left {
        _ if is_blocked(candidate, now_ms) => ProviderAccountTier::Spent,
        Some(left) if left < thresholds.switch_below => ProviderAccountTier::Spent,
        Some(left) if left < thresholds.prefer_below => ProviderAccountTier::Low,
        _ => ProviderAccountTier::Healthy,
    };
    Assessment {
        tier,
        left,
        tightest: tightest.map(|(window, _)| window.kind.clone()),
        used: left.map(|left| FULL_PERCENT - left),
    }
}

pub fn decide(input: &PolicyInput) -> Decision {
    if input.candidates.is_empty() {
        return no_provider_account(NoProviderAccountReason::Empty);
    }
    let pool = Pool::new(input);
    match input.selection {
        Selection::Pinned(name) => pool.pinned(name),
        Selection::Auto => pool.auto(),
    }
}

/// Other usable provider accounts the user could move to from `current`, best first,
/// for the exhaustion card. Metered provider accounts are offered whatever their
/// `fallback`, since the user decides.
pub fn alternatives(input: &PolicyInput, current: usize) -> Vec<usize> {
    let pool = Pool::new(input);
    let others: Vec<usize> = pool
        .usable_indices()
        .filter(|index| *index != current)
        .collect();
    ALL_TIERS
        .into_iter()
        .flat_map(|tier| pool.ranked(pool.of_tier(&others, tier)))
        .collect()
}

/// The provider account Auto gives a new conversation now, whatever `input` selects,
/// and whether it is spent, so the conversation waits for its reset. `None`
/// while no provider account is usable.
pub fn next_up(input: &PolicyInput) -> Option<(usize, bool)> {
    let new = PolicyInput {
        selection: Selection::Auto,
        lineage: Lineage::New { parent: None },
        ..input.clone()
    };
    match decide(&new) {
        Decision::Use {
            index, exhausted, ..
        } => Some((index, exhausted)),
        Decision::NoProviderAccount { .. } => None,
    }
}

fn counted<'w>(
    windows: &'w [QuotaWindow],
    watched: Option<&[&str]>,
    model_id: &str,
) -> impl Iterator<Item = &'w QuotaWindow> {
    windows.iter().filter(move |window| {
        window.kind.applies_to(model_id)
            && watched.is_none_or(|names| {
                window
                    .kind
                    .config_name()
                    .is_some_and(|name| names.contains(&name))
            })
    })
}

fn is_blocked(candidate: &Candidate, now_ms: u64) -> bool {
    candidate.blocked_until.is_some_and(|until| until > now_ms)
}

fn no_provider_account(reason: NoProviderAccountReason) -> Decision {
    Decision::NoProviderAccount { reason }
}

struct Pool<'a> {
    input: &'a PolicyInput<'a>,
    assessments: Vec<Assessment>,
}

impl<'a> Pool<'a> {
    fn new(input: &'a PolicyInput<'a>) -> Self {
        let assessments = input
            .candidates
            .iter()
            .map(|candidate| {
                assess(
                    candidate,
                    input.thresholds,
                    input.watched,
                    input.model_id,
                    input.now_ms,
                )
            })
            .collect();
        Self { input, assessments }
    }

    fn pinned(&self, name: &str) -> Decision {
        let Some(index) = self.position(name) else {
            return no_provider_account(NoProviderAccountReason::PinnedMissing);
        };
        if let Some(unusable) = self.input.candidates[index].unusable {
            return no_provider_account(NoProviderAccountReason::PinnedUnusable(unusable));
        }
        let moved = self
            .input
            .lineage
            .current()
            .is_some_and(|current| current != name);
        Decision::Use {
            index,
            switch: moved.then_some(SwitchReason::Selected),
            exhausted: self.tier(index) == ProviderAccountTier::Spent,
        }
    }

    fn auto(&self) -> Decision {
        let eligible = self.eligible();
        let current = self
            .input
            .lineage
            .current()
            .and_then(|name| self.position(name));
        let choice = match self.input.lineage {
            Lineage::Warm { .. } => {
                let open: Vec<usize> = eligible
                    .iter()
                    .copied()
                    .filter(|index| self.tier(*index) != ProviderAccountTier::Spent)
                    .collect();
                current
                    .filter(|index| open.contains(index))
                    .or_else(|| self.best(&open))
            }
            Lineage::Cold { .. } => self.cold_choice(&eligible, current),
            Lineage::New { parent } => parent
                .and_then(|name| self.position(name))
                .filter(|index| {
                    eligible.contains(index) && self.tier(*index) == ProviderAccountTier::Healthy
                })
                .or_else(|| self.cold_choice(&eligible, None)),
        };
        match choice {
            Some(index) => self.chosen(index, current, false),
            None => self.exhausted(&eligible, current),
        }
    }

    /// The best healthy provider account, else the best low one. The current provider account
    /// stays when it is low among low ones, or within the pace margin.
    fn cold_choice(&self, eligible: &[usize], current: Option<usize>) -> Option<usize> {
        OPEN_TIERS.into_iter().find_map(|tier| {
            let group = self.of_tier(eligible, tier);
            let best = self.best(&group)?;
            let kept = current.filter(|current| {
                group.contains(current)
                    && (tier == ProviderAccountTier::Low || self.within_pace_margin(*current, best))
            });
            Some(kept.unwrap_or(best))
        })
    }

    /// Every eligible provider account is spent: wait on the current one, else on the
    /// strategy's best.
    fn exhausted(&self, eligible: &[usize], current: Option<usize>) -> Decision {
        match current
            .filter(|index| self.usable(*index))
            .or_else(|| self.best(eligible))
        {
            Some(index) => self.chosen(index, current, true),
            None => no_provider_account(NoProviderAccountReason::NothingUsable),
        }
    }

    fn chosen(&self, index: usize, current: Option<usize>, exhausted: bool) -> Decision {
        let moved = self.input.lineage.current().is_some() && current != Some(index);
        Decision::Use {
            index,
            switch: moved.then(|| self.leave_reason(current)),
            exhausted,
        }
    }

    /// A current provider account that is no longer in the pool counts as signed out.
    fn leave_reason(&self, current: Option<usize>) -> SwitchReason {
        let Some(index) = current else {
            return SwitchReason::AuthFailed;
        };
        let candidate = &self.input.candidates[index];
        match candidate.unusable {
            Some(Unusable::ModelUnsupported) => return SwitchReason::ModelUnsupported,
            Some(Unusable::SignedOut | Unusable::AuthFailed) => return SwitchReason::AuthFailed,
            Some(Unusable::LendOnly | Unusable::Blocked) => return SwitchReason::Selected,
            None if is_blocked(candidate, self.input.now_ms) => {
                return SwitchReason::RateLimited {
                    until_ms: candidate.blocked_until,
                };
            }
            None => {}
        }
        let assessment = &self.assessments[index];
        let (Some(window), Some(used)) = (assessment.tightest.clone(), assessment.used) else {
            return SwitchReason::Rebalanced;
        };
        let used_percent = used.round() as u8;
        match assessment.tier {
            ProviderAccountTier::Spent => SwitchReason::Spent {
                window,
                used_percent,
            },
            ProviderAccountTier::Low => SwitchReason::Low {
                window,
                used_percent,
            },
            ProviderAccountTier::Healthy => SwitchReason::Rebalanced,
        }
    }

    /// Provider accounts of the lineage's billing kind. A metered lineage may move to
    /// anything; a subscription one reaches a metered `fallback` only once
    /// every usable subscription is spent. A lineage on an account that its space
    /// blocks starts over like a new one.
    fn eligible(&self) -> Vec<usize> {
        let candidates = self.input.candidates;
        let anchor = match self.input.lineage {
            Lineage::New { parent } => parent,
            Lineage::Cold { current } | Lineage::Warm { current } => Some(current),
        };
        let on_subscription = anchor
            .and_then(|name| self.position(name))
            .filter(|index| candidates[*index].unusable != Some(Unusable::Blocked))
            .or_else(|| self.usable_indices().next())
            .is_some_and(|index| candidates[index].billing.is_subscription());
        if !on_subscription {
            return self.usable_indices().collect();
        }
        let subscriptions_spent = self
            .usable_indices()
            .filter(|index| candidates[*index].billing.is_subscription())
            .all(|index| self.tier(index) == ProviderAccountTier::Spent);
        self.usable_indices()
            .filter(|index| {
                let candidate = &candidates[*index];
                candidate.billing.is_subscription() || (subscriptions_spent && candidate.fallback)
            })
            .collect()
    }

    /// `group` is in priority order.
    fn best(&self, group: &[usize]) -> Option<usize> {
        match self.input.strategy {
            Strategy::Drain => group
                .iter()
                .copied()
                .min_by_key(|index| self.drain_reset(*index).unwrap_or(u64::MAX)),
            Strategy::Ordered => group.first().copied(),
            Strategy::Paced => group.iter().copied().reduce(|best, next| {
                if self.paces_ahead(next, best) {
                    next
                } else {
                    best
                }
            }),
        }
    }

    fn ranked(&self, mut group: Vec<usize>) -> Vec<usize> {
        let mut ranked = Vec::with_capacity(group.len());
        while let Some(best) = self.best(&group) {
            group.retain(|index| *index != best);
            ranked.push(best);
        }
        ranked
    }

    /// More slack wins; a tie goes to the earlier reset, then to priority.
    fn paces_ahead(&self, next: usize, best: usize) -> bool {
        let (next, best) = (self.pace(next), self.pace(best));
        if (next.slack - best.slack).abs() >= SLACK_TIE {
            return next.slack > best.slack;
        }
        match (next.resets_at, best.resets_at) {
            (Some(next), Some(best)) => next < best,
            (Some(_), None) => true,
            (None, _) => false,
        }
    }

    fn within_pace_margin(&self, current: usize, best: usize) -> bool {
        self.input.strategy == Strategy::Paced
            && self.pace(best).slack - self.pace(current).slack < PACE_MARGIN
    }

    /// The minimum of `elapsed% - used%` over counted windows whose schedule
    /// is known. A window past its reset has no known next reset.
    fn pace(&self, index: usize) -> Pace {
        let input = self.input;
        counted(
            input.candidates[index].windows,
            input.watched,
            input.model_id,
        )
        .filter_map(|window| {
            let elapsed = window.elapsed_percent(input.now_ms)?;
            Some(Pace {
                slack: elapsed - (FULL_PERCENT - window.left_percent(input.now_ms)),
                resets_at: window.resets_at.filter(|reset| *reset > input.now_ms),
            })
        })
        .min_by(|first, second| first.slack.total_cmp(&second.slack))
        .unwrap_or(Pace {
            slack: UNKNOWN_SLACK,
            resets_at: None,
        })
    }

    /// When every counted window has refilled: the latest reset still ahead.
    fn drain_reset(&self, index: usize) -> Option<u64> {
        let input = self.input;
        counted(
            input.candidates[index].windows,
            input.watched,
            input.model_id,
        )
        .filter_map(|window| window.resets_at.filter(|reset| *reset > input.now_ms))
        .max()
    }

    fn position(&self, name: &str) -> Option<usize> {
        self.input
            .candidates
            .iter()
            .position(|candidate| candidate.name == name)
    }

    fn usable(&self, index: usize) -> bool {
        self.input.candidates[index].unusable.is_none()
    }

    fn usable_indices(&self) -> impl Iterator<Item = usize> {
        (0..self.input.candidates.len()).filter(|index| self.usable(*index))
    }

    fn tier(&self, index: usize) -> ProviderAccountTier {
        self.assessments[index].tier
    }

    fn of_tier(&self, group: &[usize], tier: ProviderAccountTier) -> Vec<usize> {
        group
            .iter()
            .copied()
            .filter(|index| self.tier(*index) == tier)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::provider_accounts::quota::{CONFIG_FIVE_HOUR, CONFIG_MONTHLY, CONFIG_WEEKLY};

    const NOW_MS: u64 = 1_800_000_000_000;
    const HOUR_MS: u64 = 60 * 60 * 1000;
    const DAY_MS: u64 = 24 * HOUR_MS;
    const BLOCKED_UNTIL: u64 = NOW_MS + HOUR_MS;
    const SONNET: &str = "claude-sonnet-5";
    const OPUS: &str = "claude-opus-5-5";
    const OPUS_SCOPE: &str = "opus";
    const OTHER_WINDOW: &str = "2d";
    const PRIMARY: &str = "personal";
    const SECONDARY: &str = "work";
    const SPARE: &str = "spare";
    const METERED: &str = "api";
    const RETIRED: &str = "retired";
    const MISSING: &str = "gone";
    const THRESHOLDS: Thresholds = Thresholds {
        switch_below: 5.0,
        prefer_below: 20.0,
    };
    const FULL_DRAIN: Thresholds = Thresholds {
        switch_below: 0.0,
        prefer_below: 1.0,
    };
    const WATCH_FIVE_HOUR: &[&str] = &[CONFIG_FIVE_HOUR];
    const WATCH_WEEKLY: &[&str] = &[CONFIG_WEEKLY];
    const WATCH_NAMED: &[&str] = &[CONFIG_FIVE_HOUR, CONFIG_WEEKLY, CONFIG_MONTHLY];

    struct ProviderAccount {
        name: &'static str,
        billing: Billing,
        fallback: bool,
        unusable: Option<Unusable>,
        windows: Vec<QuotaWindow>,
        blocked_until: Option<u64>,
    }

    impl ProviderAccount {
        fn with(mut self, window: QuotaWindow) -> Self {
            self.windows.push(window);
            self
        }

        fn fallback(mut self) -> Self {
            self.fallback = true;
            self
        }

        fn blocked(mut self) -> Self {
            self.blocked_until = Some(BLOCKED_UNTIL);
            self
        }

        fn unusable(mut self, reason: Unusable) -> Self {
            self.unusable = Some(reason);
            self
        }

        fn candidate(&self) -> Candidate<'_> {
            Candidate {
                name: self.name,
                billing: self.billing,
                fallback: self.fallback,
                unusable: self.unusable,
                windows: &self.windows,
                blocked_until: self.blocked_until,
            }
        }
    }

    fn provider_account(name: &'static str, billing: Billing) -> ProviderAccount {
        ProviderAccount {
            name,
            billing,
            fallback: false,
            unusable: None,
            windows: Vec::new(),
            blocked_until: None,
        }
    }

    fn sub(name: &'static str) -> ProviderAccount {
        provider_account(name, Billing::Subscription)
    }

    fn metered(name: &'static str) -> ProviderAccount {
        provider_account(name, Billing::Api)
    }

    /// A five-hour window `hours_left` before its reset, so its elapsed share
    /// is `(5 - hours_left) * 20`.
    fn paced(used: f32, hours_left: u64) -> QuotaWindow {
        QuotaWindow::new(
            WindowKind::FiveHour,
            used,
            Some(NOW_MS + hours_left * HOUR_MS),
        )
    }

    fn five_hour(used: f32) -> QuotaWindow {
        paced(used, 1)
    }

    fn refilled(used: f32) -> QuotaWindow {
        QuotaWindow::new(WindowKind::FiveHour, used, Some(NOW_MS - 1))
    }

    fn weekly(used: f32) -> QuotaWindow {
        weekly_in(used, 1)
    }

    fn weekly_in(used: f32, days_left: u64) -> QuotaWindow {
        QuotaWindow::new(WindowKind::Weekly, used, Some(NOW_MS + days_left * DAY_MS))
    }

    fn weekly_refilled(used: f32) -> QuotaWindow {
        QuotaWindow::new(WindowKind::Weekly, used, Some(NOW_MS - 1))
    }

    fn opus_weekly(used: f32) -> QuotaWindow {
        QuotaWindow::new(
            WindowKind::WeeklyScoped(OPUS_SCOPE.to_owned()),
            used,
            Some(NOW_MS + DAY_MS),
        )
    }

    fn other(used: f32) -> QuotaWindow {
        QuotaWindow::new(WindowKind::Other(OTHER_WINDOW.to_owned()), used, None)
    }

    fn input<'a>(
        candidates: &'a [Candidate<'a>],
        selection: Selection<'a>,
        strategy: Strategy,
        lineage: Lineage<'a>,
    ) -> PolicyInput<'a> {
        PolicyInput {
            candidates,
            selection,
            strategy,
            thresholds: THRESHOLDS,
            watched: None,
            model_id: SONNET,
            lineage,
            now_ms: NOW_MS,
        }
    }

    fn run(
        provider_accounts: &[ProviderAccount],
        selection: Selection,
        strategy: Strategy,
        lineage: Lineage,
    ) -> Decision {
        let candidates: Vec<Candidate> = provider_accounts
            .iter()
            .map(ProviderAccount::candidate)
            .collect();
        decide(&input(&candidates, selection, strategy, lineage))
    }

    fn chose(index: usize, switch: Option<SwitchReason>) -> Decision {
        Decision::Use {
            index,
            switch,
            exhausted: false,
        }
    }

    fn waits(index: usize, switch: Option<SwitchReason>) -> Decision {
        Decision::Use {
            index,
            switch,
            exhausted: true,
        }
    }

    fn spent(used_percent: u8) -> Option<SwitchReason> {
        Some(SwitchReason::Spent {
            window: WindowKind::FiveHour,
            used_percent,
        })
    }

    fn low(used_percent: u8) -> Option<SwitchReason> {
        Some(SwitchReason::Low {
            window: WindowKind::FiveHour,
            used_percent,
        })
    }

    #[test_case(vec![], None, None, SONNET, (ProviderAccountTier::Healthy, None, None) ; "unknown_is_healthy")]
    #[test_case(vec![five_hour(50.0)], None, None, SONNET, (ProviderAccountTier::Healthy, Some(50.0), Some(WindowKind::FiveHour)) ; "half_used_is_healthy")]
    #[test_case(vec![five_hour(80.0)], None, None, SONNET, (ProviderAccountTier::Healthy, Some(20.0), Some(WindowKind::FiveHour)) ; "at_prefer_below_is_healthy")]
    #[test_case(vec![five_hour(85.0)], None, None, SONNET, (ProviderAccountTier::Low, Some(15.0), Some(WindowKind::FiveHour)) ; "under_prefer_below_is_low")]
    #[test_case(vec![five_hour(95.0)], None, None, SONNET, (ProviderAccountTier::Low, Some(5.0), Some(WindowKind::FiveHour)) ; "at_switch_below_is_low")]
    #[test_case(vec![five_hour(97.0)], None, None, SONNET, (ProviderAccountTier::Spent, Some(3.0), Some(WindowKind::FiveHour)) ; "under_switch_below_is_spent")]
    #[test_case(vec![five_hour(30.0), weekly(90.0)], None, None, SONNET, (ProviderAccountTier::Low, Some(10.0), Some(WindowKind::Weekly)) ; "tightest_window_decides")]
    #[test_case(vec![], Some(BLOCKED_UNTIL), None, SONNET, (ProviderAccountTier::Spent, None, None) ; "blocked_is_spent")]
    #[test_case(vec![], Some(NOW_MS), None, SONNET, (ProviderAccountTier::Healthy, None, None) ; "lifted_block_is_healthy")]
    #[test_case(vec![refilled(99.0)], None, None, SONNET, (ProviderAccountTier::Healthy, Some(100.0), Some(WindowKind::FiveHour)) ; "reset_window_is_full")]
    #[test_case(vec![opus_weekly(99.0)], None, None, SONNET, (ProviderAccountTier::Healthy, None, None) ; "scoped_window_skips_other_models")]
    #[test_case(vec![opus_weekly(99.0)], None, None, OPUS, (ProviderAccountTier::Spent, Some(1.0), Some(WindowKind::WeeklyScoped(OPUS_SCOPE.to_owned()))) ; "scoped_window_limits_its_model")]
    #[test_case(vec![weekly(99.0)], None, Some(WATCH_FIVE_HOUR), SONNET, (ProviderAccountTier::Healthy, None, None) ; "unwatched_window_is_ignored")]
    #[test_case(vec![opus_weekly(99.0)], None, Some(WATCH_WEEKLY), OPUS, (ProviderAccountTier::Spent, Some(1.0), Some(WindowKind::WeeklyScoped(OPUS_SCOPE.to_owned()))) ; "scoped_window_answers_to_weekly")]
    #[test_case(vec![other(99.0)], None, None, SONNET, (ProviderAccountTier::Spent, Some(1.0), Some(WindowKind::Other(OTHER_WINDOW.to_owned()))) ; "other_window_counts_when_watching_all")]
    #[test_case(vec![other(99.0)], None, Some(WATCH_NAMED), SONNET, (ProviderAccountTier::Healthy, None, None) ; "other_window_skipped_when_watching_names")]
    fn assess_places_provider_accounts_in_tiers(
        windows: Vec<QuotaWindow>,
        blocked_until: Option<u64>,
        watched: Option<&[&str]>,
        model_id: &str,
        expected: (ProviderAccountTier, Option<f32>, Option<WindowKind>),
    ) {
        let mut provider_account = sub(PRIMARY);
        provider_account.windows = windows;
        provider_account.blocked_until = blocked_until;
        let assessment = assess(
            &provider_account.candidate(),
            THRESHOLDS,
            watched,
            model_id,
            NOW_MS,
        );
        assert_eq!(
            (assessment.tier, assessment.left, assessment.tightest),
            expected
        );
    }

    #[test]
    fn assess_reports_the_tightest_share_used() {
        let provider_account = sub(PRIMARY).with(five_hour(30.0)).with(weekly(85.0));
        let assessment = assess(
            &provider_account.candidate(),
            THRESHOLDS,
            None,
            SONNET,
            NOW_MS,
        );
        assert_eq!(assessment.used, Some(85.0));
    }

    #[test_case(vec![sub(PRIMARY).with(five_hour(85.0)), sub(SECONDARY)], Lineage::Warm { current: PRIMARY }, chose(0, None) ; "warm_stays_on_a_low_provider_account")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(97.0)), sub(SECONDARY)], Lineage::Warm { current: PRIMARY }, chose(1, spent(97)) ; "warm_leaves_a_spent_provider_account")]
    #[test_case(vec![sub(PRIMARY).blocked(), sub(SECONDARY)], Lineage::Warm { current: PRIMARY }, chose(1, Some(SwitchReason::RateLimited { until_ms: Some(BLOCKED_UNTIL) })) ; "warm_leaves_a_blocked_provider_account")]
    #[test_case(vec![sub(PRIMARY).unusable(Unusable::SignedOut), sub(SECONDARY)], Lineage::Warm { current: PRIMARY }, chose(1, Some(SwitchReason::AuthFailed)) ; "warm_leaves_a_signed_out_provider_account")]
    #[test_case(vec![sub(PRIMARY).unusable(Unusable::ModelUnsupported), sub(SECONDARY)], Lineage::Warm { current: PRIMARY }, chose(1, Some(SwitchReason::ModelUnsupported)) ; "warm_leaves_an_unsupported_model")]
    #[test_case(vec![sub(PRIMARY).unusable(Unusable::LendOnly), sub(SECONDARY)], Lineage::Warm { current: PRIMARY }, chose(1, Some(SwitchReason::Selected)) ; "warm_leaves_a_lend_only_provider_account")]
    #[test_case(vec![sub(PRIMARY).unusable(Unusable::Blocked), metered(METERED)], Lineage::Warm { current: PRIMARY }, chose(1, Some(SwitchReason::Selected)) ; "warm_leaves_a_blocked_subscription_for_a_key")]
    #[test_case(vec![sub(PRIMARY).unusable(Unusable::Blocked), metered(METERED)], Lineage::New { parent: Some(PRIMARY) }, chose(1, None) ; "child_ignores_a_blocked_parent")]
    #[test_case(vec![sub(PRIMARY).unusable(Unusable::LendOnly), sub(SECONDARY)], Lineage::New { parent: None }, chose(1, None) ; "new_lineage_skips_a_lend_only_primary")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(97.0)), sub(SECONDARY).unusable(Unusable::LendOnly)], Lineage::Warm { current: PRIMARY }, waits(0, None) ; "a_spent_provider_account_never_fails_over_to_a_lend_only_one")]
    #[test_case(vec![sub(PRIMARY).unusable(Unusable::LendOnly), sub(SECONDARY).unusable(Unusable::LendOnly)], Lineage::New { parent: None }, Decision::NoProviderAccount { reason: NoProviderAccountReason::NothingUsable } ; "every_provider_account_lend_only")]
    #[test_case(vec![sub(PRIMARY), sub(SECONDARY)], Lineage::Warm { current: MISSING }, chose(0, Some(SwitchReason::AuthFailed)) ; "warm_leaves_a_removed_provider_account")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(97.0)), sub(SECONDARY).with(five_hour(85.0)), sub(SPARE)], Lineage::Warm { current: PRIMARY }, chose(1, spent(97)) ; "warm_takes_the_first_open_provider_account")]
    #[test_case(vec![sub(PRIMARY).with(refilled(99.0)), sub(SECONDARY)], Lineage::Warm { current: SECONDARY }, chose(1, None) ; "warm_stays_off_the_primary_after_its_reset")]
    #[test_case(vec![sub(PRIMARY), sub(SECONDARY)], Lineage::Cold { current: PRIMARY }, chose(0, None) ; "cold_stays_on_the_primary")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(85.0)), sub(SECONDARY)], Lineage::Cold { current: PRIMARY }, chose(1, low(85)) ; "cold_leaves_a_low_provider_account")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(85.0)), sub(SECONDARY).with(five_hour(90.0))], Lineage::Cold { current: SECONDARY }, chose(1, None) ; "cold_keeps_low_when_all_are_low")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(97.0)), sub(SECONDARY).with(five_hour(90.0))], Lineage::Cold { current: PRIMARY }, chose(1, spent(97)) ; "cold_spent_takes_a_low_provider_account")]
    #[test_case(vec![sub(PRIMARY).with(refilled(99.0)), sub(SECONDARY)], Lineage::Cold { current: SECONDARY }, chose(0, Some(SwitchReason::Rebalanced)) ; "cold_returns_to_the_primary_after_its_reset")]
    #[test_case(vec![sub(PRIMARY), sub(SECONDARY)], Lineage::New { parent: None }, chose(0, None) ; "new_lineage_takes_the_primary")]
    #[test_case(vec![sub(PRIMARY), sub(SECONDARY)], Lineage::New { parent: Some(SECONDARY) }, chose(1, None) ; "child_inherits_a_healthy_parent")]
    #[test_case(vec![sub(PRIMARY), sub(SECONDARY).with(five_hour(85.0))], Lineage::New { parent: Some(SECONDARY) }, chose(0, None) ; "child_ignores_a_low_parent")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(97.0)), metered(METERED)], Lineage::Warm { current: PRIMARY }, waits(0, None) ; "metered_needs_fallback")]
    #[test_case(vec![metered(METERED).fallback(), sub(PRIMARY).with(five_hour(97.0)), sub(SECONDARY).with(five_hour(85.0))], Lineage::Warm { current: PRIMARY }, chose(2, spent(97)) ; "fallback_waits_for_every_subscription")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(97.0)), sub(SECONDARY).with(five_hour(99.0)), metered(METERED).fallback()], Lineage::Warm { current: PRIMARY }, chose(2, spent(97)) ; "fallback_takes_over_when_every_subscription_is_spent")]
    #[test_case(vec![sub(PRIMARY), metered(METERED).fallback()], Lineage::Warm { current: METERED }, chose(1, None) ; "metered_lineage_stays_while_warm")]
    #[test_case(vec![sub(PRIMARY), metered(METERED).fallback()], Lineage::Cold { current: METERED }, chose(0, Some(SwitchReason::Rebalanced)) ; "metered_lineage_returns_to_a_subscription_when_cold")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(97.0)), sub(SECONDARY).with(five_hour(99.0))], Lineage::Warm { current: SECONDARY }, waits(1, None) ; "warm_all_spent_stays_and_waits")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(97.0)), sub(SECONDARY).with(five_hour(99.0))], Lineage::Cold { current: SECONDARY }, waits(1, None) ; "cold_all_spent_stays_and_waits")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(97.0)), sub(SECONDARY).with(five_hour(99.0))], Lineage::New { parent: None }, waits(0, None) ; "new_lineage_waits_on_the_first_spent_provider_account")]
    #[test_case(vec![sub(PRIMARY).unusable(Unusable::SignedOut), sub(SECONDARY).with(five_hour(99.0))], Lineage::Warm { current: PRIMARY }, waits(1, Some(SwitchReason::AuthFailed)) ; "signed_out_moves_to_a_spent_provider_account")]
    #[test_case(vec![sub(PRIMARY).unusable(Unusable::AuthFailed)], Lineage::Warm { current: PRIMARY }, Decision::NoProviderAccount { reason: NoProviderAccountReason::NothingUsable } ; "nothing_usable")]
    #[test_case(vec![], Lineage::New { parent: None }, Decision::NoProviderAccount { reason: NoProviderAccountReason::Empty } ; "no_provider_accounts")]
    fn auto_ordered_decides(
        provider_accounts: Vec<ProviderAccount>,
        lineage: Lineage<'static>,
        expected: Decision,
    ) {
        assert_eq!(
            run(
                &provider_accounts,
                Selection::Auto,
                Strategy::Ordered,
                lineage
            ),
            expected
        );
    }

    #[test_case(vec![sub(PRIMARY).with(paced(10.0, 4)), sub(SECONDARY).with(paced(30.0, 1))], Lineage::New { parent: None }, chose(1, None) ; "most_slack_wins")]
    #[test_case(vec![sub(PRIMARY).with(paced(10.0, 4)), sub(SECONDARY).with(paced(65.0, 1))], Lineage::Cold { current: PRIMARY }, chose(0, None) ; "margin_keeps_the_current_provider_account")]
    #[test_case(vec![sub(PRIMARY).with(paced(10.0, 4)), sub(SECONDARY).with(paced(30.0, 1))], Lineage::Cold { current: PRIMARY }, chose(1, Some(SwitchReason::Rebalanced)) ; "beyond_the_margin_rebalances")]
    #[test_case(vec![sub(PRIMARY).with(paced(0.0, 5)), sub(SECONDARY).with(paced(80.0, 1))], Lineage::New { parent: None }, chose(1, None) ; "tie_goes_to_the_earliest_reset")]
    #[test_case(vec![sub(PRIMARY), sub(SECONDARY)], Lineage::New { parent: None }, chose(0, None) ; "full_tie_goes_to_priority")]
    #[test_case(vec![sub(PRIMARY).with(paced(10.0, 4)), sub(SECONDARY).with(paced(30.0, 1))], Lineage::Warm { current: PRIMARY }, chose(0, None) ; "warm_ignores_slack")]
    #[test_case(vec![sub(PRIMARY).with(paced(97.0, 4)), sub(SECONDARY).with(paced(10.0, 4)), sub(SPARE).with(paced(30.0, 1))], Lineage::Warm { current: PRIMARY }, chose(2, spent(97)) ; "warm_spent_takes_the_most_slack")]
    #[test_case(vec![sub(PRIMARY).with(paced(90.0, 1)), sub(SECONDARY).with(weekly(81.0))], Lineage::Cold { current: PRIMARY }, chose(0, None) ; "cold_keeps_low_whatever_the_slack")]
    fn auto_paced_decides(
        provider_accounts: Vec<ProviderAccount>,
        lineage: Lineage<'static>,
        expected: Decision,
    ) {
        assert_eq!(
            run(
                &provider_accounts,
                Selection::Auto,
                Strategy::Paced,
                lineage
            ),
            expected
        );
    }

    #[test_case(vec![sub(PRIMARY).with(weekly_in(10.0, 6)), sub(SECONDARY).with(weekly_in(70.0, 2))], Lineage::New { parent: None }, chose(1, None) ; "soonest_reset_wins")]
    #[test_case(vec![sub(PRIMARY).with(weekly_in(10.0, 6)), sub(SECONDARY).with(weekly_in(70.0, 2))], Lineage::Cold { current: PRIMARY }, chose(1, Some(SwitchReason::Rebalanced)) ; "cold_moves_to_a_sooner_reset")]
    #[test_case(vec![sub(PRIMARY).with(weekly_in(10.0, 6)), sub(SECONDARY).with(weekly_in(70.0, 2))], Lineage::Warm { current: PRIMARY }, chose(0, None) ; "warm_ignores_the_reset")]
    #[test_case(vec![sub(PRIMARY).with(weekly_in(10.0, 6)), sub(SECONDARY).with(weekly_refilled(99.0))], Lineage::Cold { current: SECONDARY }, chose(0, Some(SwitchReason::Rebalanced)) ; "cold_moves_on_once_the_drained_provider_account_resets")]
    #[test_case(vec![sub(PRIMARY), sub(SECONDARY).with(weekly_in(50.0, 6))], Lineage::New { parent: None }, chose(1, None) ; "unknown_reset_sorts_last")]
    #[test_case(vec![sub(PRIMARY).with(weekly_in(10.0, 3)), sub(SECONDARY).with(weekly_in(60.0, 3))], Lineage::New { parent: None }, chose(0, None) ; "tie_goes_to_priority")]
    #[test_case(vec![sub(PRIMARY).with(weekly_in(85.0, 1)), sub(SECONDARY).with(weekly_in(10.0, 6))], Lineage::Cold { current: PRIMARY }, chose(1, Some(SwitchReason::Low { window: WindowKind::Weekly, used_percent: 85 })) ; "cold_leaves_a_low_provider_account_for_a_healthy_one")]
    #[test_case(vec![sub(PRIMARY).with(weekly_in(10.0, 2)).with(paced(50.0, 4)), sub(SECONDARY).with(weekly_in(10.0, 6)).with(paced(50.0, 1))], Lineage::New { parent: None }, chose(0, None) ; "five_hour_reset_does_not_decide")]
    fn auto_drain_decides(
        provider_accounts: Vec<ProviderAccount>,
        lineage: Lineage<'static>,
        expected: Decision,
    ) {
        assert_eq!(
            run(
                &provider_accounts,
                Selection::Auto,
                Strategy::Drain,
                lineage
            ),
            expected
        );
    }

    /// What a new conversation gets ignores the pin and the lineage asked
    /// about, and follows the strategy.
    #[test_case(Strategy::Drain, Some((1, false)) ; "drain_takes_the_sooner_reset")]
    #[test_case(Strategy::Ordered, Some((0, false)) ; "ordered_takes_the_first_in_order")]
    fn next_up_follows_the_strategy(strategy: Strategy, expected: Option<(usize, bool)>) {
        let provider_accounts = [
            sub(PRIMARY).with(weekly_in(10.0, 6)),
            sub(SECONDARY).with(weekly_in(70.0, 2)),
            sub(SPARE),
        ];
        let candidates: Vec<Candidate> = provider_accounts
            .iter()
            .map(ProviderAccount::candidate)
            .collect();
        let pinned = input(
            &candidates,
            Selection::Pinned(SPARE),
            strategy,
            Lineage::Warm { current: SPARE },
        );

        assert_eq!(next_up(&pinned), expected);
    }

    /// Once every provider account is spent, a new conversation still goes to one
    /// and waits for its reset, which the preview says rather than naming
    /// none.
    #[test]
    fn next_up_names_a_spent_provider_account_that_waits() {
        let provider_accounts = [
            sub(PRIMARY).with(five_hour(97.0)),
            sub(SECONDARY).with(five_hour(99.0)),
        ];
        let candidates: Vec<Candidate> = provider_accounts
            .iter()
            .map(ProviderAccount::candidate)
            .collect();

        let next = next_up(&input(
            &candidates,
            Selection::Auto,
            Strategy::Drain,
            Lineage::New { parent: None },
        ));

        assert_eq!(next.map(|(_, exhausted)| exhausted), Some(true));
    }

    #[test_case(Strategy::Drain ; "drain")]
    #[test_case(Strategy::Ordered ; "ordered")]
    #[test_case(Strategy::Paced ; "paced")]
    fn next_up_never_names_a_lend_only_provider_account(strategy: Strategy) {
        let provider_accounts = [
            sub(PRIMARY).unusable(Unusable::LendOnly),
            sub(SECONDARY).with(weekly_in(70.0, 2)),
        ];
        let candidates: Vec<Candidate> = provider_accounts
            .iter()
            .map(ProviderAccount::candidate)
            .collect();

        let next = next_up(&input(
            &candidates,
            Selection::Auto,
            strategy,
            Lineage::New { parent: None },
        ));

        assert_eq!(next, Some((1, false)));
    }

    #[test_case(sub(PRIMARY).with(weekly_in(99.0, 2)), Lineage::Warm { current: PRIMARY }, chose(0, None) ; "warm_stays_at_one_percent")]
    #[test_case(sub(PRIMARY).with(weekly_in(99.0, 2)), Lineage::Cold { current: PRIMARY }, chose(0, None) ; "cold_stays_at_one_percent")]
    #[test_case(sub(PRIMARY).with(weekly_in(100.0, 2)), Lineage::Warm { current: PRIMARY }, chose(0, None) ; "warm_stays_until_refused")]
    #[test_case(sub(PRIMARY).with(weekly_in(100.0, 2)).blocked(), Lineage::Warm { current: PRIMARY }, chose(1, Some(SwitchReason::RateLimited { until_ms: Some(BLOCKED_UNTIL) })) ; "refusal_moves_on")]
    fn full_drain_decides(drained: ProviderAccount, lineage: Lineage<'static>, expected: Decision) {
        let provider_accounts = [drained, sub(SECONDARY).with(weekly_in(0.0, 6))];
        let candidates: Vec<Candidate> = provider_accounts
            .iter()
            .map(ProviderAccount::candidate)
            .collect();
        let input = PolicyInput {
            thresholds: FULL_DRAIN,
            ..input(&candidates, Selection::Auto, Strategy::Drain, lineage)
        };
        assert_eq!(decide(&input), expected);
    }

    #[test_case(vec![sub(PRIMARY), sub(SECONDARY)], SECONDARY, Lineage::Warm { current: SECONDARY }, chose(1, None) ; "pinned_provider_account_serves")]
    #[test_case(vec![sub(PRIMARY), sub(SECONDARY)], SECONDARY, Lineage::Warm { current: PRIMARY }, chose(1, Some(SwitchReason::Selected)) ; "pinning_moves_the_lineage")]
    #[test_case(vec![sub(PRIMARY), sub(SECONDARY)], SECONDARY, Lineage::New { parent: Some(PRIMARY) }, chose(1, None) ; "new_lineage_is_not_a_move")]
    #[test_case(vec![sub(PRIMARY), sub(SECONDARY).with(five_hour(99.0))], SECONDARY, Lineage::Warm { current: SECONDARY }, waits(1, None) ; "spent_pinned_provider_account_waits")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(97.0)), metered(METERED)], METERED, Lineage::Warm { current: PRIMARY }, chose(1, Some(SwitchReason::Selected)) ; "pinned_metered_ignores_fallback")]
    #[test_case(vec![sub(PRIMARY)], MISSING, Lineage::Warm { current: PRIMARY }, Decision::NoProviderAccount { reason: NoProviderAccountReason::PinnedMissing } ; "pinned_provider_account_missing")]
    #[test_case(vec![sub(PRIMARY), sub(SECONDARY).unusable(Unusable::SignedOut)], SECONDARY, Lineage::Warm { current: PRIMARY }, Decision::NoProviderAccount { reason: NoProviderAccountReason::PinnedUnusable(Unusable::SignedOut) } ; "pinned_provider_account_signed_out")]
    #[test_case(vec![sub(PRIMARY), sub(SECONDARY).unusable(Unusable::LendOnly)], SECONDARY, Lineage::New { parent: None }, Decision::NoProviderAccount { reason: NoProviderAccountReason::PinnedUnusable(Unusable::LendOnly) } ; "pinned_provider_account_lend_only")]
    fn pinned_decides(
        provider_accounts: Vec<ProviderAccount>,
        pinned: &'static str,
        lineage: Lineage<'static>,
        expected: Decision,
    ) {
        assert_eq!(
            run(
                &provider_accounts,
                Selection::Pinned(pinned),
                Strategy::Ordered,
                lineage
            ),
            expected
        );
    }

    #[test_case(vec![sub(PRIMARY).with(five_hour(97.0)), sub(SECONDARY).with(five_hour(85.0)), sub(SPARE).with(five_hour(99.0)), metered(METERED), sub(RETIRED).unusable(Unusable::SignedOut)], Strategy::Ordered, vec![3, 1, 2] ; "ordered_by_tier_then_priority")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(97.0)), sub(SECONDARY).with(paced(10.0, 4)), sub(SPARE).with(paced(30.0, 1)), metered(METERED)], Strategy::Paced, vec![2, 1, 3] ; "paced_by_tier_then_slack")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(97.0)), sub(SECONDARY).with(weekly_in(10.0, 6)), sub(SPARE).with(weekly_in(30.0, 2)), metered(METERED)], Strategy::Drain, vec![2, 1, 3] ; "drain_by_tier_then_reset")]
    #[test_case(vec![sub(PRIMARY).with(five_hour(97.0)), sub(SECONDARY).unusable(Unusable::LendOnly), sub(SPARE)], Strategy::Ordered, vec![2] ; "a_lend_only_provider_account_is_never_offered")]
    fn alternatives_rank_the_rest(
        provider_accounts: Vec<ProviderAccount>,
        strategy: Strategy,
        expected: Vec<usize>,
    ) {
        let candidates: Vec<Candidate> = provider_accounts
            .iter()
            .map(ProviderAccount::candidate)
            .collect();
        let lineage = Lineage::Warm { current: PRIMARY };
        assert_eq!(
            alternatives(&input(&candidates, Selection::Auto, strategy, lineage), 0),
            expected
        );
    }
}
