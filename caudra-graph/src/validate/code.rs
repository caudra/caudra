//! Diagnostic codes, their names and severities, and the diagnostics the validator reports.

use std::fmt;

const MANIFEST: &str = "manifest";

/// Errors always block a write. A warning blocks only when its code is listed in `blocking`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Error,
    Warning,
}

/// What a diagnostic is about. [`Code::name`] is stable: manifests and presets list warning
/// names in `blocking`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Code {
    UnknownKind,
    UnknownType,
    UnknownLinkType,
    UnknownProp,
    UndeclaredProperty,
    EndpointType,
    Evidence,
    Unsourced,
    Unstamped,
    ReceiptReused,
    UnavailablePreset,
    PresetRecordMissing,
    LinkValidity,
    PropClaim,
    UnresolvedConflict,
    InvalidId,
    Namespace,
    Shape,
    DanglingReference,
    WrongKind,
    FutureReference,
    Pin,
    PresetRecordChanged,
    Policy,
    Receipt,
    Batch,
    Cycle,
    Status,
    Time,
    Datatype,
    Support,
    Confidence,
    Lineage,
    Cardinality,
    Selector,
}

impl Code {
    pub const ALL: [Self; 35] = [
        Self::UnknownKind,
        Self::UnknownType,
        Self::UnknownLinkType,
        Self::UnknownProp,
        Self::UndeclaredProperty,
        Self::EndpointType,
        Self::Evidence,
        Self::Unsourced,
        Self::Unstamped,
        Self::ReceiptReused,
        Self::UnavailablePreset,
        Self::PresetRecordMissing,
        Self::LinkValidity,
        Self::PropClaim,
        Self::UnresolvedConflict,
        Self::InvalidId,
        Self::Namespace,
        Self::Shape,
        Self::DanglingReference,
        Self::WrongKind,
        Self::FutureReference,
        Self::Pin,
        Self::PresetRecordChanged,
        Self::Policy,
        Self::Receipt,
        Self::Batch,
        Self::Cycle,
        Self::Status,
        Self::Time,
        Self::Datatype,
        Self::Support,
        Self::Confidence,
        Self::Lineage,
        Self::Cardinality,
        Self::Selector,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::UnknownKind => "unknown-kind",
            Self::UnknownType => "unknown-type",
            Self::UnknownLinkType => "unknown-link-type",
            Self::UnknownProp => "unknown-prop",
            Self::UndeclaredProperty => "undeclared-property",
            Self::EndpointType => "endpoint-type",
            Self::Evidence => "evidence",
            Self::Unsourced => "unsourced",
            Self::Unstamped => "unstamped",
            Self::ReceiptReused => "receipt-reused",
            Self::UnavailablePreset => "unavailable-pin",
            Self::PresetRecordMissing => "preset-record-missing",
            Self::LinkValidity => "link-validity",
            Self::PropClaim => "prop-claim",
            Self::UnresolvedConflict => "conflict",
            Self::InvalidId => "id",
            Self::Namespace => "namespace",
            Self::Shape => "shape",
            Self::DanglingReference => "reference",
            Self::WrongKind => "reference-kind",
            Self::FutureReference => "future-reference",
            Self::Pin => "pin",
            Self::PresetRecordChanged => "preset-record-changed",
            Self::Policy => "policy",
            Self::Receipt => "stamp",
            Self::Batch => "batch",
            Self::Cycle => "cycle",
            Self::Status => "status",
            Self::Time => "time",
            Self::Datatype => "datatype",
            Self::Support => "support",
            Self::Confidence => "confidence",
            Self::Lineage => "lineage",
            Self::Cardinality => "cardinality",
            Self::Selector => "selector",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|code| code.name() == name)
    }

    pub fn severity(self) -> Severity {
        match self {
            Self::UnknownKind
            | Self::UnknownType
            | Self::UnknownLinkType
            | Self::UnknownProp
            | Self::UndeclaredProperty
            | Self::EndpointType
            | Self::Evidence
            | Self::Unsourced
            | Self::Unstamped
            | Self::ReceiptReused
            | Self::UnavailablePreset
            | Self::PresetRecordMissing
            | Self::LinkValidity
            | Self::PropClaim => Severity::Warning,
            Self::UnresolvedConflict
            | Self::InvalidId
            | Self::Namespace
            | Self::Shape
            | Self::DanglingReference
            | Self::WrongKind
            | Self::FutureReference
            | Self::Pin
            | Self::PresetRecordChanged
            | Self::Policy
            | Self::Receipt
            | Self::Batch
            | Self::Cycle
            | Self::Status
            | Self::Time
            | Self::Datatype
            | Self::Support
            | Self::Confidence
            | Self::Lineage
            | Self::Cardinality
            | Self::Selector => Severity::Error,
        }
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// One finding, located by record id (`None` for the manifest) and top-level field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: Code,
    pub severity: Severity,
    pub blocking: bool,
    pub record: Option<String>,
    pub field: String,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let record = self.record.as_deref().unwrap_or(MANIFEST);
        write!(
            f,
            "{record}.{}: {} [{}]",
            self.field, self.message, self.code
        )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn names_are_unique_and_read_back() {
        let names: HashSet<&str> = Code::ALL.iter().map(|code| code.name()).collect();
        assert_eq!(names.len(), Code::ALL.len());
        for code in Code::ALL {
            assert_eq!(Code::from_name(code.name()), Some(code));
        }
    }
}
