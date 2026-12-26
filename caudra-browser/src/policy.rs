//! What a tab's page may load. While a tab has a policy, each HTTP(S) request it makes pauses at
//! the request stage until the policy lets it go on or blocks it. The profile's filter lists are
//! one policy. A tab an agent uses may carry one more, which holds unless the user controls the tab.
//! A page or frame that leaves takes the session that pauses its requests with it, and Chromium
//! lets go what it still asks for, so the agent's policy decides on every request once more as it
//! pauses for the browser. Chromium pauses no WebSocket, WebTransport or WebRTC connection, no
//! request of a shared or service worker itself, none it makes for FedCM or a passkey, and not
//! every `fetchLater` request, so the agent's policy also takes those from the tab's documents and
//! dedicated workers ([`NO_SOCKETS`]). Nor does it pause what it loads ahead of a visit, so each
//! start of the browser turns that off. The headless shell has no setting for it, so an agent with
//! a policy may not use it. A connection opened before the policy stays open. A ctrl+clicked link's
//! page closes before it loads, but a service worker the profile already has for its site still
//! gets the request.

use std::borrow::Cow;

use serde_json::Value;

/// Chromium's resource type of a document, the main frame's or a subframe's.
pub const DOCUMENT: &str = "Document";
/// The `Fetch.failRequest` reason a blocked request fails with, as an extension's would.
pub(crate) const BLOCKED_BY_CLIENT: &str = "BlockedByClient";
/// Every HTTP(S) request at the request stage, documents included: a policy may stop a
/// redirect of a navigation.
pub(crate) const PATTERN: &str = "http*://*";
pub(crate) const REQUEST_STAGE: &str = "Request";
/// Takes from a document or worker the connections request interception never sees, the workers
/// whose requests it misses, `fetchLater`, whose requests it misses in a page from before the
/// policy and as a frame of another site leaves, and `navigator.credentials`, which makes the
/// browser itself ask the site a page names for FedCM or a passkey. A page that looks for either
/// finds none, so it can offer another way to sign in. A worker held at its start gets WebTransport
/// only as its own script starts, but not over a property that is not configurable.
pub(crate) const NO_SOCKETS: &str = r"(() => {
  const refusal = () => new DOMException('Caudra blocks WebSocket, WebTransport and WebRTC connections, fetchLater, navigator.credentials, shared workers and service workers on this page', 'SecurityError');
  const refused = function () { throw refusal(); };
  for (const name of ['WebSocket', 'WebSocketStream', 'WebTransport', 'RTCPeerConnection', 'webkitRTCPeerConnection', 'SharedWorker', 'fetchLater']) {
    if (name in globalThis || name === 'WebTransport') Reflect.defineProperty(globalThis, name, { value: refused, writable: true });
  }
  const rejects = async () => { throw refusal(); };
  if (globalThis.ServiceWorkerContainer) ServiceWorkerContainer.prototype.register = rejects;
  if (globalThis.CredentialsContainer) Object.assign(CredentialsContainer.prototype, { get: rejects, create: rejects });
  for (const name of ['IdentityCredential', 'PublicKeyCredential']) delete globalThis[name];
})();";

/// One request a page made, as interception paused it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Paused<'a> {
    pub url: &'a str,
    pub method: &'a str,
    /// Chromium's resource type: [`DOCUMENT`], `Script`, `Image`, `XHR` and so on.
    pub resource: &'a str,
    /// The document of the tab's main frame, which the request is first- or third-party to.
    pub page: &'a str,
    /// The main-frame document of a navigation, or a redirect of one.
    pub navigation: bool,
}

impl<'a> Paused<'a> {
    /// The request a `Fetch.requestPaused` event of tab `tab`, whose main frame shows `page`,
    /// paused.
    pub(crate) fn of(params: &'a Value, tab: &str, page: &'a str) -> Self {
        let resource = params["resourceType"].as_str().unwrap_or_default();
        Self {
            url: params["request"]["url"].as_str().unwrap_or_default(),
            method: params["request"]["method"].as_str().unwrap_or_default(),
            resource,
            page,
            navigation: resource == DOCUMENT && params["frameId"].as_str() == Some(tab),
        }
    }

