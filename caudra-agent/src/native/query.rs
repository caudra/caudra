//! What a session's runtime answers a controller's query with. Handles stay on the host: a
//! prefix carries its model's spec and never its provider, and a context snapshot its tool
//! audience as bits.

use std::collections::BTreeMap;
use std::path::PathBuf;

use caudra_storage::sessions::StoredSubagentTaskSpec;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::frame::NativeError;
use super::message::WireMessage;
use super::payload::WireSelectedMode;
use super::project::Project;
use super::unproject::FromWire;
use crate::context::{
    ContextBuiltinInventory, ContextBuiltinState, ContextBuiltinTool, ContextInventory,
    ContextMcpInventory, ContextMcpStatus, ContextMcpTool, ContextMemoryFile,
    ContextMemoryInventory, ContextModel, ContextProfile, ContextProfileInventory,
    ContextProfileSource, ContextReadiness, ContextReserve, ContextSkill, ContextSkillInventory,
    ContextSnapshot, ContextUsage, ContextWindow, RequestPrefix,
};
use crate::session::BtwPrompt;
use crate::session::query::BoundPrefix;
use crate::subagent_history::{SubagentHistoryRecord, SubagentHistorySnapshot};
use crate::tools::ToolAudience;
use crate::tools::native::plan::PlanTarget;

impl Project for ToolAudience {
    type Wire = u8;

    fn project(&self) -> u8 {
        self.bits()
    }
}

impl FromWire for ToolAudience {
    fn from_wire(wire: u8) -> Result<Self, NativeError> {
        Ok(Self::from_bits_retain(wire))
    }
}

wire_unit_enum!(WireContextReadiness from ContextReadiness {
    PreparedNextRequest,
    CapturedCurrentRequest,
});

wire_struct!(
    #[derive(PartialEq)]
    WireContextModel from ContextModel {
        spec: String,
        provider_display_name: String,
    }
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireContextReserve {
    Disabled,
    Enabled { tokens: u32 },
}

impl Project for ContextReserve {
    type Wire = WireContextReserve;

    fn project(&self) -> WireContextReserve {
        match *self {
            Self::Disabled => WireContextReserve::Disabled,
            Self::Enabled(tokens) => WireContextReserve::Enabled { tokens },
        }
    }
}

impl FromWire for ContextReserve {
    fn from_wire(wire: WireContextReserve) -> Result<Self, NativeError> {
        Ok(match wire {
            WireContextReserve::Disabled => Self::Disabled,
            WireContextReserve::Enabled { tokens } => Self::Enabled(tokens),
        })
    }
}

wire_struct!(
    #[derive(PartialEq)]
    WireContextWindow from ContextWindow {
        tokens: u32,
        reserve: WireContextReserve,
    }
);

wire_struct!(
    #[derive(PartialEq)]
    WireContextUsage from ContextUsage {
        system_prompt: u32,
        system_tools: u32,
        mcp_tools: u32,
        profiles: u32,
        memory: u32,
        skills: u32,
        messages: u32,
    }
);

wire_unit_enum!(WireContextProfileSource from ContextProfileSource { Builtin, User });

wire_struct!(
    #[derive(PartialEq)]
    WireContextProfile from ContextProfile {
        name: String,
        description: Option<String>,
        source: WireContextProfileSource,
        active: bool,
        available_for_tasks: bool,
        task_unavailable_reason: Option<String>,
    }
);

wire_struct!(
    #[derive(PartialEq)]
    WireContextProfileInventory from ContextProfileInventory {
        profiles: Vec<WireContextProfile>,
        request_tokens: u32,
    }
);

wire_struct!(
    #[derive(PartialEq)]
    WireContextMemoryFile from ContextMemoryFile {
        name: String,
        on_load_tokens: u32,
    }
);

wire_struct!(
    #[derive(PartialEq)]
    WireContextMemoryInventory from ContextMemoryInventory {
        directory: Option<PathBuf>,
        files: Vec<WireContextMemoryFile>,
        unreadable_files: usize,
        definition_tokens: u32,
        prompt_tokens: u32,
        loaded_tokens: u32,
    }
);

wire_struct!(
    #[derive(PartialEq)]
    WireContextSkill from ContextSkill {
        name: String,
        description: String,
        loaded_tokens: u32,
    }
);

wire_struct!(
    #[derive(PartialEq)]
    WireContextSkillInventory from ContextSkillInventory {
        skills: Vec<WireContextSkill>,
        definition_tokens: u32,
        loaded_tokens: u32,
    }
);

wire_unit_enum!(WireContextMcpStatus from ContextMcpStatus { Available, Disabled });

wire_struct!(
    #[derive(PartialEq)]
    WireContextMcpTool from ContextMcpTool {
        qualified_name: String,
        server: String,
        status: WireContextMcpStatus,
        reason: Option<String>,
    }
);

wire_struct!(
    #[derive(PartialEq)]
    WireContextMcpInventory from ContextMcpInventory {
        tools: Vec<WireContextMcpTool>,
        request_tokens: u32,
    }
);

wire_unit_enum!(WireContextBuiltinState from ContextBuiltinState {
    Declared,
    Hosted,
    Disabled,
});

wire_struct!(
    #[derive(PartialEq)]
    WireContextBuiltinTool from ContextBuiltinTool {
        name: String,
        source: String,
        state: WireContextBuiltinState,
        reason: Option<String>,
        module: Option<String>,
        tokens: u32,
        billed_to: Option<String>,
    }
);

wire_struct!(
    #[derive(PartialEq)]
    WireContextBuiltinInventory from ContextBuiltinInventory {
        tools: Vec<WireContextBuiltinTool>,
        unattributed_tokens: u32,
    }
);

wire_struct!(
    #[derive(PartialEq)]
    WireContextInventory from ContextInventory {
        profiles: WireContextProfileInventory,
        memory: WireContextMemoryInventory,
        skills: WireContextSkillInventory,
        builtins: WireContextBuiltinInventory,
        mcp: WireContextMcpInventory,
    }
);

wire_struct!(
    #[derive(PartialEq)]
    WireContextSnapshot from ContextSnapshot {
        readiness: WireContextReadiness,
        mode: WireSelectedMode,
        audience: u8,
        model: WireContextModel,
        window: WireContextWindow,
        usage: WireContextUsage,
        measured: Option<u32>,
        inventory: WireContextInventory,
    }
);

wire_struct!(
    #[derive(PartialEq)]
    WireSubagentRecord from SubagentHistoryRecord {
        messages: Vec<WireMessage>,
        spec: Option<StoredSubagentTaskSpec>,
        version_id: Option<String>,
    }
);

/// A session's subagent task records by task id. Their revision rides beside them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireSubagentHistory {
    pub records: BTreeMap<String, WireSubagentRecord>,
}

