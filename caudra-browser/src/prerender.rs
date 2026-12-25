//! A page `webfetch` found little readable text in, loaded once more so its scripts can write it:
//! in a throwaway browser context of its own, which shares no cookie or storage with the profile,
//! downloads nothing, and the tab list never shows.
//!
//! Every connection the context opens, from a document, a worker, a WebSocket or a preconnect,
//! goes through a [`PolicyProxy`] that holds it to the web tools' network rules and dials only an
//! address it checked. Request interception holds each request to them as well, as `webfetch`
//! holds each hop, redirects included, and to the policy of the agent it loads the page for.
//!
//! What neither holds: WebRTC sends UDP from the browser itself, past any proxy. So every document
//! loses `RTCPeerConnection`, `SharedWorker` and service workers before its scripts run, and
//! documents and workers lose WebSocket and WebTransport too. A popup opens outside this guard,
//! which is why the browser must never run with `--disable-popup-blocking`.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;
use url::{Host, Url};
use workcell_net::{
    DnsResolver, PolicyProxy, PolicyProxyRules, PrivateAllowlist, ProxyConfiguration,
    TokioDnsResolver, UrlPolicy,
};

use crate::BrowserError;
use crate::agent::{MAX_HTML_BYTES, PageHtml};
use crate::cdp::{Cdp, Event};
use crate::policy::{self, BLOCKED_BY_CLIENT, DOCUMENT, REQUEST_STAGE, RequestPolicy};
use crate::render::Throwaway;
use crate::tabs::Browser;

/// The most one prerender takes, whatever its caller allows.
pub const MAX_PRERENDER: Duration = Duration::from_secs(20);
pub const NOT_WEB: &str = "prerender loads http and https pages only";
pub const TIMED_OUT: &str = "the page did not finish loading in time";
const NO_PROXY: &str = "the page reader could not start its proxy";
/// How long the page's scripts get after its load event.
const SETTLE: Duration = Duration::from_secs(1);
const DNS_DEADLINE: Duration = Duration::from_secs(5);
const EVERY_REQUEST: &str = "*";
const PAGE_TARGETS: &[&str] = &["page", "iframe"];
const WORKER_TARGETS: &[&str] = &["worker", "shared_worker", "service_worker"];
/// Takes from a document or worker the connections request interception never sees, and the
/// workers a guard could miss.
const NO_SOCKETS: &str = r"(() => {
  const refused = function () { throw new DOMException('blocked by the page reader', 'SecurityError'); };
  for (const name of ['WebSocket', 'WebTransport', 'RTCPeerConnection', 'webkitRTCPeerConnection', 'SharedWorker']) {
    if (name in globalThis) Object.defineProperty(globalThis, name, { value: refused, writable: false, configurable: false });
  }
  if (globalThis.ServiceWorkerContainer) Object.defineProperty(ServiceWorkerContainer.prototype, 'register', { value: () => Promise.reject(new DOMException('blocked by the page reader', 'SecurityError')), writable: false, configurable: false });
})();";

/// The network rules of the web tools: what `policy`, widened by `allowlist`, lets through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkRules {
    pub policy: UrlPolicy,
    pub allowlist: PrivateAllowlist,
}

