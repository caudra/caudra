//! The Copilot quota GitHub reports at `copilot_internal/user`, the same
//! reading Copilot's own editors show.

use jiff::Timestamp;
use serde::Deserialize;

use crate::credentials::WindowKind;
use crate::{ProviderUsage, UsageLimit};

pub(super) const QUOTA_PATH: &str = "/copilot_internal/user";
const FULL_PERCENT: f64 = 100.0;
const CENTS_PER_CREDIT: u64 = 1;
const CENTS_PER_DOLLAR: u64 = 100;
const DIGIT_GROUP: usize = 3;
const CREDITS_LABEL: &str = "Monthly AI credits";
const PREMIUM_REQUESTS_LABEL: &str = "Monthly premium requests";
const CHAT_LABEL: &str = "Monthly chat messages";
const OVERAGE_NOTE: &str = "paid usage continues past the limit";

#[derive(Deserialize)]
pub(super) struct CopilotUser {
    copilot_plan: Option<String>,
    quota_reset_date_utc: Option<String>,
    #[serde(default)]
    token_based_billing: bool,
    #[serde(default)]
    quota_snapshots: QuotaSnapshots,
}

/// `completions` is left out: Caudra never asks for completions.
#[derive(Deserialize, Default)]
struct QuotaSnapshots {
    premium_interactions: Option<QuotaSnapshot>,
    chat: Option<QuotaSnapshot>,
}

#[derive(Deserialize)]
struct QuotaSnapshot {
    #[serde(default)]
    unlimited: bool,
    percent_remaining: Option<f64>,
    remaining: Option<f64>,
    entitlement: Option<f64>,
    credits_used: Option<f64>,
    #[serde(default)]
    overage_permitted: bool,
}

impl QuotaSnapshot {
    /// What was used and the allowance, in whole units.
    fn counts(&self) -> Option<(u64, u64)> {
        let entitlement = self.entitlement?;
        let used = self
            .credits_used
            .or_else(|| self.remaining.map(|remaining| entitlement - remaining))?;
        Some((whole(used), whole(entitlement)))
    }

    /// The monthly window this quota fills, `None` when it is unlimited or
    /// reports no reading.
    fn limit(
        &self,
        label: &str,
        detail: Option<String>,
        reset_at: Option<u64>,
    ) -> Option<UsageLimit> {
        if self.unlimited {
            return None;
        }
        let used = FULL_PERCENT - self.percent_remaining?;
        let detail = match (detail, self.overage_permitted) {
            (Some(detail), true) => Some(format!("{detail}; {OVERAGE_NOTE}")),
            (None, true) => Some(OVERAGE_NOTE.to_owned()),
            (detail, false) => detail,
        };
        Some(UsageLimit {
            label: label.to_owned(),
            percentage: Some(used.clamp(0.0, FULL_PERCENT).round() as u32),
            reset_at,
            detail,
            window: Some(WindowKind::Monthly),
            length_secs: None,
        })
    }
}

impl From<CopilotUser> for ProviderUsage {
    /// Premium usage, which every model request draws on, in AI credits once
    /// the account bills by them, else in premium requests. Chat shows only
    /// where it caps messages; with no cap its requests draw on premium usage.
    fn from(user: CopilotUser) -> Self {
        let reset_at = user
            .quota_reset_date_utc
            .and_then(|date| date.parse::<Timestamp>().ok())
            .and_then(|timestamp| u64::try_from(timestamp.as_millisecond()).ok());
        let snapshots = user.quota_snapshots;
        let premium = snapshots.premium_interactions.and_then(|premium| {
            let counts = premium.counts();
            let (label, detail) = if user.token_based_billing {
                (
                    CREDITS_LABEL,
                    counts.map(|(used, entitlement)| {
                        format!(
                            "{} of {} credits used (${})",
                            grouped(used),
                            grouped(entitlement),
                            dollars(used * CENTS_PER_CREDIT)
                        )
                    }),
                )
            } else {
                (
                    PREMIUM_REQUESTS_LABEL,
                    counts.map(|(used, entitlement)| {
                        format!(
                            "{} of {} premium requests used",
                            grouped(used),
                            grouped(entitlement)
                        )
                    }),
                )
            };
            premium.limit(label, detail, reset_at)
        });
        let chat = snapshots.chat.and_then(|chat| {
            let detail = chat.counts().map(|(used, entitlement)| {
                format!(
                    "{} of {} messages used",
                    grouped(used),
                    grouped(entitlement)
                )
            });
            chat.limit(CHAT_LABEL, detail, reset_at)
        });
        Self {
            plan: user.copilot_plan,
            limits: premium.into_iter().chain(chat).collect(),
        }
    }
}

fn whole(count: f64) -> u64 {
    count.max(0.0).round() as u64
}

/// `count` with its thousands separated by commas, such as `75,000`.
fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / DIGIT_GROUP);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(DIGIT_GROUP) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

