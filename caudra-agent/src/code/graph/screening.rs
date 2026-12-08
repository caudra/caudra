//! Screening (`adr/graph-documents.md` §8): a decision model's first read of new queue entries.
//! It runs in this process, as the graph engine has no network. Its three closed judgements:
//! whether a proposed object and an object outside the queue with its label are the same, whether
//! a claim's quote supports it or states its reverse, and which link type a link's quote reads
//! as, `none` allowed. Each answer is kept in a review that leaves its entry `proposed`. An entry
//! the model gives no answer for in time stays in the queue without one, and nothing is ever
//! accepted on its own.

use std::convert::Infallible;

use serde_json::{Value as Json, json};

use super::browse::ALIASES;
use super::engine::{FROM, LABEL, PREDICATE, SUBJECT, TO, TYPES};
use super::protocol::{
    Answer, Entry, Judgement, Queue, Read, Reviewable, SchemaEntry, Screened, Verdict, Window,
};
use super::{Graph, GraphError, Stop};
use crate::CancelToken;
use crate::decisions::dialect::{MAX_DECISION_CHOICE_OPTIONS, ScriptQuestions, ScriptedRequest};
use crate::decisions::script::ask;
use crate::decisions::{DecisionContext, Decisions, join_answered};

/// The most entries one screening judges.
pub const MAX_SCREENED: usize = 16;
/// The judgements asked at once. A window the model answers none of ends the screening.
const MAX_INFLIGHT: usize = 4;
/// The writer of the reviews that keep the judgements.
pub const WRITER: &str = "agent:decisions";
const QUESTION: &str = "answer";
const BY_NAME: &str = "by_name";
const CHOICE: &str = "choice";
const CONFIDENCE: &str = "confidence";
const MODEL: &str = "model";
const TYPE: &str = "type";
const NAME: &str = "name";
const INSTRUCTIONS: &str = "instructions";
const CHOICES: &str = "choices";
const VALUE: &str = "value";
const DESCRIPTION: &str = "description";
const OBJECT: &str = "object";
const PROPOSED: &str = "proposed";
const EXISTING: &str = "existing";
const CLAIM: &str = "claim";
const QUOTE: &str = "quote";
pub const SAME: &str = "same";
pub const DIFFERENT: &str = "different";
pub const SUPPORTS: &str = "supports";
pub const REVERSED: &str = "reversed";
pub const UNRELATED: &str = "unrelated";
pub const NONE: &str = "none";
const NAMESAKE_QUESTION: &str = "Are `proposed` and `existing` the same real-world thing? Two things can share a name, so judge by their types and aliases too.";
const SAME_CHOICE: &str = "They are one thing, so `proposed` duplicates `existing`.";
const DIFFERENT_CHOICE: &str = "They are different things that share a name.";
const QUOTE_QUESTION: &str =
    "Does `quote` support `claim`? Read the claim as subject, predicate and object or value.";
const SUPPORTS_CHOICE: &str = "The quote states the claim.";
const REVERSED_CHOICE: &str =
    "The quote states the claim with subject and object swapped, or its opposite.";
const UNRELATED_CHOICE: &str = "The quote does not state the claim either way.";
const LINK_QUESTION: &str =
    "Which link type does `quote` state between `from` and `to`, read from `from` to `to`?";
const NONE_CHOICE: &str = "The quote states none of these relations.";

/// What screening sends to the session's decision engine.
pub struct Screener {
    pub decisions: Decisions,
    pub context: DecisionContext,
    pub cancel: CancelToken,
}

/// The record a judgement compares an entry with.
enum Compared {
    Namesake(String),
    Quote,
    LinkType(String),
}

struct Asked {
    target: String,
    compared: Compared,
    state: Json,
    instructions: &'static str,
    choices: Vec<Json>,
}

impl Screener {
    /// Judges the entries of `targets` that wait without a judgement, at most
    /// [`MAX_SCREENED`] of them, and keeps each answer in a review of its entry.
    pub async fn screen(
        &self,
        graph: &Graph,
        targets: Vec<String>,
        stop: Stop,
    ) -> Result<Screened, GraphError> {
        let mut screened = Screened::default();
        if targets.is_empty() {
            return Ok(screened);
        }
        let queue = Queue {
            kinds: Vec::new(),
            targets,
            window: Window {
                limit: MAX_SCREENED,
                offset: 0,
            },
        };
        let Answer::Queue(pending) = graph.read(Read::Queue(queue), stop.clone()).await? else {
            return Err(unexpected());
        };
        let entries: Vec<Entry> = pending
            .page
            .items
            .into_iter()
            .filter(|entry| entry.suggestion.is_none())
            .collect();
        let link_types = match entries.iter().any(|entry| entry.kind == Reviewable::Link) {
            true => match graph.read(Read::Schema, stop.clone()).await? {
                Answer::Schema(schema) => schema.link_types,
                _ => return Err(unexpected()),
            },
            false => Vec::new(),
        };
        let asked: Vec<Asked> = entries
            .iter()
            .filter_map(|entry| asked(entry, &link_types))
            .collect();
        let mut judged = Vec::new();
        for (at, window) in asked.chunks(MAX_INFLIGHT).enumerate() {
            let answers = join_answered(
                window
                    .iter()
                    .map(|asked| async { Ok::<_, Infallible>(self.judge(asked).await) }),
            )
            .await
            .unwrap_or_else(|never| match never {});
            let before = judged.len();
            for (asked, answer) in window.iter().zip(answers) {
                match answer {
                    Some(judgement) => judged.push((asked.target.clone(), judgement)),
                    None => screened.unanswered.push(asked.target.clone()),
                }
            }
            if judged.len() == before {
                let rest = asked.iter().skip((at + 1) * MAX_INFLIGHT);
                screened
                    .unanswered
                    .extend(rest.map(|asked| asked.target.clone()));
                break;
            }
        }
        if !judged.is_empty() {
            let reviewed = graph.suggest(judged, WRITER.to_owned(), stop).await?;
            screened.sha256 = Some(reviewed.sha256);
            screened.suggestions = reviewed.written;
        }
        Ok(screened)
    }