    /// The load of `url` as the document of a tab's main frame.
    fn page(url: &'a str) -> Self {
        Self {
            url,
            method: "GET",
            resource: DOCUMENT,
            page: url,
            navigation: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Blocked, for a reason the log keeps.
    Block(Cow<'static, str>),
}

/// Decides what a page may load. It runs once per request while the tab list waits, so it answers
/// at once.
pub trait RequestPolicy: Send + Sync {
    fn decide(&self, request: &Paused<'_>) -> Verdict;
}

impl<F: Fn(&Paused<'_>) -> Verdict + Send + Sync> RequestPolicy for F {
    fn decide(&self, request: &Paused<'_>) -> Verdict {
        self(request)
    }
}

/// `policies` in turn: the first that blocks the request decides, and with none it goes on.
pub fn decide<'p>(
    policies: impl IntoIterator<Item = &'p dyn RequestPolicy>,
    request: &Paused<'_>,
) -> Verdict {
    policies
        .into_iter()
        .map(|policy| policy.decide(request))
        .find(|verdict| *verdict != Verdict::Allow)
        .unwrap_or(Verdict::Allow)
}

/// Why `policy` would not let a page at `url` load, `None` when it would or when it has no say
/// because `url` is not on the web.
pub(crate) fn refusal(policy: &dyn RequestPolicy, url: &str) -> Option<String> {
    if !url.starts_with("http") {
        return None;
    }
    match policy.decide(&Paused::page(url)) {
        Verdict::Allow => None,
        Verdict::Block(reason) => Some(reason.into_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;
    use test_case::test_case;

    use super::{DOCUMENT, Paused, RequestPolicy, Verdict, decide};

    const TAB: &str = "T1";
    const PAGE: &str = "https://news.example/";
    const SCRIPT: &str = "https://ads.example/ad.js";
    const FIRST: &str = "first policy";
    const SECOND: &str = "second policy";

    fn request() -> Paused<'static> {
        Paused {
            url: SCRIPT,
            method: "GET",
            resource: "Script",
            page: PAGE,
            navigation: false,
        }
    }

    fn blocking(reason: &'static str) -> impl RequestPolicy {
        move |_: &Paused<'_>| Verdict::Block(reason.into())
    }

    fn allowing() -> impl RequestPolicy {
        |_: &Paused<'_>| Verdict::Allow
    }

    #[test]
    fn the_first_policy_that_blocks_decides_and_the_rest_never_run() {
        let asked = AtomicUsize::new(0);
        let counting = |_: &Paused<'_>| {
            asked.fetch_add(1, Ordering::Relaxed);
            Verdict::Allow
        };
        let (allow, first, second) = (allowing(), blocking(FIRST), blocking(SECOND));
        let policies: [&dyn RequestPolicy; 4] = [&allow, &first, &counting, &second];

        assert_eq!(decide(policies, &request()), Verdict::Block(FIRST.into()));
        assert_eq!(asked.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_request_no_policy_blocks_goes_on() {
        let (first, second) = (allowing(), allowing());
        let policies: [&dyn RequestPolicy; 2] = [&first, &second];

        assert_eq!(decide(policies, &request()), Verdict::Allow);
        assert_eq!(decide([], &request()), Verdict::Allow);
    }

    #[test_case(DOCUMENT, TAB, true ; "main_frame_document")]
    #[test_case(DOCUMENT, "F2", false ; "subframe_document")]
    #[test_case("Script", TAB, false ; "main_frame_script")]
    fn only_the_main_frames_document_is_a_navigation(
        resource: &str,
        frame: &str,
        navigation: bool,
    ) {
        let params = json!({
            "requestId": "interception-1",
            "request": { "url": SCRIPT, "method": "GET" },
            "resourceType": resource,
            "frameId": frame,
        });

        let paused = Paused::of(&params, TAB, PAGE);

        assert_eq!(
            paused,
            Paused {
                url: SCRIPT,
                method: "GET",
                resource,
                page: PAGE,
                navigation,
            }
        );
    }
}
