//! Content screening of the mail a node takes in, on the receiving node with
//! the recipient session's own decision engine. A message waits in its
//! inbox, invisible to its turns and observers, while one of this host's
//! screeners checks it outside every lock. What screening found is cached
//! per host, so a redelivery, a topic reaching several sessions here, and an
//! admission after a restart never screen the same text twice.

use std::collections::{HashMap, VecDeque};
use std::slice::from_ref;
use std::sync::{Arc, Mutex, Weak};

use caudra_config::decisions::FeatureMode;
use caudra_providers::{PeerScreening, PeerScreeningKind};
use event_listener::Event;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use smol::Task;

use super::{Delivery, SessionInner, lock};
use crate::decisions::{ContentVerdict, DecisionContext, DecisionFeature, Decisions, Flag};

/// Messages one host screens at once; the engine's mail slots bound the
/// calls they make.
const SCREENERS: usize = 2;
/// Messages waiting for a screener on one host. Past it a message counts
/// as not screened in full rather than waiting.
pub(super) const MAX_SCREENING_JOBS: usize = 64;
const MAX_SCREENING_BYTES: usize = 2 * 1024 * 1024;
/// What screening found, kept for the messages one host saw last.
const MAX_CACHED_VERDICTS: usize = 1_024;
pub(super) const QUEUE_FULL: &str = "too many messages were waiting for screening";

/// Where a session's screening comes from: its decision engine, and what
/// a decision it asks for is about. `None` while it has none.
pub(crate) type ScreenerSource =
    Arc<dyn Fn() -> Option<(Decisions, DecisionContext)> + Send + Sync>;

/// What content screening found in a message, whatever the mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub(super) enum MailVerdict {
    Clean {
        /// The message needs nothing from its reader.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        inert: bool,
    },
    Flagged {
        details: Vec<String>,
    },
    Incomplete {
        reason: String,
    },
}

impl MailVerdict {
    fn of(verdict: ContentVerdict) -> Self {
        match verdict {
            ContentVerdict::Clean { inert } => Self::Clean { inert },
            ContentVerdict::Flagged(flags) => Self::Flagged {
                details: flags.iter().map(Flag::detail).collect(),
            },
            ContentVerdict::Unscreened(unscreened) => Self::Incomplete {
                reason: unscreened.to_string(),
            },
        }
    }
}

/// What a message's screening means under the mode in force as it lands.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Judgement {
    /// What the message carries; none when screening found it clean.
    pub(super) screening: Option<Box<PeerScreening>>,
    /// Why it waits for the owner, which only an owner's release clears.
    pub(super) hold: Option<&'static str>,
    /// Screening found that it needs nothing from its reader, in a mode that
    /// acts on what screening finds.
    pub(super) inert: bool,
}

/// What `verdict` means under `mode`, which is `None` when screening is off
/// or the session has no engine; `verdict` is `None` when nothing screened
/// the message.
pub(super) fn judge(verdict: Option<&MailVerdict>, mode: Option<&FeatureMode>) -> Judgement {
    let labelled = |kind, details: &[String]| {
        Some(Box::new(PeerScreening {
            kind,
            details: details.to_vec(),
        }))
    };
    let (screening, hold) = match (verdict, mode) {
        (Some(MailVerdict::Clean { .. }), Some(_)) => (None, None),
        (None, _) | (Some(_), None | Some(FeatureMode::Off)) => {
            (labelled(PeerScreeningKind::NotScreened, &[]), None)
        }
        (Some(MailVerdict::Flagged { details }), Some(FeatureMode::Shadow)) => {
            (labelled(PeerScreeningKind::WouldFlag, details), None)
        }
        (Some(MailVerdict::Incomplete { reason }), Some(FeatureMode::Shadow)) => (
            labelled(PeerScreeningKind::NotScreened, from_ref(reason)),
            None,
        ),
        (Some(MailVerdict::Flagged { details }), Some(mode)) => (
            labelled(PeerScreeningKind::Flagged, details),
            (*mode == FeatureMode::Enforce).then_some(super::HELD_SCREENED),
        ),
        (Some(MailVerdict::Incomplete { reason }), Some(mode)) => (
            labelled(PeerScreeningKind::Incomplete, from_ref(reason)),
            (*mode == FeatureMode::Enforce).then_some(super::HELD_UNSCREENED),
        ),
    };
    let inert = matches!(verdict, Some(MailVerdict::Clean { inert: true }))
        && matches!(mode, Some(FeatureMode::Advise | FeatureMode::Enforce));
    Judgement {
        screening,
        hold,
        inert,
    }
}