fn dollars(cents: u64) -> String {
    format!(
        "{}.{:02}",
        grouped(cents / CENTS_PER_DOLLAR),
        cents % CENTS_PER_DOLLAR
    )
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        CHAT_LABEL, CREDITS_LABEL, CopilotUser, OVERAGE_NOTE, PREMIUM_REQUESTS_LABEL, grouped,
    };
    use crate::credentials::WindowKind;
    use crate::{ProviderUsage, UsageLimit};

    const RESET_DATE: &str = "2027-01-01T00:00:00.000Z";
    const RESET_MILLIS: u64 = 1_798_761_600_000;
    const PLAN: &str = "business";
    const UNLIMITED_CHAT: &str =
        r#""chat":{"unlimited":true,"percent_remaining":100.0,"remaining":0,"entitlement":0}"#;
    const UNLIMITED_COMPLETIONS: &str = r#""completions":{"unlimited":true,"percent_remaining":100.0,"remaining":0,"entitlement":0}"#;
    const PREMIUM_CREDITS: &str = r#""premium_interactions":{"unlimited":false,"percent_remaining":98.3,"remaining":73737,"entitlement":75000,"credits_used":1263,"overage_permitted":false}"#;

    fn usage(token_based_billing: bool, snapshots: &[&str]) -> ProviderUsage {
        serde_json::from_str::<CopilotUser>(&format!(
            r#"{{"copilot_plan":"{PLAN}","quota_reset_date_utc":"{RESET_DATE}","token_based_billing":{token_based_billing},"quota_snapshots":{{{}}}}}"#,
            snapshots.join(",")
        ))
        .unwrap()
        .into()
    }

    fn monthly(label: &str, percentage: u32, detail: &str) -> UsageLimit {
        UsageLimit {
            label: label.into(),
            percentage: Some(percentage),
            reset_at: Some(RESET_MILLIS),
            detail: Some(detail.into()),
            window: Some(WindowKind::Monthly),
            length_secs: None,
        }
    }

    #[test]
    fn a_credit_billed_account_shows_its_credits_alone() {
        let usage = usage(
            true,
            &[UNLIMITED_CHAT, UNLIMITED_COMPLETIONS, PREMIUM_CREDITS],
        );
        assert_eq!(usage.plan.as_deref(), Some(PLAN));
        assert_eq!(
            usage.limits,
            [monthly(
                CREDITS_LABEL,
                2,
                "1,263 of 75,000 credits used ($12.63)"
            )]
        );
    }

    #[test]
    fn permitted_overage_is_noted() {
        let premium = PREMIUM_CREDITS.replace(
            r#""overage_permitted":false"#,
            r#""overage_permitted":true"#,
        );
        let usage = usage(true, &[&premium]);
        assert_eq!(
            usage.limits[0].detail.as_deref(),
            Some(format!("1,263 of 75,000 credits used ($12.63); {OVERAGE_NOTE}").as_str())
        );
    }

    #[test]
    fn a_request_billed_account_counts_premium_requests() {
        let usage = usage(
            false,
            &[
                r#""premium_interactions":{"unlimited":false,"percent_remaining":60.0,"remaining":120,"entitlement":300}"#,
            ],
        );
        assert_eq!(
            usage.limits,
            [monthly(
                PREMIUM_REQUESTS_LABEL,
                40,
                "180 of 300 premium requests used"
            )]
        );
    }

    #[test]
    fn a_capped_chat_shows_beside_premium_usage() {
        let usage = usage(
            true,
            &[
                PREMIUM_CREDITS,
                r#""chat":{"unlimited":false,"percent_remaining":10.0,"remaining":5,"entitlement":50}"#,
                r#""completions":{"unlimited":false,"percent_remaining":50.0,"remaining":1000,"entitlement":2000}"#,
            ],
        );
        let labels: Vec<&str> = usage
            .limits
            .iter()
            .map(|limit| limit.label.as_str())
            .collect();
        assert_eq!(labels, [CREDITS_LABEL, CHAT_LABEL]);
        assert_eq!(
            usage.limits[1],
            monthly(CHAT_LABEL, 90, "45 of 50 messages used")
        );
    }

    #[test_case(&[]; "no_snapshots")]
    #[test_case(&[r#""premium_interactions":{"unlimited":false}"#]; "no_percentage")]
    #[test_case(&[r#""premium_interactions":{"unlimited":true,"percent_remaining":100.0}"#, UNLIMITED_CHAT]; "unlimited")]
    fn a_quota_without_a_reading_shows_no_window(snapshots: &[&str]) {
        assert!(usage(true, snapshots).limits.is_empty());
    }

    #[test]
    fn an_account_without_copilot_fields_reads_as_no_quota() {
        let usage: ProviderUsage = serde_json::from_str::<CopilotUser>("{}").unwrap().into();
        assert_eq!(usage, ProviderUsage::default());
    }

    #[test_case(0, "0"; "zero")]
    #[test_case(999, "999"; "one_group")]
    #[test_case(1_263, "1,263"; "two_groups")]
    #[test_case(1_234_567, "1,234,567"; "three_groups")]
    fn counts_group_their_thousands(count: u64, expected: &str) {
        assert_eq!(grouped(count), expected);
    }
}
