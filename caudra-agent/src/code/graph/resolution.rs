//! `resolve`: which objects a label may name (`adr/graph-documents.md` §8). Only a label, alias
//! or identifier equal to the label, as written or normalised, names an object. Shared words and
//! the context's mentions of neighbours rank candidates, so a resolution never takes similarity
//! for identity: without exactly one such match it abstains.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use caudra_graph::{Kind, Record, Timeline, View as Moment};
use caudra_graph_index::GraphIndex;

use super::GraphError;
use super::browse::{ALIASES, IDENTIFIERS, node};
use super::engine::{
    FROM, LABEL, Loaded, TO, TYPES, index_error, link_visible, moment, object_visible, resolve,
    subtypes,
};
use super::protocol::{Abstained, Answer, Basis, Candidate, Clue, ClueField, Resolution, Resolve};
use crate::media_diff::capped;

/// The most candidates a resolution lists.
pub const MAX_CANDIDATES: usize = 10;
const EXACT_LABEL: f64 = 1.0;
const EXACT_IDENTIFIER: f64 = 1.0;
const EXACT_ALIAS: f64 = 0.95;
const NORMALIZED_LABEL: f64 = 0.9;
const NORMALIZED_IDENTIFIER: f64 = 0.9;
const NORMALIZED_ALIAS: f64 = 0.85;
/// What the best word match scores. Every other scales by its BM25 score against the best.
const WORDS_CEILING: f64 = 0.6;
/// What each neighbour the context names adds, for at most [`MAX_CONTEXT_CLUES`] of them.
const CONTEXT_STEP: f64 = 0.05;
const MAX_CONTEXT_CLUES: usize = 2;

pub(super) fn resolve_label(state: &Loaded, request: &Resolve) -> Result<Answer, GraphError> {
    let view = moment(&request.view)?;
    let document = &state.document;
    let timeline = Timeline::new(document);
    let types = request
        .type_name
        .as_deref()
        .map(|name| resolve(document, &Kind::Type, name).map(|id| subtypes(document, &id)))
        .transpose()?;
    let wanted = |object: &Record| {
        object_visible(&timeline, object, &view)
            && types
                .as_ref()
                .is_none_or(|types| object.strings(TYPES).any(|id| types.contains(id)))
    };
    let label = request.label.trim();
    let normal = normalized(label);
    let mut clues: HashMap<&str, Vec<Clue>> = HashMap::new();
    if !normal.is_empty() {
        let objects = document.records_of(&Kind::Object);
        for object in objects.iter().filter(|object| wanted(object)) {
            let keys = key_clues(object, label, &normal);
            if !keys.is_empty() {
                clues.insert(object.id(), keys);
            }
        }
        let hits = state
            .index
            .search(label, objects.len().max(1))
            .map_err(index_error)?
            .items;
        let best = hits.iter().map(|hit| hit.score).fold(0.0, f64::max);
        let words: Vec<&str> = normal.split(' ').collect();
        for hit in &hits {
            if best > 0.0
                && let Some(object) = timeline.record(&hit.id).filter(|object| wanted(object))
            {
                clues.entry(object.id()).or_default().push(word_clue(
                    object,
                    &words,
                    WORDS_CEILING * hit.score / best,
                ));
            }
        }
    }
    if let Some(context) = request.context.as_deref().map(normalized)
        && !context.is_empty()
    {
        for (id, named) in neighbours_named(&timeline, &view, &clues, &context) {
            clues.entry(id).or_default().extend(named);
        }
    }
    let identified: Vec<&str> = clues
        .iter()
        .filter(|(_, clues)| clues.iter().any(identifies))
        .map(|(id, _)| *id)
        .collect();
    let mut candidates: Vec<Candidate> = clues
        .into_iter()
        .map(|(id, mut evidence)| {
            evidence.sort_by(|left, right| right.score.total_cmp(&left.score));
            Candidate {
                node: node(&timeline, id, &view),
                score: score(&evidence),
                evidence,
            }
        })
        .collect();
    candidates.sort_by(|left, right| match right.score.total_cmp(&left.score) {
        Ordering::Equal => left.node.id.cmp(&right.node.id),
        unequal => unequal,
    });
    let total = candidates.len();
    candidates.truncate(MAX_CANDIDATES);
    let (id, abstained) = match identified.as_slice() {
        [id] => (Some((*id).to_owned()), None),
        [] if total == 0 => (None, Some(Abstained::NoMatch)),
        [] => (None, Some(Abstained::OnlySimilar)),
        _ => (None, Some(Abstained::Ambiguous)),
    };
    Ok(Answer::Resolved(Resolution {
        id,
        abstained,
        truncated: candidates.len() < total,
        candidates,
        total,
    }))
}