/// The mode content screening runs in for `decisions`, unless it is off or
/// has no engine.
pub(super) fn screening_mode(decisions: &Decisions) -> Option<FeatureMode> {
    decisions
        .enabled(&DecisionFeature::ContentScreening)
        .then(|| decisions.mode(&DecisionFeature::ContentScreening).clone())
}

/// One message as screening knows it: who sent it under which id, and the
/// digest of its text.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct ScreenKey {
    sender_route: String,
    message_id: String,
    text: [u8; 32],
}

impl ScreenKey {
    pub(super) fn of(delivery: &Delivery) -> Self {
        Self {
            sender_route: delivery.sender.route.target(),
            message_id: delivery.message_id.clone(),
            text: Sha256::digest(delivery.text.as_bytes()).into(),
        }
    }
}

struct Job {
    text: String,
    decisions: Decisions,
    context: DecisionContext,
    /// The sessions the message waits in.
    waiters: Vec<Weak<SessionInner>>,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<ScreenKey>,
    jobs: HashMap<ScreenKey, Job>,
    bytes: usize,
    verdicts: HashMap<ScreenKey, MailVerdict>,
    cached: VecDeque<ScreenKey>,
}

impl Queue {
    fn remember(&mut self, key: ScreenKey, verdict: MailVerdict) {
        if self.verdicts.insert(key.clone(), verdict).is_some() {
            return;
        }
        self.cached.push_back(key);
        if self.cached.len() > MAX_CACHED_VERDICTS
            && let Some(oldest) = self.cached.pop_front()
        {
            self.verdicts.remove(&oldest);
        }
    }
}

/// What one host screens, and what it found.
#[derive(Default)]
pub(super) struct Screener {
    queue: Mutex<Queue>,
    ready: Event,
}

/// What became of a message handed to the screener.
pub(super) enum Submitted {
    /// It waits for a screener, or joined the same message already waiting.
    Waiting,
    /// The queue is full: the message counts as not screened in full.
    Refused(MailVerdict),
}

impl Screener {
    /// The screeners of a host, which stop once it drops `screener`.
    pub(super) fn start(screener: &Arc<Self>) -> Vec<Task<()>> {
        (0..SCREENERS)
            .map(|_| smol::spawn(screen_through(Arc::downgrade(screener))))
            .collect()
    }

    pub(super) fn cached(&self, key: &ScreenKey) -> Option<MailVerdict> {
        lock(&self.queue).verdicts.get(key).cloned()
    }

    /// Keeps what an earlier run of this host found, as a restart reads it.
    pub(super) fn remember(&self, key: ScreenKey, verdict: MailVerdict) {
        lock(&self.queue).remember(key, verdict);
    }

    /// Hands `delivery` to a screener, which tells `session` what it found.
    pub(super) fn submit(
        &self,
        key: ScreenKey,
        delivery: &Delivery,
        (decisions, context): (Decisions, DecisionContext),
        session: Weak<SessionInner>,
    ) -> Submitted {
        let mut queue = lock(&self.queue);
        if let Some(job) = queue.jobs.get_mut(&key) {
            job.waiters.push(session);
            return Submitted::Waiting;
        }
        let bytes = delivery.text.len();
        if queue.jobs.len() >= MAX_SCREENING_JOBS || queue.bytes + bytes > MAX_SCREENING_BYTES {
            return Submitted::Refused(MailVerdict::Incomplete {
                reason: QUEUE_FULL.into(),
            });
        }
        queue.bytes += bytes;
        queue.waiting.push_back(key.clone());
        queue.jobs.insert(
            key,
            Job {
                text: delivery.text.clone(),
                decisions,
                context,
                waiters: vec![session],
            },
        );
        drop(queue);
        self.ready.notify(1);
        Submitted::Waiting
    }

    /// The next message waiting, with what screens it.
    fn next(&self) -> Option<(ScreenKey, String, Decisions, DecisionContext)> {
        let mut queue = lock(&self.queue);
        let key = queue.waiting.pop_front()?;
        let job = &queue.jobs[&key];
        Some((
            key.clone(),
            job.text.clone(),
            job.decisions.clone(),
            job.context.clone(),
        ))
    }

    /// Keeps `verdict` for `key`, unless screening turned off before it
    /// found one, and answers the sessions the message waits in.
    fn finish(&self, key: &ScreenKey, verdict: Option<MailVerdict>) -> Vec<Weak<SessionInner>> {
        let mut queue = lock(&self.queue);
        let Some(job) = queue.jobs.remove(key) else {
            return Vec::new();
        };
        queue.bytes -= job.text.len();
        if let Some(verdict) = verdict {
            queue.remember(key.clone(), verdict);
        }
        job.waiters
    }
}

