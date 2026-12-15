//! What a session's `computer` calls send `caudra serve` and what it answers, kept here so the
//! agent speaks it without linking the computers' runtime.

use std::collections::BTreeMap;

use caudra_config::computers::ComputerNetwork;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use workcell_shell::RenderedStream;

/// Raised whenever a request or a reply changes shape.
pub const PROTOCOL_VERSION: u32 = 3;
/// Where a terminal posts an [`AgentCall`], with the server's secret, below the prefix of the
/// server's own node.
pub const AGENT_PATH: &str = "/computers/agent";
/// The largest file `write`, `upload` and `download` move.
pub const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
/// The bytes of a file one `read` answers when the call names no `length`.
pub const DEFAULT_READ_BYTES: usize = 256 * 1024;
/// The most one `read` answers: a page of control characters, each escaped to six bytes in JSON,
/// still fits the 8 MiB a `code` call may return.
pub const MAX_READ_BYTES: usize = 1024 * 1024;
/// The most terminal output one `since` answers, its newest bytes.
pub const MAX_SINCE_BYTES: usize = 256 * 1024;
/// The most a `send` types at once, as much as one page's input message holds.
pub const MAX_KEYS_BYTES: usize = 64 * 1024;
/// How long an `exec` runs when the call names no `timeout_sec`, as the shell tool's default.
pub const DEFAULT_EXEC_TIMEOUT_SECS: u64 = 120;
pub const MIN_EXEC_TIMEOUT_SECS: u64 = 1;
pub const MAX_EXEC_TIMEOUT_SECS: u64 = 600;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentCall {
    pub version: u32,
    /// The session whose agent makes the call, which a computer it creates records as its creator.
    #[serde(default)]
    pub session: Option<String>,
    /// The ID of the computer the user approved the call in, which the server refuses the call
    /// for when another computer has since taken its name.
    #[serde(default)]
    pub computer: Option<String>,
    pub request: AgentRequest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentRequest {
    Images,
    List,
    Create {
        name: String,
        image: String,
        #[serde(default)]
        cpus: Option<u32>,
        #[serde(default)]
        memory_mib: Option<u32>,
        #[serde(default)]
        disk_gib: Option<u32>,
        #[serde(default)]
        network: Option<ComputerNetwork>,
    },
    Get {
        name: String,
    },
    Start {
        name: String,
    },
    Stop {
        name: String,
    },
    Remove {
        name: String,
        #[serde(default)]
        stop: bool,
    },
    Exec {
        name: String,
        command: String,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default)]
        timeout_sec: Option<u64>,
    },
    /// `length` bytes of the file from `offset`, as text.
    Read {
        name: String,
        path: String,
        #[serde(default)]
        offset: Option<u64>,
        #[serde(default)]
        length: Option<usize>,
    },
    Write {
        name: String,
        path: String,
        text: String,
    },
    /// `data` is the file's bytes in base64.
    Upload {
        name: String,
        path: String,
        data: String,
    },
    Download {
        name: String,
        path: String,
    },
    /// Opens a terminal in computer `name`, or names `terminal`, one already open there.
    Terminal {
        name: String,
        #[serde(default)]
        terminal: Option<u64>,
    },
    Send {
        terminal: u64,
        keys: String,
    },
    Screen {
        terminal: u64,
    },
    Since {
        terminal: u64,
        #[serde(default)]
        cursor: Option<u64>,
    },
    Resize {
        terminal: u64,
        cols: u16,
        rows: u16,
    },
    Close {
        terminal: u64,
    },
    /// The computer a terminal runs in, and the session that opened it.
    Describe {
        terminal: u64,
    },
}

impl AgentRequest {
    /// The computer the request acts on, `None` for one about all of them or a terminal, which
    /// the server knows the computer of.
    pub fn computer(&self) -> Option<&str> {
        match self {
            Self::Create { name, .. }
            | Self::Get { name }
            | Self::Start { name }
            | Self::Stop { name }
            | Self::Remove { name, .. }
            | Self::Exec { name, .. }
            | Self::Read { name, .. }
            | Self::Write { name, .. }
            | Self::Upload { name, .. }
            | Self::Download { name, .. }
            | Self::Terminal { name, .. } => Some(name),
            Self::Images
            | Self::List
            | Self::Send { .. }
            | Self::Screen { .. }
            | Self::Since { .. }
            | Self::Resize { .. }
            | Self::Close { .. }
            | Self::Describe { .. } => None,
        }
    }

    /// The terminal the request acts on, as the server numbers it.
    pub fn terminal(&self) -> Option<u64> {
        match self {
            Self::Terminal { terminal, .. } => *terminal,
            Self::Send { terminal, .. }
            | Self::Screen { terminal }
            | Self::Since { terminal, .. }
            | Self::Resize { terminal, .. }
            | Self::Close { terminal }
            | Self::Describe { terminal } => Some(*terminal),
            Self::Images
            | Self::List
            | Self::Create { .. }
            | Self::Get { .. }
            | Self::Start { .. }
            | Self::Stop { .. }
            | Self::Remove { .. }
            | Self::Exec { .. }
            | Self::Read { .. }
            | Self::Write { .. }
            | Self::Upload { .. }
            | Self::Download { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentReply {
    Ok(Value),
    Error(String),
}

impl From<AgentReply> for Result<Value, String> {
    fn from(reply: AgentReply) -> Self {
        match reply {
            AgentReply::Ok(value) => Ok(value),
            AgentReply::Error(message) => Err(message),
        }
    }
}

/// What an `exec` answers: each stream rendered as the shell tool renders it, its newest bytes
/// kept, and how the command ended.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExecReply {
    pub stdout: RenderedStream,
    pub stderr: RenderedStream,
    /// The UTF-8 bytes each stream decoded to, kept or not.
    pub stdout_utf8_bytes: u64,
    pub stderr_utf8_bytes: u64,
    /// The decoded chunks the command wrote.
    pub chunks: u64,
    /// `None` when the command was killed for its time or its output.
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub output_limit_exceeded: bool,
    pub duration_ms: u64,
}

/// What `read` answers: the text from `offset` up to `next`, where the next page starts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReadReply {
    pub text: String,
    pub offset: u64,
    pub next: u64,
    pub eof: bool,
}

/// What `describe` answers: the computer as `get` answers it, and the session that opened the
/// terminal, `None` when a person or a call outside a session did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DescribeReply {
    pub computer: Value,
    #[serde(default)]
    pub opener: Option<String>,
}

/// What `since` answers: terminal output from `from` up to `cursor`, as text with escape
/// sequences stripped and progress frames collapsed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SinceReply {
    pub text: String,
    /// Where the next `since` goes on from.
    pub cursor: u64,
    /// Where `text` starts, later than the cursor asked for when the terminal dropped older
    /// output or more came than one answer holds.
    pub from: u64,
    pub exited: bool,
}