    /// The model's answer to `asked`, or none when it gives no usable one in time.
    async fn judge(&self, asked: &Asked) -> Option<Judgement> {
        let list = json!([{
            TYPE: CHOICE,
            NAME: QUESTION,
            INSTRUCTIONS: asked.instructions,
            CHOICES: asked.choices,
        }]);
        let (questions, internal) = ScriptQuestions::parse(&list).ok()?;
        let request = ScriptedRequest {
            state: asked.state.clone(),
            questions: internal,
            model: None,
            timeout_ms: None,
        };
        let result = ask(&self.decisions, &self.context, &request, &self.cancel)
            .await
            .ok()?;
        let answers = questions.answers(&result).ok()?;
        let answer = answers.get(BY_NAME)?.get(QUESTION)?;
        let choice = answer.get(CHOICE)?.as_str()?.to_owned();
        let (verdict, about) = read(&asked.compared, &choice);
        Some(Judgement {
            verdict,
            about,
            confidence: answer.get(CONFIDENCE)?.as_f64()?,
            model: answers.get(MODEL).and_then(Json::as_str).map(str::to_owned),
            answer: choice,
        })
    }
}

/// The review an answer points to, and the record it names.
fn read(compared: &Compared, answer: &str) -> (Option<Verdict>, Option<String>) {
    match compared {
        Compared::Namesake(namesake) => {
            let verdict = (answer == SAME).then_some(Verdict::Reject);
            (verdict, Some(namesake.clone()))
        }
        Compared::Quote => (
            match answer {
                SUPPORTS => Some(Verdict::Accept),
                REVERSED => Some(Verdict::Dispute),
                _ => Some(Verdict::Reject),
            },
            None,
        ),
        Compared::LinkType(written) if answer == written => (Some(Verdict::Accept), None),
        Compared::LinkType(_) if answer == NONE => (Some(Verdict::Reject), None),
        Compared::LinkType(_) => (Some(Verdict::Dispute), Some(answer.to_owned())),
    }
}

/// The judgement `entry` takes, if any: an object with a namesake, or a claim or link with a
/// quote.
fn asked(entry: &Entry, link_types: &[SchemaEntry]) -> Option<Asked> {
    let field = |name: &str| entry.record.get(name).cloned().unwrap_or(Json::Null);
    let label = |id: Option<&str>| {
        entry
            .ends
            .iter()
            .find(|node| Some(node.id.as_str()) == id)
            .and_then(|node| node.label.clone())
            .or(id.map(str::to_owned))
    };
    let choice = |value: &str, description: &str| json!({ VALUE: value, DESCRIPTION: description });
    let end = |name: &str| label(entry.record.get(name).and_then(Json::as_str));
    let (compared, state, instructions, choices) = match entry.kind {
        Reviewable::Object => {
            let namesake = entry.namesakes.first()?;
            let state = json!({
                PROPOSED: { LABEL: field(LABEL), ALIASES: field(ALIASES), TYPES: field(TYPES) },
                EXISTING: { LABEL: namesake.label, TYPES: namesake.types },
            });
            let choices = vec![
                choice(SAME, SAME_CHOICE),
                choice(DIFFERENT, DIFFERENT_CHOICE),
            ];
            (
                Compared::Namesake(namesake.id.clone()),
                state,
                NAMESAKE_QUESTION,
                choices,
            )
        }
        Reviewable::Claim => {
            let quote = entry.quote.as_deref()?;
            let predicate = entry.predicate.as_ref()?;
            let state = json!({
                CLAIM: {
                    SUBJECT: end(SUBJECT),
                    PREDICATE: predicate.label.as_ref().unwrap_or(&predicate.id),
                    OBJECT: end(OBJECT),
                    VALUE: field(VALUE),
                },
                QUOTE: quote,
            });
            let choices = vec![
                choice(SUPPORTS, SUPPORTS_CHOICE),
                choice(REVERSED, REVERSED_CHOICE),
                choice(UNRELATED, UNRELATED_CHOICE),
            ];
            (Compared::Quote, state, QUOTE_QUESTION, choices)
        }
        Reviewable::Link => {
            let quote = entry.quote.as_deref()?;
            let written = entry.predicate.as_ref()?.id.clone();
            let declared: Vec<&SchemaEntry> =
                link_types.iter().filter(|entry| entry.declared).collect();
            if declared.len() >= MAX_DECISION_CHOICE_OPTIONS {
                return None;
            }
            let mut choices: Vec<Json> = declared
                .iter()
                .map(|link_type| {
                    choice(
                        &link_type.id,
                        link_type.label.as_deref().unwrap_or(&link_type.id),
                    )
                })
                .collect();
            choices.push(choice(NONE, NONE_CHOICE));
            let state = json!({ FROM: end(FROM), TO: end(TO), QUOTE: quote });
            (Compared::LinkType(written), state, LINK_QUESTION, choices)
        }
    };
    Some(Asked {
        target: entry.target.clone(),
        compared,
        state,
        instructions,
        choices,
    })
}

fn unexpected() -> GraphError {
    GraphError::EngineFailed("it answered another kind of read".to_owned())
}
