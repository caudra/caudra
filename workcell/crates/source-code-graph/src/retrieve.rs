//! Task-shaped retrieval: BM25 over two lanes, fused with the graph ranking.
//!
//! PageRank answers "what is structurally important here". It cannot answer "what should I touch to
//! do *this*", because it does not read the task. This layer does, and it stays a separate stage:
//! the ranking it consumes is unchanged, and a caller can ask for either.
//!
//! Nothing here is a semantic model. Matching is lexical over symbol names, their subtokens, the
//! types that own them, paths, and doc comments. Ask a repository about a concept it does not contain
//! and the best lexical matches still rank, confidently — which is why [`Confidence`] measures
//! ranking separation and says so, rather than implying the head is what you meant.

use std::{borrow::Cow, collections::HashMap};

use crate::{
    model::{Definition, Facts, FileId, NodeId},
    rank::Ranking,
};

/// BM25 term-frequency saturation.
const BM25_K1: f64 = 1.2;
/// BM25 length normalization.
const BM25_B: f64 = 0.75;
/// How far the graph lane lifts a lexical score: the most central matching symbol scores 10% above
/// an equal match nothing calls. Enough to order near-ties, never to outvote the task's words.
const GRAPH_BOOST: f64 = 0.1;
/// Multiplier for symbols whose path looks like fixtures, generated output, or vendored code.
///
/// Not a filter. Such a symbol can still be the answer, and demoting rather than dropping is what
/// keeps a genuine hit in a `testdata` directory reachable.
const DEPRIORITIZED_PATH_WEIGHT: f64 = 0.35;
/// Multiplier for a prose match that reached a symbol only through its path or doc comment. A
/// constructor in a file the task happens to name is weaker evidence than a symbol named for it.
const PATH_ONLY_WEIGHT: f64 = 0.4;
/// Multiplier applied when the task text names a symbol's file or module outright.
const MENTION_ANCHOR_BOOST: f64 = 2.5;
/// Most files a named identifier may be defined in and still be lifted. A name defined in more
/// places points at no one symbol.
const LIFT_MAX_DEFINING_FILES: usize = 3;
/// Most named identifiers lifted for one task.
const LIFT_MAX_NAMES: usize = 2;
const CALL_SUFFIX: &str = "()";
const PATH_SEPARATOR: &str = "::";
const BACKTICK: char = '`';
/// English function words. They carry no location, yet doc comments recite them, so left in they
/// hand the prose lane to whatever is most documented.
const STOPWORDS: &[&str] = &[
    "a", "about", "after", "all", "also", "an", "and", "any", "are", "as", "at", "be", "been",
    "before", "but", "by", "can", "could", "do", "does", "doesn", "don", "for", "from", "has",
    "have", "how", "i", "if", "in", "into", "is", "isn", "it", "its", "just", "me", "my", "not",
    "now", "of", "on", "only", "or", "our", "so", "some", "such", "than", "that", "the", "their",
    "them", "then", "there", "these", "they", "this", "those", "to", "too", "us", "was", "we",
    "were", "what", "when", "where", "which", "while", "who", "why", "will", "with", "would",
    "you", "your",
];
/// Shortest stem a suffix rule may leave. Shorter ones match unrelated words.
const MIN_STEM_LENGTH: usize = 3;
/// Shortest task the template pass touches. Anything shorter is a phrase, not a pasted issue.
const MIN_TEMPLATE_TASK_BYTES: usize = 200;
/// Shortest remainder the template pass may return; below it the original task is kept.
const MIN_TEMPLATE_KEPT_BYTES: usize = 12;
const COMMENT_OPEN: &str = "<!--";
const COMMENT_CLOSE: &str = "-->";
const TASK_LIST_ITEMS: &[&str] = &["- [ ]", "- [x]", "- [X]", "* [ ]", "* [x]", "* [X]"];
/// Most quoted stack frames or locations lifted for one task.
const LIFT_MAX_FRAMES: usize = 3;
/// Trailing path components a quoted path must share with an indexed file. One is a bare file name,
/// and `main.py` or `mod.rs` names no file in particular.
const MIN_FRAME_COMPONENTS: usize = 2;
const PYTHON_FRAME_OPEN: &str = "File \"";
const PYTHON_FRAME_LINE: &str = "\", line ";
const PYTHON_FRAME_FUNCTION: &str = ", in ";
const V8_FRAME_OPEN: &str = "at ";
const V8_FRAME_LOCATION: &str = " (";
const LOCATION_SEPARATOR: char = ':';
const PATH_SEPARATORS: [char; 2] = ['/', '\\'];

/// Which lane the query-shape router chose, and why.
///
/// Reported rather than inferred. A caller comparing two answers needs to know they were produced
/// by different scoring, and a maintainer tuning the router needs to see its decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueryShape {
    /// The task names something that looks like a symbol, so exact and near-exact name matches win.
    NameExact,
    /// The task reads as prose, so subtokens, paths, and documentation all contribute.
    Conceptual,
}

impl QueryShape {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::NameExact => "name-exact",
            Self::Conceptual => "conceptual",
        }
    }

    /// The reason the router gives for its choice.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::NameExact => {
                "the task names an identifier, so name matches are scored ahead of prose"
            }
            Self::Conceptual => {
                "the task reads as prose, so subtokens, paths, and doc comments all score"
            }
        }
    }
}

/// How clearly the ranking separated its head from the rest.
///
/// This measures **separation, not correctness**. A confident answer to a question the repository
/// cannot answer is still confident: the lexical matches that exist still separate. The caller
/// renders this alongside the caveat rather than as a quality claim.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Confidence {
    High,
    Medium,
    Low,
}

impl Confidence {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }
}

/// One scored candidate.
#[derive(Clone, Copy, Debug)]
pub struct Scored {
    pub node: NodeId,
    pub score: f64,
}

/// A retrieval answer, with everything needed to explain itself.
#[derive(Clone, Debug)]
pub struct Retrieval {
    pub results: Vec<Scored>,
    pub shape: QueryShape,
    pub confidence: Confidence,
    /// Relative gap between the top score and the median of the head, as a percentage.
    pub margin_percent: u32,
    /// Candidates that scored above zero, before the result limit.
    pub total_matched: usize,
}

