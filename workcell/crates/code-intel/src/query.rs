//! The queries, as pure functions over a [`FileView`] or a [`Snapshot`].
//!
//! Per-file queries read one view and need no snapshot, so a hub can answer them on every
//! keystroke. Cross-file queries read a snapshot, whose file texts are the ones its byte offsets
//! came from, so a position is always converted against the text the facts describe.

use std::collections::{HashMap, HashSet};

use workcell_source_code_graph::{
    ByteSpan, Definition, FileId, Language, NodeId, ReferenceKind, Resolution, ResolutionTier,
    SyntaxErrorKind, subtokens,
};

use crate::{
    model::{
        Call, CallDirection, CallHierarchy, CompletionItem, CompletionList, CompletionSource,
        Diagnostic, DiagnosticReport, DocumentSymbol, Exactness, Highlight, HighlightKind, Hover,
        HoverSymbol, Location, ProviderId, Severity, Symbol, SymbolKind,
    },
    position::{Position, PositionEncoding},
    snapshot::{FileView, Snapshot},
    view::View,
};

const SYNTAX_SOURCE: &str = "syntax";
const MISSING_CODE: &str = "missing";
const ERROR_CODE: &str = "error";
const GENERIC_SYNTAX_MESSAGE: &str = "syntax error";
const MAX_SNIPPET_CHARS: usize = 40;
const SNIPPET_ELLIPSIS: char = '…';
const MAX_HOVER_SYMBOLS: usize = 8;

/// The file's syntax errors. An `ERROR` range stops at the end of its first line, since one can
/// swallow the rest of a file; a `MISSING` range is empty where the token belongs.
#[must_use]
pub fn diagnostics(view: &FileView, encoding: PositionEncoding) -> DiagnosticReport {
    DiagnosticReport {
        path: view.path.to_string(),
        items: located_diagnostics(view, encoding)
            .into_iter()
            .map(|(_, diagnostic)| diagnostic)
            .collect(),
        truncated: view.facts.syntax_errors_truncated,
    }
}

/// The file's definitions, each nested inside the one whose span contains it, and a member with no
/// container in its span under its owning type when the file defines one.
#[must_use]
pub fn document_symbols(view: &FileView, encoding: PositionEncoding) -> Vec<DocumentSymbol> {
    let mut definitions: Vec<_> = view.facts.definitions.iter().collect();
    definitions.sort_by_key(|definition| {
        (
            definition.span.start,
            std::cmp::Reverse(definition.span.end),
        )
    });

    let mut roots: Vec<Outline<'_>> = Vec::new();
    let mut stack: Vec<Outline<'_>> = Vec::new();
    for definition in definitions {
        while stack
            .last()
            .is_some_and(|open| !open.span.contains(definition.span))
        {
            close_innermost(&mut stack, &mut roots);
        }
        stack.push(Outline {
            span: definition.span,
            owner: definition.owner.as_deref(),
            symbol: DocumentSymbol {
                name: definition.name.clone(),
                kind: definition.kind.into(),
                detail: definition.signature.clone(),
                range: view.line_index.range(definition.span, encoding),
                selection_range: view.line_index.range(definition.name_span, encoding),
                children: Vec::new(),
                exactness: Exactness::Exact,
                provider: ProviderId::GRAPH,
            },
        });
    }
    while !stack.is_empty() {
        close_innermost(&mut stack, &mut roots);
    }

    let (members, mut nested): (Vec<_>, Vec<_>) = roots
        .into_iter()
        .partition(|root| root.owner.is_some_and(|owner| owner != root.symbol.name));
    for member in members {
        let container = nested.iter().position(|root| {
            Some(root.symbol.name.as_str()) == member.owner
                && matches!(root.symbol.kind, SymbolKind::Class | SymbolKind::Interface)
        });
        match container {
            Some(index) => nested[index].symbol.children.push(member.symbol),
            None => nested.push(member),
        }
    }
    nested.sort_by_key(|root| root.span.start);
    nested
        .into_iter()
        .map(|root| {
            let mut symbol = root.symbol;
            symbol
                .children
                .sort_by_key(|child| child.selection_range.start);
            symbol
        })
        .collect()
}

/// A definition while the outline is being nested.
struct Outline<'a> {
    span: ByteSpan,
    owner: Option<&'a str>,
    symbol: DocumentSymbol,
}

fn close_innermost<'a>(stack: &mut Vec<Outline<'a>>, roots: &mut Vec<Outline<'a>>) {
    if let Some(closed) = stack.pop() {
        match stack.last_mut() {
            Some(parent) => parent.symbol.children.push(closed.symbol),
            None => roots.push(closed),
        }
    }
}

/// Every definition and use of the name at `position` in this file, matched by spelling.
#[must_use]
pub fn highlights(
    view: &FileView,
    position: Position,
    encoding: PositionEncoding,
) -> Vec<Highlight> {
    let offset = view.line_index.offset(position, encoding);
    let facts = &view.facts;
    let Some((name, _)) = name_at(view, offset) else {
        return Vec::new();
    };

    let mut spans: Vec<(ByteSpan, HighlightKind)> = facts
        .definitions
        .iter()
        .filter(|definition| definition.name == name)
        .map(|definition| (definition.name_span, HighlightKind::Definition))
        .chain(
            facts
                .references
                .iter()
                .filter(|reference| reference.name == name)
                .map(|reference| (reference.name_span, HighlightKind::Reference)),
        )
        .collect();
    spans.sort_by_key(|(span, kind)| (span.start, span.end, *kind == HighlightKind::Reference));
    spans.dedup_by_key(|(span, _)| *span);
    spans
        .into_iter()
        .map(|(span, kind)| Highlight {
            range: view.line_index.range(span, encoding),
            kind,
            exactness: Exactness::NameOnly,
            provider: ProviderId::GRAPH,
        })
        .collect()
}

