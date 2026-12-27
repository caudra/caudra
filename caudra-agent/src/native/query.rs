//! What a session's runtime answers a controller's query with. Handles stay on the host: a
//! prefix carries its model's spec and never its provider, and a context snapshot its tool
//! audience as bits.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use caudra_providers::{RequestOptions, ThinkingConfig};
use caudra_storage::sessions::StoredSubagentTaskSpec;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::client::shown_model;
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
use crate::session::query::BoundPrefix;
use crate::session::{BtwPrompt, ModelSlot};
use crate::subagent_history::{DeferredTask, SubagentHistoryRecord, SubagentHistorySnapshot};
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

/// A session's subagent task records by task id, and the tasks whose histories it has not
/// read in. Their revision rides beside them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireSubagentHistory {
    pub records: BTreeMap<String, WireSubagentRecord>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub deferred: BTreeMap<String, DeferredTask>,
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
            deferred: self
                .deferred()
                .iter()
                .map(|(task_id, task)| (task_id.clone(), task.clone()))
                .collect(),
        }
    }
}

impl WireSubagentHistory {
    /// The records as the host read them at `revision`.
    pub fn read(self, revision: u64) -> Result<SubagentHistorySnapshot, NativeError> {
        let records = self
            .records
            .into_iter()
            .map(|(task_id, record)| Ok((task_id, Arc::new(FromWire::from_wire(record)?))))
            .collect::<Result<_, NativeError>>()?;
        Ok(SubagentHistorySnapshot::read(
            revision,
            records,
            self.deferred.into_iter().collect(),
        ))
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
/// the profile it was built from, `edited` while that profile builds another prompt now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireBoundPrefix {
    Task {
        prefix: WirePrefix,
    },
    Main {
        prefix: WirePrefix,
        profile: Option<String>,
        edited: bool,
    },
}

/// The thinking `ThinkingConfig`'s display names, whichever spelling the host's model declared.
fn thinking(setting: &str) -> ThinkingConfig {
    match setting {
        "off" => ThinkingConfig::Off,
        "adaptive" => ThinkingConfig::Adaptive,
        _ => setting.parse().map_or_else(
            |_| ThinkingConfig::Effort(setting.into()),
            ThinkingConfig::Budget,
        ),
    }
}

impl WirePrefix {
    /// The prefix on `shown`'s provider, the front end's own: the host's provider never leaves
    /// it. The cache it was read from stays the host's.
    fn read(self, shown: &ModelSlot) -> RequestPrefix {
        let Self {
            model,
            system,
            tools,
            thinking: setting,
            fast,
            plan,
        } = self;
        RequestPrefix {
            provider: Arc::clone(&shown.provider),
            model: shown_model(&model, shown),
            system,
            tools,
            opts: RequestOptions {
                thinking: thinking(&setting),
                fast,
                cross: None,
                space: None,
                purpose: None,
                output: None,
            },
            cache_key: None,
            plan,
        }
    }
}

impl WireBoundPrefix {
    /// The prefix the host answered at `revision`, on `shown`'s provider. The main prompt's
    /// profile names the host's, which only the host reads, so it carries none.
    pub fn read(self, revision: u64, shown: &ModelSlot) -> BoundPrefix {
        match self {
            Self::Task { prefix } => BoundPrefix::Task(Arc::new(prefix.read(shown))),
            Self::Main { prefix, edited, .. } => {
                let RequestPrefix {
                    provider,
                    model,
                    system,
                    tools,
                    opts,
                    plan,
                    ..
                } = prefix.read(shown);
                BoundPrefix::Main {
                    prompt: Arc::new(BtwPrompt {
                        provider,
                        model,
                        system,
                        tools,
                        opts,
                        profile: None,
                        plan,
                        revision,
                    }),
                    edited,
                }
            }
        }
    }
}

/// The main conversation's prompt, `edited` as the host weighed it.
fn main_prefix(prompt: &BtwPrompt, edited: bool) -> WireBoundPrefix {
    let BtwPrompt {
        provider: _,
        model,
        system,
        tools,
        opts,
        profile,
        plan,
        revision: _,
    } = prompt;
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
        edited,
    }
}

impl Project for BoundPrefix {
    type Wire = WireBoundPrefix;

    fn project(&self) -> WireBoundPrefix {
        match self {
            Self::Task(prefix) => WireBoundPrefix::Task {
                prefix: prefix.project(),
            },
            Self::Main { prompt, edited } => main_prefix(prompt, *edited),
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_providers::Message;
    use test_case::test_case;

    use super::*;

    const REVISION: u64 = 7;
    const READ_TASK: &str = "task-read";
    const DEFERRED_TASK: &str = "task-deferred";
    const SELECTED_VERSION: &str = "call-selected";
    const RETARGETED_MODEL: &str = "anthropic/claude-sonnet-4-6";
    const READ_PROMPT: &str = "Map the session store.";

    #[test_case(None ; "a_task_whose_conversation_selects_no_version")]
    #[test_case(Some(SELECTED_VERSION) ; "a_task_whose_conversation_selects_a_version")]
    fn a_history_with_unread_tasks_reads_back_as_the_host_holds_it(version_id: Option<&str>) {
        let mut spec = StoredSubagentTaskSpec::generic();
        spec.retarget(Some(RETARGETED_MODEL.into()), None);
        let deferred = DeferredTask {
            spec: Some(spec),
            version_id: version_id.map(str::to_owned),
        };
        let held = SubagentHistorySnapshot::read(
            REVISION,
            [(
                READ_TASK.to_owned(),
                Arc::new(SubagentHistoryRecord::new(
                    vec![Message::user(READ_PROMPT.into())],
                    Some(StoredSubagentTaskSpec::generic()),
                )),
            )]
            .into(),
            [(DEFERRED_TASK.to_owned(), deferred.clone())].into(),
        );
        let wire = held.project();

        let sent = serde_json::to_string(&wire).unwrap();
        let read = serde_json::from_str::<WireSubagentHistory>(&sent)
            .unwrap()
            .read(REVISION)
            .unwrap();

        assert_eq!(read.revision(), REVISION);
        assert_eq!(read.deferred().get(DEFERRED_TASK), Some(&deferred));
        assert_eq!(read.project(), wire);
    }

    #[test_case(ThinkingConfig::Off ; "off")]
    #[test_case(ThinkingConfig::Adaptive ; "adaptive")]
    #[test_case(ThinkingConfig::Effort("high".into()) ; "a_level_caudra_ranks")]
    #[test_case(ThinkingConfig::Effort("max-ultra".into()) ; "a_spelling_only_the_model_declares")]
    #[test_case(ThinkingConfig::Budget(8_000) ; "a_budget")]
    fn thinking_reads_back_as_the_host_named_it(config: ThinkingConfig) {
        assert_eq!(thinking(&config.to_string()), config);
    }
}