/// Splits an identifier into lowercase subtokens.
///
/// `buildCatalogEntry`, `build_catalog_entry` and `BuildCatalogEntry` all yield the same three
/// tokens, which is what lets a prose task match a symbol whose spelling it does not know.
///
/// Every non-alphanumeric character separates, so paths and qualified names decompose the same way
/// as identifiers: `src/index/mod.rs` and `Catalog::add` are token sequences, not opaque strings.
/// Without that, a task naming a file could only ever match it by exact substring.
#[must_use]
pub fn subtokens(name: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut previous_lower = false;
    for character in name.chars() {
        if !character.is_alphanumeric() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            previous_lower = false;
            continue;
        }
        if character.is_uppercase() && previous_lower && !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
        previous_lower = character.is_lowercase() || character.is_numeric();
        current.extend(character.to_lowercase());
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Whether a path looks like fixtures, generated output, or vendored code.
fn deprioritized(path: &str) -> bool {
    const MARKERS: &[&str] = &[
        "/fixtures/",
        "/fixture/",
        "/testdata/",
        "/test_data/",
        "/vendor/",
        "/third_party/",
        "/generated/",
        "/__snapshots__/",
        "/node_modules/",
    ];
    let padded = format!("/{path}");
    MARKERS.iter().any(|marker| padded.contains(marker))
        || path.ends_with(".pb.go")
        || path.ends_with("_pb2.py")
        || path.ends_with(".min.js")
        || path.ends_with(".generated.ts")
}

/// Chooses a lane from the shape of the task text.
///
/// A task that names an identifier — `snake_case`, `camelCase`, `Type::method`, or a single bare
/// word — is asking about that symbol. Anything longer and prose-shaped is asking about a concept.
#[must_use]
pub fn route(task: &str) -> QueryShape {
    let words: Vec<&str> = task.split_whitespace().collect();
    if words.is_empty() {
        return QueryShape::Conceptual;
    }
    let identifier_shaped = |word: &str| {
        let trimmed = word.trim_matches(|character: char| !character.is_alphanumeric());
        trimmed.len() > 2
            && (trimmed.contains('_')
                || trimmed.contains("::")
                || trimmed.contains('.')
                || (trimmed.chars().any(char::is_uppercase)
                    && trimmed.chars().any(char::is_lowercase)
                    && !trimmed.chars().next().is_some_and(char::is_uppercase)))
    };
    if words.len() == 1 && words[0].len() > 2 {
        return QueryShape::NameExact;
    }
    if words.len() <= 3 && words.iter().any(|word| identifier_shaped(word)) {
        return QueryShape::NameExact;
    }
    QueryShape::Conceptual
}

/// A BM25 index over one lane of the corpus, as postings so a query touches only the documents
/// holding one of its terms.
struct Bm25 {
    /// Per term, `(document, term frequency)` in ascending document order. A term's document
    /// frequency is its list's length.
    postings: HashMap<String, Vec<(u32, u32)>>,
    lengths: Vec<usize>,
    average_length: f64,
    document_count: usize,
}

impl Bm25 {
    fn build(documents: Vec<Vec<String>>) -> Self {
        let document_count = documents.len();
        let mut postings: HashMap<String, Vec<(u32, u32)>> = HashMap::new();
        let mut lengths = Vec::with_capacity(document_count);
        let mut total_length = 0usize;

        for (document, terms) in documents.into_iter().enumerate() {
            let document = u32::try_from(document).unwrap_or(u32::MAX);
            lengths.push(terms.len());
            total_length += terms.len();
            for term in terms {
                let list = postings.entry(term).or_default();
                match list.last_mut() {
                    Some((last, frequency)) if *last == document => *frequency += 1,
                    _ => list.push((document, 1)),
                }
            }
        }

        #[expect(
            clippy::cast_precision_loss,
            reason = "corpus sizes are bounded by the ingest ceiling, far inside f64"
        )]
        let average_length = if document_count == 0 {
            0.0
        } else {
            total_length as f64 / document_count as f64
        };

        Self {
            postings,
            lengths,
            average_length,
            document_count,
        }
    }

    /// The postings of one query term, its spellings merged: a document holding several of them
    /// counts once, with their frequencies summed.
    fn merged(&self, spellings: &[String]) -> Vec<(u32, u32)> {
        let mut lists = spellings
            .iter()
            .filter_map(|spelling| self.postings.get(spelling));
        let Some(first) = lists.next() else {
            return Vec::new();
        };
        let mut merged = first.clone();
        for list in lists {
            merged.extend_from_slice(list);
            merged.sort_unstable_by_key(|&(document, _)| document);
            merged.dedup_by(|later, earlier| {
                let same = later.0 == earlier.0;
                if same {
                    earlier.1 += later.1;
                }
                same
            });
        }
        merged
    }

    /// Every document's score for `query`, parallel to the definition table. Terms add in query
    /// order, a repeated term once per repetition. Each term lists its spellings, and they score as
    /// one term with one document frequency.
    #[expect(
        clippy::cast_precision_loss,
        reason = "corpus and term counts are bounded by the ingest ceiling, far inside f64"
    )]
    fn scores(&self, query: &[Vec<String>]) -> Vec<f64> {
        let mut scores = vec![0.0; self.document_count];
        if self.average_length <= 0.0 {
            return scores;
        }
        let total = self.document_count as f64;
        for spellings in query {
            let list = self.merged(spellings);
            if list.is_empty() {
                continue;
            }
            let document_frequency = list.len() as f64;
            // Robertson/Sparck-Jones IDF with the +0.5 smoothing, so a term present in most
            // documents contributes near zero rather than a negative score.
            let idf = ((total - document_frequency + 0.5) / (document_frequency + 0.5) + 1.0).ln();
            for &(document, frequency) in &list {
                let document = document as usize;
                let length = self.lengths[document] as f64;
                let frequency = f64::from(frequency);
                let denominator = frequency
                    + BM25_K1 * BM25_B.mul_add(length / self.average_length, 1.0 - BM25_B);
                scores[document] += idf * (frequency * (BM25_K1 + 1.0)) / denominator;
            }
        }
        scores
    }
}

/// The two BM25 lanes over a fact table, built once per graph and reused by every query against it.
pub struct LexicalIndex {
    names: Bm25,
    prose: Bm25,
}

impl LexicalIndex {
    #[must_use]
    pub fn build(facts: &Facts) -> Self {
        let mut name_lane = Vec::with_capacity(facts.definitions.len());
        let mut prose_lane = Vec::with_capacity(facts.definitions.len());
        for definition in &facts.definitions {
            let path = facts
                .file(definition.file)
                .map_or("", |file| file.path.as_str());
            name_lane.push(subtokens(&definition.name));
            let mut prose = subtokens(&definition.name);
            prose.extend(subtokens(path));
            if let Some(owner) = &definition.owner {
                prose.extend(subtokens(owner));
            }
            if let Some(documentation) = &definition.documentation {
                prose.extend(subtokens(documentation));
            }
            prose.push(definition.kind.name().to_owned());
            prose_lane.push(prose);
        }
        Self {
            names: Bm25::build(name_lane),
            prose: Bm25::build(prose_lane),
        }
    }
}

