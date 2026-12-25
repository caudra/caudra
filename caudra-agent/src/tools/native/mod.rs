//! Caudra's own first-party tools.
//!
//! Workcell owns the protocol-neutral file, web, shell, and code contracts.
//! Everything here is work only Caudra can do: it reaches into session state,
//! the agent loop, or the terminal, so there is nothing to delegate.
//!
//! These were Lua plugins until this migration. They are native again so their
//! results survive a session reload as structured `ToolOutput` that Rust
//! renders directly, instead of a `BufferSnapshot` that has to be repainted by
//! the Lua thread on every load, click, and theme change.

pub mod batch;
pub mod browser;
pub mod code;
pub mod computer;
pub mod docs;
pub mod drawing;
mod drawing_export;
pub mod graph;
pub mod html_render;
pub mod image_generate;
pub(crate) mod media_diff_call;
pub mod memory;
pub mod pdf;
pub mod peers;
pub mod plan;
pub mod question;
pub(crate) mod report_to_parent;
pub mod secret;
pub mod sheet;
pub mod skill;
pub mod task;
pub mod task_control;
pub mod todo_write;
pub(crate) mod tool_output;
pub mod typst;
pub mod view_image;

use std::path::Path;
use std::sync::Arc;

use serde_json::json;

use super::registry::{RegisteredTool, RegistryError, Tool, ToolEffect, ToolRegistry, ToolSource};
use super::{DescriptionContext, ToolAudience, ToolFilter};
use crate::permissions::canonical_json_sha256;

pub const OWNER: &str = "caudra";

pub fn review_contracts() -> Vec<(String, String)> {
    [
        entry(tool_output::ToolOutputTool, ToolEffect::ReadOnly),
        entry(view_image::ViewImage, ToolEffect::ReadOnly),
    ]
    .into_iter()
    .filter_map(|(tool, source, _)| {
        if let ToolSource::Native { contract, .. } = source {
            Some((contract.to_string(), tool.name().to_owned()))
        } else {
            None
        }
    })
    .collect()
}

/// Registers the native tools with project skills from the session directory.
pub fn register_in(registry: &ToolRegistry, project: &Path) -> Result<(), RegistryError> {
    registry.register_many_audited(entries(skill::SkillTool::in_project(project)))
}

/// [`register_in`] with no project, for a registry that only names the tools.
pub fn register(registry: &ToolRegistry) -> Result<(), RegistryError> {
    registry.register_many_audited(entries(skill::SkillTool::global()))
}

/// The [`code::McpCodeTool`] a session inside a computer calls its MCP servers with.
pub(crate) fn mcp_code() -> RegisteredTool {
    let (tool, source, effect) = entry(code::McpCodeTool, ToolEffect::Orchestrator);
    RegisteredTool {
        tool,
        source,
        effect,
    }
}

fn entries(skill: skill::SkillTool) -> Vec<(Arc<dyn Tool>, ToolSource, ToolEffect)> {
    vec![
        entry(tool_output::ToolOutputTool, ToolEffect::ReadOnly),
        entry(batch::BatchTool, ToolEffect::Orchestrator),
        entry(image_generate::ImageGenerate, ToolEffect::Mutating),
        entry(code::CodeTool, ToolEffect::Orchestrator),
        entry(memory::MemoryTool, ToolEffect::Mutating),
        entry(plan::PlanTool, ToolEffect::Mutating),
        entry(question::QuestionTool, ToolEffect::Isolated),
        entry(secret::RequestSecretTool, ToolEffect::Isolated),
        entry(sheet::SheetTool, ToolEffect::Mutating),
        entry(drawing::DrawingTool, ToolEffect::Mutating),
        entry(typst::TypstTool, ToolEffect::Mutating),
        entry(pdf::PdfTool, ToolEffect::Mutating),
        entry(docs::DocsTool, ToolEffect::Mutating),
        entry(skill, ToolEffect::ReadOnly),
        entry(task::TaskTool, ToolEffect::Orchestrator),
        entry(task_control::TaskControl, ToolEffect::Orchestrator),
        entry(todo_write::TodoWrite, ToolEffect::Isolated),
        entry(view_image::ViewImage, ToolEffect::ReadOnly),
        entry(html_render::HtmlRender, ToolEffect::Isolated),
        entry(browser::BrowserTool, ToolEffect::Mutating),
        entry(computer::ComputerTool, ToolEffect::Mutating),
        entry(graph::GraphTool, ToolEffect::Mutating),
        entry(peers::ListSessions, ToolEffect::ReadOnly),
        entry(peers::SendMessage, ToolEffect::Mutating),
        entry(peers::PublishMessage, ToolEffect::Mutating),
        entry(peers::ReadTopic, ToolEffect::ReadOnly),
        entry(peers::WorkAssignment, ToolEffect::Mutating),
        entry(peers::CommissionTool, peers::COMMISSION_EFFECT),
    ]
}