/// The name at `offset` in `file` and the qualifier it is spelled with: a definition's name, else
/// a reference's, else the identifier there.
pub(crate) fn name_at(file: &FileView, offset: usize) -> Option<(&str, Option<&str>)> {
    let facts = &file.facts;
    if let Some(definition) = facts
        .definitions
        .iter()
        .filter(|definition| holds(definition.name_span, offset))
        .min_by_key(|definition| definition.name_span.len())
    {
        return Some((&definition.name, None));
    }
    if let Some(reference) = facts
        .references
        .iter()
        .filter(|reference| holds(reference.name_span, offset))
        .min_by_key(|reference| reference.name_span.len())
    {
        return Some((&reference.name, reference.qualifier.as_deref()));
    }
    word_at(&file.text, offset).map(|span| (&file.text[span.start..span.end], None))
}

/// Names that start with the word before `position`: this file's definitions first, then names
/// this file uses or imports, then definitions elsewhere in `workspace` once a prefix is typed. A
/// prefix match on known names, never a type-aware member list.
#[must_use]
pub fn completion<'a>(
    view: &'a FileView,
    workspace: Option<&'a View>,
    position: Position,
    encoding: PositionEncoding,
    limit: usize,
) -> CompletionList {
    let offset = view.line_index.offset(position, encoding);
    let start = word_start(&view.text, offset);
    let prefix = &view.text[start..offset];
    let typed = ByteSpan { start, end: offset };
    let matches = |name: &str| name.len() > prefix.len() && starts_with_ignoring_case(name, prefix);

    let mut seen: HashSet<&str> = HashSet::new();
    let mut candidates: Vec<Candidate<'_>> = Vec::new();
    let mut offer = |candidate: Candidate<'a>| {
        if matches(candidate.name) && seen.insert(candidate.name) {
            candidates.push(candidate);
        }
    };
    for definition in &view.facts.definitions {
        if definition.name_span.start != typed.start {
            offer(Candidate {
                source: CompletionSource::SameFile,
                name: &definition.name,
                kind: Some(definition.kind.into()),
                detail: definition.signature.as_ref(),
            });
        }
    }
    let mentioned = view
        .facts
        .references
        .iter()
        .filter(|reference| reference.name_span.start != typed.start)
        .map(|reference| reference.name.as_str())
        .chain(view.facts.mentions.iter().map(String::as_str));
    for name in mentioned {
        offer(Candidate {
            source: CompletionSource::Mentioned,
            name,
            kind: None,
            detail: None,
        });
    }
    if let Some(workspace) = workspace.filter(|_| !prefix.is_empty()) {
        let elsewhere = |path: &str, language: Language| {
            *path != *view.path && language.compatible_with(view.language)
        };
        let facts = workspace.disk().facts();
        let on_disk = facts.files.iter().filter(|file| {
            elsewhere(&file.path, file.language) && workspace.overlay(&file.path).is_none()
        });
        for file in on_disk {
            for definition in facts.definitions_in(file.id) {
                offer(Candidate {
                    source: CompletionSource::Workspace,
                    name: &definition.name,
                    kind: Some(definition.kind.into()),
                    detail: definition.signature.as_ref(),
                });
            }
        }
        let overlays = workspace
            .overlays()
            .iter()
            .filter(|overlay| elsewhere(&overlay.path, overlay.language));
        for overlay in overlays {
            for definition in &overlay.facts.definitions {
                offer(Candidate {
                    source: CompletionSource::Workspace,
                    name: &definition.name,
                    kind: Some(definition.kind.into()),
                    detail: definition.signature.as_ref(),
                });
            }
        }
    }

    candidates.sort_unstable_by_key(|candidate| {
        (
            candidate.source,
            !candidate.name.starts_with(prefix),
            candidate.name,
        )
    });
    let incomplete = candidates.len() > limit;
    let items = candidates
        .into_iter()
        .take(limit)
        .map(|candidate| CompletionItem {
            label: candidate.name.to_owned(),
            kind: candidate.kind,
            detail: candidate.detail.cloned(),
            source: candidate.source,
            exactness: Exactness::NameOnly,
            provider: ProviderId::GRAPH,
        })
        .collect();
    CompletionList {
        range: view.line_index.range(typed, encoding),
        items,
        incomplete,
    }
}

/// A name completion may offer, before ordering and the limit.
struct Candidate<'a> {
    source: CompletionSource,
    name: &'a str,
    kind: Option<SymbolKind>,
    detail: Option<&'a String>,
}

/// Definitions whose names match `query`: exact, prefix, substring, subtokens in order, then any
/// subsequence, each tier ordered by name, then path and position.
#[must_use]
pub fn workspace_symbols(
    workspace: &View,
    query: &str,
    limit: usize,
    encoding: PositionEncoding,
) -> Vec<Symbol> {
    let query = query.trim().to_lowercase();
    let query_tokens = subtokens(&query);
    let compact: String = query_tokens.concat();
    let disk = workspace.disk().as_ref();
    let overlaid = (!workspace.overlays().is_empty()).then(|| workspace.overlaid());
    let on_disk = disk
        .facts()
        .definitions
        .iter()
        .filter(|definition| workspace.overlay(disk.path(definition.file)).is_none())
        .map(|definition| (disk, definition));
    let in_overlays = overlaid.iter().flat_map(|snapshot| {
        snapshot
            .facts()
            .definitions
            .iter()
            .map(move |definition| (snapshot, definition))
    });

    let mut matched: Vec<(u8, &Snapshot, &Definition)> = on_disk
        .chain(in_overlays)
        .filter_map(|(snapshot, definition)| {
            match_tier(&definition.name, &query, &compact, &query_tokens)
                .map(|tier| (tier, snapshot, definition))
        })
        .collect();
    matched.sort_by(
        |(left_tier, left_in, left), (right_tier, right_in, right)| {
            left_tier
                .cmp(right_tier)
                .then_with(|| left.name.cmp(&right.name))
                .then_with(|| left_in.path(left.file).cmp(right_in.path(right.file)))
                .then_with(|| left.span.start.cmp(&right.span.start))
        },
    );
    matched
        .into_iter()
        .take(limit)
        .map(|(_, snapshot, definition)| symbol(snapshot, definition, Exactness::Exact, encoding))
        .collect()
}

