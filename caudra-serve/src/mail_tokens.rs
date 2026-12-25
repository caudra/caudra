use std::fmt;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path, State};
use axum::response::IntoResponse;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use caudra_agent::peers::hub::usd_micros;
use caudra_agent::peers::mail::{CommandAnswer, MailCommand};
use caudra_agent::peers::parse_handle_address;
use caudra_agent::peers::script::parse_label;
use caudra_agent::peers::topics::validate_patterns;
use caudra_storage::chains::MICROS_PER_USD;
use caudra_storage::id::MailTokenId;
use caudra_storage::mail_ingress::{IngressToken, NewIngressToken, SecretHash, TokenLimits};
pub use caudra_storage::mail_ingress::{ScopeKind, TokenPolicy, TokenScopes};
use caudra_storage::private_file::FileRevision;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::ALL_SPACES;
use http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::auth::random_token;
use crate::link::now_ms;
use crate::mail_ingress::{BODY_LIMIT, MailError, MailIngress, service};
use crate::routes::AppState;

pub(crate) const TOKENS_PATH: &str = "/api/mail/tokens";
pub(crate) const TOKEN_PATH: &str = "/api/mail/tokens/{id}";
pub(crate) const COMMAND_PATH: &str = "/api/mail/command";
pub(crate) const PAUSE_PATH: &str = "/api/mail/pause";
pub(crate) const RESUME_PATH: &str = "/api/mail/resume";
const INVALID_TOKEN: &str = "invalid_token";
const MAX_SCOPES: usize = 64;
const DEFAULT_RATE: u32 = 60;
const DEFAULT_MESSAGES: u32 = 1000;
const DEFAULT_BYTES: u64 = 32 * 1024 * 1024;
/// A token's daily spend stays far below where micro-USD stop fitting.
const MAX_DAILY_USD: f64 = 1_000_000.0;

#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TokenSecret(String);