/// Page `url`'s HTML once its scripts ran, as far as it got within `within`, at most
/// [`MAX_PRERENDER`], loaded in a throwaway context under `rules` and `policy`.
pub(crate) async fn prerender(
    browser: &Browser,
    url: &str,
    rules: NetworkRules,
    policy: Option<Arc<dyn RequestPolicy>>,
    within: Duration,
) -> Result<PageHtml, BrowserError> {
    let deadline = Instant::now() + within.min(MAX_PRERENDER);
    let url = Url::parse(url)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or_else(|| BrowserError::Refused(NOT_WEB.to_owned()))?;
    let cdp = Arc::clone(&browser.cdp);
    let proxy = PolicyProxy::bind(PolicyProxyRules {
        policy: rules.policy,
        allowlist: rules.allowlist.clone(),
        upstream: upstream(),
        resolver: Arc::new(TokioDnsResolver),
    })
    .await
    .map_err(|error| BrowserError::Refused(format!("{NO_PROXY}: {error}")))?;
    let (sender, events) = mpsc::unbounded_channel();
    let (throwaway, target) =
        Throwaway::open(browser, sender.clone(), Some(proxy.address())).await?;
    let session = throwaway.session().to_owned();
    let (loaded, load) = oneshot::channel();
    let stop = CancellationToken::new();
    let _stop = stop.clone().drop_guard();
    let hops = Hops {
        rules,
        policy,
        target: target.clone(),
        page_open: true,
        needed: HashMap::new(),
        resolved: HashMap::new(),
    };
    tokio::spawn(guard(
        Arc::clone(&cdp),
        hops,
        Watch {
            session: session.clone(),
            events,
            sender,
            loaded,
            stop,
            proxy,
        },
    ));
    let page = Some(session.as_str());
    intercept(&cdp, &session, Realm::Document).await?;
    let navigated = cdp
        .call_within(
            "Page.navigate",
            json!({ "url": url }),
            page,
            left(deadline)?,
        )
        .await?;
    if let Some(error) = navigated["errorText"]
        .as_str()
        .filter(|error| !error.is_empty())
    {
        return Err(BrowserError::Refused(format!(
            "the page did not load: {error}"
        )));
    }
    let _ = time::timeout_at(deadline, load).await;
    time::sleep_until(deadline.min(Instant::now() + SETTLE)).await;
    let document = cdp
        .call_within(
            "DOM.getDocument",
            json!({ "depth": 0 }),
            page,
            left(deadline)?,
        )
        .await?;
    let markup = cdp
        .call_within(
            "DOM.getOuterHTML",
            json!({ "nodeId": document["root"]["nodeId"] }),
            page,
            left(deadline)?,
        )
        .await?;
    let info = cdp
        .call("Target.getTargetInfo", json!({ "targetId": target }), None)
        .await?;
    let mut html = markup["outerHTML"].as_str().unwrap_or_default().to_owned();
    let truncated = html.len() > MAX_HTML_BYTES;
    html.truncate(html.floor_char_boundary(MAX_HTML_BYTES));
    let info = &info["targetInfo"];
    Ok(PageHtml {
        tab: target,
        url: info["url"].as_str().unwrap_or_default().to_owned(),
        title: info["title"].as_str().unwrap_or_default().to_owned(),
        html,
        truncated,
        untrusted: true,
    })
}

/// The proxy the page's connections go through on their way out, as `webfetch` would use: one
/// the environment names cannot fail the page, so it dials directly.
fn upstream() -> ProxyConfiguration {
    ProxyConfiguration::from_lookup(|name| caudra_config::global_env_value(name).ok().flatten())
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "prerender ignores a proxy setting it cannot use and dials directly");
            ProxyConfiguration::direct()
        })
}

fn left(deadline: Instant) -> Result<Duration, BrowserError> {
    Some(deadline.saturating_duration_since(Instant::now()))
        .filter(|left| !left.is_zero())
        .ok_or_else(|| BrowserError::Refused(TIMED_OUT.to_owned()))
}

/// What a target runs scripts in, which decides how it loses [`NO_SOCKETS`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Realm {
    Document,
    Worker,
    Other,
}

impl Realm {
    fn of(kind: &str) -> Self {
        if PAGE_TARGETS.contains(&kind) {
            Self::Document
        } else if WORKER_TARGETS.contains(&kind) {
            Self::Worker
        } else {
            Self::Other
        }
    }
}

/// Holds every request target `session` makes to the rules, and attaches the frames and workers
/// it starts, paused until they are held too. Its documents or its worker lose [`NO_SOCKETS`]
/// first.
async fn intercept(cdp: &Cdp, session: &str, realm: Realm) -> Result<(), BrowserError> {
    let session = Some(session);
    match realm {
        Realm::Document => {
            cdp.call("Page.enable", json!({}), session).await?;
            cdp.call(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": NO_SOCKETS, "runImmediately": true }),
                session,
            )
            .await?;
        }
        Realm::Worker => {
            cdp.call(
                "Runtime.evaluate",
                json!({ "expression": NO_SOCKETS }),
                session,
            )
            .await?;
        }
        Realm::Other => {}
    }
    cdp.call(
        "Fetch.enable",
        json!({ "patterns": [{ "urlPattern": EVERY_REQUEST, "requestStage": REQUEST_STAGE }] }),
        session,
    )
    .await?;
    cdp.call(
        "Target.setAutoAttach",
        json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true }),
        session,
    )
    .await?;
    Ok(())
}