fn entry(tool: impl Tool, effect: ToolEffect) -> (Arc<dyn Tool>, ToolSource, ToolEffect) {
    let tool: Arc<dyn Tool> = Arc::new(tool);
    let contract = permission_contract(tool.as_ref(), effect);
    let source = ToolSource::Native {
        owner: OWNER.into(),
        contract: contract.into(),
        trusted: true,
    };
    (tool, source, effect)
}

/// Permission memory keys on what a tool can do: its name, effect and input schema. Its
/// description is left out, so rewording it never revokes an approval.
fn permission_contract(tool: &dyn Tool, effect: ToolEffect) -> String {
    canonical_json_sha256(&json!({
        "tool": tool.name(),
        "effect": effect.as_str(),
        "schema": tool.schema(),
    }))
}

/// Neutral context for callers that need a description outside a live turn.
pub fn static_description(tool: &dyn Tool) -> String {
    let filter = ToolFilter::All;
    tool.description(&DescriptionContext {
        filter: &filter,
        audience: ToolAudience::MAIN,
        permissions: None,
        space: None,
    })
    .into_owned()
}

#[cfg(test)]
pub(crate) mod tests {
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    use caudra_config::{ProfileToolDefault, ProfileToolPolicy};
    use caudra_storage::StateDir;
    use caudra_storage::memory_journal::EntryOrigin;
    use caudra_storage::usage_ledger::LedgerPurpose;
    use serde_json::json;
    use tempfile::{Builder, TempDir};
    use test_case::test_case;

    use super::{entries, register, skill, static_description};
    use crate::AgentMode;
    use crate::agent::tool_dispatch::{Emit, run};
    use crate::memory::store::MemoryStore;
    use crate::permissions::PermissionMode;
    use crate::template::Vars;
    use crate::tools::registry::{Tool, ToolEffect, ToolSource};
    use crate::tools::test_support::{stub_ctx, stub_ctx_in};
    use crate::tools::{
        BATCH_TOOL_NAME, DescriptionContext, MEMORY_TOOL_NAME, ToolAudience, ToolFilter,
    };
    use crate::types::{BatchToolStatus, ToolOutput};

    const DUPLICATE_NAME: &str = "two native tools share a name";
    const NAME_DRIFT: &str = "CAUDRA_NATIVE_TOOL_NAMES must list exactly what `entries` registers; \
         it drives tool classification, prompt filters, and permission defaults";
    const REMOVED_TOOLS: &[&str] = &[
        "local_document_read",
        "local_document_write",
        "local_document_apply_patch",
    ];
    const UNKNOWN_TOOL: &str = "unknown tool";
    const NOTE: &str = "incognito.md";
    const ORIGINAL: &str = "The original note.";
    #[cfg(unix)]
    const DIRECTORY_MODE: u32 = 0o700;

    /// A temporary directory only its owner may open, as private files need.
    pub(crate) fn tempdir() -> TempDir {
        let builder = &mut Builder::new();
        #[cfg(unix)]
        builder.permissions(Permissions::from_mode(DIRECTORY_MODE));
        builder
            .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
            .unwrap()
    }

    #[test_case(false ; "direct")]
    #[test_case(true ; "batch")]
    fn incognito_yolo_allows_memory_reads_but_never_writes(batch: bool) {
        let cwd = tempdir();
        let store = MemoryStore::for_cwd(&StateDir::resolve().unwrap(), cwd.path()).unwrap();
        store.write(NOTE, ORIGINAL, &EntryOrigin::External).unwrap();
        let mut ctx = stub_ctx_in(cwd.path(), Vec::new());
        ctx.mode = AgentMode::ReadOnly;
        ctx.permissions.set_session_mode(Some(PermissionMode::Yolo));
        ctx.opts.purpose = Some(LedgerPurpose::Incognito.storage_name());
        ctx.tool_filter =
            ToolFilter::reads_among(&[BATCH_TOOL_NAME, MEMORY_TOOL_NAME], &ToolFilter::All);
        register(&ctx.registry).unwrap();
        for (parameters, denied) in [
            (json!({"command":"read","path":NOTE}), false),
            (
                json!({"command":"write","path":NOTE,"content":"changed"}),
                true,
            ),
            (json!({"command":"delete","path":NOTE}), true),
        ] {
            let (name, input) = if batch {
                (
                    BATCH_TOOL_NAME,
                    json!({"tool_calls":[{"tool":MEMORY_TOOL_NAME,"parameters":parameters}]}),
                )
            } else {
                (MEMORY_TOOL_NAME, parameters)
            };
            let done = smol::block_on(run(
                &ctx.registry,
                None,
                name.into(),
                name,
                &input,
                &ctx,
                Emit::Silent,
            ));
            if batch {
                let ToolOutput::Batch { entries, .. } = &done.output else {
                    panic!("expected batch output")
                };
                assert_eq!(entries[0].refused, denied);
            } else {
                assert_eq!(done.refused(), denied);
            }
            if !denied {
                assert!(done.output.as_text().contains(ORIGINAL));
            }
        }
        assert_eq!(store.journal().len(store.scope()).unwrap(), 1);
        assert!(store.accesses().unwrap().is_empty());
    }