/// Where the name at `position` is defined.
#[must_use]
pub fn definition(
    snapshot: &Snapshot,
    path: &str,
    position: Position,
    encoding: PositionEncoding,
) -> Vec<Symbol> {
    let Some(cursor) = Cursor::at(snapshot, path, position, encoding) else {
        return Vec::new();
    };
    cursor
        .targets(snapshot)
        .into_iter()
        .filter_map(|(node, exactness)| {
            Some(symbol(
                snapshot,
                snapshot.facts().definition(node)?,
                exactness,
                encoding,
            ))
        })
        .collect()
}

/// Every use of what the name at `position` names. A reference bound to it carries its binding's
/// exactness; one the resolver could not choose for carries `NameOnly`.
#[must_use]
pub fn references(
    snapshot: &Snapshot,
    path: &str,
    position: Position,
    include_declaration: bool,
    encoding: PositionEncoding,
) -> Vec<Location> {
    let Some(cursor) = Cursor::at(snapshot, path, position, encoding) else {
        return Vec::new();
    };
    let facts = snapshot.facts();
    let mut found: Vec<(FileId, ByteSpan, Exactness)> = Vec::new();
    for (node, target_exactness) in cursor.targets(snapshot) {
        let Some(target) = facts.definition(node) else {
            continue;
        };
        if include_declaration {
            found.push((target.file, target.name_span, target_exactness));
        }
        for reference in snapshot.references_spelling(target) {
            let exactness = match snapshot.resolver().resolve_reference(facts, reference) {
                Resolution::Bound {
                    tier,
                    targets,
                    name_only,
                } if targets.binary_search(&node).is_ok() => {
                    bound_exactness(tier, targets.len(), name_only)
                }
                Resolution::Unresolved
                    if reference.name == target.name
                        && snapshot.compatible(reference.file, target.file) =>
                {
                    Exactness::NameOnly
                }
                _ => continue,
            };
            found.push((reference.file, reference.name_span, exactness));
        }
    }
    found.sort_by_key(|(file, span, exactness)| (*file, span.start, span.end, *exactness));
    found.dedup_by_key(|(file, span, _)| (*file, *span));
    found
        .into_iter()
        .map(|(file, span, exactness)| location(snapshot, file, span, exactness, encoding))
        .collect()
}

/// What the name at `position` is, plus any syntax error under it.
#[must_use]
pub fn hover(
    snapshot: &Snapshot,
    path: &str,
    position: Position,
    encoding: PositionEncoding,
) -> Option<Hover> {
    let (_, view) = snapshot.file(path)?;
    let offset = view.line_index.offset(position, encoding);
    let diagnostics: Vec<Diagnostic> = located_diagnostics(view, encoding)
        .into_iter()
        .filter(|(span, _)| span.start <= offset && offset <= span.end)
        .map(|(_, diagnostic)| diagnostic)
        .collect();
    let cursor = Cursor::at(snapshot, path, position, encoding);
    let symbols: Vec<HoverSymbol> = cursor
        .as_ref()
        .map(|cursor| cursor.targets(snapshot))
        .unwrap_or_default()
        .into_iter()
        .take(MAX_HOVER_SYMBOLS)
        .filter_map(|(node, exactness)| {
            let definition = snapshot.facts().definition(node)?;
            let target = symbol(snapshot, definition, exactness, encoding);
            Some(HoverSymbol {
                name: target.name,
                kind: target.kind,
                signature: definition.signature.clone(),
                documentation: definition.documentation.clone(),
                path: target.path,
                range: target.selection_range,
                exactness,
                provider: ProviderId::GRAPH,
            })
        })
        .collect();
    if symbols.is_empty() && diagnostics.is_empty() {
        return None;
    }
    Some(Hover {
        range: cursor.map(|cursor| view.line_index.range(cursor.span, encoding)),
        symbols,
        diagnostics,
    })
}