/// What the guard listens to: the page's session and those of the targets it starts, which
/// subscribe with `sender`, until `stop`.
struct Watch {
    session: String,
    events: mpsc::UnboundedReceiver<Event>,
    sender: mpsc::UnboundedSender<Event>,
    loaded: oneshot::Sender<()>,
    stop: CancellationToken,
    /// Lives as long as the guard, whose rules it follows.
    proxy: PolicyProxy,
}

/// Lets each paused request of the page's targets go on or fails it, attaches what the page starts,
/// dismisses dialogs, and says when the page loaded.
async fn guard(cdp: Arc<Cdp>, mut hops: Hops, watch: Watch) {
    let Watch {
        session,
        mut events,
        sender,
        loaded,
        stop,
        proxy,
    } = watch;
    let mut loaded = Some(loaded);
    let mut children = Vec::new();
    loop {
        let event = tokio::select! {
            () = stop.cancelled() => break,
            event = events.recv() => match event {
                Some(event) => event,
                None => break,
            },
        };
        let from = event["sessionId"].as_str();
        let params = &event["params"];
        match event["method"].as_str().unwrap_or_default() {
            "Fetch.requestPaused" => {
                let request = json!({ "requestId": params["requestId"] });
                let verdict = hops.decide(params).await;
                proxy.admit_private(hops.page_open);
                match verdict {
                    Ok(()) => cdp.notify("Fetch.continueRequest", request, from),
                    Err(reason) => {
                        tracing::debug!(url = params["request"]["url"].as_str(), %reason, "prerender blocked a request");
                        let mut failed = request;
                        failed["errorReason"] = json!(BLOCKED_BY_CLIENT);
                        cdp.notify("Fetch.failRequest", failed, from);
                    }
                }
            }
            "Target.attachedToTarget" => {
                let Some(child) = params["sessionId"].as_str() else {
                    continue;
                };
                cdp.subscribe_with(child, sender.clone());
                children.push(child.to_owned());
                let realm = Realm::of(params["targetInfo"]["type"].as_str().unwrap_or_default());
                match intercept(&cdp, child, realm).await {
                    Ok(()) => cdp.notify("Runtime.runIfWaitingForDebugger", json!({}), Some(child)),
                    Err(error) => {
                        tracing::debug!(%error, "prerender left a target it could not hold paused");
                    }
                }
            }
            "Page.javascriptDialogOpening" => {
                cdp.notify(
                    "Page.handleJavaScriptDialog",
                    json!({ "accept": false }),
                    from,
                );
            }
            "Page.loadEventFired" if from == Some(session.as_str()) => {
                if let Some(loaded) = loaded.take() {
                    let _ = loaded.send(());
                }
            }
            _ => {}
        }
    }
    for child in children {
        cdp.unsubscribe(&child);
    }
}

/// The rules as they apply to each request of one page, as `webfetch` applies them to each hop.
struct Hops {
    rules: NetworkRules,
    policy: Option<Arc<dyn RequestPolicy>>,
    /// The page's target, whose id its main frame shares.
    target: String,
    /// Whether the allowlist may admit a request that is no redirect: open for the page asked
    /// for, then as far as the main frame's latest document needed it.
    page_open: bool,
    /// Whether each request let through needed the allowlist, which the redirect it leads to
    /// may use only then.
    needed: HashMap<String, bool>,
    resolved: HashMap<String, Vec<IpAddr>>,
}

