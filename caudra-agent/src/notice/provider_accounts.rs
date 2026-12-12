//! The rows a move between provider accounts or providers draws, and the one a spent provider account raises.

use caudra_config::providers::ProvidersConfig;
use caudra_providers::provider;
use caudra_providers::provider_accounts::{
    ProviderAccountAlternative, ProviderAccountExhaustion, ProviderAccountSwitch, Reroute,
    RerouteReason, SelectionMode, SwitchReason, WindowKind,
};
use caudra_providers::{Billing, COUNT_SUFFIXES, compact_count};
use caudra_storage::provider_account_switches::StoredProviderAccountSwitch;

use super::format::format_elapsed;
use super::{NoticeKind, NoticeTone, SessionNotice};
use crate::AgentEvent;

pub const SWITCH_HINT: &str = "Ctrl+X i chooses another account";
const MILLIS_PER_SECOND: u64 = 1_000;
const SPEC_SEPARATOR: char = '/';

/// The name the user knows the provider by, as `/login` lists it.
pub fn provider_display_name(provider: &str) -> String {
    provider::provider_display_name(provider, &ProvidersConfig::load())
}

/// `provider` is the display name of the provider account's provider.
pub fn switch_row(provider: &str, switch: &ProviderAccountSwitch, to: &str, now_ms: u64) -> String {
    let from = &switch.from;
    let reason = match &switch.reason {
        SwitchReason::Spent {
            window,
            used_percent,
        } => format!("{from} {} {used_percent}% used", window.label()),
        SwitchReason::Low {
            window,
            used_percent,
        } => format!(
            "{from} {} {used_percent}% used while the cache was cold",
            window.label()
        ),
        SwitchReason::RateLimited {
            until_ms: Some(until_ms),
        } if *until_ms > now_ms => format!(
            "{from} rate limited for {}",
            format_elapsed((until_ms - now_ms) / MILLIS_PER_SECOND)
        ),
        SwitchReason::RateLimited { .. } => format!("{from} rate limited"),
        SwitchReason::AuthFailed => format!("{from} refused the sign-in"),
        SwitchReason::ModelUnsupported => format!("{from} does not offer the model"),
        SwitchReason::Rebalanced => format!("{to} had more room while the cache was cold"),
        SwitchReason::Selected => format!("you selected {to}"),
    };
    let row = format!("Switched {provider} account {from} → {to}: {reason}.");
    with_cache_cost(row, switch.cached_tokens)
}

/// `from` and `to` are the providers' display names.
pub fn reroute_row(from: &str, to: &str, reroute: &Reroute) -> String {
    let model = spec_model(&reroute.to);
    let row = match &reroute.reason {
        RerouteReason::Spent {
            window,
            used_percent,
        } => format!(
            "Switched to {to} {model}: every {from} subscription is spent{}.",
            standing(window.as_ref(), *used_percent)
        ),
        RerouteReason::Low {
            window,
            used_percent,
        } => format!(
            "Switched to {to} {model}: every {from} subscription runs low{} and the cache was cold.",
            standing(window.as_ref(), *used_percent)
        ),
        RerouteReason::Home => {
            format!("Switched back to {to} {model}: its subscriptions have room again.")
        }
        RerouteReason::Rebalanced => format!(
            "Switched to {to} {model}: it comes before {from} in your order and has room again."
        ),
    };
    with_cache_cost(row, reroute.cached_tokens)
}

fn standing(window: Option<&WindowKind>, used_percent: Option<u8>) -> String {
    match (window, used_percent) {
        (Some(window), Some(used_percent)) => format!(" ({} {used_percent}% used)", window.label()),
        _ => String::new(),
    }
}

fn with_cache_cost(mut row: String, cached_tokens: u32) -> String {
    if cached_tokens > 0 {
        row.push_str(&format!(
            " Prompt cache rebuilds (~{} tokens).",
            compact_count(u64::from(cached_tokens), &COUNT_SUFFIXES)
        ));
    }
    row
}

/// The provider a `provider/model` spec names.
pub fn spec_provider(spec: &str) -> &str {
    spec.split_once(SPEC_SEPARATOR)
        .map_or(spec, |(provider, _)| provider)
}

fn spec_model(spec: &str) -> &str {
    spec.split_once(SPEC_SEPARATOR)
        .map_or(spec, |(_, model)| model)
}

/// `provider` is the display name of the spent provider account's provider.
pub fn exhausted_row(
    provider: &str,
    exhaustion: &ProviderAccountExhaustion,
    now_ms: u64,
) -> String {
    let mut row = match exhaustion.mode {
        SelectionMode::Pinned => {
            format!(
                "{provider} account {} is spent",
                exhaustion.provider_account
            )
        }
        SelectionMode::Auto => format!("Every {provider} account is spent"),
    };
    if let Some(until_ms) = exhaustion.until_ms.filter(|until_ms| *until_ms > now_ms) {
        row.push_str(&format!(
            ", refills in {}",
            format_elapsed((until_ms - now_ms) / MILLIS_PER_SECOND)
        ));
    }
    row.push('.');
    if !exhaustion.alternatives.is_empty() {
        let alternatives: Vec<String> = exhaustion.alternatives.iter().map(alternative).collect();
        row.push_str(&format!(" Others: {}.", alternatives.join(", ")));
    }
    row.push_str(&format!(" {SWITCH_HINT}."));
    row
}

