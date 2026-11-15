//! The session's peer registration across a link: the review tokens a host keeps for the
//! link's client, and what a remote tab asks of its host's registration.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use caudra_agent::native::{RemotePeerHost, WirePeerAnswer, WirePeerRead};
use caudra_agent::peers::PeerReviewToken;
use caudra_providers::provider::BoxFuture;

use super::answers::unexpected;
use super::client::Requests;
use super::rpc::{WireOperation, WireOutcome};
use crate::locked;

/// The most review tokens a link keeps for its client, the oldest giving way.
const MAX_REVIEWS: usize = 64;

/// The review tokens the host minted for a link's client, which names each by id.
#[derive(Default)]
pub(super) struct PeerReviews(Mutex<Reviews>);

#[derive(Default)]
struct Reviews {
    next: u64,
    tokens: BTreeMap<u64, PeerReviewToken>,
}

impl PeerReviews {
    /// Keeps `token`, answering the id the client names it by.
    pub(super) fn keep(&self, token: PeerReviewToken) -> u64 {
        let mut reviews = locked(&self.0);
        if reviews.tokens.len() == MAX_REVIEWS {
            reviews.tokens.pop_first();
        }
        reviews.next += 1;
        let id = reviews.next;
        reviews.tokens.insert(id, token);
        id
    }

    /// The token kept under `id`, until it gives way to newer ones.
    pub(super) fn kept(&self, id: u64) -> Option<PeerReviewToken> {
        locked(&self.0).tokens.get(&id).cloned()
    }
}

/// The host's registration as a remote tab reads it.
pub(super) struct HostPeer(pub(super) Arc<Requests>);

impl RemotePeerHost for HostPeer {
    fn read(&self, read: WirePeerRead) -> BoxFuture<'static, Result<WirePeerAnswer, String>> {
        let asking = self.0.submit(WireOperation::PeerRead { read });
        Box::pin(async move {
            match asking
                .map_err(|error| error.to_string())?
                .outcome()
                .await
                .map_err(|error| error.to_string())?
            {
                WireOutcome::Peer { result } => result.map(|answer| *answer),
                outcome => unexpected(outcome).map_err(|error| error.to_string()),
            }
        })
    }
}
