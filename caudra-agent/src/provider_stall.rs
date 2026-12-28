//! What an agent hears about a task whose model provider gives no answers.

use std::time::Duration;

use caudra_config::ModelPolicy;
use caudra_config::spaces::SpaceContext;
use caudra_providers::provider_accounts::{cross_route, spent_until};
use caudra_providers::{CacheKey, Model, spending};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};

use crate::ProviderStall;
use crate::background::fill;
use crate::prompt::{
    HEADLINE_SLOT, MODEL_SLOT, PROVIDER_STALL_NOTE_PROMPT, RESET_SLOT, TASK_ID_SLOT,
};
use crate::speed::now_ms;

/// How long a provider may give no answers before anyone is told. Most
/// hiccups and rate limits are over sooner.
pub(crate) const STALL_AFTER: Duration = Duration::from_secs(120);

const THIS_WEEK_FORMAT: &str = "%a %H:%M";
const LATER_FORMAT: &str = "%b %-d, %H:%M";
const HOURS_PER_WEEK: i64 = 7 * 24;

/// Whether quota is back too late, at `until_ms`, for a request to wait.
pub(crate) fn outlasts_a_hiccup(until_ms: u64) -> bool {
    Duration::from_millis(until_ms.saturating_sub(now_ms())) >= STALL_AFTER
}

/// Why a task of `space` cannot start on `model`, while no account that the
/// space allows has quota for it and nothing takes over. `None` where the space
/// lets no request out, which the first request says. Blocks on storage.
pub(crate) fn refusal(
    model: &Model,
    key: &CacheKey,
    policy: &ModelPolicy,
    space: &SpaceContext,
) -> Option<String> {
    if spending::refusal(space, model).is_some() {
        return None;
    }
    let cross = cross_route(model, policy);
    let until_ms = spent_until(model, key, cross.as_ref(), Some(space.shown().limits()))
        .filter(|until| outlasts_a_hiccup(*until))?;
    Some(format!(
        "{} has no quota left until {} ({}). Start a new task on another model, or ask the user.",
        model.provider_display_name(),
        reset_time(until_ms)?,
        model.spec(),
    ))
}

pub(crate) fn note(task_id: &str, stall: &ProviderStall) -> String {
    let reset = stall
        .until_ms
        .and_then(reset_time)
        .map(|time| format!(" Its quota comes back {time}."))
        .unwrap_or_default();
    fill(
        PROVIDER_STALL_NOTE_PROMPT,
        &[
            (TASK_ID_SLOT, task_id),
            (HEADLINE_SLOT, &stall.headline()),
            (MODEL_SLOT, &stall.model),
            (RESET_SLOT, &reset),
        ],
    )
}

fn reset_time(until_ms: u64) -> Option<String> {
    let reset = Timestamp::from_millisecond(until_ms.try_into().ok()?).ok()?;
    let format = match reset < Timestamp::now() + HOURS_PER_WEEK.hours() {
        true => THIS_WEEK_FORMAT,
        false => LATER_FORMAT,
    };
    Some(
        reset
            .to_zoned_datetime(TimeZone::system())
            .strftime(format)
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use caudra_terminal_host::status::StallCause;
    use test_case::test_case;

    use super::*;

    const TASK: &str = "tsk_review";
    const MODEL: &str = "openai/gpt-6.3-astra";
    const MILLIS_PER_DAY: u64 = 24 * 60 * 60 * 1000;

    #[test_case(StallCause::Spent, Some(1) => true ; "resets_this_week")]
    #[test_case(StallCause::Spent, Some(20) => true ; "resets_later")]
    #[test_case(StallCause::Failing, None => false ; "an_outage")]
    fn the_note_names_what_the_task_waits_for(cause: StallCause, days: Option<u64>) -> bool {
        let stall = ProviderStall {
            provider: "OpenAI".into(),
            model: MODEL.into(),
            cause,
            message: String::new(),
            until_ms: days.map(|days| now_ms() + days * MILLIS_PER_DAY),
        };

        let note = note(TASK, &stall);

        for fact in [TASK, MODEL, &stall.headline()] {
            assert!(note.contains(fact), "{fact} missing: {note}");
        }
        assert!(!note.contains('{'), "a slot is left: {note}");
        note.contains("Its quota comes back")
    }
}
