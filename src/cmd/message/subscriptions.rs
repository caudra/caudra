//! `caudra message subscriptions`: what each subscribe token streams of the
//! hub's mail events, and how far its program acknowledged them.

use std::io::Write;

use caudra_agent::peers::literal;
use caudra_serve::mail_stream::{SubscriptionFilter, SubscriptionView};
use caudra_serve::{create_mail_subscription, mail_subscriptions, remove_mail_subscription};
use caudra_storage::StateDir;
use color_eyre::Result;

use super::{PATTERN_SEPARATOR, SEPARATOR, local_time};
use crate::cli::{SubscriptionAction, TokenId};

const NO_SUBSCRIPTIONS: &str = "No subscriptions";
const CREATED_SUBSCRIPTION: &str = "Created subscription";
const REMOVED_SUBSCRIPTION: &str = "Removed subscription";
const EVERY_EVENT: &str = "every event";
const KINDS: &str = "kinds";
const TOPICS: &str = "topics";
const AGENTS: &str = "agents";
const ACKED: &str = "acknowledged up to";
const GENERATION: &str = "generation";
const LAST_SEEN: &str = "last seen";

pub(super) fn run(
    state: &StateDir,
    action: SubscriptionAction,
    out: &mut impl Write,
) -> Result<()> {
    match action {
        SubscriptionAction::List {
            token: TokenId { id },
            json,
        } => {
            let subscriptions = mail_subscriptions(state, &id)?;
            if subscriptions.is_empty() && !json {
                writeln!(out, "{NO_SUBSCRIPTIONS}")?;
            }
            subscriptions
                .iter()
                .try_for_each(|subscription| write_subscription(out, subscription, json))
        }
        SubscriptionAction::Create {
            token: TokenId { id },
            kinds,
            topics,
            agents,
            json,
        } => {
            let filter = SubscriptionFilter {
                kinds,
                topics,
                agents,
            };
            let created = create_mail_subscription(state, &id, &filter)?;
            if !json {
                write!(out, "{CREATED_SUBSCRIPTION} ")?;
            }
            write_subscription(out, &created, json)
        }
        SubscriptionAction::Remove {
            token: TokenId { id },
            subscription,
        } => {
            remove_mail_subscription(state, &id, &subscription)?;
            Ok(writeln!(out, "{REMOVED_SUBSCRIPTION} {subscription}")?)
        }
    }
}

fn write_subscription(
    out: &mut impl Write,
    subscription: &SubscriptionView,
    json: bool,
) -> Result<()> {
    if json {
        writeln!(out, "{}", serde_json::to_string(subscription)?)?;
    } else {
        writeln!(out, "{}", render_subscription(subscription))?;
    }
    Ok(())
}

fn render_subscription(subscription: &SubscriptionView) -> String {
    let filter = &subscription.filter;
    let mut parts = vec![subscription.id.to_string()];
    let listed = |label: &str, values: Vec<String>| {
        (!values.is_empty()).then(|| format!("{label} {}", values.join(PATTERN_SEPARATOR)))
    };
    parts.extend(
        [
            listed(
                KINDS,
                filter.kinds.iter().map(ToString::to_string).collect(),
            ),
            listed(
                TOPICS,
                filter
                    .topics
                    .iter()
                    .map(|topic| literal(topic, false))
                    .collect(),
            ),
            listed(
                AGENTS,
                filter
                    .agents
                    .iter()
                    .map(|agent| literal(agent, false))
                    .collect(),
            ),
        ]
        .into_iter()
        .flatten(),
    );
    if *filter == SubscriptionFilter::default() {
        parts.push(EVERY_EVENT.to_owned());
    }
    parts.push(format!("{ACKED} {}", subscription.acked_seq));
    parts.push(format!("{GENERATION} {}", subscription.generation));
    parts.push(format!(
        "{LAST_SEEN} {}",
        local_time(subscription.last_seen_ms)
    ));
    parts.join(SEPARATOR)
}