/// The callers or callees of the definition at `position`, through calls the resolver bound.
#[must_use]
pub fn call_hierarchy(
    snapshot: &Snapshot,
    path: &str,
    position: Position,
    direction: CallDirection,
    encoding: PositionEncoding,
) -> Option<CallHierarchy> {
    let cursor = Cursor::at(snapshot, path, position, encoding)?;
    let (node, exactness) = cursor.targets(snapshot).into_iter().next()?;
    let facts = snapshot.facts();
    let item = facts.definition(node)?;

    let mut grouped: HashMap<NodeId, (Vec<(FileId, ByteSpan)>, Exactness)> = HashMap::new();
    let mut record = |other: NodeId, file: FileId, span: ByteSpan, exactness: Exactness| {
        let entry = grouped.entry(other).or_insert((Vec::new(), exactness));
        entry.0.push((file, span));
        entry.1 = entry.1.max(exactness);
    };
    match direction {
        CallDirection::Incoming => {
            for reference in snapshot.references_spelling(item) {
                let Some(caller) = reference.enclosing else {
                    continue;
                };
                if reference.kind != ReferenceKind::Call {
                    continue;
                }
                if let Resolution::Bound {
                    tier,
                    targets,
                    name_only,
                } = snapshot.resolver().resolve_reference(facts, reference)
                    && targets.binary_search(&node).is_ok()
                {
                    let exactness = bound_exactness(tier, targets.len(), name_only);
                    record(caller, reference.file, reference.name_span, exactness);
                }
            }
        }
        CallDirection::Outgoing => {
            for reference in &facts.references[facts.reference_range(item.file)] {
                if reference.enclosing != Some(node) || reference.kind != ReferenceKind::Call {
                    continue;
                }
                if let Resolution::Bound {
                    tier,
                    targets,
                    name_only,
                } = snapshot.resolver().resolve_reference(facts, reference)
                {
                    let exactness = bound_exactness(tier, targets.len(), name_only);
                    for target in targets {
                        record(target, reference.file, reference.name_span, exactness);
                    }
                }
            }
        }
    }

    let mut calls: Vec<Call> = grouped
        .into_iter()
        .filter_map(|(other, (mut sites, exactness))| {
            let definition = facts.definition(other)?;
            sites.sort_by_key(|(file, span)| (*file, span.start));
            Some(Call {
                symbol: symbol(snapshot, definition, exactness, encoding),
                sites: sites
                    .into_iter()
                    .map(|(file, span)| location(snapshot, file, span, exactness, encoding).range)
                    .collect(),
                exactness,
                provider: ProviderId::GRAPH,
            })
        })
        .collect();
    calls.sort_by(|left, right| {
        (
            &left.symbol.path,
            left.symbol.range.start,
            &left.symbol.name,
        )
            .cmp(&(
                &right.symbol.path,
                right.symbol.range.start,
                &right.symbol.name,
            ))
    });
    Some(CallHierarchy {
        item: symbol(snapshot, item, exactness, encoding),
        direction,
        calls,
    })
}

/// What sits under a position in a snapshot file.
struct Cursor<'a> {
    file: FileId,
    span: ByteSpan,
    on: On<'a>,
}

enum On<'a> {
    Definition(NodeId),
    Reference(usize),
    Word(&'a str),
}

impl<'a> Cursor<'a> {
    fn at(
        snapshot: &'a Snapshot,
        path: &str,
        position: Position,
        encoding: PositionEncoding,
    ) -> Option<Self> {
        let (file, view) = snapshot.file(path)?;
        let facts = snapshot.facts();
        let offset = view.line_index.offset(position, encoding);
        if let Some(definition) = facts
            .definitions_in(file)
            .iter()
            .filter(|definition| holds(definition.name_span, offset))
            .min_by_key(|definition| definition.name_span.len())
        {
            return Some(Self {
                file,
                span: definition.name_span,
                on: On::Definition(definition.node),
            });
        }
        if let Some(index) = facts.reference_at(file, offset) {
            return Some(Self {
                file,
                span: facts.references[index].name_span,
                on: On::Reference(index),
            });
        }
        let span = word_at(&view.text, offset)?;
        Some(Self {
            file,
            span,
            on: On::Word(&view.text[span.start..span.end]),
        })
    }

    /// The definitions the cursor names, best first.
    fn targets(&self, snapshot: &Snapshot) -> Vec<(NodeId, Exactness)> {
        let facts = snapshot.facts();
        let name = match self.on {
            On::Definition(node) => return vec![(node, Exactness::Exact)],
            On::Reference(index) => {
                let reference = &facts.references[index];
                match snapshot.resolver().resolve_reference(facts, reference) {
                    Resolution::Bound {
                        tier,
                        targets,
                        name_only,
                    } => {
                        let exactness = bound_exactness(tier, targets.len(), name_only);
                        return targets.into_iter().map(|node| (node, exactness)).collect();
                    }
                    Resolution::Declined => return Vec::new(),
                    Resolution::Unresolved => reference.name.as_str(),
                }
            }
            On::Word(word) => word,
        };
        snapshot
            .definitions_named(name)
            .filter(|definition| snapshot.compatible(definition.file, self.file))
            .map(|definition| (definition.node, Exactness::NameOnly))
            .collect()
    }
}

fn bound_exactness(tier: ResolutionTier, candidates: usize, name_only: bool) -> Exactness {
    if name_only {
        Exactness::NameOnly
    } else if tier == ResolutionTier::Precise && candidates == 1 {
        Exactness::Exact
    } else {
        Exactness::Approximate
    }
}

fn symbol(
    snapshot: &Snapshot,
    definition: &Definition,
    exactness: Exactness,
    encoding: PositionEncoding,
) -> Symbol {
    let view = snapshot.view(definition.file);
    let range = |span| {
        view.map(|view| view.line_index.range(span, encoding))
            .unwrap_or_default()
    };
    Symbol {
        name: definition.name.clone(),
        kind: definition.kind.into(),
        container: definition.owner.clone(),
        detail: definition.signature.clone(),
        path: snapshot.path(definition.file).to_owned(),
        range: range(definition.span),
        selection_range: range(definition.name_span),
        exactness,
        provider: ProviderId::GRAPH,
    }
}

fn location(
    snapshot: &Snapshot,
    file: FileId,
    span: ByteSpan,
    exactness: Exactness,
    encoding: PositionEncoding,
) -> Location {
    Location {
        path: snapshot.path(file).to_owned(),
        range: snapshot
            .view(file)
            .map(|view| view.line_index.range(span, encoding))
            .unwrap_or_default(),
        exactness,
        provider: ProviderId::GRAPH,
    }
}