fn alternative(alternative: &ProviderAccountAlternative) -> String {
    let name = &alternative.name;
    let standing = match (alternative.billing, alternative.left_percent) {
        (Billing::Api, _) => "pay per token".to_owned(),
        (Billing::Subscription, Some(left)) => format!("{left}% left"),
        (Billing::Subscription, None) => "quota unknown".to_owned(),
    };
    if alternative.fallback {
        format!("{name} {standing} (fallback)")
    } else {
        format!("{name} {standing}")
    }
}

/// A stored switch's row, as it drew when the switch was made.
pub fn stored_switch_notice(switch: &StoredProviderAccountSwitch) -> SessionNotice {
    SessionNotice::new(
        NoticeKind::ProviderAccountSwitched,
        NoticeTone::Info,
        switch.summary.clone(),
    )
}

/// The row a provider account event draws: a switch, a move to another provider, or a spent provider account.
pub(super) fn provider_account_notice(event: &AgentEvent, now_ms: u64) -> Option<SessionNotice> {
    let notice = match event {
        AgentEvent::ProviderAccountRouted {
            provider_account,
            switch: Some(switch),
        } => SessionNotice::new(
            NoticeKind::ProviderAccountSwitched,
            NoticeTone::Info,
            switch_row(
                &provider_display_name(&provider_account.provider),
                switch,
                &provider_account.name,
                now_ms,
            ),
        ),
        AgentEvent::ModelRerouted(reroute) => SessionNotice::new(
            NoticeKind::ModelRerouted,
            NoticeTone::Info,
            reroute_text(reroute),
        ),
        AgentEvent::ProviderAccountExhausted(exhaustion) => SessionNotice::new(
            NoticeKind::ProviderAccountsExhausted,
            NoticeTone::Error,
            exhausted_row(
                &provider_display_name(&exhaustion.provider),
                exhaustion,
                now_ms,
            ),
        ),
        _ => return None,
    };
    Some(notice)
}

fn reroute_text(reroute: &Reroute) -> String {
    reroute_row(
        &provider_display_name(spec_provider(&reroute.from)),
        &provider_display_name(spec_provider(&reroute.to)),
        reroute,
    )
}