impl TokenSecret {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for TokenSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("TokenSecret(..)")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateToken {
    pub label: String,
    pub scopes: TokenScopes,
    #[serde(default = "hold")]
    pub policy: TokenPolicy,
    #[serde(default = "default_rate")]
    pub rate_per_minute: u32,
    #[serde(default = "default_messages")]
    pub daily_messages: u32,
    #[serde(default = "default_bytes")]
    pub daily_bytes: u64,
    #[serde(default)]
    pub signed: bool,
    /// What the chains this token's messages start may spend a day, in US
    /// dollars at list price. `None` spends without a limit of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_usd: Option<f64>,
}

fn usd(micros: u64) -> f64 {
    micros as f64 / MICROS_PER_USD
}

fn hold() -> TokenPolicy {
    TokenPolicy::Hold
}
fn default_rate() -> u32 {
    DEFAULT_RATE
}
fn default_messages() -> u32 {
    DEFAULT_MESSAGES
}
fn default_bytes() -> u64 {
    DEFAULT_BYTES
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeToken {
    pub label: Option<String>,
    pub scopes: Option<TokenScopes>,
    pub policy: Option<TokenPolicy>,
    pub rate_per_minute: Option<u32>,
    pub daily_messages: Option<u32>,
    pub daily_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_usd: Option<f64>,
}

/// Whether the hub's owner paused mail: the hub then queues it, and wakes
/// and delivers none of it until they resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailPause {
    pub paused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenView {
    pub id: MailTokenId,
    pub label: String,
    pub scopes: TokenScopes,
    pub policy: TokenPolicy,
    pub rate_per_minute: u32,
    pub daily_messages: u32,
    pub daily_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_usd: Option<f64>,
    pub signed: bool,
    pub created_ms: u64,
    pub revoked_ms: Option<u64>,
    pub last_used_ms: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct CreatedToken {
    pub token: TokenView,
    pub secret: TokenSecret,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signing_key: Option<TokenSecret>,
}

impl From<IngressToken> for TokenView {
    fn from(token: IngressToken) -> Self {
        Self {
            id: token.id,
            label: token.label,
            scopes: token.scopes,
            policy: token.policy,
            rate_per_minute: token.limits.rate_per_minute,
            daily_messages: token.limits.daily_messages,
            daily_bytes: token.limits.daily_bytes,
            daily_usd: token.limits.daily_micros.map(usd),
            signed: token.signed,
            created_ms: token.created_ms,
            revoked_ms: token.revoked_ms,
            last_used_ms: token.last_used_ms,
        }
    }
}

impl CreateToken {
    /// A request for a token labelled `label` reaching `scopes`, held for
    /// review, unsigned, with the default limits.
    pub fn new(label: String, scopes: TokenScopes) -> Self {
        Self {
            label,
            scopes,
            policy: hold(),
            rate_per_minute: default_rate(),
            daily_messages: default_messages(),
            daily_bytes: default_bytes(),
            signed: false,
            daily_usd: None,
        }
    }

    fn validated(mut self) -> Result<NewIngressToken, MailError> {
        parse_label(&self.label).map_err(|_| MailError::bad(INVALID_TOKEN))?;
        self.scopes.aliases = self
            .scopes
            .aliases
            .iter()
            .map(|alias| parse_handle_address(alias))
            .collect::<Result<_, _>>()
            .map_err(|_| MailError::bad(INVALID_TOKEN))?;
        if self.scopes.aliases.len() > MAX_SCOPES
            || validate_patterns(&self.scopes.topics).is_err()
            || self.rate_per_minute == 0
            || self.daily_messages == 0
            || self.daily_bytes == 0
            || self.daily_bytes > i64::MAX as u64
            || self
                .daily_usd
                .is_some_and(|usd| !(0.0..=MAX_DAILY_USD).contains(&usd))
            || self.scopes.kind == ScopeKind::Subscribe
                && (self.signed
                    || !self.scopes.aliases.is_empty()
                    || !self.scopes.topics.is_empty())
        {
            return Err(MailError::bad(INVALID_TOKEN));
        }
        Ok(NewIngressToken {
            label: self.label,
            scopes: self.scopes,
            policy: self.policy,
            signed: self.signed,
            limits: TokenLimits {
                rate_per_minute: self.rate_per_minute,
                daily_messages: self.daily_messages,
                daily_bytes: self.daily_bytes,
                daily_micros: self.daily_usd.map(usd_micros),
            },
        })
    }
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(TOKENS_PATH, get(list).post(create))
        .route(TOKEN_PATH, patch(change).delete(revoke))
        .route(COMMAND_PATH, post(command))
        .route(PAUSE_PATH, post(pause))
        .route(RESUME_PATH, post(resume))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Vec<TokenView>>, MailError> {
    let mail = service(&state)?;
    Ok(Json(
        mail.database(|tokens| Ok(tokens.list()?.into_iter().map(TokenView::from).collect()))
            .await?,
    ))
}

async fn create(
    State(state): State<Arc<AppState>>,
    Json(request): Json<CreateToken>,
) -> Result<impl IntoResponse, MailError> {
    let mail = service(&state)?;
    let request = request.validated()?;
    if let Some(space) = request.scopes.space {
        let state = mail.state.clone();
        let known = tokio::task::spawn_blocking(move || {
            let database = SessionDatabase::open_state(&state).map_err(MailError::internal)?;
            Ok::<_, MailError>(
                database
                    .spaces()
                    .tree()
                    .map_err(MailError::internal)?
                    .get(space)
                    .is_some(),
            )
        })
        .await
        .map_err(MailError::internal)??;
        if space == ALL_SPACES || !known {
            return Err(MailError::bad(INVALID_TOKEN));
        }
    }
    // Finish provisioning even when the caller disconnects after its token was stored.
    let created = tokio::spawn(async move { mail.create_token(request).await })
        .await
        .map_err(MailError::internal)??;
    Ok((StatusCode::CREATED, Json(created)))
}

impl MailIngress {
    async fn create_token(&self, request: NewIngressToken) -> Result<CreatedToken, MailError> {
        let secret = TokenSecret(random_token().map_err(MailError::internal)?);
        let signing_key = request
            .signed
            .then(random_token)
            .transpose()
            .map_err(MailError::internal)?
            .map(TokenSecret);
        let hash = SecretHash::of(secret.expose());
        let token = self
            .database(move |tokens| tokens.create(&request, &hash, now_ms()))
            .await?;
        if let Some(key) = &signing_key {
            let file = self.key_file(&token.id)?;
            let bytes = key.expose().as_bytes().to_vec();
            let saved = tokio::task::spawn_blocking(move || {
                file.compare_exchange(&FileRevision::Missing, Some(&bytes))
            })
            .await
            .map_err(MailError::internal)?;
            if saved.is_err() {
                let id = token.id;
                self.database(move |tokens| tokens.revoke(&id, now_ms()))
                    .await?;
                return Err(MailError::unavailable());
            }
        }
        Ok(CreatedToken {
            token: token.into(),
            secret,
            signing_key,
        })
    }
}

async fn change(
    State(state): State<Arc<AppState>>,
    Path(id): Path<MailTokenId>,
    Json(change): Json<ChangeToken>,
) -> Result<Json<TokenView>, MailError> {
    let mail = service(&state)?;
    let old = mail
        .database(move |tokens| Ok(tokens.list()?.into_iter().find(|token| token.id == id)))
        .await?
        .filter(|token| token.revoked_ms.is_none())
        .ok_or_else(MailError::not_found)?;
    if change
        .scopes
        .as_ref()
        .is_some_and(|scopes| scopes.kind != old.scopes.kind)
    {
        return Err(MailError::bad(INVALID_TOKEN));
    }
    let space = old.scopes.space;
    let mut scopes = change.scopes.unwrap_or(old.scopes);
    scopes.space = space;
    let request = CreateToken {
        label: change.label.unwrap_or(old.label),
        scopes,
        policy: change.policy.unwrap_or(old.policy),
        signed: old.signed,
        rate_per_minute: change.rate_per_minute.unwrap_or(old.limits.rate_per_minute),
        daily_messages: change.daily_messages.unwrap_or(old.limits.daily_messages),
        daily_bytes: change.daily_bytes.unwrap_or(old.limits.daily_bytes),
        daily_usd: change
            .daily_usd
            .or_else(|| old.limits.daily_micros.map(usd)),
    }
    .validated()?;
    let updated = mail
        .database(move |tokens| tokens.update(&id, &request))
        .await?
        .ok_or_else(MailError::not_found)?;
    Ok(Json(updated.into()))
}

/// Revocation prevents new requests. Mail already queued at the hub stays queued.
async fn revoke(
    State(state): State<Arc<AppState>>,
    Path(id): Path<MailTokenId>,
) -> Result<StatusCode, MailError> {
    service(&state)?
        .database(move |tokens| tokens.revoke(&id, now_ms()))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn command(
    State(state): State<Arc<AppState>>,
    Json(command): Json<MailCommand>,
) -> Result<Json<CommandAnswer>, MailError> {
    let mail = service(&state)?;
    Ok(Json(mail.router.command(mail.node.clone(), command).await))
}

async fn pause(State(state): State<Arc<AppState>>) -> Result<Json<MailPause>, MailError> {
    set_paused(&state, true).await
}

async fn resume(State(state): State<Arc<AppState>>) -> Result<Json<MailPause>, MailError> {
    set_paused(&state, false).await
}

/// Resuming drains the mail of every agent it waits for.
async fn set_paused(state: &Arc<AppState>, paused: bool) -> Result<Json<MailPause>, MailError> {
    let router = service(state)?.router.clone();
    let drains = tokio::task::spawn_blocking(move || router.set_paused(paused))
        .await
        .map_err(MailError::internal)?
        .map_err(MailError::internal)?;
    if let Some(drains) = drains {
        tokio::spawn(drains);
    }
    Ok(Json(MailPause { paused }))
}

#[cfg(test)]
mod tests {
    use super::TokenSecret;

    const SECRET: &str = "mtk-0123456789abcdef";

    #[test]
    fn a_token_secret_prints_redacted() {
        let secret = TokenSecret(SECRET.into());

        assert!(!format!("{:?}", Some(secret)).contains(SECRET));
    }
}