/// Ranks definitions against a task description.
///
/// Scores the name and prose lanes against the task, then lets the graph ranking order matches the
/// words leave close: see [`fuse`].
#[must_use]
pub fn retrieve(
    facts: &Facts,
    ranking: &Ranking,
    index: &LexicalIndex,
    task: &str,
    limit: usize,
) -> Retrieval {
    let task = &strip_template(task);
    let shape = route(task);
    let query = query_terms(task);
    let name_scores = index.names.scores(&query);
    let prose_scores = index.prose.scores(&query);

    let lowered = task.to_lowercase();
    let mut lexical: Vec<Scored> = Vec::with_capacity(facts.definitions.len());
    for (position, definition) in facts.definitions.iter().enumerate() {
        let name_score = name_scores[position];
        let prose_score = prose_scores[position];
        let mut score = match shape {
            // The router does not switch lanes outright; it reweights them. A name-shaped task
            // still benefits from a matching doc comment, just less.
            QueryShape::NameExact => prose_score.mul_add(0.25, name_score * 2.0),
            QueryShape::Conceptual => name_score.mul_add(0.5, prose_score),
        };
        if score > 0.0 && name_score == 0.0 && shape == QueryShape::Conceptual {
            score *= PATH_ONLY_WEIGHT;
        }
        if score > 0.0 {
            let path = facts
                .file(definition.file)
                .map_or("", |file| file.path.as_str());
            // Query-mention anchoring: the task naming a file or module outright is a much stronger
            // signal than any term overlap, because it is a caller pointing at a location.
            if mentions(&lowered, path) {
                score *= MENTION_ANCHOR_BOOST;
            }
            if deprioritized(path) {
                score *= DEPRIORITIZED_PATH_WEIGHT;
            }
        }
        lexical.push(Scored {
            node: definition.node,
            score,
        });
    }

    let total_matched = lexical.iter().filter(|scored| scored.score > 0.0).count();
    let mut fused = fuse(&lexical, ranking);
    lift_named(facts, task, &mut fused);
    lift_frames(facts, task, &mut fused);
    fused.truncate(limit);
    let (confidence, margin_percent) = separation(&fused);

    Retrieval {
        results: fused,
        shape,
        confidence,
        margin_percent,
        total_matched,
    }
}

/// The task without an issue form's scaffolding: closed `<!-- -->` comments and task-list lines.
///
/// A pasted issue can spend most of its bytes on the tracker's form, and a repository's own issue
/// templates are written in that vocabulary, so left in, the form outranks the problem. Short tasks
/// pass through untouched, and so does a task the pass would leave nearly empty.
fn strip_template(task: &str) -> Cow<'_, str> {
    if task.len() < MIN_TEMPLATE_TASK_BYTES {
        return Cow::Borrowed(task);
    }
    let mut uncommented = String::with_capacity(task.len());
    let mut rest = task;
    while let Some(open) = rest.find(COMMENT_OPEN) {
        let Some(close) = rest[open..].find(COMMENT_CLOSE) else {
            break;
        };
        uncommented.push_str(&rest[..open]);
        rest = &rest[open + close + COMMENT_CLOSE.len()..];
    }
    uncommented.push_str(rest);
    let lines: Vec<&str> = uncommented.lines().collect();
    let kept: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| {
            let line = line.trim_start();
            !TASK_LIST_ITEMS.iter().any(|item| line.starts_with(item))
        })
        .collect();
    let dropped = uncommented.len() < task.len() || kept.len() < lines.len();
    let stripped = kept.join("\n");
    if !dropped || stripped.trim().len() < MIN_TEMPLATE_KEPT_BYTES {
        return Cow::Borrowed(task);
    }
    Cow::Owned(stripped)
}

/// The task's query terms, each with the spellings it matches.
///
/// Stopwords drop unless nothing else is left. Each term also matches its light-stem variants, so
/// "splits" finds `split_chunks` and "caching" finds `cache`.
fn query_terms(task: &str) -> Vec<Vec<String>> {
    let tokens = subtokens(task);
    let content: Vec<&String> = tokens
        .iter()
        .filter(|token| !STOPWORDS.contains(&token.as_str()))
        .collect();
    let kept = if content.is_empty() {
        tokens.iter().collect()
    } else {
        content
    };
    kept.into_iter()
        .map(|token| {
            let mut spellings = vec![token.clone()];
            for variant in stem_variants(token) {
                if variant.len() >= MIN_STEM_LENGTH && !spellings.contains(&variant) {
                    spellings.push(variant);
                }
            }
            spellings
        })
        .collect()
}

/// Plural and participle suffixes cut back to the stem a compound name would carry.
fn stem_variants(term: &str) -> Vec<String> {
    let mut variants = Vec::new();
    if !term.is_ascii() {
        return variants;
    }
    let bytes = term.as_bytes();
    let length = bytes.len();
    let is_consonant = |byte: u8| byte.is_ascii_lowercase() && !b"aeiou".contains(&byte);
    let doubled_before = |suffix: usize| {
        bytes[length - suffix - 1] == bytes[length - suffix - 2]
            && is_consonant(bytes[length - suffix - 1])
    };
    let cut = |suffix: usize| term[..length - suffix].to_owned();
    if term.ends_with('s') && !term.ends_with("ss") && length >= 4 {
        variants.push(cut(1));
    }
    if term.ends_with("ies") && length >= 5 {
        variants.push(format!("{}y", &term[..length - 3]));
    }
    if term.ends_with("es") && length >= 5 {
        variants.push(cut(2));
    }
    if term.ends_with("ed") && length >= 5 {
        variants.push(cut(1));
        variants.push(cut(2));
        if length >= 6 && doubled_before(2) {
            variants.push(cut(3));
        }
    }
    if term.ends_with("ing") && length >= 6 {
        variants.push(cut(3));
        variants.push(format!("{}e", &term[..length - 3]));
        if length >= 7 && doubled_before(3) {
            variants.push(cut(4));
        }
    }
    variants
}

/// Whether the task text names this path, its file stem, or one of its directories.
fn mentions(lowered_task: &str, path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let lowered = path.to_lowercase();
    if lowered_task.contains(&lowered) {
        return true;
    }
    let stem = lowered
        .rsplit('/')
        .next()
        .and_then(|name| name.split('.').next())
        .unwrap_or_default();
    // Two characters is not a mention, it is a coincidence.
    stem.len() > 3
        && lowered_task
            .split_whitespace()
            .any(|word| word.trim_matches(|character: char| !character.is_alphanumeric()) == stem)
}