/// `text` lowercased, with every run of characters that are not letters or digits read as one
/// space, and none at either end.
pub(super) fn normalized(text: &str) -> String {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The label, aliases and identifiers of `object` that equal `label`, as written or normalised.
fn key_clues(object: &Record, label: &str, normal: &str) -> Vec<Clue> {
    let fields = [
        (ClueField::Label, LABEL, EXACT_LABEL, NORMALIZED_LABEL),
        (ClueField::Alias, ALIASES, EXACT_ALIAS, NORMALIZED_ALIAS),
        (
            ClueField::Identifier,
            IDENTIFIERS,
            EXACT_IDENTIFIER,
            NORMALIZED_IDENTIFIER,
        ),
    ];
    let mut clues = Vec::new();
    for (field, name, exact, normalised) in fields {
        let texts: Vec<&str> = match field {
            ClueField::Label => object.str_field(name).into_iter().collect(),
            _ => object.strings(name).collect(),
        };
        for text in texts {
            let (basis, score) = match text.trim() {
                same if same == label => (Basis::Exact, exact),
                other if normalized(other) == normal => (Basis::Normalized, normalised),
                _ => continue,
            };
            clues.push(Clue {
                field,
                basis,
                text: capped(text),
                score,
            });
        }
    }
    clues
}

/// The first text of `object` that holds one of `words`: its label, an alias, or an identifier.
fn word_clue(object: &Record, words: &[&str], score: f64) -> Clue {
    let holds = |text: &&str| {
        let text = normalized(text);
        text.split(' ').any(|word| words.contains(&word))
    };
    let (field, text) = [
        (ClueField::Label, object.str_field(LABEL).filter(holds)),
        (ClueField::Alias, object.strings(ALIASES).find(holds)),
        (
            ClueField::Identifier,
            object.strings(IDENTIFIERS).find(holds),
        ),
    ]
    .into_iter()
    .find_map(|(field, text)| Some((field, text?)))
    .unwrap_or((
        ClueField::Label,
        object.str_field(LABEL).unwrap_or_default(),
    ));
    Clue {
        field,
        basis: Basis::Words,
        text: capped(text),
        score,
    }
}

/// For each candidate, the labels of the objects linked to it at `view` that `context` names as
/// whole words, at most [`MAX_CONTEXT_CLUES`] of them.
fn neighbours_named<'a>(
    timeline: &Timeline<'a>,
    view: &Moment,
    candidates: &HashMap<&'a str, Vec<Clue>>,
    context: &str,
) -> Vec<(&'a str, Vec<Clue>)> {
    let padded = format!(" {context} ");
    let mut around: HashMap<&'a str, Vec<&'a str>> = HashMap::new();
    for link in timeline.document().records_of(&Kind::Link) {
        let (Some(from), Some(to)) = (link.str_field(FROM), link.str_field(TO)) else {
            continue;
        };
        if !link_visible(timeline, link.id(), view) {
            continue;
        }
        for (end, other) in [(from, to), (to, from)] {
            if let Some((&candidate, _)) = candidates.get_key_value(end) {
                around.entry(candidate).or_default().push(other);
            }
        }
    }
    around
        .into_iter()
        .map(|(candidate, neighbours)| {
            let mut seen = HashSet::new();
            let named = neighbours
                .into_iter()
                .filter_map(|id| timeline.record(id)?.str_field(LABEL))
                .filter(|label| {
                    let label = normalized(label);
                    !label.is_empty()
                        && seen.insert(label.clone())
                        && padded.contains(&format!(" {label} "))
                })
                .take(MAX_CONTEXT_CLUES)
                .map(|label| Clue {
                    field: ClueField::Neighbor,
                    basis: Basis::Context,
                    text: capped(label),
                    score: CONTEXT_STEP,
                })
                .collect();
            (candidate, named)
        })
        .collect()
}

/// Whether `clue` names its object: its label, an alias or an identifier equals the label.
fn identifies(clue: &Clue) -> bool {
    matches!(clue.basis, Basis::Exact | Basis::Normalized)
}

