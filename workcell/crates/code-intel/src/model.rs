//! The result types every provider returns, shaped for a web editor and an agent tool alike.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use workcell_source_languages::SymbolKind as SourceSymbolKind;

use crate::position::{PositionEncoding, Range};

/// How far a result can be trusted.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Exactness {
    /// Read straight from the syntax, or bound through an import or qualifier that names it.
    Exact,
    /// Chosen by a scope ladder (same file, same directory, the only one in the tree), or one of
    /// several candidates.
    Approximate,
    /// Matched by its spelling alone.
    NameOnly,
}

/// Which provider answered.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(transparent)]
pub struct ProviderId(pub Cow<'static, str>);

impl ProviderId {
    /// The built-in syntax graph.
    pub const GRAPH: Self = Self(Cow::Borrowed("graph"));
}

/// Who an overlay belongs to: one web connection, one editor. Opaque to the engine.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(transparent)]
pub struct OverlayOwner(pub String);

/// Whose view a query reads and how it counts columns.
///
/// An owner sees its own overlays over the files on disk; no owner, or another owner, sees disk.
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<OverlayOwner>,
    #[serde(default)]
    pub encoding: PositionEncoding,
}

/// What a symbol is, in the vocabulary editors share.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SymbolKind {
    Section,
    Function,
    Constant,
    Field,
    Module,
    Macro,
    Class,
    Interface,
    Method,
}

impl From<SourceSymbolKind> for SymbolKind {
    fn from(kind: SourceSymbolKind) -> Self {
        match kind {
            SourceSymbolKind::Section => Self::Section,
            SourceSymbolKind::Function => Self::Function,
            SourceSymbolKind::Constant => Self::Constant,
            SourceSymbolKind::Field => Self::Field,
            SourceSymbolKind::Module => Self::Module,
            SourceSymbolKind::Macro => Self::Macro,
            SourceSymbolKind::Class => Self::Class,
            SourceSymbolKind::Interface => Self::Interface,
            SourceSymbolKind::Method => Self::Method,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Severity {
    Error,
    Warning,
    Information,
    Hint,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    pub range: Range,
    pub severity: Severity,
    pub message: String,
    /// Groups diagnostics for merging: `syntax` for the graph's parse errors.
    pub source: String,
    pub code: String,
    pub exactness: Exactness,
    pub provider: ProviderId,
}

/// One file's diagnostics.
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticReport {
    pub path: String,
    pub items: Vec<Diagnostic>,
    /// A per-file ceiling dropped some.
    pub truncated: bool,
}

/// A definition, with its whole extent and its name.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub path: String,
    pub range: Range,
    pub selection_range: Range,
    pub exactness: Exactness,
    pub provider: ProviderId,
}

/// A [`Symbol`] nested by span inside the definition that contains it.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentSymbol {
    pub name: String,
    pub kind: SymbolKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub range: Range,
    pub selection_range: Range,
    pub children: Vec<DocumentSymbol>,
    pub exactness: Exactness,
    pub provider: ProviderId,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Location {
    pub path: String,
    pub range: Range,
    pub exactness: Exactness,
    pub provider: ProviderId,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HoverSymbol {
    pub name: String,
    pub kind: SymbolKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documentation: Option<String>,
    pub path: String,
    pub range: Range,
    pub exactness: Exactness,
    pub provider: ProviderId,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hover {
    /// The word or token the hover is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<Range>,
    pub symbols: Vec<HoverSymbol>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Why a completion was offered, which is also its order.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CompletionSource {
    /// Defined in this file.
    SameFile,
    /// Used or imported in this file.
    Mentioned,
    /// Defined elsewhere in the tree.
    Workspace,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionItem {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<SymbolKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub source: CompletionSource,
    pub exactness: Exactness,
    pub provider: ProviderId,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionList {
    /// The prefix the items replace.
    pub range: Range,
    pub items: Vec<CompletionItem>,
    /// The limit cut the list.
    pub incomplete: bool,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HighlightKind {
    Definition,
    Reference,
    Text,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Highlight {
    pub range: Range,
    pub kind: HighlightKind,
    pub exactness: Exactness,
    pub provider: ProviderId,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CallDirection {
    Incoming,
    Outgoing,
}

/// One caller or callee, with the call sites that tie it to the item.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Call {
    pub symbol: Symbol,
    /// Call sites: in the caller's file for incoming calls, in the item's file for outgoing.
    pub sites: Vec<Range>,
    pub exactness: Exactness,
    pub provider: ProviderId,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallHierarchy {
    pub item: Symbol,
    pub direction: CallDirection,
    pub calls: Vec<Call>,
}
