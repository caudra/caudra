//! `caudra message tokens`: the ingress tokens of the hub this machine's
//! server runs, which webhooks post messages to it with.

use std::io::Write;

use caudra_agent::peers::{handle_address, literal, parse_handle_address};
use caudra_serve::mail_tokens::{
    ChangeToken, CreateToken, CreatedToken, ScopeKind, TokenScopes, TokenView,
};
use caudra_serve::{change_mail_token, create_mail_token, mail_tokens, revoke_mail_token};
use caudra_storage::StateDir;
use caudra_storage::id::SpaceId;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::{ALL_SPACES, GENERAL, SpaceError, SpaceTree};
use color_eyre::Result;
use color_eyre::eyre::ensure;

use super::{PATTERN_SEPARATOR, SEPARATOR, local_time, naming_spaces};
use crate::cli::{TokenAction, TokenId, TokenLimitArgs, TokenScopeArgs};

const NO_TOKENS: &str = "No ingress tokens";
const CREATED_TOKEN: &str = "Created ingress token";
const REVOKED_TOKEN: &str = "Revoked ingress token";
const SECRET_LABEL: &str = "secret";
const SIGNING_KEY_LABEL: &str = "signing key";
pub(in crate::cmd) const SHOWN_ONCE: &str = "warning: this is the only time the token's secret and any signing key are shown; store them now";
const IN_SPACE: &str = "in";
const SENDS_TO: &str = "to";
const PUBLISHES_TO: &str = "topics";
const NO_SCOPES: &str = "no scopes";
const SUBSCRIBES: &str = "streams mail events";
const SIGNED: &str = "signed";
const REVOKED: &str = "revoked";
const LAST_USED: &str = "last used";