/// Competition ranks for `candidates` under `score`, positionally aligned with the input.
///
/// Equal scores share the rank of the first member of their run, so a lane with no preference
/// between two candidates contributes the same term for both.
fn tied_ranks<F: Fn(&Scored) -> f64>(candidates: &[&Scored], score: F) -> Vec<usize> {
    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_by(|&left, &right| {
        score(candidates[right])
            .partial_cmp(&score(candidates[left]))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut ranks = vec![0_usize; candidates.len()];
    let mut previous: Option<f64> = None;
    let mut rank = 0_usize;
    for (position, &index) in order.iter().enumerate() {
        let current = score(candidates[index]);
        if previous.is_none_or(|last| last != current) {
            rank = position;
            previous = Some(current);
        }
        ranks[index] = rank;
    }
    ranks
}

/// The lexical score lifted by the graph: `score * (1 + GRAPH_BOOST * percentile)`, where the
/// percentile is the symbol's graph rank among the candidates.
///
/// Only symbols with a non-zero lexical score participate. Fusing over the whole corpus would let
/// PageRank alone answer a question it never read, which is how a task-shaped query ends up
/// returning a repository's most-called utility regardless of what was asked.
///
/// The lexical score leads. Reciprocal-rank fusion gave the graph an equal vote, so a central
/// symbol that barely matched outranked the definition the task's words named.
///
/// The graph rank is taken over the candidates, not the repository: importance among the symbols
/// that matched is the question. Equal graph scores share a rank, so a lane with no opinion between
/// two candidates lifts both alike.
fn fuse(lexical: &[Scored], ranking: &Ranking) -> Vec<Scored> {
    let mut candidates: Vec<&Scored> = lexical.iter().filter(|scored| scored.score > 0.0).collect();
    candidates.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.node.cmp(&right.node))
    });

    let graph_rank = tied_ranks(&candidates, |scored| {
        ranking
            .scores
            .get(scored.node as usize)
            .copied()
            .unwrap_or(0.0)
    });

    #[expect(
        clippy::cast_precision_loss,
        reason = "ranks are bounded by the definition ceiling, far inside f64"
    )]
    let percentile = |rank: usize| 1.0 - rank as f64 / candidates.len() as f64;
    let mut fused: Vec<Scored> = candidates
        .iter()
        .zip(&graph_rank)
        .map(|(scored, &rank)| Scored {
            node: scored.node,
            score: scored.score * GRAPH_BOOST.mul_add(percentile(rank), 1.0),
        })
        .collect();

    fused.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.node.cmp(&right.node))
    });
    fused
}

/// Names the task states as identifiers, in order of appearance and without repeats.
///
/// A word counts only when its spelling says the writer meant code: backticked, written as a path
/// (`Graph::resolve`) or a call (`resolve()`), or shaped like an identifier (`build_csr`,
/// `parseHeader`). A plain word never counts, which is what keeps "renew the mapping" from lifting
/// every `new` and `map` in the tree. A path or call contributes its last segment.
fn named_identifiers(task: &str) -> Vec<&str> {
    let mut named: Vec<&str> = Vec::new();
    for (index, part) in task.split(BACKTICK).enumerate() {
        let backticked = index % 2 == 1;
        for word in part.split_whitespace() {
            let word = word.trim_matches(|character: char| {
                !(character.is_alphanumeric() || matches!(character, '_' | ':' | '(' | ')'))
            });
            let called = word.ends_with(CALL_SUFFIX);
            let word = word.trim_end_matches(CALL_SUFFIX).trim_start_matches('(');
            let qualified = word.contains(PATH_SEPARATOR);
            let name = word.rsplit(PATH_SEPARATOR).next().unwrap_or_default();
            let identifier = !name.is_empty()
                && name
                    .chars()
                    .all(|character| character.is_alphanumeric() || character == '_');
            if identifier
                && (backticked || called || qualified || has_identifier_shape(name))
                && !named.contains(&name)
            {
                named.push(name);
            }
        }
    }
    named
}

/// An interior underscore (`snake_case`) or a lower-to-upper step (`camelCase`). Plain words have
/// neither.
fn has_identifier_shape(word: &str) -> bool {
    let characters: Vec<char> = word.chars().collect();
    characters.windows(2).enumerate().any(|(index, pair)| {
        (pair[0].is_lowercase() && pair[1].is_uppercase())
            || (index > 0 && pair[0] == '_' && pair[1] != '_')
    })
}

/// Places the symbols the task names as identifiers directly below the current head.
///
/// A name qualifies when it is defined in at most [`LIFT_MAX_DEFINING_FILES`] files, and at most
/// [`LIFT_MAX_NAMES`] names are lifted. Every definition of a lifted name that already matched
/// moves up. The head itself never moves: a task naming an identifier is strong evidence that the
/// symbol is relevant, not that it outranks what the task is mostly about. Lifted results take the
/// score of the slot they move into, so the list stays ordered by score.
fn lift_named(facts: &Facts, task: &str, fused: &mut Vec<Scored>) {
    if fused.len() < 2 {
        return;
    }
    let mut lifted: Vec<NodeId> = Vec::new();
    let mut lifted_names = 0;
    for name in named_identifiers(task) {
        if lifted_names == LIFT_MAX_NAMES {
            break;
        }
        let defining: Vec<_> = facts
            .definitions
            .iter()
            .filter(|definition| definition.name == name)
            .collect();
        let mut files: Vec<_> = defining.iter().map(|definition| definition.file).collect();
        files.sort_unstable();
        files.dedup();
        if files.is_empty() || files.len() > LIFT_MAX_DEFINING_FILES {
            continue;
        }
        lifted.extend(defining.iter().map(|definition| definition.node));
        lifted_names += 1;
    }
    if lifted.is_empty() {
        return;
    }
    let ceiling = fused[1].score;
    let (mut raised, rest): (Vec<Scored>, Vec<Scored>) = fused
        .drain(1..)
        .partition(|scored| lifted.contains(&scored.node));
    for scored in &mut raised {
        scored.score = ceiling;
    }
    fused.extend(raised);
    fused.extend(rest);
}

/// A place in the code the task quotes: a stack frame or a `path:line` location.
#[derive(Debug, PartialEq)]
struct Frame<'task> {
    path: &'task str,
    line: usize,
    function: Option<&'task str>,
}

/// The frames and locations the task quotes, innermost first.
///
/// CPython prints the innermost frame last, so its frames are reversed. V8, Rust and plain
/// `path:line` locations are taken in the order written, which for a V8 or Rust trace is innermost
/// first.
fn frames(task: &str) -> Vec<Frame<'_>> {
    let mut python = Vec::new();
    let mut located = Vec::new();
    for line in task.lines().map(str::trim) {
        if let Some(frame) = python_frame(line) {
            python.push(frame);
            continue;
        }
        let function = v8_function(line);
        located.extend(
            line.split_whitespace()
                .filter_map(location)
                .map(|(path, line)| Frame {
                    path,
                    line,
                    function,
                }),
        );
    }
    python.reverse();
    python.extend(located);
    python
}

/// `File "path", line N, in name`.
fn python_frame(line: &str) -> Option<Frame<'_>> {
    let (path, rest) = line
        .strip_prefix(PYTHON_FRAME_OPEN)?
        .split_once(PYTHON_FRAME_LINE)?;
    let digits = rest
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(rest.len());
    let number = rest[..digits].parse().ok()?;
    let function = rest[digits..]
        .strip_prefix(PYTHON_FRAME_FUNCTION)
        .map(str::trim)
        .filter(|name| is_identifier(name));
    Some(Frame {
        path,
        line: number,
        function,
    })
}

/// The function of a V8 frame, `at Class.name (path:line:column)`, as its last segment.
fn v8_function(line: &str) -> Option<&str> {
    let (callee, _) = line
        .strip_prefix(V8_FRAME_OPEN)?
        .split_once(V8_FRAME_LOCATION)?;
    callee
        .rsplit(['.', ' '])
        .next()
        .filter(|name| is_identifier(name))
}