/// A candidate's score: its strongest match, plus what the context adds.
fn score(evidence: &[Clue]) -> f64 {
    let (context, matched): (Vec<&Clue>, Vec<&Clue>) = evidence
        .iter()
        .partition(|clue| clue.basis == Basis::Context);
    let best = matched.iter().map(|clue| clue.score).fold(0.0, f64::max);
    best + context.iter().map(|clue| clue.score).sum::<f64>()
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::code::graph::protocol::{Read, View};
    use crate::code::graph::tests::{ACME, ADA, GRAPH, ask, load};

    const CY: &str = "o_cy";
    const BOB: &str = "o_bob";
    const ADA_TWIN: &str = "o_ada2";
    const ACME_CORP: &str = "o_acme_corp";
    /// A second Ada working nowhere, and Acme Corporation, known by Acme's identifier's alias.
    const MORE: &str = r#"{"kind":"object","id":"o_ada2","label":"ada","types":["t:local/Person"],"recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
{"kind":"object","id":"o_acme_corp","label":"Acme Corporation","aliases":["ACME Corp."],"identifiers":["lei:5493"],"types":["t:local/Company"],"recorded_at":"2025-01-01T00:00:00Z","recorded_by":"user"}
"#;

    fn resolved(text: &str, request: Resolve) -> Resolution {
        match ask(&mut load(text), Read::Resolve(request)).unwrap() {
            Answer::Resolved(resolution) => resolution,
            other => panic!("not a resolution: {other:?}"),
        }
    }

    fn named(label: &str) -> Resolve {
        Resolve {
            label: label.to_owned(),
            ..Resolve::default()
        }
    }

    fn ids(resolution: &Resolution) -> Vec<&str> {
        resolution
            .candidates
            .iter()
            .map(|candidate| candidate.node.id.as_str())
            .collect()
    }

    #[test_case("Acme", Some(ACME), None ; "an_exact_label")]
    #[test_case("  cy ", Some(CY), None ; "a_normalised_label")]
    #[test_case("acme corp", Some(ACME_CORP), None ; "a_normalised_alias")]
    #[test_case("lei:5493", Some(ACME_CORP), None ; "an_identifier")]
    #[test_case("Ada", None, Some(Abstained::Ambiguous) ; "two_objects_of_one_label")]
    #[test_case("Acme Industries", None, Some(Abstained::OnlySimilar) ; "shared_words_only")]
    #[test_case("Zed", None, Some(Abstained::NoMatch) ; "nothing")]
    fn a_label_names_one_object_only_by_an_equal_key(
        label: &str,
        id: Option<&str>,
        abstained: Option<Abstained>,
    ) {
        let resolution = resolved(&format!("{GRAPH}{MORE}"), named(label));
        assert_eq!(
            (resolution.id.as_deref(), resolution.abstained),
            (id, abstained),
            "{resolution:?}"
        );
    }

    #[test]
    fn shared_words_rank_below_an_equal_label_and_carry_their_evidence() {
        let resolution = resolved(&format!("{GRAPH}{MORE}"), named("Acme"));
        assert_eq!(ids(&resolution), [ACME, ACME_CORP]);
        let first = &resolution.candidates[0].evidence[0];
        assert_eq!(
            (first.field, first.basis, first.score),
            (ClueField::Label, Basis::Exact, EXACT_LABEL)
        );
        let second = &resolution.candidates[1].evidence[0];
        assert_eq!(
            (second.field, second.basis),
            (ClueField::Label, Basis::Words)
        );
        assert!(second.score <= WORDS_CEILING, "{second:?}");
    }

    #[test]
    fn a_type_keeps_only_objects_of_it() {
        let request = Resolve {
            type_name: Some("Company".to_owned()),
            ..named("Ada")
        };
        let resolution = resolved(&format!("{GRAPH}{MORE}"), request);
        assert_eq!(resolution.abstained, Some(Abstained::NoMatch));
    }

    #[test]
    fn context_that_names_a_neighbour_adds_evidence_without_deciding() {
        let request = Resolve {
            context: Some("an engineer at ACME".to_owned()),
            ..named("Ada")
        };
        let resolution = resolved(&format!("{GRAPH}{MORE}"), request);
        assert_eq!(resolution.abstained, Some(Abstained::Ambiguous));
        assert_eq!(ids(&resolution)[0], ADA);
        assert!(
            resolution.candidates[0]
                .evidence
                .iter()
                .any(|clue| clue.field == ClueField::Neighbor && clue.text == "Acme"),
            "{resolution:?}"
        );
        assert_eq!(ids(&resolution)[1], ADA_TWIN);
    }

    #[test]
    fn an_object_the_view_does_not_know_is_no_candidate() {
        let request = Resolve {
            view: View {
                known_at: Some("2025-03-01".to_owned()),
                ..View::default()
            },
            ..named("Cy")
        };
        assert_eq!(resolved(GRAPH, request).abstained, Some(Abstained::NoMatch));
        assert_eq!(resolved(GRAPH, named("Bob")).id.as_deref(), Some(BOB));
    }
}