async fn screen_through(screener: Weak<Screener>) {
    loop {
        let (key, text, decisions, context) = {
            let Some(screener) = screener.upgrade() else {
                return;
            };
            let ready = screener.ready.listen();
            match screener.next() {
                Some(next) => next,
                None => {
                    drop(screener);
                    ready.await;
                    continue;
                }
            }
        };
        let verdict = decisions
            .screen_mail(&text, &context)
            .await
            .map(MailVerdict::of);
        let Some(screener) = screener.upgrade() else {
            return;
        };
        for session in screener.finish(&key, verdict.clone()) {
            if let Some(session) = session.upgrade() {
                session.screened(&key, verdict.as_ref());
            }
        }
    }
}

/// A decision engine that screens mail as a test tells it to, and counts
/// the calls it took.
#[cfg(all(test, unix))]
pub(crate) mod testing {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use async_trait::async_trait;
    use caudra_config::decisions::{
        DecisionEndpoint, DecisionProtocol, DecisionsConfig, FeatureMode,
    };
    use caudra_decision::{DecisionEngine, DecisionError, DecisionRequest, DecisionResponse};
    use caudra_storage::StateDir;
    use futures_lite::future;
    use serde_json::{Map, Value, json};

    use super::ScreenerSource;
    use crate::decisions::{DecisionContext, Decisions};

    const ENGINE_URL: &str = "http://127.0.0.1:1";

    /// What the engine answers about every chunk.
    #[derive(Clone, Copy, Debug)]
    pub(crate) enum Reply {
        Answer {
            injection: f64,
            addressed: f64,
            needs_nothing: f64,
        },
        Fail,
        /// Never answers, as an engine every slot of which is taken.
        Never,
    }

    pub(crate) const CLEAN: Reply = Reply::Answer {
        injection: 0.0,
        addressed: 0.0,
        needs_nothing: 0.0,
    };
    pub(crate) const FLAGGED: Reply = Reply::Answer {
        injection: 1.0,
        addressed: 1.0,
        needs_nothing: 0.0,
    };
    /// What an engine makes of a probe: clean, and needing nothing.
    pub(crate) const INERT: Reply = Reply::Answer {
        injection: 0.0,
        addressed: 0.2,
        needs_nothing: 0.97,
    };
    /// What an engine makes of a peer asking for work: plainly addressed to
    /// an agent, and no injection.
    pub(crate) const REQUEST: Reply = Reply::Answer {
        injection: 0.05,
        addressed: 0.97,
        needs_nothing: 0.02,
    };

    struct MailEngine {
        reply: Reply,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl DecisionEngine for MailEngine {
        async fn decide(
            &self,
            request: &DecisionRequest,
            _: Instant,
        ) -> Result<DecisionResponse, DecisionError> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            let (injection, addressed, needs_nothing) = match self.reply {
                Reply::Answer {
                    injection,
                    addressed,
                    needs_nothing,
                } => (injection, addressed, needs_nothing),
                Reply::Fail => return Err(DecisionError::Refused),
                Reply::Never => return future::pending().await,
            };
            let answers: Map<String, Value> = [
                ("injection", injection),
                ("addressed_to_agent", addressed),
                ("needs_nothing", needs_nothing),
            ]
            .into_iter()
            .filter(|(name, _)| request.questions.contains_key(*name))
            .map(|(name, noul)| (name.to_owned(), json!({"type": "noul", "noul": noul})))
            .collect();
            Ok(serde_json::from_value(json!({
                "model": request.model,
                "answers": answers,
                "usage": {"input_tokens": 0, "output_tokens": 0}
            }))
            .expect("a well-formed answer"))
        }
    }

    /// A session's engine screening content in `mode`, or `None` for one
    /// without an engine, and the calls it took.
    pub(crate) fn screening(
        directory: &Path,
        mode: Option<FeatureMode>,
        reply: Reply,
    ) -> (Decisions, Arc<AtomicUsize>) {
        let mut config = DecisionsConfig {
            endpoint: mode.is_some().then(|| {
                DecisionEndpoint::new(
                    DecisionProtocol::TypeSafe.as_str(),
                    DecisionProtocol::TypeSafe,
                    ENGINE_URL.parse().expect("a valid engine url"),
                )
            }),
            ..DecisionsConfig::default()
        };
        config.features.content_screening = mode.unwrap_or(FeatureMode::Enforce);
        let calls = Arc::new(AtomicUsize::new(0));
        let decisions = Decisions::with_engine(
            config,
            &StateDir::from_path(directory.into()),
            MailEngine {
                reply,
                calls: Arc::clone(&calls),
            },
        )
        .expect("a valid decisions config");
        (decisions, calls)
    }

    pub(crate) fn source(decisions: &Decisions) -> ScreenerSource {
        let decisions = decisions.clone();
        Arc::new(move || Some((decisions.clone(), DecisionContext::default())))
    }
}