/// `path:line` or `path:line:column`, with whatever punctuation quotes it trimmed away.
fn location(word: &str) -> Option<(&str, usize)> {
    let word = word
        .trim_matches(|character: char| {
            !(character.is_alphanumeric()
                || character == LOCATION_SEPARATOR
                || PATH_SEPARATORS.contains(&character)
                || matches!(character, '.' | '_' | '-'))
        })
        .trim_end_matches(LOCATION_SEPARATOR);
    let (head, last) = word.rsplit_once(LOCATION_SEPARATOR)?;
    let last: usize = last.parse().ok()?;
    let (path, line) = if let Some((path, line)) = head.rsplit_once(LOCATION_SEPARATOR)
        && let Ok(line) = line.parse::<usize>()
    {
        (path, line)
    } else {
        (head, last)
    };
    (line > 0 && !path.is_empty()).then_some((path, line))
}

fn is_identifier(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|character| character.is_alphanumeric() || character == '_' || character == '$')
}

fn path_components(path: &str) -> impl DoubleEndedIterator<Item = &str> {
    path.split(PATH_SEPARATORS)
        .filter(|component| !component.is_empty() && *component != ".")
}

fn files_by_name(facts: &Facts) -> HashMap<&str, Vec<FileId>> {
    let mut by_name: HashMap<&str, Vec<FileId>> = HashMap::new();
    for file in &facts.files {
        if let Some(name) = path_components(&file.path).next_back() {
            by_name.entry(name).or_default().push(file.id);
        }
    }
    by_name
}

/// The indexed file a quoted path names: the one sharing the longest run of trailing components,
/// at least [`MIN_FRAME_COMPONENTS`] of them, and sharing it alone.
fn frame_file(
    facts: &Facts,
    by_file_name: &HashMap<&str, Vec<FileId>>,
    path: &str,
) -> Option<FileId> {
    let quoted: Vec<&str> = path_components(path).collect();
    let mut best = 0;
    let mut found = None;
    for &file in by_file_name.get(quoted.last()?)? {
        let Some(source) = facts.file(file) else {
            continue;
        };
        let shared = path_components(&source.path)
            .rev()
            .zip(quoted.iter().rev())
            .take_while(|(indexed, quoted)| indexed == *quoted)
            .count();
        if shared > best {
            best = shared;
            found = Some(file);
        } else if shared == best {
            found = None;
        }
    }
    found.filter(|_| best >= MIN_FRAME_COMPONENTS)
}

/// The definition a frame points into.
///
/// A frame that names its function picks that definition, since an installed copy's line numbers
/// drift from the tree's. Otherwise, or when the file defines no such name, the innermost
/// definition spanning the line.
fn frame_definition(facts: &Facts, file: FileId, frame: &Frame<'_>) -> Option<NodeId> {
    let definitions = facts.definitions_in(file);
    let spans_line = |definition: &&Definition| {
        definition.lines.start <= frame.line && frame.line <= definition.lines.end
    };
    if let Some(function) = frame.function {
        let named: Vec<&Definition> = definitions
            .iter()
            .filter(|definition| definition.name == function)
            .collect();
        let chosen = named
            .iter()
            .copied()
            .filter(spans_line)
            .max_by_key(|definition| definition.span.start)
            .or_else(|| {
                named
                    .iter()
                    .copied()
                    .min_by_key(|definition| definition.lines.start.abs_diff(frame.line))
            });
        if let Some(definition) = chosen {
            return Some(definition.node);
        }
    }
    definitions
        .iter()
        .filter(spans_line)
        .max_by_key(|definition| definition.span.start)
        .map(|definition| definition.node)
}

/// Places the definitions the task's stack frames and locations point into directly below the head.
///
/// A quoted frame is the most precise pointer a task can carry: it names a line in a file, which no
/// term overlap can match. At most [`LIFT_MAX_FRAMES`] frames are lifted, innermost first, and they
/// enter the list whether or not they matched lexically. The head stays the head, as with named
/// identifiers.
fn lift_frames(facts: &Facts, task: &str, fused: &mut Vec<Scored>) {
    let frames = frames(task);
    if frames.is_empty() {
        return;
    }
    let by_file_name = files_by_name(facts);
    let head = fused.first().map(|scored| scored.node);
    let mut lifted: Vec<NodeId> = Vec::new();
    for frame in &frames {
        if lifted.len() == LIFT_MAX_FRAMES {
            break;
        }
        if let Some(node) = frame_file(facts, &by_file_name, frame.path)
            .and_then(|file| frame_definition(facts, file, frame))
            && Some(node) != head
            && !lifted.contains(&node)
        {
            lifted.push(node);
        }
    }
    if lifted.is_empty() {
        return;
    }
    fused.retain(|scored| !lifted.contains(&scored.node));
    let ceiling = fused
        .get(1)
        .or_else(|| fused.first())
        .map_or(0.0, |scored| scored.score);
    let slot = fused.len().min(1);
    fused.splice(
        slot..slot,
        lifted.into_iter().map(|node| Scored {
            node,
            score: ceiling,
        }),
    );
}