impl Hops {
    /// Whether paused request `params` may go on, else why not.
    async fn decide(&mut self, params: &Value) -> Result<(), String> {
        let url = Url::parse(params["request"]["url"].as_str().unwrap_or_default())
            .map_err(|error| error.to_string())?;
        let policy = self.policy.as_deref();
        if let Some(reason) = policy.and_then(|policy| policy::refusal(policy, url.as_str())) {
            return Err(reason);
        }
        let open = match params["redirectedRequestId"].as_str() {
            Some(previous) => self.needed.get(previous).copied().unwrap_or(false),
            None => self.page_open,
        };
        let answers = match url.host() {
            Some(Host::Domain(name)) => self.resolve(name).await?,
            _ => Vec::new(),
        };
        let needed = self
            .rules
            .allowlist
            .check_hop(self.rules.policy, &url, open, &answers)
            .map_err(|error| error.to_string())?;
        if let Some(id) = params["requestId"].as_str() {
            self.needed.insert(id.to_owned(), needed);
        }
        if params["resourceType"] == DOCUMENT && params["frameId"].as_str() == Some(&self.target) {
            self.page_open = needed;
        }
        Ok(())
    }

    /// Every address `name` resolves to, looked up once per prerender.
    async fn resolve(&mut self, name: &str) -> Result<Vec<IpAddr>, String> {
        if let Some(answers) = self.resolved.get(name) {
            return Ok(answers.clone());
        }
        let answers = time::timeout(DNS_DEADLINE, TokioDnsResolver.resolve(name))
            .await
            .map_err(|_| format!("DNS for {name} timed out"))?
            .map_err(|error| error.to_string())?;
        self.resolved.insert(name.to_owned(), answers.clone());
        Ok(answers)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;
    use workcell_net::{PrivateHost, PrivateNetwork};

    use super::*;

    const TARGET: &str = "T1";
    const LISTED: &str = "http://127.0.0.1:8080/";
    const UNLISTED: &str = "http://127.0.0.1:9090/";

    fn hops() -> Hops {
        Hops {
            rules: NetworkRules {
                policy: UrlPolicy::PublicInternet,
                allowlist: PrivateAllowlist::new(
                    vec![PrivateHost::new(Host::parse("127.0.0.1").unwrap(), 8080)],
                    Vec::new(),
                ),
            },
            policy: None,
            target: TARGET.to_owned(),
            page_open: true,
            needed: HashMap::new(),
            resolved: HashMap::new(),
        }
    }

    fn paused(id: &str, url: &str, resource: &str, redirected: Option<&str>) -> Value {
        json!({
            "requestId": id,
            "request": { "url": url, "method": "GET" },
            "resourceType": resource,
            "frameId": TARGET,
            "redirectedRequestId": redirected,
        })
    }

    #[test_case(LISTED, true ; "listed_host_and_port")]
    #[test_case(UNLISTED, false ; "other_port")]
    #[test_case("http://169.254.169.254/latest", false ; "metadata_address")]
    #[test_case("file:///etc/passwd", false ; "local_file")]
    #[tokio::test]
    async fn the_page_asked_for_passes_only_the_rules(url: &str, allowed: bool) {
        let verdict = hops().decide(&paused("1", url, DOCUMENT, None)).await;

        assert_eq!(verdict.is_ok(), allowed, "{verdict:?}");
    }

    #[test_case(true, Ok(()) ; "after_a_listed_page")]
    #[test_case(false, Err(()) ; "after_a_public_page")]
    #[tokio::test]
    async fn the_list_admits_a_request_only_while_the_page_needed_it(
        page_open: bool,
        expected: Result<(), ()>,
    ) {
        let mut hops = Hops {
            rules: NetworkRules {
                policy: UrlPolicy::PublicInternet,
                allowlist: PrivateAllowlist::new(Vec::new(), vec![PrivateNetwork::Loopback]),
            },
            page_open,
            ..hops()
        };

        let verdict = hops.decide(&paused("2", UNLISTED, "Script", None)).await;

        assert_eq!(verdict.map_err(drop), expected);
    }

    #[tokio::test]
    async fn a_redirect_is_held_to_the_hop_that_led_to_it() {
        let mut hops = hops();
        hops.decide(&paused("1", LISTED, DOCUMENT, None))
            .await
            .unwrap();

        assert!(hops.page_open);
        assert!(
            hops.decide(&paused("2", UNLISTED, DOCUMENT, Some("1")))
                .await
                .is_err()
        );
        assert!(
            hops.decide(&paused("3", LISTED, DOCUMENT, Some("unknown")))
                .await
                .is_err()
        );
    }
}
