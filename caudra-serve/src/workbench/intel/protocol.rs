use caudra_code_intel::{Scope, ScopedReport, Status};
use serde::{Deserialize, Serialize};
use workcell_code_intel::{Capabilities, Coverage, Diagnostic, Exactness, ProviderId, Response};

#[derive(Deserialize)]
#[serde(
    tag = "op",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum Input {
    Open {
        path: String,
        revision: u64,
        text: String,
    },
    Change {
        path: String,
        base_revision: u64,
        revision: u64,
        text: String,
    },
    Close {
        path: String,
    },
    Resync,
}

impl Input {
    /// The document the message is about.
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Open { path, .. } | Self::Change { path, .. } | Self::Close { path } => {
                Some(path)
            }
            Self::Resync => None,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum DiagnosticScope {
    Disk,
    Overlay,
}

impl From<Scope> for DiagnosticScope {
    fn from(scope: Scope) -> Self {
        match scope {
            Scope::Disk => Self::Disk,
            Scope::Overlay(_) => Self::Overlay,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Diagnostics {
    pub path: String,
    pub scope: DiagnosticScope,
    pub items: Vec<Diagnostic>,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
}

impl Diagnostics {
    pub fn new(report: ScopedReport) -> Self {
        Self {
            path: report.report.path,
            scope: report.scope.into(),
            items: report.report.items,
            truncated: report.report.truncated,
            revision: report.revision,
        }
    }
}

#[derive(Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(super) enum Output {
    Ready {
        connection: String,
        epoch: String,
        capabilities: Capabilities,
        status: Status,
    },
    Ack {
        path: String,
        revision: u64,
    },
    Snapshot {
        seq: u64,
        status: Status,
        diagnostics: Vec<Diagnostics>,
    },
    Diagnostics {
        seq: u64,
        #[serde(flatten)]
        report: Diagnostics,
    },
    Status {
        seq: u64,
        status: Status,
    },
    Cleared {
        seq: u64,
        path: String,
        scope: DiagnosticScope,
    },
    Error {
        code: &'static str,
        message: String,
        /// The document whose open, change or close was refused; `None` for the connection.
        #[serde(skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Resync,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::workbench) struct Reply {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epoch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    pub index_generation: u64,
    pub provider: ProviderId,
    pub exactness: Exactness,
    pub coverage: Coverage,
    pub stale: bool,
    pub truncated: bool,
    #[serde(flatten)]
    pub response: Response,
}
