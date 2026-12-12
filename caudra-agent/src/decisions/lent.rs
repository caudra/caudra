//! A decision endpoint the managing hub lends. Its engine answers only while
//! the hub still lends the endpoint as it was built, with the same key, so a
//! session that started with it stops calling it once the lease ends.

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use caudra_config::decisions::DecisionEndpoint;
use caudra_decision::{
    Capabilities, Deadlines, DecisionEngine, DecisionError, DecisionRequest, DecisionResponse,
    Meter,
};

use crate::named_endpoints::{self, DecisionEndpoints};

const LEASE_ENDED: &str = "the hub no longer lends this endpoint or its key";

pub(super) struct LentEngine {
    endpoint: DecisionEndpoint,
    key: Option<String>,
    inner: Arc<dyn DecisionEngine>,
}

impl LentEngine {
    pub(super) fn new(
        endpoint: DecisionEndpoint,
        key: Option<String>,
        inner: Arc<dyn DecisionEngine>,
    ) -> Self {
        Self {
            endpoint,
            key,
            inner,
        }
    }

    /// Whether the hub still lends the endpoint as it was built, with the
    /// same key, under its name or, once the hub renamed it, another.
    fn still_lent(&self) -> Result<(), DecisionError> {
        let name = &self.endpoint.name;
        let lent_as = |endpoint: &DecisionEndpoint| {
            named_endpoints::lent_api_key::<DecisionEndpoints>(endpoint)
                .is_ok_and(|key| key.map(|key| key.value) == self.key)
        };
        let renamed = || {
            named_endpoints::lent_names::<DecisionEndpoints>()
                .into_iter()
                .any(|(_, name)| {
                    lent_as(&DecisionEndpoint {
                        name,
                        ..self.endpoint.clone()
                    })
                })
        };
        if lent_as(&self.endpoint) || renamed() {
            Ok(())
        } else {
            tracing::warn!(endpoint = %name, "skipped a decision: the hub no longer lends its endpoint or key");
            Err(DecisionError::Rejected(LEASE_ENDED))
        }
    }
}

#[async_trait]
impl DecisionEngine for LentEngine {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    async fn decide(
        &self,
        request: &DecisionRequest,
        deadline: Instant,
    ) -> Result<DecisionResponse, DecisionError> {
        self.still_lent()?;
        self.inner.decide(request, deadline).await
    }