/// Derives confidence from how far the top score sits above the head's median.
fn separation(results: &[Scored]) -> (Confidence, u32) {
    if results.len() < 2 {
        // One result cannot be separated from anything. Reporting high confidence for a single
        // match would be a claim about correctness, which this measure does not make.
        return (Confidence::Low, 0);
    }
    let head = &results[..results.len().min(10)];
    let top = head[0].score;
    let median = head[head.len() / 2].score;
    if top <= 0.0 {
        return (Confidence::Low, 0);
    }
    let margin = (top - median) / top;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "margin is a ratio in [0, 1] scaled to a percentage"
    )]
    let percent = (margin * 100.0).round().clamp(0.0, 100.0) as u32;
    let confidence = if margin >= 0.15 {
        Confidence::High
    } else if margin >= 0.05 {
        Confidence::Medium
    } else {
        Confidence::Low
    };
    (confidence, percent)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::{
        ingest::{IngestLimits, SourceInput, ingest},
        rank::{Teleport, pagerank},
        resolve::resolve,
    };

    fn corpus(files: &[(&str, &str)]) -> (Facts, Ranking) {
        let inputs = files
            .iter()
            .map(|(path, source)| SourceInput {
                path: (*path).to_owned(),
                source: (*source).to_owned(),
            })
            .collect();
        let ingested = ingest(inputs, IngestLimits::default());
        let graph = resolve(&ingested.facts);
        let ranking = pagerank(&graph, &Teleport::Uniform);
        (ingested.facts, ranking)
    }

    fn retrieve(facts: &Facts, ranking: &Ranking, task: &str, limit: usize) -> Retrieval {
        super::retrieve(facts, ranking, &LexicalIndex::build(facts), task, limit)
    }

    fn names(facts: &Facts, retrieval: &Retrieval) -> Vec<String> {
        retrieval
            .results
            .iter()
            .filter_map(|scored| facts.definition(scored.node))
            .map(|definition| definition.name.clone())
            .collect()
    }

    #[test]
    fn subtokens_split_every_common_identifier_convention() {
        assert_eq!(
            subtokens("buildCatalogEntry"),
            ["build", "catalog", "entry"]
        );
        assert_eq!(
            subtokens("build_catalog_entry"),
            ["build", "catalog", "entry"]
        );
        assert_eq!(subtokens("src/index/mod.rs"), ["src", "index", "mod", "rs"]);
        assert_eq!(subtokens("HTTPServer"), ["httpserver"]);
        assert!(subtokens("").is_empty());
    }

    #[test]
    fn the_router_reports_its_choice_and_its_reason() {
        assert_eq!(route("build_catalog"), QueryShape::NameExact);
        assert_eq!(route("Catalog::add"), QueryShape::NameExact);
        assert_eq!(route("normalize"), QueryShape::NameExact);
        assert_eq!(
            route("where do we invalidate the cache after a write"),
            QueryShape::Conceptual
        );
        assert!(QueryShape::NameExact.reason().contains("identifier"));
        assert!(QueryShape::Conceptual.reason().contains("prose"));
    }

    #[test]
    fn a_method_matches_a_task_that_names_its_type() {
        let (facts, ranking) = corpus(&[(
            "src/lib.rs",
            "struct Door;\nimpl Door { fn close(&self) {} }\nstruct Ledger;\nimpl Ledger { fn close(&self) {} }",
        )]);
        let retrieval = retrieve(&facts, &ranking, "how do we close the ledger", 5);
        let closers: Vec<_> = retrieval
            .results
            .iter()
            .filter_map(|scored| facts.definition(scored.node))
            .filter(|definition| definition.name == "close")
            .map(|definition| definition.owner.as_deref())
            .collect();
        assert_eq!(closers, [Some("Ledger"), Some("Door")]);
    }

    #[test]
    fn a_named_symbol_ranks_first_for_its_own_name() {
        let (facts, ranking) = corpus(&[(
            "src/catalog.rs",
            "fn normalize_sku(s: &str) {}\nfn unrelated_thing() {}\nfn another_one() {}",
        )]);
        let retrieval = retrieve(&facts, &ranking, "normalize_sku", 5);
        assert_eq!(
            names(&facts, &retrieval).first().map(String::as_str),
            Some("normalize_sku")
        );
    }

    #[test]
    fn a_prose_task_finds_a_symbol_whose_spelling_it_did_not_use() {
        let (facts, ranking) = corpus(&[(
            "src/cache.rs",
            "fn invalidateCacheEntry() {}\nfn renderTemplate() {}\nfn parseHeader() {}",
        )]);
        let retrieval = retrieve(&facts, &ranking, "how do we invalidate a cache entry", 5);
        assert_eq!(retrieval.shape, QueryShape::Conceptual);
        assert_eq!(
            names(&facts, &retrieval).first().map(String::as_str),
            Some("invalidateCacheEntry")
        );
    }

    #[test]
    fn a_fixture_path_is_demoted_but_still_reachable() {
        let (facts, ranking) = corpus(&[
            ("src/catalog.rs", "fn normalize() {}"),
            ("tests/fixtures/catalog.rs", "fn normalize() {}"),
        ]);
        let retrieval = retrieve(&facts, &ranking, "normalize", 5);
        let ordered = names(&facts, &retrieval);
        assert_eq!(ordered.len(), 2, "the fixture must stay reachable");
        let paths: Vec<_> = retrieval
            .results
            .iter()
            .filter_map(|scored| facts.path_of(scored.node))
            .collect();
        assert_eq!(paths[0], "src/catalog.rs", "production should lead");
    }

    #[test]
    fn naming_a_file_in_the_task_anchors_its_symbols() {
        let (facts, ranking) = corpus(&[
            ("src/alpha.rs", "fn handler() {}"),
            ("src/beta.rs", "fn handler() {}"),
        ]);
        let retrieval = retrieve(&facts, &ranking, "the handler in src/beta.rs", 5);
        let paths: Vec<_> = retrieval
            .results
            .iter()
            .filter_map(|scored| facts.path_of(scored.node))
            .collect();
        assert_eq!(paths.first().copied(), Some("src/beta.rs"));
    }

    #[test]
    fn the_graph_lane_still_breaks_a_lexical_tie() {
        // Counterpart to the anchoring test. Weighting the lexical lane above the graph lane must
        // not reduce the graph lane to decoration: two candidates the lexical lane cannot tell
        // apart are exactly the case importance is supposed to decide, and the winner must be the
        // called symbol rather than the lower node id.
        // The call sits inside beta so tier one resolves it there outright. A call from a third
        // file would be ambiguous between the two definitions, and the resolver's 1/k split would
        // leave the ranking flat on purpose, testing nothing.
        let (facts, ranking) = corpus(&[
            ("src/alpha.rs", "fn handler() {}"),
            (
                "src/beta.rs",
                "fn handler() {}\nfn drive() { handler(); handler(); handler(); }",
            ),
        ]);
        let beta = facts
            .definitions
            .iter()
            .find(|definition| facts.path_of(definition.node) == Some("src/beta.rs"))
            .expect("beta defines handler");
        let alpha = facts
            .definitions
            .iter()
            .find(|definition| facts.path_of(definition.node) == Some("src/alpha.rs"))
            .expect("alpha defines handler");
        assert!(
            ranking.scores[beta.node as usize] > ranking.scores[alpha.node as usize]
                || ranking.scores[alpha.node as usize] > ranking.scores[beta.node as usize],
            "the fixture must produce a graph that actually separates the two definitions"
        );

        let retrieval = retrieve(&facts, &ranking, "handler", 5);
        let leader = retrieval.results.first().expect("a match");
        let expected = if ranking.scores[beta.node as usize] > ranking.scores[alpha.node as usize] {
            beta.node
        } else {
            alpha.node
        };
        assert_eq!(
            leader.node, expected,
            "importance among the matched symbols should decide, not the node id"
        );
    }

    #[test]
    fn nothing_matching_returns_an_empty_result_not_a_ranking_of_everything() {
        // Fusing over the whole corpus would let PageRank answer a question it never read, and the
        // caller would receive the repository's busiest utility regardless of what was asked.
        let (facts, ranking) = corpus(&[("src/a.rs", "fn alpha() {}\nfn beta() {}")]);
        let retrieval = retrieve(&facts, &ranking, "zzzznonexistentterm", 5);
        assert!(retrieval.results.is_empty());
        assert_eq!(retrieval.total_matched, 0);
        assert_eq!(retrieval.confidence, Confidence::Low);
    }

    #[test]
    fn confidence_reports_separation_and_a_flat_ranking_reads_low() {
        let flat = [
            Scored {
                node: 0,
                score: 1.0,
            },
            Scored {
                node: 1,
                score: 1.0,
            },
            Scored {
                node: 2,
                score: 1.0,
            },
        ];
        let (confidence, margin) = separation(&flat);
        assert_eq!(confidence, Confidence::Low);
        assert_eq!(margin, 0);

        let separated = [
            Scored {
                node: 0,
                score: 1.0,
            },
            Scored {
                node: 1,
                score: 0.5,
            },
            Scored {
                node: 2,
                score: 0.4,
            },
        ];
        let (confidence, margin) = separation(&separated);
        assert_eq!(confidence, Confidence::High);
        assert_eq!(margin, 50);
    }

    #[test]
    fn a_single_result_is_never_reported_as_high_confidence() {
        let (confidence, margin) = separation(&[Scored {
            node: 0,
            score: 9.0,
        }]);
        assert_eq!(confidence, Confidence::Low);
        assert_eq!(margin, 0);
    }

    #[test]
    fn retrieval_is_deterministic_across_repeated_runs() {
        let files = [
            ("src/retrieve.rs", include_str!("retrieve.rs")),
            ("src/rank.rs", include_str!("rank.rs")),
            ("src/resolve.rs", include_str!("resolve.rs")),
        ];
        let run = || {
            let (facts, ranking) = corpus(&files);
            let retrieval = retrieve(&facts, &ranking, "rank the graph deterministically", 20);
            retrieval
                .results
                .iter()
                .map(|scored| (scored.node, scored.score.to_bits()))
                .collect::<Vec<_>>()
        };
        let first = run();
        for _ in 0..3 {
            assert_eq!(first, run());
        }
    }

    #[test_case("renew the mapping", &[] ; "plain words that contain short names")]
    #[test_case("why does `build_csr` drop self loops", &["build_csr"] ; "a backticked name")]
    #[test_case("why does build_csr drop self loops", &["build_csr"] ; "a snake case word")]
    #[test_case("where is parseHeader called", &["parseHeader"] ; "a camel case word")]
    #[test_case("what does resolve() return, and Graph::call_sites?", &["resolve", "call_sites"] ; "a call and a path")]
    #[test_case("`new` and `new`", &["new"] ; "a repeated name once")]
    fn a_task_names_only_identifiers_it_spells_as_code(task: &str, expected: &[&str]) {
        assert_eq!(named_identifiers(task), expected);
    }

    fn scored(nodes: &[NodeId]) -> Vec<Scored> {
        let mut score = 1.0;
        nodes
            .iter()
            .map(|&node| {
                score /= 2.0;
                Scored { node, score }
            })
            .collect()
    }

    fn defined(facts: &Facts, name: &str) -> NodeId {
        facts
            .definitions
            .iter()
            .find(|definition| definition.name == name)
            .expect("defined")
            .node
    }

    #[test]
    fn a_symbol_named_for_the_task_outranks_one_only_in_a_named_file() {
        let (facts, ranking) = corpus(&[
            (
                "src/editor/selection.rs",
                "pub struct Span;\nimpl Span { pub fn new() -> Self { Span } }\n",
            ),
            ("src/view.rs", "pub fn clear() {}\n"),
        ]);
        let retrieval = retrieve(&facts, &ranking, "clear the editor selection", 5);
        let ordered = names(&facts, &retrieval);
        let position = |name: &str| ordered.iter().position(|found| found == name);
        let named = position("clear").expect("the named symbol matches");
        assert!(
            position("new").is_none_or(|path_only| named < path_only),
            "a name match must lead a path-only match, got {ordered:?}"
        );
    }

    #[test]
    fn a_named_identifier_is_lifted_directly_below_the_head() {
        let (facts, _) = corpus(&[(
            "src/a.rs",
            "fn drop_self_loops() {}\nfn self_loops() {}\nfn loops() {}\nfn build_csr() {}",
        )]);
        let order = ["drop_self_loops", "self_loops", "loops", "build_csr"]
            .map(|name| defined(&facts, name));
        let mut fused = scored(&order);
        lift_named(&facts, "why does build_csr drop self loops", &mut fused);
        let lifted: Vec<_> = fused.iter().map(|scored| scored.node).collect();
        assert_eq!(lifted, [order[0], order[3], order[1], order[2]]);
        assert!(fused.windows(2).all(|pair| pair[0].score >= pair[1].score));
    }

    #[test]
    fn a_lifted_head_stays_the_head() {
        let (facts, _) = corpus(&[("src/a.rs", "fn build_csr() {}\nfn loops() {}")]);
        let order = ["build_csr", "loops"].map(|name| defined(&facts, name));
        let mut fused = scored(&order);
        lift_named(&facts, "`build_csr` loops", &mut fused);
        assert_eq!(
            fused.iter().map(|scored| scored.node).collect::<Vec<_>>(),
            order
        );
    }

    #[test]
    fn a_name_defined_in_too_many_files_is_not_lifted() {
        let files: Vec<(String, &str)> = (0..=LIFT_MAX_DEFINING_FILES)
            .map(|index| (format!("src/m{index}.rs"), "fn build_csr() {}"))
            .chain(std::iter::once((
                "src/z.rs".to_owned(),
                "fn loops() {}\nfn csr_loops() {}",
            )))
            .collect();
        let borrowed: Vec<(&str, &str)> = files
            .iter()
            .map(|(path, source)| (path.as_str(), *source))
            .collect();
        let (facts, _) = corpus(&borrowed);
        let order = [
            defined(&facts, "loops"),
            defined(&facts, "csr_loops"),
            defined(&facts, "build_csr"),
        ];
        let mut fused = scored(&order);
        lift_named(&facts, "build_csr loops", &mut fused);
        assert_eq!(
            fused.iter().map(|scored| scored.node).collect::<Vec<_>>(),
            order
        );
    }

    #[test_case("splits", "split" ; "a plural")]
    #[test_case("entries", "entry" ; "an ies plural")]
    #[test_case("classes", "class" ; "an es plural")]
    #[test_case("resolved", "resolve" ; "a participle on e")]
    #[test_case("flagged", "flag" ; "a doubled consonant before ed")]
    #[test_case("caching", "cache" ; "a gerund on e")]
    #[test_case("running", "run" ; "a doubled consonant before ing")]
    fn a_suffixed_term_also_matches_its_stem(term: &str, stem: &str) {
        assert!(stem_variants(term).iter().any(|variant| variant == stem));
    }

    #[test_case("class" ; "a double s")]
    #[test_case("bus" ; "too short")]
    #[test_case("größes" ; "not ascii")]
    fn a_term_without_a_suffix_rule_has_no_variants(term: &str) {
        assert!(stem_variants(term).is_empty());
    }

    #[test_case("where do we invalidate the cache", &["invalidate", "cache"] ; "stopwords drop")]
    #[test_case("the", &["the"] ; "a task of only stopwords keeps them")]
    fn a_query_keeps_its_content_words(task: &str, expected: &[&str]) {
        let firsts: Vec<String> = query_terms(task)
            .into_iter()
            .map(|spellings| spellings[0].clone())
            .collect();
        assert_eq!(firsts, expected);
    }

    #[test]
    fn an_issue_form_is_stripped_from_a_long_task() {
        let task = format!(
            "Crash when parsing nested headers\n<!-- {} -->\n- [x] I searched existing issues\n\
             The parser panics on a nested header.",
            "Please describe the problem in detail. ".repeat(6)
        );
        assert_eq!(
            strip_template(&task),
            "Crash when parsing nested headers\n\n\
             The parser panics on a nested header."
        );
    }

    #[test_case("- [x] fix the parser" ; "a short task")]
    #[test_case("<!-- unterminated comment that runs on and on and on and on and on and on and on and on and on and on and on and on and on and on and on and on and on and on and on and on and on and on and on and on and on and on and on and on" ; "an unterminated comment")]
    fn a_task_without_a_form_to_strip_passes_through(task: &str) {
        assert!(matches!(strip_template(task), Cow::Borrowed(kept) if kept == task));
    }

    #[test]
    fn a_plural_in_the_task_finds_the_singular_name() {
        let (facts, ranking) = corpus(&[(
            "src/chunks.rs",
            "fn split_chunk() {}\nfn render_page() {}\nfn parse_header() {}",
        )]);
        let retrieval = retrieve(&facts, &ranking, "why do the splits fail", 5);
        assert_eq!(
            names(&facts, &retrieval).first().map(String::as_str),
            Some("split_chunk")
        );
    }

    #[test_case("src/main.rs:10:5", Some(("src/main.rs", 10)) ; "a rust panic location")]
    #[test_case("(lib/a.js:3:14)", Some(("lib/a.js", 3)) ; "a quoted v8 location")]
    #[test_case("crates/gpui/src/scene.rs:1359,", Some(("crates/gpui/src/scene.rs", 1359)) ; "trailing punctuation")]
    #[test_case(r"C:\proj\pkg\mod.py:12", Some((r"C:\proj\pkg\mod.py", 12)) ; "a windows drive")]
    #[test_case("src/main.rs:0", None ; "line zero")]
    #[test_case("note:", None ; "no line")]
    fn a_word_reads_as_a_location_only_when_it_ends_in_a_line(
        word: &str,
        expected: Option<(&str, usize)>,
    ) {
        assert_eq!(location(word), expected);
    }

    #[test]
    fn a_python_traceback_reads_innermost_first_and_a_v8_trace_as_written() {
        let task = "Traceback (most recent call last):\n  \
                    File \"/venv/site-packages/pkg/cli.py\", line 9, in <module>\n  \
                    File \"/venv/site-packages/pkg/core.py\", line 41, in parse\n\
                    TypeError: boom\n    \
                    at Parser.next (src/parser.js:7:3)\n    \
                    at src/main.js:2:1";
        assert_eq!(
            frames(task),
            [
                Frame {
                    path: "/venv/site-packages/pkg/core.py",
                    line: 41,
                    function: Some("parse"),
                },
                Frame {
                    path: "/venv/site-packages/pkg/cli.py",
                    line: 9,
                    function: None,
                },
                Frame {
                    path: "src/parser.js",
                    line: 7,
                    function: Some("next"),
                },
                Frame {
                    path: "src/main.js",
                    line: 2,
                    function: None,
                },
            ]
        );
    }

    #[test_case("/venv/lib/site-packages/pkg/io/reader.py", Some("src/pkg/io/reader.py") ; "an installed copy")]
    #[test_case(r"C:\venv\Lib\pkg\io\reader.py", Some("src/pkg/io/reader.py") ; "a windows path")]
    #[test_case("reader.py", None ; "a bare file name")]
    #[test_case("/home/me/other/util.py", None ; "a tie between two files")]
    #[test_case("/home/me/script/pkg/missing.py", None ; "a file outside the tree")]
    fn a_quoted_path_names_the_file_sharing_its_tail(path: &str, expected: Option<&str>) {
        let (facts, _) = corpus(&[
            ("src/pkg/io/reader.py", "def read():\n    pass\n"),
            ("src/pkg/reader.py", "def read():\n    pass\n"),
            ("a/other/util.py", "def helper():\n    pass\n"),
            ("b/other/util.py", "def helper():\n    pass\n"),
        ]);
        let named = frame_file(&facts, &files_by_name(&facts), path)
            .and_then(|file| facts.file(file))
            .map(|file| file.path.as_str());
        assert_eq!(named, expected);
    }

    const TRACED_SOURCE: &str = "class Reader:\n    def read(self):\n        return self.decode()\n\n    \
                                 def decode(self):\n        raise ValueError()\n\n\
                                 def unrelated_reader_helper():\n    pass\n";

    #[test_case(5, Some("decode"), "decode" ; "the named function")]
    #[test_case(90, Some("decode"), "decode" ; "the named function despite a drifted line")]
    #[test_case(6, None, "decode" ; "the innermost definition spanning the line")]
    #[test_case(1, None, "Reader" ; "the class at its own line")]
    fn a_frame_points_into_the_definition_it_names(
        line: usize,
        function: Option<&str>,
        expected: &str,
    ) {
        let (facts, _) = corpus(&[("pkg/reader.py", TRACED_SOURCE)]);
        let frame = Frame {
            path: "pkg/reader.py",
            line,
            function,
        };
        let node = frame_definition(&facts, 0, &frame).expect("a definition");
        assert_eq!(
            facts
                .definition(node)
                .map(|definition| definition.name.as_str()),
            Some(expected)
        );
    }

    #[test_case(&["write_value", "Reader"], &["write_value", "decode", "read", "Reader"] ; "frames that never matched enter below the head")]
    #[test_case(&["decode", "write_value"], &["decode", "read", "write_value"] ; "a frame at the head stays the head")]
    #[test_case(&[], &["decode", "read"] ; "an empty list takes the frames")]
    fn quoted_locations_are_lifted_below_the_head_innermost_first(
        before: &[&str],
        expected: &[&str],
    ) {
        let (facts, _) = corpus(&[
            ("pkg/codec.py", TRACED_SOURCE),
            ("pkg/writer.py", "def write_value():\n    pass\n"),
        ]);
        let order: Vec<NodeId> = before.iter().map(|name| defined(&facts, name)).collect();
        let mut fused = scored(&order);
        lift_frames(
            &facts,
            "fails here\n  at /srv/app/pkg/codec.py:6:9\n  at /srv/app/pkg/codec.py:3:5",
            &mut fused,
        );
        let lifted: Vec<&str> = fused
            .iter()
            .filter_map(|scored| facts.definition(scored.node))
            .map(|definition| definition.name.as_str())
            .collect();
        assert_eq!(lifted, expected);
        assert!(fused.windows(2).all(|pair| pair[0].score >= pair[1].score));
    }

    #[test]
    fn results_respect_the_limit() {
        let (facts, ranking) = corpus(&[(
            "src/a.rs",
            "fn handler_one() {}\nfn handler_two() {}\nfn handler_three() {}\nfn handler_four() {}",
        )]);
        let retrieval = retrieve(&facts, &ranking, "handler", 2);
        assert_eq!(retrieval.results.len(), 2);
        assert_eq!(retrieval.total_matched, 4, "total is the pre-limit count");
    }
}