pub(super) fn run(
    state: &StateDir,
    action: TokenAction,
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> Result<()> {
    match action {
        TokenAction::List { json } => {
            let tokens = mail_tokens(state)?;
            if tokens.is_empty() && !json {
                writeln!(out, "{NO_TOKENS}")?;
            }
            write_tokens(state, &tokens, json, out)
        }
        TokenAction::Create {
            label,
            space,
            scopes,
            limits,
            signed,
            subscribe,
            json,
        } => {
            let mut request = creation(label, scopes, limits, signed, subscribe);
            let mut spaces = SpaceTree::default();
            if let Some(space) = space {
                spaces = SessionDatabase::open_state(state)?.spaces().tree()?;
                request.scopes.space = token_space(&spaces, &space)?;
            }
            let created = create_mail_token(state, &request)?;
            if json {
                writeln!(out, "{}", serde_json::to_string(&created)?)?;
            } else {
                write!(out, "{}", render_created(&created, &spaces))?;
            }
            Ok(writeln!(warnings, "{SHOWN_ONCE}")?)
        }
        TokenAction::Change {
            token,
            label,
            scopes,
            limits,
            json,
        } => {
            let change = ChangeToken {
                label,
                scopes: (!scopes.to.is_empty() || !scopes.topics.is_empty())
                    .then(|| token_scopes(scopes)),
                policy: limits.policy.map(Into::into),
                rate_per_minute: limits.rate,
                daily_messages: limits.daily_messages,
                daily_bytes: limits.daily_bytes,
                daily_usd: limits.daily_usd,
            };
            let changed = change_mail_token(state, &token.id, &change)?;
            write_tokens(state, &[changed], json, out)
        }
        TokenAction::Revoke(TokenId { id }) => {
            revoke_mail_token(state, &id)?;
            Ok(writeln!(out, "{REVOKED_TOKEN} {id}")?)
        }
    }
}

/// The space `selector` names, as a token's scopes hold it: `None` for
/// General.
fn token_space(spaces: &SpaceTree, selector: &str) -> Result<Option<SpaceId>> {
    let space = spaces.find(selector)?;
    ensure!(space != ALL_SPACES, SpaceError::Baseline);
    Ok(Some(space).filter(|space| *space != GENERAL))
}

fn token_scopes(scopes: TokenScopeArgs) -> TokenScopes {
    TokenScopes {
        aliases: scopes.to,
        topics: scopes.topics,
        ..TokenScopes::default()
    }
}

/// A token labelled `label` reaching `scopes`, or streaming mail events when
/// `subscribe`, with the limits given and the hub's defaults for the rest.
fn creation(
    label: String,
    scopes: TokenScopeArgs,
    limits: TokenLimitArgs,
    signed: bool,
    subscribe: bool,
) -> CreateToken {
    let kind = if subscribe {
        ScopeKind::Subscribe
    } else {
        ScopeKind::Send
    };
    let scopes = TokenScopes {
        kind,
        ..token_scopes(scopes)
    };
    let defaults = CreateToken::new(label, scopes);
    CreateToken {
        policy: limits.policy.map_or(defaults.policy, Into::into),
        rate_per_minute: limits.rate.unwrap_or(defaults.rate_per_minute),
        daily_messages: limits.daily_messages.unwrap_or(defaults.daily_messages),
        daily_bytes: limits.daily_bytes.unwrap_or(defaults.daily_bytes),
        daily_usd: limits.daily_usd,
        signed,
        ..defaults
    }
}

fn write_tokens(
    state: &StateDir,
    tokens: &[TokenView],
    json: bool,
    out: &mut impl Write,
) -> Result<()> {
    if json {
        for token in tokens {
            writeln!(out, "{}", serde_json::to_string(token)?)?;
        }
        return Ok(());
    }
    let homes = tokens.iter().filter_map(|token| token.scopes.space);
    let spaces = naming_spaces(state, homes)?;
    for token in tokens {
        writeln!(out, "{}", render_token(token, &spaces))?;
    }
    Ok(())
}

fn render_created(created: &CreatedToken, spaces: &SpaceTree) -> String {
    let mut text = format!(
        "{CREATED_TOKEN} {}\n{SECRET_LABEL}: {}\n",
        render_token(&created.token, spaces),
        created.secret.expose()
    );
    if let Some(key) = &created.signing_key {
        text.push_str(&format!("{SIGNING_KEY_LABEL}: {}\n", key.expose()));
    }
    text
}

fn render_token(token: &TokenView, spaces: &SpaceTree) -> String {
    let mut parts = vec![
        token.id.to_string(),
        literal(&token.label, false),
        token.policy.to_string(),
    ];
    let scopes = &token.scopes;
    if let Some(space) = scopes.space.filter(|space| *space != GENERAL) {
        parts.push(format!("{IN_SPACE} {}", spaces.path(space)));
    }
    if !scopes.aliases.is_empty() {
        let aliases: Vec<String> = scopes
            .aliases
            .iter()
            .map(|alias| {
                let address = parse_handle_address(alias)
                    .map_or_else(|_| alias.clone(), |handle| handle_address(&handle));
                literal(&address, false)
            })
            .collect();
        parts.push(format!("{SENDS_TO} {}", aliases.join(PATTERN_SEPARATOR)));
    }
    if !scopes.topics.is_empty() {
        let topics: Vec<String> = scopes
            .topics
            .iter()
            .map(|topic| literal(topic, false))
            .collect();
        parts.push(format!("{PUBLISHES_TO} {}", topics.join(PATTERN_SEPARATOR)));
    }
    if scopes.kind == ScopeKind::Subscribe {
        parts.push(SUBSCRIBES.to_owned());
    } else if scopes.aliases.is_empty() && scopes.topics.is_empty() {
        parts.push(NO_SCOPES.to_owned());
    }
    parts.push(format!(
        "{}/min, {} messages and {} bytes a day",
        token.rate_per_minute, token.daily_messages, token.daily_bytes
    ));
    if let Some(usd) = token.daily_usd {
        parts.push(format!("${usd} a day for the agent turns it starts"));
    }
    if token.signed {
        parts.push(SIGNED.to_owned());
    }
    if let Some(revoked) = token.revoked_ms {
        parts.push(format!("{REVOKED} {}", local_time(revoked)));
    }
    if let Some(used) = token.last_used_ms {
        parts.push(format!("{LAST_USED} {}", local_time(used)));
    }
    parts.join(SEPARATOR)
}