/// Each diagnostic with the byte span hover matches against.
fn located_diagnostics(view: &FileView, encoding: PositionEncoding) -> Vec<(ByteSpan, Diagnostic)> {
    let index = &view.line_index;
    view.facts
        .syntax_errors
        .iter()
        .map(|error| {
            let (span, message, code) = match &error.kind {
                SyntaxErrorKind::Missing { .. } => (
                    ByteSpan {
                        start: error.span.start,
                        end: error.span.start,
                    },
                    error.kind.to_string(),
                    MISSING_CODE,
                ),
                SyntaxErrorKind::Error => {
                    let line_end = index
                        .line_span(index.line_of(error.span.start))
                        .map_or(error.span.end, |line| line.end);
                    let span = ByteSpan {
                        start: error.span.start,
                        end: error.span.end.min(line_end).max(error.span.start),
                    };
                    (span, unexpected(&view.text, span), ERROR_CODE)
                }
            };
            let diagnostic = Diagnostic {
                range: index.range(span, encoding),
                severity: Severity::Error,
                message,
                source: SYNTAX_SOURCE.to_owned(),
                code: code.to_owned(),
                exactness: Exactness::Exact,
                provider: ProviderId::GRAPH,
            };
            (span, diagnostic)
        })
        .collect()
}

fn unexpected(text: &str, span: ByteSpan) -> String {
    let snippet = text.get(span.start..span.end).unwrap_or_default().trim();
    if snippet.is_empty() {
        return GENERIC_SYNTAX_MESSAGE.to_owned();
    }
    let mut shown: String = snippet.chars().take(MAX_SNIPPET_CHARS).collect();
    if shown.len() < snippet.len() {
        shown.push(SNIPPET_ELLIPSIS);
    }
    format!("unexpected `{shown}`")
}

fn match_tier(name: &str, query: &str, compact: &str, query_tokens: &[String]) -> Option<u8> {
    if query.is_empty() {
        return Some(5);
    }
    let lower = name.to_lowercase();
    if lower == query {
        Some(0)
    } else if lower.starts_with(query) {
        Some(1)
    } else if lower.contains(query) {
        Some(2)
    } else if !is_subsequence(compact, &lower) {
        None
    } else if subtokens_in_order(query_tokens, &subtokens(name)) {
        Some(3)
    } else {
        Some(4)
    }
}

/// Whether each query token starts a later name token than the one before it.
fn subtokens_in_order(query_tokens: &[String], name_tokens: &[String]) -> bool {
    let mut remaining = name_tokens.iter();
    query_tokens
        .iter()
        .all(|token| remaining.any(|name_token| name_token.starts_with(token.as_str())))
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut characters = haystack.chars();
    needle
        .chars()
        .all(|wanted| characters.any(|character| character == wanted))
}

fn starts_with_ignoring_case(name: &str, prefix: &str) -> bool {
    if prefix.is_ascii() {
        return name
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix));
    }
    name.to_lowercase().starts_with(&prefix.to_lowercase())
}

/// Whether a name span holds an offset, counting the offset just past it.
const fn holds(span: ByteSpan, offset: usize) -> bool {
    span.start <= offset && offset <= span.end
}

fn is_word_char(character: char) -> bool {
    character.is_alphanumeric() || character == '_' || character == '$'
}

fn word_start(text: &str, offset: usize) -> usize {
    text[..offset]
        .char_indices()
        .rev()
        .take_while(|(_, character)| is_word_char(*character))
        .last()
        .map_or(offset, |(index, _)| index)
}