/// What the session's provider account switch log keeps of a main agent's move, placed at `history_len`
/// transcript items: a subagent starts on its parent's route, so only the main agent's moves are
/// kept.
pub fn provider_account_switch_record(
    event: &AgentEvent,
    now_ms: u64,
    history_len: usize,
) -> Option<StoredProviderAccountSwitch> {
    let (provider, from_provider_account, to_provider_account, summary) = match event {
        AgentEvent::ProviderAccountRouted {
            provider_account,
            switch: Some(switch),
        } => (
            provider_account.provider.clone(),
            switch.from.clone(),
            provider_account.name.clone(),
            switch_row(
                &provider_display_name(&provider_account.provider),
                switch,
                &provider_account.name,
                now_ms,
            ),
        ),
        AgentEvent::ModelRerouted(reroute) => (
            spec_provider(&reroute.to).to_owned(),
            reroute.from.clone(),
            reroute.to.clone(),
            reroute_text(reroute),
        ),
        _ => return None,
    };
    Some(StoredProviderAccountSwitch {
        seq: 0,
        at_ms: now_ms,
        history_len,
        provider,
        from_provider_account,
        to_provider_account,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const NOW_MS: u64 = 1_767_225_600_000;
    const HOUR_MS: u64 = 3_600_000;
    const PROVIDER: &str = "anthropic";
    const DISPLAY: &str = "Anthropic";
    const OPENAI_DISPLAY: &str = "OpenAI";
    const PERSONAL: &str = "personal";
    const WORK: &str = "work";
    const API: &str = "api";

    fn switch(reason: SwitchReason, cached_tokens: u32) -> ProviderAccountSwitch {
        ProviderAccountSwitch {
            from: PERSONAL.into(),
            reason,
            cached_tokens,
        }
    }

    fn exhaustion(
        mode: SelectionMode,
        until_ms: Option<u64>,
        alternatives: Vec<ProviderAccountAlternative>,
    ) -> ProviderAccountExhaustion {
        ProviderAccountExhaustion {
            provider: PROVIDER.into(),
            provider_account: PERSONAL.into(),
            mode,
            until_ms,
            alternatives,
        }
    }

    fn subscription(name: &str, left_percent: Option<u8>) -> ProviderAccountAlternative {
        ProviderAccountAlternative {
            name: name.into(),
            billing: Billing::Subscription,
            left_percent,
            fallback: false,
        }
    }

    fn metered(name: &str, fallback: bool) -> ProviderAccountAlternative {
        ProviderAccountAlternative {
            name: name.into(),
            billing: Billing::Api,
            left_percent: None,
            fallback,
        }
    }

    #[test_case(
        switch(SwitchReason::Spent { window: WindowKind::Weekly, used_percent: 96 }, 84_000),
        "Switched Anthropic account personal → work: personal weekly 96% used. Prompt cache rebuilds (~84K tokens)."
        ; "spent_names_the_window_and_the_cache_cost"
    )]
    #[test_case(
        switch(SwitchReason::Low { window: WindowKind::FiveHour, used_percent: 85 }, 0),
        "Switched Anthropic account personal → work: personal 5h 85% used while the cache was cold."
        ; "low_at_a_cold_point_costs_no_cache"
    )]
    #[test_case(
        switch(SwitchReason::RateLimited { until_ms: Some(NOW_MS + 2 * HOUR_MS) }, 0),
        "Switched Anthropic account personal → work: personal rate limited for 2h00m."
        ; "rate_limited_says_for_how_long"
    )]
    #[test_case(
        switch(SwitchReason::RateLimited { until_ms: None }, 0),
        "Switched Anthropic account personal → work: personal rate limited."
        ; "rate_limited_without_a_reset"
    )]
    #[test_case(
        switch(SwitchReason::Selected, 12_000),
        "Switched Anthropic account personal → work: you selected work. Prompt cache rebuilds (~12K tokens)."
        ; "a_selection_names_the_new_provider_account"
    )]
    fn a_switch_row_says_why_and_what_it_cost(switch: ProviderAccountSwitch, expected: &str) {
        assert_eq!(switch_row(DISPLAY, &switch, WORK, NOW_MS), expected);
    }

    fn reroute(reason: RerouteReason, cached_tokens: u32) -> Reroute {
        Reroute {
            from: format!("{PROVIDER}/claude-opus-5-5"),
            to: "openai/gpt-6-astra".into(),
            reason,
            cached_tokens,
        }
    }

    #[test_case(
        reroute(RerouteReason::Spent { window: Some(WindowKind::FiveHour), used_percent: Some(97) }, 84_000),
        "Switched to OpenAI gpt-6-astra: every Anthropic subscription is spent (5h 97% used). Prompt cache rebuilds (~84K tokens)."
        ; "spent_names_the_window_and_the_cache_cost"
    )]
    #[test_case(
        reroute(RerouteReason::Spent { window: None, used_percent: None }, 0),
        "Switched to OpenAI gpt-6-astra: every Anthropic subscription is spent."
        ; "spent_without_a_reading"
    )]
    #[test_case(
        reroute(RerouteReason::Low { window: Some(WindowKind::Weekly), used_percent: Some(91) }, 0),
        "Switched to OpenAI gpt-6-astra: every Anthropic subscription runs low (weekly 91% used) and the cache was cold."
        ; "low_moves_at_a_cold_point"
    )]
    #[test_case(
        reroute(RerouteReason::Home, 0),
        "Switched back to OpenAI gpt-6-astra: its subscriptions have room again."
        ; "home_says_back"
    )]
    #[test_case(
        reroute(RerouteReason::Rebalanced, 0),
        "Switched to OpenAI gpt-6-astra: it comes before Anthropic in your order and has room again."
        ; "rebalanced_names_the_order"
    )]
    fn a_reroute_row_names_the_model_and_why(reroute: Reroute, expected: &str) {
        assert_eq!(reroute_row(DISPLAY, OPENAI_DISPLAY, &reroute), expected);
    }

    #[test_case(
        exhaustion(SelectionMode::Pinned, Some(NOW_MS + HOUR_MS), vec![subscription(WORK, Some(62)), metered(API, true)]),
        "Anthropic account personal is spent, refills in 1h00m. Others: work 62% left, api pay per token (fallback). Ctrl+X i chooses another account."
        ; "pinned_lists_where_else_to_go"
    )]
    #[test_case(
        exhaustion(SelectionMode::Auto, None, vec![metered(API, false)]),
        "Every Anthropic account is spent. Others: api pay per token. Ctrl+X i chooses another account."
        ; "auto_offers_the_key_it_will_not_use"
    )]
    #[test_case(
        exhaustion(SelectionMode::Pinned, Some(NOW_MS - HOUR_MS), vec![subscription(WORK, None)]),
        "Anthropic account personal is spent. Others: work quota unknown. Ctrl+X i chooses another account."
        ; "a_past_reset_is_not_shown"
    )]
    fn an_exhausted_row_offers_the_alternatives(
        exhaustion: ProviderAccountExhaustion,
        expected: &str,
    ) {
        assert_eq!(exhausted_row(DISPLAY, &exhaustion, NOW_MS), expected);
    }
}
