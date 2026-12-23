//! Assembles per-file extraction into one fact table.
//!
//! The determinism contract starts here. Output is a sorted ranking, and a sort has no tolerance
//! band, so the same tree must produce the same bytes on every run. Two rules hold up this stage:
//!
//! 1. **Paths are sorted by byte before any id is assigned.** `FileId` is an index into that sorted
//!    list, so it does not depend on directory iteration order, which no filesystem guarantees.
//! 2. **`NodeId` is assigned in `(file, span start, name start)` order** after every file has been
//!    extracted and merged. Collection order never reaches the output, which is what makes it safe
//!    to parse files in any order or concurrently.
//!
//! Neither rule is expensive, and both are invisible until someone runs the same map on two
//! machines and diffs it.

use std::sync::Arc;

use workcell_source_languages::Language;

use crate::{
    cache::FactsCache,
    extract::{ExtractItem, ExtractLimits, FileFacts, extract_batch, worker_threads},
    model::{Definition, Facts, FileId, NodeId, Reference, SkipReason, SkippedFile, SourceFile},
};

/// One file offered to the crawl.
///
/// The caller has already resolved, authorized, and read it. This crate never opens a path.
#[derive(Clone, Debug)]
pub struct SourceInput {
    /// Root-relative, forward-slash separated.
    pub path: String,
    pub source: String,
}

/// One file already extracted, offered to [`ingest_facts`].
#[derive(Clone, Debug)]
pub struct FactsInput {
    /// Root-relative, forward-slash separated.
    pub path: String,
    pub language: Language,
    /// The source's length in bytes.
    pub bytes: usize,
    /// The source's `str::lines` count.
    pub lines: usize,
    pub facts: Arc<FileFacts>,
}

/// Ingest limits. Host-owned; never accepted from model input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IngestLimits {
    pub extract: ExtractLimits,
    /// Most files admitted to one map.
    pub max_files: usize,
    /// Most definitions retained across the whole tree.
    pub max_definitions: usize,
    /// Most references retained across the whole tree.
    pub max_references: usize,
    /// Extraction worker threads. Narrowed by the machine and by the batch.
    ///
    /// Bounded because each worker holds one live parse tree. It is a cost decision only: the
    /// facts, their order, and their ids are identical at any setting.
    pub max_extract_threads: usize,
}

impl Default for IngestLimits {
    fn default() -> Self {
        Self {
            extract: ExtractLimits::default(),
            max_files: 25_000,
            max_definitions: 400_000,
            max_references: 2_000_000,
            max_extract_threads: 16,
        }
    }
}

/// What ingest had to leave out, so the caller can disclose it rather than imply completeness.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct IngestTruncation {
    pub files: bool,
    pub definitions: bool,
    pub references: bool,
}

impl IngestTruncation {
    #[must_use]
    pub const fn any(self) -> bool {
        self.files || self.definitions || self.references
    }
}

/// The result of ingesting a tree.
#[derive(Clone, Debug, Default)]
pub struct Ingested {
    pub facts: Facts,
    pub truncation: IngestTruncation,
}

/// Builds the fact table for a set of already-read sources.
///
/// Inputs may arrive in any order; this sorts them. Duplicated paths are resolved by keeping the
/// first after sorting, so a caller that offers the same path twice cannot mint two file ids.
#[must_use]
pub fn ingest(inputs: Vec<SourceInput>, limits: IngestLimits) -> Ingested {
    ingest_with(inputs, limits, &mut |batch, extract_limits| {
        let threads = worker_threads(limits.max_extract_threads, batch.len());
        extract_batch(batch, extract_limits, threads)
            .into_iter()
            .map(|facts| facts.map(Arc::new))
            .collect()
    })
}

/// [`ingest`], reusing extraction results already retained for unchanged content.
///
/// Identical output to [`ingest`] for identical content. The cache is a cost decision, never a
/// correctness one, and `cache::tests::warm_facts_are_identical_to_cold_facts` is the gate that
/// keeps it that way.
#[must_use]
pub fn ingest_cached(
    inputs: Vec<SourceInput>,
    limits: IngestLimits,
    cache: &mut FactsCache,
) -> Ingested {
    ingest_with(inputs, limits, &mut |batch, extract_limits| {
        cache.facts_batch(batch, extract_limits, limits.max_extract_threads)
    })
}