    async fn decide_metered(
        &self,
        request: &DecisionRequest,
        deadlines: Deadlines,
        meter: &dyn Meter,
    ) -> Result<DecisionResponse, DecisionError> {
        self.still_lent()?;
        self.inner.decide_metered(request, deadlines, meter).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use caudra_config::decisions::{DecisionEndpoint, DecisionProtocol, DecisionsConfig};
    use caudra_config::named_endpoint::{KeySource, ModelClass};
    use caudra_config::providers::ProvidersConfig;
    use caudra_decision::{DecisionEngine, DecisionError};
    use caudra_providers::AgentError;
    use caudra_providers::provider_accounts::hub::{
        HubAssignment, HubLeases, Lease, Lent, LentEndpoints, install_hub_leases,
    };
    use caudra_storage::StateDir;
    use caudra_storage::active_endpoint::EndpointSelection;
    use caudra_storage::auth::save_decision_credentials;
    use caudra_storage::decisions::ACTIVE_DECISION_ENDPOINT;
    use caudra_storage::provider_accounts::{ProviderAccountName, StoredProviderAccountHealth};
    use serde_json::json;
    use tempfile::TempDir;

    use super::LEASE_ENDED;
    use crate::decisions::probe::tests::serve;
    use crate::decisions::probe::{TEST_QUESTION, test_request};
    use crate::decisions::{Decisions, resolve_active_decisions};

    const NAME: &str = "tunnel";
    const RENAMED: &str = "bore";
    const HUB: &str = "hub-fingerprint";
    const MODEL: &str = "jev-lent";
    const HUB_KEY: &str = "hub-key-canary";
    const LOCAL_KEY: &str = "local-key-canary";
    const DEFINITION: &str = "definition-digest";
    const STATUS_OK: u16 = 200;
    const WAIT: Duration = Duration::from_secs(30);
    const UNREACHABLE: &str = "no hub in this test lends provider accounts";

    /// A hub that lends this node one decision endpoint, keyed, while
    /// `key` holds its lease.
    struct LendingHub {
        endpoint: Mutex<DecisionEndpoint>,
        key: Mutex<Option<String>>,
    }

    impl LendingHub {
        fn endpoint(&self) -> DecisionEndpoint {
            self.endpoint
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    impl HubLeases for LendingHub {
        fn assigned(&self) -> Vec<HubAssignment> {
            Vec::new()
        }

        fn held(&self, _: &str, _: &str, _: &ProviderAccountName) -> Option<Lease> {
            None
        }

        fn lease(
            &self,
            _: &str,
            _: &str,
            _: &ProviderAccountName,
            _: Option<&str>,
        ) -> Result<Lease, AgentError> {
            Err(AgentError::Config {
                message: UNREACHABLE.to_owned(),
            })
        }

        fn report_quota(
            &self,
            _: &str,
            _: &str,
            _: &ProviderAccountName,
            _: &StoredProviderAccountHealth,
        ) {
        }

        fn lent_endpoints(&self) -> LentEndpoints {
            LentEndpoints {
                hub: HUB.to_owned(),
                decisions: vec![Lent {
                    endpoint: self.endpoint(),
                    keyed: true,
                    definition: DEFINITION.to_owned(),
                }],
                embeddings: Vec::new(),
            }
        }

        fn lent_key(&self, class: ModelClass, name: &str, definition: &str) -> Option<String> {
            (class == ModelClass::Decisions
                && name == self.endpoint().name
                && definition == DEFINITION)
                .then(|| {
                    self.key
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone()
                })
                .flatten()
        }
    }

    struct Lending {
        hub: Arc<LendingHub>,
        decisions: Decisions,
        requests: Receiver<String>,
        dir: StateDir,
        _root: TempDir,
    }

    /// A session whose active decision endpoint is `NAME`, which the hub
    /// lends with `HUB_KEY` leased though this node saved `LOCAL_KEY` under
    /// the same name.
    fn lending() -> Lending {
        let reply = json!({
            "model": MODEL,
            "answers": {TEST_QUESTION: {"type": "noul", "noul": 0.9}},
            "usage": {"input_tokens": 1, "output_tokens": 1}
        });
        let (base_url, requests) = serve(STATUS_OK, &reply.to_string());
        let mut endpoint =
            DecisionEndpoint::new(NAME, DecisionProtocol::TypeSafe, base_url.parse().unwrap());
        endpoint.model = MODEL.to_owned();
        endpoint.lent = true;
        let hub = Arc::new(LendingHub {
            endpoint: Mutex::new(endpoint),
            key: Mutex::new(Some(HUB_KEY.to_owned())),
        });
        install_hub_leases(Arc::clone(&hub) as Arc<dyn HubLeases>);
        let root = TempDir::new().unwrap();
        let dir = StateDir::from_path(root.path().into());
        save_decision_credentials(&dir, NAME, LOCAL_KEY).unwrap();
        let chosen = EndpointSelection::Hub {
            hub: HUB.to_owned(),
            name: NAME.to_owned(),
        };
        ACTIVE_DECISION_ENDPOINT
            .persist_selection(&dir, Some(&chosen))
            .unwrap();
        let config =
            resolve_active_decisions(&DecisionsConfig::default(), &dir, ProvidersConfig::default)
                .unwrap();
        Lending {
            hub,
            decisions: Decisions::new(config, &dir).unwrap(),
            requests,
            dir,
            _root: root,
        }
    }

    fn assert_sent_only_the_hubs_key(sent: &str) {
        assert!(
            sent.contains(&format!("authorization: bearer {HUB_KEY}")),
            "{sent}"
        );
        assert!(!sent.contains(LOCAL_KEY), "{sent}");
    }

    /// The active lent endpoint calls the hub's address with the hub's key
    /// alone, and once the lease ends it calls nothing and the next session
    /// finds decisions off.
    #[test]
    fn a_lent_endpoint_sends_only_the_hubs_key_to_the_hubs_address_until_its_lease_ends() {
        let Lending {
            hub,
            decisions,
            requests,
            dir,
            _root,
        } = lending();

        let engine = decisions.0.engine.clone().unwrap();
        smol::block_on(engine.decide(&test_request(MODEL), Instant::now() + WAIT)).unwrap();
        let sent = requests.recv_timeout(WAIT).unwrap().to_ascii_lowercase();

        assert_eq!(decisions.key_source(), Some(KeySource::Hub));
        assert_sent_only_the_hubs_key(&sent);
        *hub.key.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let ended = smol::block_on(engine.decide(&test_request(MODEL), Instant::now() + WAIT));
        assert!(
            matches!(ended, Err(DecisionError::Rejected(reason)) if reason == LEASE_ENDED),
            "{ended:?}"
        );
        let off =
            resolve_active_decisions(&DecisionsConfig::default(), &dir, ProvidersConfig::default)
                .unwrap();
        assert!(off.endpoint.is_none());
    }

    /// A session that started with the endpoint keeps deciding once the hub
    /// renames it, since the hub still lends it as it was built, with the
    /// same key.
    #[test]
    fn a_running_session_keeps_deciding_once_the_hub_renames_its_endpoint() {
        let Lending {
            hub,
            decisions,
            requests,
            ..
        } = lending();
        let engine = decisions.0.engine.clone().unwrap();

        hub.endpoint
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .name = RENAMED.to_owned();
        smol::block_on(engine.decide(&test_request(MODEL), Instant::now() + WAIT)).unwrap();

        let sent = requests.recv_timeout(WAIT).unwrap().to_ascii_lowercase();
        assert_sent_only_the_hubs_key(&sent);
    }
}
