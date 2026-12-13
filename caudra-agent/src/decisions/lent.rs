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

use crate::named_endpoints::{self, DecisionEndpoints, Lender};

const LEASE_ENDED: &str = "the hub no longer lends this endpoint or its key";

pub(super) struct LentEngine {
    endpoint: DecisionEndpoint,
    lender: Option<Lender>,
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
            lender: named_endpoints::lender::<DecisionEndpoints>(&endpoint.name),
            endpoint,
            key,
            inner,
        }
    }

    /// Whether the hub that lent the endpoint still lends it, in the same
    /// tenure, as it was built, with the same key, under its name or, once
    /// the hub renamed it, under the name its origin goes by now.
    fn still_lent(&self) -> Result<(), DecisionError> {
        let lent = self.lender.as_ref().is_some_and(|lender| {
            named_endpoints::lent_api_key_from::<DecisionEndpoints>(lender, &self.endpoint)
                .is_ok_and(|key| key.map(|key| key.value) == self.key)
        });
        if lent {
            Ok(())
        } else {
            tracing::warn!(endpoint = %self.endpoint.name, "skipped a decision: the hub no longer lends its endpoint or key");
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
    use test_case::test_case;

    use super::LEASE_ENDED;
    use crate::decisions::probe::tests::serve;
    use crate::decisions::probe::{TEST_QUESTION, test_request};
    use crate::decisions::{Decisions, resolve_active_decisions};

    const NAME: &str = "tunnel";
    const RENAMED: &str = "bore";
    /// An endpoint the hub lends beside [`NAME`], as it is built but for
    /// its name and origin.
    const TWIN: &str = "twin";
    const ORIGIN: &str = "tunnel-origin";
    const TWIN_ORIGIN: &str = "twin-origin";
    const OTHER_ORIGIN: &str = "other-origin";
    const HUB: &str = "hub-fingerprint";
    const OTHER_HUB: &str = "other-hub-fingerprint";
    const TENURE: &str = "first-tenure";
    const NEXT_TENURE: &str = "next-tenure";
    const MODEL: &str = "jev-lent";
    const HUB_KEY: &str = "hub-key-canary";
    const LOCAL_KEY: &str = "local-key-canary";
    const DEFINITION: &str = "definition-digest";
    const STATUS_OK: u16 = 200;
    const WAIT: Duration = Duration::from_secs(30);
    const UNREACHABLE: &str = "no hub in this test lends provider accounts";

    /// What a hub lends now: who, in which tenure, and each endpoint by name
    /// and origin, all built alike.
    struct Lends {
        hub: &'static str,
        tenure: &'static str,
        named: Vec<(&'static str, &'static str)>,
    }

    /// A hub that lends this node decision endpoints built alike, keyed,
    /// while `key` holds their lease.
    struct LendingHub {
        endpoint: DecisionEndpoint,
        lends: Mutex<Lends>,
        key: Mutex<Option<String>>,
    }

    impl LendingHub {
        fn lends(&self, lends: Lends) {
            *self.lends.lock().unwrap_or_else(PoisonError::into_inner) = lends;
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
            let lends = self.lends.lock().unwrap_or_else(PoisonError::into_inner);
            LentEndpoints {
                hub: lends.hub.to_owned(),
                tenure: lends.tenure.to_owned(),
                decisions: lends
                    .named
                    .iter()
                    .map(|(name, origin)| Lent {
                        endpoint: DecisionEndpoint {
                            name: (*name).to_owned(),
                            ..self.endpoint.clone()
                        },
                        keyed: true,
                        definition: DEFINITION.to_owned(),
                        origin: Some((*origin).to_owned()),
                    })
                    .collect(),
                embeddings: Vec::new(),
            }
        }

        fn lent_key(&self, class: ModelClass, name: &str, definition: &str) -> Option<String> {
            let lends = self.lends.lock().unwrap_or_else(PoisonError::into_inner);
            (class == ModelClass::Decisions
                && lends.named.iter().any(|(lent, _)| *lent == name)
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
    /// lends beside [`TWIN`] with `HUB_KEY` leased though this node saved
    /// `LOCAL_KEY` under the same name.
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
            endpoint,
            lends: Mutex::new(Lends {
                hub: HUB,
                tenure: TENURE,
                named: vec![(NAME, ORIGIN), (TWIN, TWIN_ORIGIN)],
            }),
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

    /// A session that started with the endpoint keeps deciding while the
    /// hub that lent it lends its origin in the same tenure, as it was
    /// built, under any name: once the hub renames it, never once it lends
    /// only a twin, gives the name to another origin, or lends anew in
    /// another tenure.
    #[test_case(HUB, TENURE, &[(RENAMED, ORIGIN), (TWIN, TWIN_ORIGIN)], true ; "renamed")]
    #[test_case(HUB, TENURE, &[(TWIN, TWIN_ORIGIN)], false ; "withdrawn_beside_a_twin")]
    #[test_case(HUB, TENURE, &[(NAME, OTHER_ORIGIN)], false ; "name_given_to_another_origin")]
    #[test_case(HUB, NEXT_TENURE, &[(NAME, ORIGIN)], false ; "another_tenure")]
    #[test_case(OTHER_HUB, TENURE, &[(NAME, ORIGIN)], false ; "another_hub")]
    fn a_running_session_keeps_deciding_only_while_its_endpoints_origin_is_lent(
        hub: &'static str,
        tenure: &'static str,
        named: &[(&'static str, &'static str)],
        decides: bool,
    ) {
        let Lending {
            hub: lending,
            decisions,
            requests,
            ..
        } = lending();
        let engine = decisions.0.engine.clone().unwrap();

        lending.lends(Lends {
            hub,
            tenure,
            named: named.to_vec(),
        });
        let decided = smol::block_on(engine.decide(&test_request(MODEL), Instant::now() + WAIT));

        if decides {
            decided.unwrap();
            let sent = requests.recv_timeout(WAIT).unwrap().to_ascii_lowercase();
            assert_sent_only_the_hubs_key(&sent);
        } else {
            assert!(
                matches!(decided, Err(DecisionError::Rejected(reason)) if reason == LEASE_ENDED),
                "{decided:?}"
            );
        }
    }
}