/// The one ingest body. Cached and uncached runs differ only in this callback, so no stage after
/// extraction can behave differently depending on where the facts came from.
///
/// It receives the whole admitted batch rather than one file at a time, which is what lets an
/// implementation extract in parallel. Position `i` of the result must belong to position `i` of the
/// batch, so the callback cannot reorder anything.
type Extractor<'a> =
    dyn FnMut(&[ExtractItem<'_>], ExtractLimits) -> Vec<Result<Arc<FileFacts>, SkipReason>> + 'a;

fn ingest_with(
    mut inputs: Vec<SourceInput>,
    limits: IngestLimits,
    extractor: &mut Extractor<'_>,
) -> Ingested {
    inputs.sort_by(|left, right| left.path.cmp(&right.path));
    inputs.dedup_by(|left, right| left.path == right.path);

    let mut truncation = IngestTruncation::default();
    if inputs.len() > limits.max_files {
        truncation.files = true;
        inputs.truncate(limits.max_files);
    }

    // Admission is decided before extraction, so which files are skipped and why never depends on
    // how the extraction was scheduled.
    let admitted: Vec<Result<Language, SkipReason>> = inputs
        .iter()
        .map(
            |input| match Language::from_path(std::path::Path::new(&input.path)) {
                None => Err(SkipReason::UnknownLanguage),
                Some(_) if input.source.len() > limits.extract.max_source_bytes => {
                    Err(SkipReason::Oversize)
                }
                Some(language) => Ok(language),
            },
        )
        .collect();
    let batch: Vec<ExtractItem<'_>> = inputs
        .iter()
        .zip(&admitted)
        .filter_map(|(input, language)| {
            language.ok().map(|language| ExtractItem {
                path: &input.path,
                source: &input.source,
                language,
            })
        })
        .collect();
    let mut extracted = extractor(&batch, limits.extract).into_iter();
    debug_assert_eq!(batch.len(), extracted.len());
    drop(batch);

    let files = inputs.into_iter().zip(admitted).map(|(input, language)| {
        let skip = |reason| SkippedFile {
            extension: extension_of(&input.path),
            path: input.path.clone(),
            reason,
        };
        let language = language.map_err(skip)?;
        let facts = extracted
            .next()
            .unwrap_or(Err(SkipReason::ParserFailed))
            .map_err(skip)?;
        Ok(FactsInput {
            bytes: input.source.len(),
            lines: input.source.lines().count(),
            path: input.path,
            language,
            facts,
        })
    });
    assemble(files, limits, truncation)
}

/// Builds the fact table from files already extracted, with no source text.
///
/// Identical output to [`ingest`] over the same files, except that skips are the caller's to
/// record: every input here was admitted and extracted. Inputs may arrive in any order.
#[must_use]
pub fn ingest_facts(mut inputs: Vec<FactsInput>, limits: IngestLimits) -> Ingested {
    inputs.sort_by(|left, right| left.path.cmp(&right.path));
    inputs.dedup_by(|left, right| left.path == right.path);

    let mut truncation = IngestTruncation::default();
    if inputs.len() > limits.max_files {
        truncation.files = true;
        inputs.truncate(limits.max_files);
    }
    assemble(inputs.into_iter().map(Ok), limits, truncation)
}

/// Assigns file and node ids to files in sorted path order. The one assembly body behind
/// [`ingest`], [`ingest_cached`] and [`ingest_facts`].
fn assemble(
    files: impl Iterator<Item = Result<FactsInput, SkippedFile>>,
    limits: IngestLimits,
    mut truncation: IngestTruncation,
) -> Ingested {
    let mut facts = Facts::default();
    // Per-file extraction results, retained only until ids are assigned. The tree itself is already
    // gone: `extract` drops it before returning.
    let mut per_file: Vec<(FileId, Arc<FileFacts>)> = Vec::with_capacity(files.size_hint().0);

    for file in files {
        let input = match file {
            Ok(input) => input,
            Err(skipped) => {
                facts.skipped.push(skipped);
                continue;
            }
        };
        let file_facts = input.facts;
        let id = FileId::try_from(facts.files.len()).unwrap_or(FileId::MAX);
        if file_facts.parse_error {
            facts.files_with_parse_errors += 1;
        }
        truncation.definitions |= file_facts.definitions_truncated;
        truncation.references |= file_facts.references_truncated;
        facts.files.push(SourceFile {
            id,
            path: input.path,
            language: input.language,
            bytes: input.bytes,
            lines: input.lines,
            mentions: file_facts.mentions.clone(),
            links: file_facts.links.clone(),
        });
        per_file.push((id, file_facts));
    }

    // Ids are assigned here, in file order and then span order, never during extraction.
    let mut first_node_of_file: Vec<NodeId> = Vec::with_capacity(per_file.len());
    for (file, file_facts) in &per_file {
        first_node_of_file.push(NodeId::try_from(facts.definitions.len()).unwrap_or(NodeId::MAX));
        for raw in &file_facts.definitions {
            if facts.definitions.len() >= limits.max_definitions {
                truncation.definitions = true;
                break;
            }
            let node = NodeId::try_from(facts.definitions.len()).unwrap_or(NodeId::MAX);
            facts.definitions.push(Definition {
                node,
                file: *file,
                name: raw.name.clone(),
                kind: raw.kind,
                name_span: raw.name_span,
                span: raw.span,
                signature: raw.signature.clone(),
                lines: raw.lines,
                metrics: raw.metrics,
                test_scope: raw.test_scope,
                documentation: raw.documentation.clone(),
                owner: raw.owner.clone(),
            });
        }
    }

    for (index, (file, file_facts)) in per_file.iter().enumerate() {
        let base = first_node_of_file[index];
        let count = facts
            .definitions
            .iter()
            .skip(base as usize)
            .take_while(|definition| definition.file == *file)
            .count();
        for raw in &file_facts.references {
            if facts.references.len() >= limits.max_references {
                truncation.references = true;
                break;
            }
            // A reference whose enclosing definition was dropped by the definition ceiling loses
            // its attribution rather than pointing at an unrelated symbol.
            let enclosing = raw
                .enclosing
                .filter(|&local| local < count)
                .and_then(|local| NodeId::try_from(base as usize + local).ok());
            facts.references.push(Reference {
                file: *file,
                name: raw.name.clone(),
                kind: raw.kind,
                qualifier: raw.qualifier.clone(),
                call_form: raw.call_form,
                receiver: raw.receiver.clone(),
                byte: raw.byte,
                line: raw.line,
                name_span: raw.name_span,
                enclosing,
            });
        }
    }

    Ingested { facts, truncation }
}

fn extension_of(path: &str) -> Option<String> {
    let name = path.rsplit('/').next()?;
    let (_, extension) = name.rsplit_once('.')?;
    if extension.is_empty() || extension.len() > 16 {
        return None;
    }
    Some(extension.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(path: &str, source: &str) -> SourceInput {
        SourceInput {
            path: path.to_owned(),
            source: source.to_owned(),
        }
    }

    #[test]
    fn a_cached_pipeline_is_byte_identical_to_a_cold_one_before_and_after_a_mutation() {
        // The end-to-end half of the warm==cold gate. `cache::tests` proves one file's facts
        // survive a round trip; this proves the assembled table does, including the ids, which are
        // assigned after extraction and are exactly what a stale entry would corrupt silently.
        let before = vec![
            input("src/a.rs", "fn alpha() { beta(); }"),
            input("src/b.rs", "fn beta() { gamma(); }"),
            input("src/c.rs", "fn gamma() {}"),
        ];
        let after = vec![
            input("src/a.rs", "fn alpha() { beta(); }"),
            input("src/b.rs", "fn beta() { gamma(); delta(); }\nfn delta() {}"),
            input("src/c.rs", "fn gamma() {}"),
        ];

        let mut cache = FactsCache::new(crate::cache::CacheLimits::default());
        let warm_before = ingest_cached(before.clone(), IngestLimits::default(), &mut cache);
        let warm_after = ingest_cached(after.clone(), IngestLimits::default(), &mut cache);

        let cold_before = ingest(before, IngestLimits::default());
        let cold_after = ingest(after, IngestLimits::default());

        assert_eq!(
            format!("{:?}", cold_before.facts),
            format!("{:?}", warm_before.facts)
        );
        assert_eq!(
            format!("{:?}", cold_after.facts),
            format!("{:?}", warm_after.facts),
            "a mutated file must not be served from the cache"
        );
        assert_eq!(
            cache.stats().hits,
            2,
            "the two unchanged files must have hit, or this test proves nothing"
        );
    }

    /// The trap ripwire's own architecture notes describe: a change that reads the machine's core
    /// count is invisible in review and passes every test on the machine that makes it. Worker count
    /// is a cost decision here, so this asserts it across the whole range a machine could report.
    #[test]
    fn extraction_is_independent_of_worker_count() {
        // Deliberately uneven: enough files that a static split would assign them differently at
        // each width, and enough definitions per file that ids would visibly shift if a result
        // landed out of position.
        let inputs: Vec<SourceInput> = (0..24)
            .map(|index| {
                let body = (0..=index)
                    .map(|inner| format!("fn f{index}_{inner}() {{ f{index}_0(); }}\n"))
                    .collect::<String>();
                input(&format!("src/m{index:02}.rs"), &body)
            })
            .collect();

        let single = ingest(
            inputs.clone(),
            IngestLimits {
                max_extract_threads: 1,
                ..IngestLimits::default()
            },
        );
        for threads in [2, 3, 7, 16, 64] {
            let parallel = ingest(
                inputs.clone(),
                IngestLimits {
                    max_extract_threads: threads,
                    ..IngestLimits::default()
                },
            );
            assert_eq!(
                format!("{:?}", single.facts),
                format!("{:?}", parallel.facts),
                "{threads} workers produced different facts"
            );
        }

        // And the same through the cache, whose insertion order decides which entries eviction
        // reaches. A cache that inserted in completion order would pass the check above and still
        // retain a different set.
        let mut cache = FactsCache::new(crate::cache::CacheLimits::default());
        let cached = ingest_cached(
            inputs,
            IngestLimits {
                max_extract_threads: 8,
                ..IngestLimits::default()
            },
            &mut cache,
        );
        assert_eq!(format!("{:?}", single.facts), format!("{:?}", cached.facts));
    }

    #[test]
    fn ingesting_extracted_facts_matches_ingesting_their_sources() {
        let sources = vec![
            input("src/b.rs", "fn beta() { alpha(); }\nfn broken( {}"),
            input("src/a.rs", "fn alpha() {}"),
            input("app/main.py", "def main():\n    beta()\n"),
        ];
        let extracted: Vec<FactsInput> = sources
            .iter()
            .map(|source| {
                let language = Language::from_path(std::path::Path::new(&source.path))
                    .expect("known language");
                FactsInput {
                    path: source.path.clone(),
                    language,
                    bytes: source.source.len(),
                    lines: source.source.lines().count(),
                    facts: Arc::new(
                        crate::extract::extract(&source.source, language, ExtractLimits::default())
                            .expect("parses"),
                    ),
                }
            })
            .collect();

        let from_sources = ingest(sources, IngestLimits::default());
        let from_facts = ingest_facts(extracted, IngestLimits::default());

        assert_eq!(
            format!("{:?}", from_sources.facts),
            format!("{:?}", from_facts.facts)
        );
        assert_eq!(from_sources.truncation, from_facts.truncation);
        assert_eq!(from_facts.facts.files_with_parse_errors, 1);
    }

    #[test]
    fn file_ids_follow_sorted_paths_not_input_order() {
        // The rule that makes a map reproducible across machines: no filesystem guarantees
        // directory iteration order, so ids must come from a sort the crawl controls.
        let forward = ingest(
            vec![
                input("a/one.rs", "fn one() {}"),
                input("b/two.rs", "fn two() {}"),
                input("c/three.rs", "fn three() {}"),
            ],
            IngestLimits::default(),
        );
        let shuffled = ingest(
            vec![
                input("c/three.rs", "fn three() {}"),
                input("a/one.rs", "fn one() {}"),
                input("b/two.rs", "fn two() {}"),
            ],
            IngestLimits::default(),
        );
        let paths = |ingested: &Ingested| {
            ingested
                .facts
                .files
                .iter()
                .map(|file| (file.id, file.path.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(paths(&forward), paths(&shuffled));
        assert_eq!(forward.facts.files[0].path, "a/one.rs");
    }

    #[test]
    fn node_ids_are_dense_and_ordered_by_file_then_span() {
        let ingested = ingest(
            vec![
                input("a.rs", "fn first() {}\nfn second() {}"),
                input("b.rs", "fn third() {}"),
            ],
            IngestLimits::default(),
        );
        for (index, definition) in ingested.facts.definitions.iter().enumerate() {
            assert_eq!(definition.node as usize, index);
        }
        let order: Vec<_> = ingested
            .facts
            .definitions
            .iter()
            .map(|definition| (definition.file, definition.span.start))
            .collect();
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(order, sorted);
    }

    #[test]
    fn a_reference_points_at_the_global_id_of_its_enclosing_definition() {
        let ingested = ingest(
            vec![
                input("a.rs", "fn alpha() {}"),
                input("b.rs", "fn beta() { alpha(); }"),
            ],
            IngestLimits::default(),
        );
        let call = ingested
            .facts
            .references
            .iter()
            .find(|reference| reference.name == "alpha")
            .expect("call");
        let enclosing = call.enclosing.expect("attributed");
        let definition = ingested.facts.definition(enclosing).expect("definition");
        assert_eq!(definition.name, "beta");
        assert_eq!(ingested.facts.path_of(enclosing), Some("b.rs"));
    }

    #[test]
    fn an_unknown_extension_is_recorded_as_a_skip_not_dropped() {
        let ingested = ingest(
            vec![
                input("model.ml", "let f x = x"),
                input("keep.rs", "fn keep() {}"),
            ],
            IngestLimits::default(),
        );
        assert_eq!(ingested.facts.files.len(), 1);
        assert_eq!(ingested.facts.skipped.len(), 1);
        assert_eq!(
            ingested.facts.skipped[0].reason,
            SkipReason::UnknownLanguage
        );
        assert_eq!(ingested.facts.skipped[0].extension.as_deref(), Some("ml"));
    }

    #[test]
    fn an_oversize_file_is_skipped_with_its_own_reason() {
        let limits = IngestLimits {
            extract: ExtractLimits {
                max_source_bytes: 8,
                ..ExtractLimits::default()
            },
            ..IngestLimits::default()
        };
        let ingested = ingest(
            vec![input("big.rs", "fn a_long_function_name() {}")],
            limits,
        );
        assert!(ingested.facts.files.is_empty());
        assert_eq!(ingested.facts.skipped[0].reason, SkipReason::Oversize);
    }

    #[test]
    fn duplicate_paths_cannot_mint_two_file_ids() {
        let ingested = ingest(
            vec![input("a.rs", "fn one() {}"), input("a.rs", "fn two() {}")],
            IngestLimits::default(),
        );
        assert_eq!(ingested.facts.files.len(), 1);
    }

    #[test]
    fn exceeding_the_file_ceiling_truncates_and_says_so() {
        let limits = IngestLimits {
            max_files: 1,
            ..IngestLimits::default()
        };
        let ingested = ingest(
            vec![input("a.rs", "fn a() {}"), input("b.rs", "fn b() {}")],
            limits,
        );
        assert!(ingested.truncation.files);
        assert_eq!(ingested.facts.files.len(), 1);
    }

    #[test]
    fn ingest_is_byte_identical_across_repeated_runs() {
        let inputs = || {
            vec![
                input("src/lib.rs", include_str!("lib.rs")),
                input("src/model.rs", include_str!("model.rs")),
                input("src/ingest.rs", include_str!("ingest.rs")),
            ]
        };
        let first = ingest(inputs(), IngestLimits::default());
        let second = ingest(inputs(), IngestLimits::default());
        let shape = |ingested: &Ingested| {
            format!(
                "{:?}|{:?}",
                ingested
                    .facts
                    .definitions
                    .iter()
                    .map(|definition| (
                        definition.node,
                        definition.file,
                        definition.name.as_str(),
                        definition.kind,
                        definition.span.start,
                    ))
                    .collect::<Vec<_>>(),
                ingested
                    .facts
                    .references
                    .iter()
                    .map(|reference| (
                        reference.file,
                        reference.name.as_str(),
                        reference.byte,
                        reference.enclosing
                    ))
                    .collect::<Vec<_>>()
            )
        };
        assert_eq!(shape(&first), shape(&second));
    }
}