    #[test]
    fn removed_document_tools_are_absent_and_refused() {
        smol::block_on(async {
            let ctx = stub_ctx(&AgentMode::Build);
            register(&ctx.registry).unwrap();
            for default in [ProfileToolDefault::Eager, ProfileToolDefault::Disabled] {
                let definitions = ctx.registry.definitions_split_with_policy(
                    &Vars::new(),
                    &DescriptionContext {
                        filter: &ToolFilter::All,
                        audience: ToolAudience::MAIN,
                        permissions: None,
                        space: None,
                    },
                    false,
                    &ProfileToolPolicy {
                        default,
                        ..ProfileToolPolicy::default()
                    },
                    ctx.has_session_plan(),
                );
                for name in REMOVED_TOOLS {
                    assert!(!ctx.registry.has(name));
                    assert!(!definitions.available_filter().matches(name));
                }
            }
            for name in REMOVED_TOOLS {
                let done = run(
                    &ctx.registry,
                    None,
                    (*name).into(),
                    name,
                    &json!({}),
                    &ctx,
                    Emit::Silent,
                )
                .await;
                assert!(done.is_error);
                assert_eq!(done.output.as_text(), format!("{UNKNOWN_TOOL}: {name}"));
            }
            let calls: Vec<_> = REMOVED_TOOLS
                .iter()
                .map(|name| json!({"tool": name, "parameters": {}}))
                .collect();
            let done = run(
                &ctx.registry,
                None,
                BATCH_TOOL_NAME.into(),
                BATCH_TOOL_NAME,
                &json!({"tool_calls": calls}),
                &ctx,
                Emit::Silent,
            )
            .await;
            let ToolOutput::Batch { entries, .. } = done.output else {
                panic!("expected batch output");
            };
            assert_eq!(entries.len(), REMOVED_TOOLS.len());
            for (entry, name) in entries.iter().zip(REMOVED_TOOLS) {
                assert_eq!(entry.status, BatchToolStatus::Error);
                assert_eq!(
                    entry.output.as_ref().unwrap().as_text(),
                    format!("{UNKNOWN_TOOL}: {name}")
                );
            }
        });
    }

    fn every_entry() -> Vec<(Arc<dyn Tool>, ToolSource, ToolEffect)> {
        entries(skill::SkillTool::global())
    }

    #[test]
    fn registered_names_match_the_declared_list() {
        let registered = every_entry();
        let mut registered: Vec<&str> = registered.iter().map(|(t, ..)| t.name()).collect();
        registered.sort_unstable();
        let mut declared = caudra_config::CAUDRA_NATIVE_TOOL_NAMES.to_vec();
        declared.sort_unstable();
        assert_eq!(registered, declared, "{NAME_DRIFT}");
    }

    #[test]
    fn every_native_tool_registers_under_a_unique_name() {
        let registered = every_entry();
        let mut names: Vec<&str> = registered.iter().map(|(t, ..)| t.name()).collect();
        names.sort_unstable();
        let unique = names.len();
        names.dedup();
        assert_eq!(names.len(), unique, "{DUPLICATE_NAME}");
    }

    #[test]
    fn contracts_are_stable_across_calls() {
        let contract = |source: &ToolSource| match source {
            ToolSource::Native { contract, .. } => contract.to_string(),
            other => panic!("native tools must register as native, got {other:?}"),
        };
        let first: Vec<String> = every_entry().iter().map(|(_, s, _)| contract(s)).collect();
        let second: Vec<String> = every_entry().iter().map(|(_, s, _)| contract(s)).collect();
        assert_eq!(first, second);
    }

    #[test]
    fn descriptions_are_non_empty() {
        for (tool, ..) in every_entry() {
            assert!(
                !static_description(tool.as_ref()).trim().is_empty(),
                "{} has no description",
                tool.name()
            );
        }
    }
}
