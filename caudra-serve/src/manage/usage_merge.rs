//! `manage/usage/merge`: moves the usage this node recorded under a
//! provider, provider account or model endpoint name its configuration no
//! longer has into a current one, and tells which names those are.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use caudra_config::images::IMAGE_BACKENDS;
use caudra_config::providers::ProvidersConfig;
use caudra_providers::endpoint_usage::endpoint_usage_provider;
use caudra_providers::provider::provider_known;
use caudra_providers::provider_accounts::hub::lent_endpoints;
use caudra_providers::provider_accounts::{
    implicit_provider_account, listed_providers, pool_status,
};
use caudra_storage::endpoint_usage::UsageClass;
use caudra_storage::provider_rename::{ProviderRenames, read_provider_renames};
use caudra_storage::sessions::{SessionDatabase, SessionError};
use caudra_storage::usage_ledger::UsageReport;
use caudra_storage::usage_merge::{
    UsageMerge, UsageMergeError, UsageMerged, UsageSubject, recorded_models,
};
use caudra_storage::{StateClass, StorageError};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::task::{self, JoinError};

use super::usage::USAGE_VERSION;
use super::{ManageGuard, ManageRefusal};
use crate::node::NodeState;
use crate::precondition::refused;

pub(super) const WRITE_OPERATION: &str = "usage.write";
pub(super) const MERGE_PATH: &str = "/manage/usage/merge";
pub(super) const TARGETS_PATH: &str = "/manage/usage/merge/targets";
const INVALID: &str = "bad_usage_merge";
const NOTHING: &str = "no_usage_to_merge";
const FAILED: &str = "usage_merge_failed";
/// Between the provider and the account in a provider account row's label.
const LABEL_SEPARATOR: char = '/';