impl Project for SubagentHistorySnapshot {
    type Wire = WireSubagentHistory;

    fn project(&self) -> WireSubagentHistory {
        WireSubagentHistory {
            records: self
                .records()
                .iter()
                .map(|(task_id, record)| (task_id.clone(), record.project()))
                .collect(),
        }
    }
}

/// What a request sent ahead of its messages, its route named by the model's spec.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WirePrefix {
    pub model: String,
    pub system: String,
    pub tools: Value,
    pub thinking: String,
    pub fast: bool,
    pub plan: Option<PlanTarget>,
}

impl Project for RequestPrefix {
    type Wire = WirePrefix;

    fn project(&self) -> WirePrefix {
        let Self {
            provider: _,
            model,
            system,
            tools,
            opts,
            cache_key: _,
            plan,
        } = self;
        WirePrefix {
            model: model.spec(),
            system: system.clone(),
            tools: tools.clone(),
            thinking: opts.thinking.to_string(),
            fast: opts.fast,
            plan: plan.clone(),
        }
    }
}

/// The prefix a side question continues: a task's own, or the main conversation's prompt with
/// the profile it was built from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireBoundPrefix {
    Task {
        prefix: WirePrefix,
    },
    Main {
        prefix: WirePrefix,
        profile: Option<String>,
    },
}

impl Project for BtwPrompt {
    type Wire = WireBoundPrefix;

    fn project(&self) -> WireBoundPrefix {
        let Self {
            provider: _,
            model,
            system,
            tools,
            opts,
            profile,
            plan,
            revision: _,
        } = self;
        WireBoundPrefix::Main {
            prefix: WirePrefix {
                model: model.spec(),
                system: system.clone(),
                tools: tools.clone(),
                thinking: opts.thinking.to_string(),
                fast: opts.fast,
                plan: plan.clone(),
            },
            profile: profile.as_ref().map(|profile| profile.name().to_owned()),
        }
    }
}

impl Project for BoundPrefix {
    type Wire = WireBoundPrefix;

    fn project(&self) -> WireBoundPrefix {
        match self {
            Self::Task(prefix) => WireBoundPrefix::Task {
                prefix: prefix.project(),
            },
            Self::Main(prompt) => prompt.project(),
        }
    }
}