/// The identifier holding `offset`, or ending at it.
fn word_at(text: &str, offset: usize) -> Option<ByteSpan> {
    let start = word_start(text, offset);
    let end = offset
        + text[offset..]
            .char_indices()
            .find(|(_, character)| !is_word_char(*character))
            .map_or(text.len() - offset, |(index, _)| index);
    (start < end).then_some(ByteSpan { start, end })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use test_case::test_case;
    use workcell_source_code_graph::IngestLimits;

    use super::*;
    use crate::{
        index::Index,
        model::{OverlayOwner, QueryContext},
        position::{LineIndex, Range},
        provider::{Query, Request, Response, answer},
        view::Reach,
    };

    const UTF16: PositionEncoding = PositionEncoding::Utf16;
    const LIB: &str = "src/lib.rs";
    const UTIL: &str = "src/util.rs";
    const LIB_SOURCE: &str = "mod util;\nuse crate::util::helper;\n\npub fn add_one(value: i32) -> i32 {\n    helper(value) + 1\n}\n\npub struct Counter {\n    count: i32,\n}\n\nimpl Counter {\n    pub fn bump(&mut self) {\n        self.count = add_one(self.count);\n    }\n}\n";
    const UTIL_SOURCE: &str = "pub fn helper(value: i32) -> i32 {\n    value\n}\n";
    const GREETER: &str = "src/greeter.ts";
    const GREETER_SOURCE: &str =
        "export class Greeter {\n  greet(name: string): string {\n    return name;\n  }\n}\n";
    const MAIN_TS: &str = "src/main.ts";
    const MAIN_TS_SOURCE: &str =
        "import { Greeter } from \"./greeter\";\nconst greeter = new Greeter();\n";
    const MISSING_SEMICOLON: &str = "missing `;`";

    fn index(files: &[(&str, &str)]) -> Index {
        let mut index = Index::new(IngestLimits::default());
        for (path, text) in files {
            index.upsert_file(path, text);
        }
        index
    }

    fn rust_tree() -> Arc<Snapshot> {
        index(&[(LIB, LIB_SOURCE), (UTIL, UTIL_SOURCE)]).snapshot()
    }

    /// The position of the `occurrence`th `needle` in `text`, `shift` bytes into it.
    fn at(text: &str, needle: &str, occurrence: usize, shift: usize) -> Position {
        let offset = text
            .match_indices(needle)
            .nth(occurrence)
            .map(|(offset, _)| offset)
            .unwrap_or_else(|| panic!("{needle} #{occurrence} not in text"));
        LineIndex::new(text).position(offset + shift, UTF16)
    }

    fn definition_in(view: &View, path: &str, position: Position) -> Vec<Symbol> {
        let request = Request {
            context: QueryContext {
                owner: None,
                encoding: UTF16,
            },
            query: Query::Definition {
                path: path.to_owned(),
                position,
            },
        };
        match answer(view, &request) {
            Ok(Response::Definition(found)) => found,
            other => panic!("expected definitions: {other:?}"),
        }
    }

    fn names_and_paths(symbols: &[Symbol]) -> Vec<(&str, &str)> {
        symbols
            .iter()
            .map(|symbol| (symbol.name.as_str(), symbol.path.as_str()))
            .collect()
    }

    #[test_case(LIB_SOURCE, "helper(value)", 0 ; "call_site")]
    #[test_case(LIB_SOURCE, "helper;", 0 ; "import")]
    fn definition_crosses_files(text: &str, needle: &str, occurrence: usize) {
        let snapshot = rust_tree();
        let found = definition(&snapshot, LIB, at(text, needle, occurrence, 2), UTF16);
        assert_eq!(names_and_paths(&found), [("helper", UTIL)]);
        assert_ne!(found[0].exactness, Exactness::NameOnly);
        assert_eq!(
            found[0].selection_range,
            Range {
                start: Position::new(0, 7),
                end: Position::new(0, 13),
            }
        );
    }

    #[test]
    fn definition_on_a_definition_name_is_itself() {
        let snapshot = rust_tree();
        let found = definition(&snapshot, LIB, at(LIB_SOURCE, "add_one(value", 0, 0), UTF16);
        assert_eq!(names_and_paths(&found), [("add_one", LIB)]);
        assert_eq!(found[0].exactness, Exactness::Exact);
    }

    #[test]
    fn definition_crosses_typescript_files() {
        let snapshot = index(&[(GREETER, GREETER_SOURCE), (MAIN_TS, MAIN_TS_SOURCE)]).snapshot();
        let found = definition(
            &snapshot,
            MAIN_TS,
            at(MAIN_TS_SOURCE, "Greeter()", 0, 1),
            UTF16,
        );
        assert_eq!(names_and_paths(&found), [("Greeter", GREETER)]);
    }

    #[test]
    fn unknown_name_falls_back_to_spelling() {
        let source = "fn caller() {\n    let value = helper;\n}\n";
        let snapshot = index(&[(LIB, source), (UTIL, UTIL_SOURCE)]).snapshot();
        let found = definition(&snapshot, LIB, at(source, "helper", 0, 1), UTF16);
        assert_eq!(names_and_paths(&found), [("helper", UTIL)]);
    }

    #[test]
    fn references_cross_files_with_declaration() {
        let snapshot = rust_tree();
        let found = references(
            &snapshot,
            UTIL,
            at(UTIL_SOURCE, "helper", 0, 0),
            true,
            UTF16,
        );
        let lines: Vec<(&str, u32)> = found
            .iter()
            .map(|location| (location.path.as_str(), location.range.start.line))
            .collect();
        assert_eq!(lines, [(LIB, 1), (LIB, 4), (UTIL, 0)]);

        let without = references(
            &snapshot,
            UTIL,
            at(UTIL_SOURCE, "helper", 0, 0),
            false,
            UTF16,
        );
        assert_eq!(without.len(), 2);
    }

    #[test_case("fn main() {\n    let x = 1\n}\n", MISSING_SEMICOLON, Position::new(1, 13) ; "rust_let")]
    #[test_case("const x = f(1;\n", "missing `)`", Position::new(0, 13) ; "typescript_call")]
    fn missing_tokens_are_zero_width(source: &str, message: &str, position: Position) {
        let path = if message == MISSING_SEMICOLON {
            LIB
        } else {
            MAIN_TS
        };
        let index = index(&[(path, source)]);
        let report = diagnostics(&index.file(path, None).unwrap(), UTF16);
        let missing: Vec<&Diagnostic> = report
            .items
            .iter()
            .filter(|diagnostic| diagnostic.code == MISSING_CODE)
            .collect();
        assert_eq!(missing.len(), 1, "{report:?}");
        assert_eq!(missing[0].message, message);
        assert_eq!(missing[0].source, SYNTAX_SOURCE);
        assert_eq!(
            missing[0].range,
            Range {
                start: position,
                end: position,
            }
        );
    }

    #[test]
    fn error_ranges_stop_at_their_first_line() {
        let source = "fn main() {\n    let = = ;\n}\nfn other() {}\n";
        let index = index(&[(LIB, source)]);
        let report = diagnostics(&index.file(LIB, None).unwrap(), UTF16);
        assert!(!report.items.is_empty());
        for diagnostic in &report.items {
            assert_eq!(diagnostic.range.start.line, diagnostic.range.end.line);
        }
    }

    #[test]
    fn hover_shows_signature_and_syntax_errors() {
        let snapshot = rust_tree();
        let hovered = hover(&snapshot, LIB, at(LIB_SOURCE, "add_one(self", 0, 1), UTF16).unwrap();
        assert_eq!(hovered.symbols.len(), 1);
        let symbol = &hovered.symbols[0];
        assert_eq!(symbol.name, "add_one");
        assert_eq!(
            symbol.signature.as_deref(),
            Some("pub fn add_one(value: i32) -> i32")
        );

        let broken = "fn main() {\n    let x = 1\n}\n";
        let snapshot = index(&[(LIB, broken)]).snapshot();
        let hovered = hover(&snapshot, LIB, Position::new(1, 13), UTF16).unwrap();
        assert_eq!(hovered.diagnostics[0].message, MISSING_SEMICOLON);
    }

    #[test]
    fn document_symbols_nest_members_under_their_type() {
        let index = index(&[(LIB, LIB_SOURCE), (GREETER, GREETER_SOURCE)]);
        let outline = |path| document_symbols(&index.file(path, None).unwrap(), UTF16);
        let shape = |symbols: &[DocumentSymbol]| -> Vec<(String, Vec<String>)> {
            symbols
                .iter()
                .map(|symbol| {
                    let children = symbol.children.iter().map(|child| child.name.clone());
                    (symbol.name.clone(), children.collect())
                })
                .collect()
        };
        let rust = outline(LIB);
        let counter = shape(&rust)
            .into_iter()
            .find(|(name, _)| name == "Counter")
            .unwrap();
        assert!(counter.1.contains(&"bump".to_owned()), "{counter:?}");
        assert_eq!(
            shape(&outline(GREETER)),
            [("Greeter".to_owned(), vec!["greet".to_owned()])]
        );
    }

    #[test]
    fn completion_orders_same_file_then_mentioned_then_workspace() {
        let other = "pub fn alpha_remote() {}\npub fn alpha_used() {}\n";
        let draft = "fn alpha_local() {}\nfn main() {\n    alpha_used();\n    alp\n}\n";
        let mut index = index(&[("src/other.rs", other), (LIB, "")]);
        let owner = OverlayOwner("editor".to_owned());
        index.open(&owner, LIB, draft, 1).unwrap();
        let workspace = index.view(Some(&owner));
        let view = index.file(LIB, Some(&owner)).unwrap();
        let position = at(draft, "alp\n", 0, 3);

        let list = completion(&view, Some(&workspace), position, UTF16, 10);
        let labels: Vec<(&str, CompletionSource)> = list
            .items
            .iter()
            .map(|item| (item.label.as_str(), item.source))
            .collect();
        assert_eq!(
            labels,
            [
                ("alpha_local", CompletionSource::SameFile),
                ("alpha_used", CompletionSource::Mentioned),
                ("alpha_remote", CompletionSource::Workspace),
            ]
        );
        assert_eq!(
            list.range,
            Range {
                start: Position::new(3, 4),
                end: position,
            }
        );
        assert!(!list.incomplete);
        assert!(completion(&view, Some(&workspace), position, UTF16, 1).incomplete);

        let untyped = completion(&view, Some(&workspace), Position::new(3, 4), UTF16, 10);
        assert!(!untyped.items.is_empty());
        assert!(
            untyped
                .items
                .iter()
                .all(|item| item.source != CompletionSource::Workspace)
        );
    }

    #[test]
    fn overlay_definitions_reflect_the_draft_for_its_owner_only() {
        let caller = "fn caller() {\n    drafted();\n}\n";
        let mut index = index(&[("src/caller.rs", caller), (UTIL, UTIL_SOURCE)]);
        let author = OverlayOwner("author".to_owned());
        let reader = OverlayOwner("reader".to_owned());
        index
            .open(&author, UTIL, "\n\npub fn drafted() {}\n", 1)
            .unwrap();
        let position = at(caller, "drafted", 0, 1);

        let mine = definition_in(&index.view(Some(&author)), "src/caller.rs", position);
        assert_eq!(names_and_paths(&mine), [("drafted", UTIL)]);
        assert_eq!(mine[0].selection_range.start, Position::new(2, 7));
        let theirs = definition_in(&index.view(Some(&reader)), "src/caller.rs", position);
        assert!(theirs.is_empty());
    }

    #[test]
    fn a_draft_resolves_names_in_itself_and_on_disk_from_a_focused_snapshot() {
        let draft = "use crate::util::helper;\n\nfn drafted() {}\n\nfn caller() {\n    drafted();\n    helper(1);\n}\n";
        let mut index = index(&[
            (LIB, ""),
            (UTIL, UTIL_SOURCE),
            ("src/unrelated.rs", "pub fn unrelated() {}\n"),
        ]);
        let author = OverlayOwner("author".to_owned());
        index.open(&author, LIB, draft, 1).unwrap();
        let view = index.view(Some(&author));

        let own = definition_in(&view, LIB, at(draft, "drafted()", 1, 1));
        assert_eq!(names_and_paths(&own), [("drafted", LIB)]);
        assert_ne!(own[0].exactness, Exactness::NameOnly);
        let elsewhere = definition_in(&view, LIB, at(draft, "helper(1)", 0, 1));
        assert_eq!(names_and_paths(&elsewhere), [("helper", UTIL)]);

        let offset = LineIndex::new(draft).offset(at(draft, "helper(1)", 0, 1), UTF16);
        let focused = view.focus(LIB, offset, Reach::Definitions).unwrap();
        let paths: Vec<&str> = focused
            .facts()
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect();
        assert_eq!(paths, [LIB, UTIL]);
        assert!(Arc::ptr_eq(view.disk(), &index.snapshot()));
    }

    #[test]
    fn references_from_a_draft_include_its_own_uses_and_the_disks() {
        let draft =
            "pub fn helper(value: i32) -> i32 {\n    value\n}\n\nfn again() {\n    helper(2);\n}\n";
        let mut index = index(&[(LIB, LIB_SOURCE), (UTIL, UTIL_SOURCE)]);
        let author = OverlayOwner("author".to_owned());
        index.open(&author, UTIL, draft, 1).unwrap();
        let request = Request {
            context: QueryContext {
                owner: Some(author.clone()),
                encoding: UTF16,
            },
            query: Query::References {
                path: UTIL.to_owned(),
                position: at(draft, "helper", 0, 0),
                include_declaration: true,
            },
        };
        let Ok(Response::References(found)) = answer(&index.view(Some(&author)), &request) else {
            panic!("expected references");
        };
        let lines: Vec<(&str, u32)> = found
            .iter()
            .map(|location| (location.path.as_str(), location.range.start.line))
            .collect();
        assert_eq!(lines, [(LIB, 1), (LIB, 4), (UTIL, 0), (UTIL, 5)]);
    }

    #[test]
    fn workspace_symbols_read_drafts_over_the_disk() {
        let mut index = index(&[(LIB, LIB_SOURCE), (UTIL, UTIL_SOURCE)]);
        let author = OverlayOwner("author".to_owned());
        index
            .open(&author, UTIL, "pub fn helper_renamed() {}\n", 1)
            .unwrap();
        let found = workspace_symbols(&index.view(Some(&author)), "helper", 10, UTF16);
        assert_eq!(names_and_paths(&found), [("helper_renamed", UTIL)]);
    }

    #[test]
    fn highlights_every_same_name_occurrence() {
        let source = "fn tick() {}\nfn run() {\n    tick();\n    tick();\n}\n";
        let index = index(&[(LIB, source)]);
        let found = highlights(
            &index.file(LIB, None).unwrap(),
            at(source, "tick", 2, 0),
            UTF16,
        );
        let kinds: Vec<(u32, HighlightKind)> = found
            .iter()
            .map(|highlight| (highlight.range.start.line, highlight.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                (0, HighlightKind::Definition),
                (2, HighlightKind::Reference),
                (3, HighlightKind::Reference),
            ]
        );
    }

    #[test_case("add_one", &["add_one"] ; "exact")]
    #[test_case("add", &["add_one"] ; "prefix")]
    #[test_case("one", &["add_one"] ; "substring")]
    #[test_case("ad on", &["add_one"] ; "subtokens")]
    #[test_case("cntr", &["Counter"] ; "subsequence")]
    fn workspace_symbols_match_by_tier(query: &str, expected: &[&str]) {
        let found = workspace_symbols(
            &index(&[(LIB, LIB_SOURCE), (UTIL, UTIL_SOURCE)]).view(None),
            query,
            10,
            UTF16,
        );
        let names: Vec<&str> = found.iter().map(|symbol| symbol.name.as_str()).collect();
        assert_eq!(&names[..expected.len()], expected);
    }

    #[test]
    fn call_hierarchy_follows_bound_calls() {
        let snapshot = rust_tree();
        let position = at(LIB_SOURCE, "add_one(value", 0, 0);
        let incoming =
            call_hierarchy(&snapshot, LIB, position, CallDirection::Incoming, UTF16).unwrap();
        let callers: Vec<&str> = incoming
            .calls
            .iter()
            .map(|call| call.symbol.name.as_str())
            .collect();
        assert_eq!(callers, ["bump"]);
        assert_eq!(incoming.calls[0].sites[0].start.line, 13);

        let outgoing =
            call_hierarchy(&snapshot, LIB, position, CallDirection::Outgoing, UTF16).unwrap();
        assert_eq!(
            names_and_paths(
                &outgoing
                    .calls
                    .into_iter()
                    .map(|call| call.symbol)
                    .collect::<Vec<_>>()
            ),
            [("helper", UTIL)]
        );
    }

    const WEB_MAIN: &str = "web/main.ts";
    const BARREL: &str = "web/lib/index.ts";
    const HELPERS: &str = "web/lib/helpers.ts";
    const HELPERS_SOURCE: &str = "export function helper() {}\n";
    const RENAMING_BARREL: &str = "export { helper as shared } from './helpers';\n";
    const RENAMING_MAIN: &str =
        "import { shared as h } from './lib';\nfunction run() {\n  h();\n}\n";

    #[test_case(None ; "on disk")]
    #[test_case(Some((HELPERS, HELPERS_SOURCE)) ; "with a draft of the definition")]
    #[test_case(Some((BARREL, RENAMING_BARREL)) ; "with a draft of the barrel")]
    #[test_case(Some((WEB_MAIN, RENAMING_MAIN)) ; "with a draft of the caller")]
    fn a_renamed_function_is_found_from_both_ends(draft: Option<(&str, &str)>) {
        let on_disk = |path: &'static str, text: &'static str| match draft {
            Some((drafted, _)) if drafted == path => (path, ""),
            _ => (path, text),
        };
        let mut index = index(&[
            on_disk(HELPERS, HELPERS_SOURCE),
            on_disk(BARREL, RENAMING_BARREL),
            on_disk(WEB_MAIN, RENAMING_MAIN),
            ("web/other.ts", HELPERS_SOURCE),
        ]);
        let owner = OverlayOwner("author".to_owned());
        if let Some((path, text)) = draft {
            index.open(&owner, path, text, 1).unwrap();
        }
        let view = index.view(Some(&owner));
        let call = at(RENAMING_MAIN, "h()", 0, 0);
        let declaration = at(HELPERS_SOURCE, "helper", 0, 0);

        let defined = definition_in(&view, WEB_MAIN, call);
        assert_eq!(names_and_paths(&defined), [("helper", HELPERS)]);
        assert_eq!(defined[0].exactness, Exactness::Exact);

        for (path, position) in [(HELPERS, declaration), (WEB_MAIN, call)] {
            let request = Request {
                context: QueryContext {
                    owner: Some(owner.clone()),
                    encoding: UTF16,
                },
                query: Query::References {
                    path: path.to_owned(),
                    position,
                    include_declaration: false,
                },
            };
            let Ok(Response::References(found)) = answer(&view, &request) else {
                panic!("expected references");
            };
            assert!(
                found
                    .iter()
                    .any(|location| location.path == WEB_MAIN && location.range.start == call),
                "{path}: {found:?}"
            );
        }

        let offset = LineIndex::new(HELPERS_SOURCE).offset(declaration, UTF16);
        let focused = view.focus(HELPERS, offset, Reach::Calls).unwrap();
        let incoming = call_hierarchy(
            &focused,
            HELPERS,
            declaration,
            CallDirection::Incoming,
            UTF16,
        )
        .unwrap();
        let callers: Vec<&str> = incoming
            .calls
            .iter()
            .map(|call| call.symbol.name.as_str())
            .collect();
        assert_eq!(callers, ["run"]);
    }
}