#[derive(Debug, Error)]
enum MergeError {
    #[error("{0}")]
    Request(String),
    #[error(transparent)]
    Merge(#[from] UsageMergeError),
    #[error(transparent)]
    Storage(#[from] SessionError),
    #[error(transparent)]
    Worker(#[from] JoinError),
    #[error(transparent)]
    Refused(#[from] ManageRefusal),
}

impl IntoResponse for MergeError {
    fn into_response(self) -> Response {
        match self {
            Self::Refused(refusal) => refusal.into_response(),
            Self::Request(_)
            | Self::Merge(
                UsageMergeError::Subject(_)
                | UsageMergeError::Kinds { .. }
                | UsageMergeError::Providers { .. }
                | UsageMergeError::ForeignAccount { .. }
                | UsageMergeError::Cutoff(_)
                | UsageMergeError::LaterCutoff(_)
                | UsageMergeError::Same(_),
            ) => refused(StatusCode::BAD_REQUEST, &self.to_string(), INVALID),
            Self::Merge(UsageMergeError::Nothing(_) | UsageMergeError::NothingOfModel { .. }) => {
                refused(StatusCode::NOT_FOUND, &self.to_string(), NOTHING)
            }
            Self::Merge(
                UsageMergeError::Backup { .. }
                | UsageMergeError::Changed { .. }
                | UsageMergeError::Unsettled { .. }
                | UsageMergeError::Storage(_),
            )
            | Self::Storage(_)
            | Self::Worker(_) => {
                tracing::error!(error = %self, "could not merge recorded usage");
                refused(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Could not merge the usage recorded on this node",
                    FAILED,
                )
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MergeRequest {
    from: String,
    into: String,
    #[serde(default)]
    model: Option<String>,
    /// RFC 3339 or a date, as `caudra usage merge --before` takes it.
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetParams {
    from: String,
}

#[derive(Serialize)]
struct Merged {
    version: u32,
    dry_run: bool,
    #[serde(flatten)]
    merged: UsageMerged,
}

#[derive(Serialize)]
struct Targets {
    version: u32,
    from: String,
    kind: &'static str,
    /// The likeliest first.
    targets: Vec<Target>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct Target {
    name: String,
    /// A rename moved the name here, or it is the same provider's account
    /// or an endpoint of the same class serving a model the name recorded.
    suggested: bool,
}

type Accounts = fn(&str) -> Option<BTreeSet<String>>;

/// The names this node files usage under now: the providers it defines or
/// knows, their provider accounts, and its own and hub-lent endpoints.
pub(super) struct CurrentNames {
    config: ProvidersConfig,
    /// The providers with a provider account, a definition, or a hub's
    /// lending, which a provider's usage merges into.
    providers: BTreeSet<String>,
    /// Each class's endpoints, with the models each serves.
    endpoints: BTreeMap<UsageClass, BTreeMap<String, Vec<String>>>,
    /// A provider's accounts, `None` when they cannot be read.
    accounts: Accounts,
}

impl CurrentNames {
    /// Reads the configuration and the account pools, so async code calls
    /// it off the runtime's workers.
    pub(super) fn load() -> Self {
        let config = ProvidersConfig::load();
        let lent = lent_endpoints();
        let decisions = config
            .decisions
            .iter()
            .map(|(name, def)| {
                let model = def
                    .model
                    .clone()
                    .unwrap_or_else(|| def.protocol.default_model().to_owned());
                (name.clone(), vec![model])
            })
            .chain(
                lent.decisions
                    .into_iter()
                    .map(|lent| (lent.endpoint.name, vec![lent.endpoint.model])),
            )
            .collect();
        let embeddings = config
            .embeddings
            .iter()
            .map(|(name, def)| (name.clone(), vec![def.model.clone()]))
            .chain(
                lent.embeddings
                    .into_iter()
                    .map(|lent| (lent.endpoint.name, vec![lent.endpoint.model])),
            )
            .collect();
        let images = IMAGE_BACKENDS
            .iter()
            .map(|backend| (backend.name.to_owned(), Vec::new()))
            .chain(
                config
                    .images
                    .iter()
                    .map(|(name, def)| (name.clone(), def.models.clone())),
            )
            .collect();
        Self {
            providers: listed_providers()
                .into_iter()
                .chain(config.providers.keys().cloned())
                .collect(),
            endpoints: BTreeMap::from([
                (UsageClass::Decisions, decisions),
                (UsageClass::Embeddings, embeddings),
                (UsageClass::Images, images),
            ]),
            accounts: current_accounts,
            config,
        }
    }

    /// Each provider, provider account and endpoint row of `usage`, nested
    /// ones too, whose name this node no longer has, by the row's label,
    /// with the name a merge takes for it. An account of a provider the node no longer has
    /// is left to the provider's row, and a provider's spend with no account recorded
    /// names no account to have.
    pub(super) fn stale(&self, usage: &UsageReport) -> BTreeMap<String, String> {
        let breakdowns = &usage.breakdowns;
        let providers = breakdowns
            .provider
            .labels()
            .filter_map(|label| Some((label, label.parse::<UsageSubject>().ok()?)));
        let accounts = breakdowns.provider_account.labels().filter_map(|label| {
            let (provider, name) = label
                .split_once(LABEL_SEPARATOR)
                .filter(|(_, name)| !name.is_empty())?;
            let subject = UsageSubject::ProviderAccount {
                provider: provider.to_owned(),
                name: name.to_owned(),
            };
            Some((label, subject))
        });
        providers
            .chain(accounts)
            .filter(|(_, subject)| self.is_current(subject) == Some(false))
            .map(|(label, subject)| (label.to_owned(), subject.to_string()))
            .collect()
    }

    /// `None` for an account of a provider the node no longer has, whose
    /// accounts it cannot read, or whose name a process makes from its
    /// environment or configuration, which another process may still have.
    fn is_current(&self, subject: &UsageSubject) -> Option<bool> {
        match subject {
            UsageSubject::Provider(provider) => Some(provider_known(provider, &self.config)),
            UsageSubject::Endpoint { class, name } => Some(
                self.endpoints
                    .get(class)
                    .is_some_and(|endpoints| endpoints.contains_key(name)),
            ),
            UsageSubject::ProviderAccount { provider, name } => {
                if !provider_known(provider, &self.config) || implicit_provider_account(name) {
                    return None;
                }
                (self.accounts)(provider).map(|accounts| accounts.contains(name))
            }
        }
    }

    /// The current names of `from`'s kind it can merge into, the likeliest
    /// first: where a provider rename moved it, the same provider's
    /// accounts, or the endpoints of its class that serve a model it
    /// recorded usage of.
    fn targets(
        &self,
        from: &UsageSubject,
        renames: &ProviderRenames,
        models: &[String],
    ) -> Vec<Target> {
        let mut targets: Vec<Target> = match from {
            UsageSubject::Provider(provider) => {
                let renamed = renamed_to(renames, provider)
                    .filter(|renamed| provider_known(renamed, &self.config));
                self.providers
                    .iter()
                    .chain(&renamed)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .map(|name| Target {
                        name: name.clone(),
                        suggested: Some(name) == renamed.as_ref(),
                    })
                    .collect()
            }
            UsageSubject::ProviderAccount { provider, .. } => (self.accounts)(provider)
                .unwrap_or_default()
                .into_iter()
                .map(|name| Target {
                    name: UsageSubject::ProviderAccount {
                        provider: provider.clone(),
                        name,
                    }
                    .to_string(),
                    suggested: true,
                })
                .collect(),
            UsageSubject::Endpoint { class, .. } => self
                .endpoints
                .get(class)
                .into_iter()
                .flatten()
                .map(|(name, served)| Target {
                    name: class.usage_provider(name),
                    suggested: served.iter().any(|model| models.contains(model)),
                })
                .collect(),
        };
        let from = from.to_string();
        targets.retain(|target| target.name != from);
        targets.sort_by(|left, right| {
            right
                .suggested
                .cmp(&left.suggested)
                .then_with(|| left.name.cmp(&right.name))
        });
        targets
    }
}

fn current_accounts(provider: &str) -> Option<BTreeSet<String>> {
    let pool = pool_status(provider, None).ok()?;
    Some(
        pool.provider_accounts
            .into_iter()
            .map(|account| account.name)
            .collect(),
    )
}

/// Where the renames in `renames` took `provider` last.
fn renamed_to(renames: &ProviderRenames, provider: &str) -> Option<String> {
    let mut seen = BTreeSet::from([provider.to_owned()]);
    let mut to = renames.get(provider)?.to.clone();
    while seen.insert(to.clone())
        && let Some(next) = renames.get(&to)
    {
        to = next.to.clone();
    }
    Some(to)
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(MERGE_PATH, post(merge))
        .route(TARGETS_PATH, get(targets))
}

async fn merge(
    State(state): State<Arc<NodeState>>,
    Extension(guard): Extension<ManageGuard>,
    body: Bytes,
) -> Result<Json<Merged>, MergeError> {
    let request: MergeRequest =
        serde_json::from_slice(&body).map_err(|error| MergeError::Request(error.to_string()))?;
    let before = request.before.as_deref().map(str::parse).transpose()?;
    let merge = UsageMerge::new(request.from.parse()?, request.into.parse()?, request.model)?
        .recorded_before(before)?;
    let dry_run = request.dry_run;
    let hub = guard.managing_hub().map(|(hub, _)| hub.to_owned());
    let merged = task::spawn_blocking(move || {
        let providers = ProvidersConfig::load();
        let merge = match merge.with_endpoints_counted_under(&state.state_dir, &|class, name| {
            endpoint_usage_provider(&providers, class, name)
        }) {
            Ok(merge) => merge,
            Err(error) => return Ok(Err(error)),
        };
        if dry_run {
            return Ok(merge.plan(&state.state_dir));
        }
        guard.commit(|| merge.run(&state.state_dir))
    })
    .await??;
    match &merged {
        Ok(merged) => tracing::info!(
            from = %merged.from,
            into = %merged.into,
            model = merged.model.as_deref(),
            no_account = merged.no_account,
            before = merged.before.as_ref().map(ToString::to_string),
            dry_run,
            rows = merged.rows(),
            backup = ?merged.backup,
            hub = hub.as_deref(),
            "answered a usage merge"
        ),
        Err(error) => {
            tracing::warn!(%error, dry_run, hub = hub.as_deref(), "refused a usage merge")
        }
    }
    let mut merged = merged?;
    merged.backup = merged
        .backup
        .and_then(|path| path.file_name().map(PathBuf::from));
    Ok(Json(Merged {
        version: USAGE_VERSION,
        dry_run,
        merged,
    }))
}

async fn targets(
    State(state): State<Arc<NodeState>>,
    query: Result<Query<TargetParams>, QueryRejection>,
) -> Result<Json<Targets>, MergeError> {
    let Query(params) = query.map_err(|error| MergeError::Request(error.body_text()))?;
    let from: UsageSubject = params.from.parse()?;
    task::spawn_blocking(move || {
        let models = match SessionDatabase::open_read_only(
            &state.state_dir.for_class(StateClass::Persistent),
        ) {
            Ok(database) => recorded_models(&database, &from)?,
            Err(SessionError::Storage(StorageError::NotFound(_))) => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        let renames = read_provider_renames(&state.state_dir).map_err(UsageMergeError::from)?;
        Ok(Json(Targets {
            version: USAGE_VERSION,
            from: from.to_string(),
            kind: from.kind(),
            targets: CurrentNames::load().targets(&from, &renames, &models),
        }))
    })
    .await?
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use caudra_config::providers::ProvidersConfig;
    use caudra_storage::endpoint_usage::UsageClass;
    use caudra_storage::provider_rename::{ProviderRenames, RenamedProvider};
    use caudra_storage::usage_ledger::{LedgerPurpose, MAX_KEYS, TurnUsage, UsageLedger};
    use caudra_storage::usage_merge::UsageSubject;
    use http::{Method, StatusCode};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{CurrentNames, INVALID, MERGE_PATH, NOTHING, TARGETS_PATH, Target};
    use crate::manage::usage::USAGE_PATH;
    use crate::test_server::{Reply, TestServer, self_path};

    const ANTHROPIC: &str = "anthropic";
    const OPENAI: &str = "openai";
    const RETIRED: &str = "retired-gpu";
    const RENAMED_ONCE: &str = "renamed-gpu";
    const ACCOUNT: &str = "anthropic";
    const SECOND_ACCOUNT: &str = "anthropic2";
    const OLD_ACCOUNT: &str = "personal";
    const ENDPOINT: &str = "qwen";
    const OTHER_ENDPOINT: &str = "fast";
    const OLD_ENDPOINT: &str = "decisions:decision";
    const MODEL: &str = "qwen4-35b-a3b";
    const OTHER_MODEL: &str = "gemma-5";
    const INPUT: u64 = 40;
    const COST: f64 = 0.5;
    const FLAGGED: &str = "a row under a name the node no longer has must be flagged";
    const SUGGESTED_FIRST: &str = "the likeliest targets must come first";
    const CUTOFF: &str = "2026-06-01";
    const CUTOFF_RFC_3339: &str = "2026-06-01T00:00:00Z";
    const LATER_YEAR: &str = "2200-01-01";
    /// When a turn before [`CUTOFF`] was recorded, in seconds.
    const EARLIER: u64 = 1_767_225_600;
    const BACKUP_PREFIX: &str = "usage-merge.";
    const BACKUP_NAME_ONLY: &str = "a merge must name its backup without the node's path";

    fn anthropic_accounts(provider: &str) -> Option<BTreeSet<String>> {
        (provider == ANTHROPIC).then(|| BTreeSet::from([ACCOUNT.into(), SECOND_ACCOUNT.into()]))
    }

    fn names() -> CurrentNames {
        CurrentNames {
            config: ProvidersConfig::default(),
            providers: BTreeSet::from([ANTHROPIC.into(), OPENAI.into()]),
            endpoints: BTreeMap::from([(
                UsageClass::Decisions,
                BTreeMap::from([
                    (ENDPOINT.into(), vec![MODEL.into()]),
                    (OTHER_ENDPOINT.into(), vec![OTHER_MODEL.into()]),
                ]),
            )]),
            accounts: anthropic_accounts,
        }
    }

    fn subject(text: &str) -> UsageSubject {
        text.parse().unwrap()
    }

    fn target(name: &str, suggested: bool) -> Target {
        Target {
            name: name.into(),
            suggested,
        }
    }

    #[test_case(&format!("{ANTHROPIC}:{OLD_ACCOUNT}"), Some(false) ; "a_signed_out_account")]
    #[test_case(&format!("{ANTHROPIC}:{ACCOUNT}"), Some(true) ; "a_current_account")]
    #[test_case(&format!("{RETIRED}:{ACCOUNT}"), None ; "an_account_of_a_provider_gone_too")]
    #[test_case(&format!("{ANTHROPIC}:env"), None ; "an_environment_key")]
    #[test_case(&format!("{ANTHROPIC}:env-2"), None ; "a_numbered_environment_key")]
    #[test_case(&format!("{ANTHROPIC}:config"), None ; "a_configured_key")]
    #[test_case(&format!("{ANTHROPIC}:default"), None ; "a_keyless_provider")]
    #[test_case(RETIRED, Some(false) ; "a_provider_gone")]
    #[test_case(OPENAI, Some(true) ; "a_known_provider")]
    #[test_case(OLD_ENDPOINT, Some(false) ; "an_endpoint_gone")]
    #[test_case(&format!("decisions:{ENDPOINT}"), Some(true) ; "a_current_endpoint")]
    fn a_name_is_current_while_the_node_has_it(name: &str, expected: Option<bool>) {
        assert_eq!(names().is_current(&subject(name)), expected);
    }

    #[test]
    fn an_account_merges_into_the_same_providers_accounts() {
        let targets = names().targets(
            &subject(&format!("{ANTHROPIC}:{ACCOUNT}")),
            &ProviderRenames::new(),
            &[],
        );

        assert_eq!(
            targets,
            [target(&format!("{ANTHROPIC}:{SECOND_ACCOUNT}"), true)]
        );
    }

    #[test]
    fn an_endpoint_serving_a_model_the_old_one_recorded_comes_first() {
        let targets = names().targets(
            &subject(OLD_ENDPOINT),
            &ProviderRenames::new(),
            &[MODEL.into()],
        );

        assert_eq!(
            targets,
            [
                target(&format!("decisions:{ENDPOINT}"), true),
                target(&format!("decisions:{OTHER_ENDPOINT}"), false),
            ],
            "{SUGGESTED_FIRST}"
        );
    }

    #[test]
    fn a_provider_merges_first_where_its_renames_took_it() {
        let renamed = |to: &str| RenamedProvider {
            to: to.into(),
            at_ms: 0,
        };
        let renames = ProviderRenames::from([
            (RETIRED.into(), renamed(RENAMED_ONCE)),
            (RENAMED_ONCE.into(), renamed(OPENAI)),
        ]);

        let targets = names().targets(&subject(RETIRED), &renames, &[]);

        assert_eq!(
            targets,
            [target(OPENAI, true), target(ANTHROPIC, false)],
            "{SUGGESTED_FIRST}"
        );
    }

    fn turn(provider: &str) -> TurnUsage {
        TurnUsage {
            provider: provider.into(),
            provider_account: String::new(),
            model: MODEL.into(),
            cwd: String::new(),
            purpose: LedgerPurpose::Chat,
            input: INPUT,
            output: 0,
            cache_creation: 0,
            cache_read: 0,
            cost: Some(COST),
            subscription: false,
        }
    }

    fn post(server: &TestServer, body: Value) -> Reply {
        server.send(Method::POST, &self_path(MERGE_PATH), |request| {
            request
                .bearer_auth(server.server.secret().expose())
                .body(body.to_string())
        })
    }

    fn get(server: &TestServer, path: &str) -> Value {
        let reply = server.send(Method::GET, &self_path(path), |request| {
            request.bearer_auth(server.server.secret().expose())
        });
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn record(server: &TestServer) {
        let ledger = UsageLedger::open(&server.state_dir).unwrap();
        for provider in [RETIRED, OLD_ENDPOINT, ANTHROPIC] {
            ledger.record(&turn(provider)).unwrap();
        }
    }

    #[test]
    fn the_report_flags_the_rows_of_names_the_node_no_longer_has() {
        let server = TestServer::start();
        record(&server);

        let report = get(&server, &format!("{USAGE_PATH}?split=provider"));

        assert_eq!(
            report["stale"],
            json!({ RETIRED: RETIRED, OLD_ENDPOINT: OLD_ENDPOINT }),
            "{FLAGGED}"
        );
    }

    #[test]
    fn the_report_flags_the_rows_its_breakdown_folds_into_other() {
        let server = TestServer::start();
        let ledger = UsageLedger::open(&server.state_dir).unwrap();
        let retired: Vec<String> = (0..=MAX_KEYS).map(|n| format!("{RETIRED}-{n}")).collect();
        for provider in &retired {
            ledger.record(&turn(provider)).unwrap();
        }

        let report = get(&server, &format!("{USAGE_PATH}?split=provider"));

        assert!(
            report["breakdowns"]["provider"]["other"].is_object(),
            "{report}"
        );
        let flagged = report["stale"].as_object().unwrap();
        assert_eq!(flagged.len(), retired.len(), "{FLAGGED}");
    }

    #[test]
    fn a_dry_run_answers_what_would_move_and_a_merge_moves_it() {
        let server = TestServer::start();
        record(&server);
        let request = |dry_run| json!({ "from": RETIRED, "into": OPENAI, "dry_run": dry_run });

        let planned = post(&server, request(true));
        let merged = post(&server, request(false));
        let again = post(&server, request(true));

        assert_eq!(planned.status, StatusCode::OK, "{}", planned.body);
        let planned: Value = serde_json::from_str(&planned.body).unwrap();
        assert_eq!(planned["dry_run"], true);
        assert_eq!(planned["tables"][0]["table"], "usage_ledger");
        assert_eq!(planned["tables"][0]["tokens"], INPUT);
        assert_eq!(planned["backup"], Value::Null);
        let merged: Value = serde_json::from_str(&merged.body).unwrap();
        let backup = merged["backup"].as_str().unwrap();
        assert!(
            backup.starts_with(BACKUP_PREFIX),
            "{BACKUP_NAME_ONLY}: {backup}"
        );
        assert_eq!(again.status, StatusCode::NOT_FOUND, "{}", again.body);
        assert_eq!(
            serde_json::from_str::<Value>(&again.body).unwrap()["kind"],
            NOTHING
        );
    }

    #[test_case(json!({ "from": RETIRED, "into": OPENAI, "before": CUTOFF, "dry_run": true }), RETIRED, Some(CUTOFF_RFC_3339), false ; "before_a_time")]
    #[test_case(json!({ "from": ANTHROPIC, "into": format!("{ANTHROPIC}:{ACCOUNT}"), "dry_run": true }), ANTHROPIC, None, true ; "of_a_providers_usage_with_no_account")]
    fn a_dry_run_answers_how_the_merge_is_scoped(
        body: Value,
        from: &str,
        before: Option<&str>,
        no_account: bool,
    ) {
        let server = TestServer::start();
        record(&server);
        UsageLedger::open(&server.state_dir)
            .unwrap()
            .record_at(&turn(RETIRED), EARLIER)
            .unwrap();

        let reply = post(&server, body);

        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let planned: Value = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(planned["from"], from);
        assert_eq!(planned["before"], json!(before));
        assert_eq!(planned["no_account"], no_account);
    }

    #[test_case(json!({ "from": ANTHROPIC, "into": format!("{OPENAI}:{ACCOUNT}") }) ; "into_another_providers_account")]
    #[test_case(json!({ "from": RETIRED, "into": OPENAI, "before": "soon" }) ; "before_no_time")]
    #[test_case(json!({ "from": RETIRED, "into": OPENAI, "before": LATER_YEAR }) ; "before_a_time_later_than_now")]
    #[test_case(json!({ "from": RETIRED, "into": OLD_ENDPOINT }) ; "across_kinds")]
    #[test_case(json!({ "from": RETIRED, "into": RETIRED }) ; "into_itself")]
    #[test_case(json!({ "from": "decisions", "into": OPENAI }) ; "a_bare_class")]
    #[test_case(json!({ "from": RETIRED }) ; "no_target")]
    fn a_merge_it_cannot_make_is_refused(body: Value) {
        let server = TestServer::start();

        let reply = post(&server, body);

        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
        assert_eq!(
            serde_json::from_str::<Value>(&reply.body).unwrap()["kind"],
            INVALID
        );
    }

    #[test]
    fn the_targets_name_the_kind_of_the_name_merged() {
        let server = TestServer::start();

        let targets = get(&server, &format!("{TARGETS_PATH}?from={OLD_ENDPOINT}"));

        assert_eq!(targets["from"], OLD_ENDPOINT);
        assert_eq!(targets["kind"], "decision model");
        assert!(targets["targets"].is_array(), "{targets}");
    }
}
