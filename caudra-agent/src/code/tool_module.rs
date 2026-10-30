//! Modules backed by a registered tool: `image`, `host`, `workflow` and `automation`. A member call
//! becomes that tool's input, and the gateway runs it through tool dispatch, so the tool keeps its
//! own permission rules, mode checks, change records, ledger name and card.

use serde_json::{Map, Value, json};

use super::args::bind;
use super::module::{HostModule, MemberDoc, ModuleDoc, Prepared, ToolCallPlan};
use super::names::{AUTOMATION_MODULE, HOST_MODULE, IMAGE_MODULE, WORKFLOW_MODULE};
use super::output::CodeCall;
use super::runner::{ScriptCall, ScriptError, ScriptErrorKind};
use super::types::{Fallback, Param, Type};
use crate::automation::handle::AutomationHandle;
use crate::tools::native::{automation, workflow};
use crate::tools::{
    AUTOMATION_TOOL_NAME, EXECUTION_ENVIRONMENT_TOOL_NAME, IMAGE_GENERATE_TOOL_NAME, ToolContext,
    WORKFLOW_TOOL_NAME,
};
use crate::types::ToolOutput;

const ACTION_FIELD: &str = "action";
const PROMPT_PARAM: &str = "prompt";
const OUT_PARAM: &str = "out";
const QUALITY_PARAM: &str = "quality";
const SIZE_PARAM: &str = "size";
const IMAGES_PARAM: &str = "images";
const ASPECT_RATIO_PARAM: &str = "aspect_ratio";
const SEED_PARAM: &str = "seed";
const NAME_PARAM: &str = "name";
const ARGS_PARAM: &str = "args";
const AGENT_BUDGET_PARAM: &str = "agent_budget";
const RUN_ID_PARAM: &str = "run_id";
const LIMIT_PARAM: &str = "limit";
const FIRE_ID_PARAM: &str = "fire_id";
const NAME: Param = Param::required(
    NAME_PARAM,
    Type::Str,
    "The script's name, as `list` reports it.",
);
const RUN_ID: Param = Param::required(RUN_ID_PARAM, Type::Str, "The run's `run_id`.");
const WORKFLOW_ARGS: Param = Param::optional(
    ARGS_PARAM,
    Type::Dict,
    Fallback::Null,
    "What the script reads as `args`; `objective` or `query` becomes the run's objective.",
);
const AGENT_BUDGET: Param = Param::optional(
    AGENT_BUDGET_PARAM,
    Type::Int,
    Fallback::Null,
    "The most agents the run may launch.",
);
const AUTOMATION_ARGS: Param = Param::optional(
    ARGS_PARAM,
    Type::Dict,
    Fallback::Null,
    "The script's args; the stored args or defaults when left out.",
);
const PATH_FIELD: &str = "path";
const TEXT_FIELD: &str = "text";
const MODEL_FIELD: &str = "model";
const COST_FIELD: &str = "cost";
const IMAGE_UNAVAILABLE: &str = "image is unavailable: no image backend is signed in (see the Images page of `/model`), or the profile or `disabled_tools` turns off the `images` tool group";
const HOST_UNAVAILABLE: &str = "host is unavailable: the profile or `disabled_tools` turns off the `execution` tool group, or this session's Workcell does not offer it";
const WORKFLOW_DISABLED: &str = "workflow is unavailable: the profile or `disabled_tools` turns off the `delegation` tool group";
const AUTOMATION_DISABLED: &str = "automation is unavailable: the profile or `disabled_tools` turns off the `delegation` tool group";
pub(crate) const READ_ONLY_UNAVAILABLE: &str =
    "is unavailable in read-only mode, because each of its calls changes something";

/// One member of a tool-backed module and the tool's `action` it stands for, if the tool has
/// several. Each of the member's parameters is passed as the tool's field of the same name.
struct ToolMethod {
    member: &'static str,
    action: Option<&'static str>,
}

struct ToolBacking {
    doc: &'static ModuleDoc,
    tool: &'static str,
    methods: &'static [ToolMethod],
}

const fn action(member: &'static str) -> ToolMethod {
    ToolMethod {
        member,
        action: Some(member),
    }
}

static IMAGE: ToolBacking = ToolBacking {
    doc: &IMAGE_DOC,
    tool: IMAGE_GENERATE_TOOL_NAME,
    methods: &[ToolMethod {
        member: "generate",
        action: None,
    }],
};

static HOST: ToolBacking = ToolBacking {
    doc: &HOST_DOC,
    tool: EXECUTION_ENVIRONMENT_TOOL_NAME,
    methods: &[ToolMethod {
        member: "environment",
        action: None,
    }],
};

static WORKFLOW: ToolBacking = ToolBacking {
    doc: &WORKFLOW_DOC,
    tool: WORKFLOW_TOOL_NAME,
    methods: &[
        action("list"),
        action("validate"),
        action("start"),
        action("status"),
        action("inspect"),
        action("history"),
        action("pause"),
        action("resume"),
        action("stop"),
    ],
};

static AUTOMATION: ToolBacking = ToolBacking {
    doc: &AUTOMATION_DOC,
    tool: AUTOMATION_TOOL_NAME,
    methods: &[
        action("list"),
        action("validate"),
        action("history"),
        action("arm"),
        action("disarm"),
        action("delete"),
    ],
};

pub static IMAGE_DOC: ModuleDoc = ModuleDoc {
    namespace: IMAGE_MODULE,
    summary: "`image`: generate a raster image with the image model picked in `/model`; `image.generate`.",
    page: "image: raster images from the image model picked on the Images page of `/model`, or set by `[images] model`. A call billed to an API key costs money. Prefer SVG, HTML/CSS or canvas when the asset can be written directly.\n\
Example: `saved = await image.generate(\"a pixel-art fox, transparent background\", \"assets/fox.png\", aspect_ratio=\"1:1\")`, then `view_image` on `saved[\"path\"]` to see it.",
    members: &[MemberDoc {
        name: "generate",
        params: &[
            Param::required(PROMPT_PARAM, Type::Str, "What to draw."),
            Param::required(
                OUT_PARAM,
                Type::Str,
                "Where to save the PNG, relative to the project directory unless absolute.",
            ),
            Param::optional(
                QUALITY_PARAM,
                Type::Str,
                Fallback::Null,
                "One of the model's quality levels, such as `low`, `medium` or `high`.",
            ),
            Param::optional(
                SIZE_PARAM,
                Type::Str,
                Fallback::Null,
                "`auto`, exact `WIDTHxHEIGHT` pixels, or a resolution tier: `1K`, `2K` or `4K`.",
            ),
            Param::optional(
                IMAGES_PARAM,
                Type::List(&Type::Str),
                Fallback::Null,
                "Reference images, in the order the prompt describes them.",
            ),
            Param::optional(
                ASPECT_RATIO_PARAM,
                Type::Str,
                Fallback::Null,
                "`W:H`, such as `16:9`. Combines with a tier in `size`, not with exact pixels.",
            ),
            Param::optional(
                SEED_PARAM,
                Type::Int,
                Fallback::Null,
                "Seed for a repeatable result, on models that take one.",
            ),
        ],
        returns: Type::Dict,
        awaited: true,
        replay_safe: false,
        read_first: true,
        page: "Saves one PNG and returns `path`, where it was saved, and `text`, the tool's note, which lists any setting the model ignored. A local save also returns `model`, the `<backend>/<model>` that drew it, and `cost` in US dollars, `None` when unknown. It never overwrites: a local file that exists gets a versioned name, so read `path`.\n\
- `out` is relative to the project directory unless absolute.\n\
- `size` is `auto`, `WIDTHxHEIGHT`, or a resolution tier `1K`, `2K` or `4K`; `aspect_ratio` is `W:H`, such as `16:9`. Give exact pixels or a ratio, not both. Each model rounds to what it supports.\n\
- `quality` is one of the model's levels, such as `low`, `medium` or `high`; leave it out for the model's default.\n\
- `images` are reference images, described in prompt order; name their roles in `prompt` (\"Image 1: style reference\").\n\
- Asks under `image_generate`'s own permission rules. One image per call; `asyncio.gather` several calls for several assets.",
    }],
};

pub static HOST_DOC: ModuleDoc = ModuleDoc {
    namespace: HOST_MODULE,
    summary: "`host`: what the machine commands run on offers (OS, runtimes, sandboxing, commands, versions); `host.environment`.",
    page: "host: the machine `shell` commands run on, local or remote, as this session's Workcell reports it. It never describes the machine Caudra runs on when commands run elsewhere.\n\
Example: `env = await host.environment()`, then `[c[\"id\"] for c in env[\"commands\"] if c[\"available\"]]`.",
    members: &[MemberDoc {
        name: "environment",
        params: &[],
        returns: Type::Dict,
        awaited: true,
        replay_safe: true,
        read_first: false,
        page: "Returns `{\"headline\", \"summary\", \"facts\", \"commands\"}`: `headline` names the OS, `summary` what commands run in and may reach, `facts` maps labels such as `workspace` to values, and `commands` lists `{\"id\", \"available\", \"version\"}` for a fixed set of tools. Takes a fresh snapshot each call, so call it again when something may have changed.",
    }],
};

pub static WORKFLOW_DOC: ModuleDoc = ModuleDoc {
    namespace: WORKFLOW_MODULE,
    summary: "`workflow`: durable multi-agent workflows, scripted plans that launch subagents in phases; `workflow.list`, `.start`, `.status` and more.",
    page: "workflow: durable, multi-agent workflows: scripted plans that launch subagents in phases, keep a journal, and can be paused and resumed. A run outlives the call that started it, so every call answers at once; read progress back with `workflow.status`. A run's completion is also reported to you later.\n\
Answers are the runtime's own records as dicts (`status` is `active`, `paused`, `budget_limited`, `interrupted`, `completed`, `cancelled` or `failed`).\n\
Polling example, with `timeoutSec` raised to cover the wait:\n\
```python\n\
import asyncio\n\
run = await workflow.start(\"review\", {\"objective\": \"review the open PR\"})\n\
while (run := await workflow.status(run[\"run_id\"]))[\"status\"] == \"active\":\n\
    await asyncio.sleep(10)\n\
run[\"status\"], run.get(\"result\")\n\
```",
    members: &[
        MemberDoc {
            name: "list",
            params: &[],
            returns: Type::Dict,
            awaited: true,
            replay_safe: true,
            read_first: false,
            page: "Returns `{\"entries\", \"invalid\", \"project_dir\", \"user_dir\"}`: every workflow this session can launch, with its source, trust state and description, invalid scripts with their error, and the directories scripts go in. `project_dir` is missing without a project root.",
        },
        MemberDoc {
            name: "validate",
            params: &[NAME],
            returns: Type::Dict,
            awaited: true,
            replay_safe: true,
            read_first: false,
            page: "Parses, compiles and smoke-runs `name` against a canned host without launching agents. Returns `{\"name\", \"ok\", \"report\"}`.",
        },
        MemberDoc {
            name: "start",
            params: &[NAME, WORKFLOW_ARGS, AGENT_BUDGET],
            returns: Type::Dict,
            awaited: true,
            replay_safe: false,
            read_first: true,
            page: "Launches `name` and returns the run's snapshot at once, `run_id` included; the run continues in the background. The script reads `args` as `args`; `objective` or `query` becomes the run's objective. `agent_budget` caps the agents it may launch. Only trusted definitions start: built-in and user scripts are, a project script must be approved in `/workflows` first.",
        },
        MemberDoc {
            name: "status",
            params: &[Param::optional(
                RUN_ID_PARAM,
                Type::Str,
                Fallback::Null,
                "The run to show; every run of this session when left out.",
            )],
            returns: Type::Any,
            awaited: true,
            replay_safe: true,
            read_first: false,
            page: "One run's snapshot as a dict, or a list of every run of this session when `run_id` is omitted: current phase, phases so far, agent roster, usage, and once it ended its `result` or `error`.",
        },
        MemberDoc {
            name: "inspect",
            params: &[RUN_ID],
            returns: Type::Dict,
            awaited: true,
            replay_safe: true,
            read_first: false,
            page: "One run in full, from any session: its snapshot, every journaled host call with timings and a bounded result or error, and its timeline of phases and log lines.",
        },
        MemberDoc {
            name: "history",
            params: &[Param::optional(
                LIMIT_PARAM,
                Type::Int,
                Fallback::Null,
                "Runs to list.",
            )],
            returns: Type::List(&Type::Dict),
            awaited: true,
            replay_safe: true,
            read_first: false,
            page: "Recent runs of earlier sessions, newest first, each with the title of the session that ran it. View only: a run resumes only in the session that started it.",
        },
        MemberDoc {
            name: "pause",
            params: &[RUN_ID],
            returns: Type::Any,
            awaited: true,
            replay_safe: false,
            read_first: false,
            page: "Ends the current attempt of an active run and keeps it resumable.",
        },
        MemberDoc {
            name: "resume",
            params: &[RUN_ID, AGENT_BUDGET],
            returns: Type::Any,
            awaited: true,
            replay_safe: false,
            read_first: false,
            page: "Continues a paused, failed, cancelled or budget-limited run from its journal. A budget-limited run needs a higher `agent_budget`.",
        },
        MemberDoc {
            name: "stop",
            params: &[RUN_ID],
            returns: Type::Any,
            awaited: true,
            replay_safe: false,
            read_first: false,
            page: "Ends an active run for good.",
        },
    ],
};

pub static AUTOMATION_DOC: ModuleDoc = ModuleDoc {
    namespace: AUTOMATION_MODULE,
    summary: "`automation`: inspect and manage this session's automations (Rhai scripts reacting to session events); `automation.list`, `.validate`, `.history`, `.arm`, `.disarm`, `.delete`.",
    page: "automation: this session's automations, short Rhai scripts that react to events such as the session going idle, a goal finishing or a schedule coming due. Load the `caudra-automation-dev` skill before writing or debugging one. For an ad-hoc reminder or follow-up, write to the `session_dir` that `list` reports, validate, then arm. Session scripts need no digest trust and disappear when the session is deleted. If `session_dir` is absent, report that instead of writing elsewhere. A one-shot calls `done(reason)` after acting. Reads never prompt. Arm requires permission unless a rule, YOLO or autopilot approves. Disarm and delete do too, except in session scope, where they need no prompt by default. User deny or ask rules still win. All changes are unavailable in Plan mode. Approval to arm also trusts an untrusted project script's exact reviewed digest. Tell the user what you armed.\n\
Answers are the runtime's own records as dicts.",
    members: &[
        MemberDoc {
            name: "list",
            params: &[],
            returns: Type::Dict,
            awaited: true,
            replay_safe: true,
            read_first: false,
            page: "Returns `{\"automations\", \"session_dir\", \"project_dir\", \"user_dir\"}`. Each automation has its scope (`session`, `project`, `user`, or `bundled`), availability, status, triggers, args and warnings. Files that cannot load include the reason. The directories are the resolved locations for scripts. `session_dir` is absent when tools run remotely. Bundled scripts ship with Caudra through an enabled provider such as pstack.",
        },
        MemberDoc {
            name: "validate",
            params: &[NAME],
            returns: Type::Dict,
            awaited: true,
            replay_safe: true,
            read_first: false,
            page: "Parses the header of `name`, compiles the script, checks the args its body reads, and runs the body once per trigger against a canned event, performing nothing. Returns `{\"name\", \"ok\", \"report\"}`.",
        },
        MemberDoc {
            name: "history",
            params: &[
                Param::optional(
                    NAME_PARAM,
                    Type::Str,
                    Fallback::Null,
                    "Keeps only this automation's firings.",
                ),
                Param::optional(
                    FIRE_ID_PARAM,
                    Type::Str,
                    Fallback::Null,
                    "One firing to show in full.",
                ),
                Param::optional(
                    LIMIT_PARAM,
                    Type::Int,
                    Fallback::Null,
                    "Firings to list: 20 when left out, at most 50.",
                ),
            ],
            returns: Type::Any,
            awaited: true,
            replay_safe: true,
            read_first: false,
            page: "This session's newest firings with their status, only `name`'s when given, at most `limit` (20 by default, at most 50). With `fire_id`, one firing's event and actions, log lines included, with its error and state patch.",
        },
        MemberDoc {
            name: "arm",
            params: &[NAME, AUTOMATION_ARGS],
            returns: Type::Dict,
            awaited: true,
            replay_safe: false,
            read_first: false,
            page: "Arms or re-arms a validated script in this session. Omit args to reuse stored args or defaults. The permission prompt shows its scope, path, digest, triggers, args and capabilities. Approval also trusts an untrusted project script's reviewed digest. A changed script is refused. Returns its automation snapshot.",
        },
        MemberDoc {
            name: "disarm",
            params: &[NAME],
            returns: Type::Dict,
            awaited: true,
            replay_safe: false,
            read_first: false,
            page: "Disarms the automation in this session and drops queued firings and deliveries. Session scope needs no prompt by default, subject to user deny or ask rules. Other scopes require permission approval. Returns its automation snapshot.",
        },
        MemberDoc {
            name: "delete",
            params: &[NAME],
            returns: Type::Any,
            awaited: true,
            replay_safe: false,
            read_first: false,
            page: "Disarms the automation in this session, removes its session, project or user script file, and rescans. Session scope needs no prompt by default, subject to user deny or ask rules. Other scopes require permission approval. Refuses bundled scripts and symlinks. Other open sessions keep their bindings.",
        },
    ],
};

/// A tool-backed module as one run sees it: the tool's availability is taken when the run starts.
pub struct ToolModule {
    backing: &'static ToolBacking,
    unavailable: Option<String>,
}

impl ToolModule {
    pub fn image(ctx: &ToolContext) -> Self {
        Self::of(ctx, &IMAGE, IMAGE_UNAVAILABLE, true)
    }

    pub fn host(ctx: &ToolContext) -> Self {
        Self::of(ctx, &HOST, HOST_UNAVAILABLE, true)
    }

    pub fn workflow(ctx: &ToolContext) -> Self {
        match ctx.workflow.is_some() {
            true => Self::of(ctx, &WORKFLOW, WORKFLOW_DISABLED, true),
            false => Self::of(ctx, &WORKFLOW, workflow::UNAVAILABLE, false),
        }
    }

    pub fn automation(ctx: &ToolContext) -> Self {
        let runtime = ctx
            .session_id
            .as_ref()
            .is_some_and(|session| AutomationHandle::lookup(session.id()).is_some());
        match runtime {
            true => Self::of(ctx, &AUTOMATION, AUTOMATION_DISABLED, true),
            false => Self::of(ctx, &AUTOMATION, automation::UNAVAILABLE, false),
        }
    }

    fn of(
        ctx: &ToolContext,
        backing: &'static ToolBacking,
        reason: &'static str,
        runtime: bool,
    ) -> Self {
        let available = runtime && ctx.tool_available(backing.tool);
        let hidden_by_read_only = ctx.policy().is_read_only()
            && ctx
                .registry
                .get(backing.tool)
                .is_some_and(|entry| !entry.is_visible_in_read_only());
        Self {
            backing,
            unavailable: (!available).then(|| match hidden_by_read_only {
                true => format!("{} {READ_ONLY_UNAVAILABLE}", backing.doc.namespace),
                false => reason.to_owned(),
            }),
        }
    }
}

impl HostModule for ToolModule {
    fn doc(&self) -> &'static ModuleDoc {
        self.backing.doc
    }

    fn unavailable(&self) -> Option<String> {
        self.unavailable.clone()
    }

    fn prepare(&self, _ctx: &ToolContext, call: ScriptCall) -> Prepared {
        let doc = self.backing.doc;
        let Some(method) = self
            .backing
            .methods
            .iter()
            .find(|method| method.member == call.name)
        else {
            return Prepared::Plan(Err(ScriptError::new(
                ScriptErrorKind::Attribute,
                doc.no_member(&call.name),
            )));
        };
        let called_as = format!("{}.{}", doc.namespace, method.member);
        let params: Vec<&str> = doc
            .member(method.member)
            .map(MemberDoc::param_names)
            .unwrap_or_default();
        let arguments = match bind(&called_as, &params, &call) {
            Ok(arguments) => arguments,
            Err(error) => return Prepared::Plan(Err(error)),
        };
        let mut input: Map<String, Value> = arguments
            .iter()
            .filter(|(_, value)| !value.is_null())
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        if let Some(action) = method.action {
            input.insert(ACTION_FIELD.to_owned(), Value::String(action.to_owned()));
        }
        Prepared::Tool(Box::new(ToolCallPlan {
            row: CodeCall {
                server: doc.namespace.to_owned(),
                tool: method.member.to_owned(),
                called_as,
                input: Value::Object(arguments),
                ..CodeCall::default()
            },
            tool: self.backing.tool,
            input: Value::Object(input),
        }))
    }
}

/// What a snippet receives for a hosted tool's card when the tool offered nothing richer: the
/// card's own fields for the outputs that have them.
pub fn output_value(output: &ToolOutput) -> Option<Value> {
    match output {
        ToolOutput::SavedImage {
            path,
            text,
            generated,
        } => {
            let mut value = json!({PATH_FIELD: path, TEXT_FIELD: text});
            if let Some(generated) = generated {
                value[MODEL_FIELD] = json!(generated.model);
                value[COST_FIELD] = json!(generated.cost.usd());
            }
            Some(value)
        }
        ToolOutput::Environment {
            headline,
            summary,
            facts,
            commands,
        } => Some(json!({
            "headline": headline,
            "summary": summary,
            "facts": facts
                .iter()
                .map(|fact| (fact.label.clone(), Value::String(fact.value.clone())))
                .collect::<Map<String, Value>>(),
            "commands": commands,
        })),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use caudra_providers::images::ImageCost;

    use super::*;
    use crate::AgentMode;
    use crate::tools::test_support::stub_ctx;
    use crate::types::ImageProvenance;

    /// Every member a module documents is a call it makes, and each tool it makes calls of is
    /// one of the tools only modules reach.
    #[test_case(&IMAGE ; "image")]
    #[test_case(&HOST ; "host")]
    #[test_case(&WORKFLOW ; "workflow")]
    #[test_case(&AUTOMATION ; "automation")]
    fn every_documented_member_is_a_tool_call(backing: &ToolBacking) {
        let documented: Vec<&str> = backing.doc.member_names().collect();
        let methods: Vec<&str> = backing.methods.iter().map(|method| method.member).collect();
        assert_eq!(documented, methods);
        assert!(caudra_config::CODE_HOSTED_TOOLS.contains(&backing.tool));
    }

    #[test]
    fn a_call_becomes_the_tools_input_with_its_action() {
        let module = ToolModule {
            backing: &WORKFLOW,
            unavailable: None,
        };
        let call = ScriptCall {
            namespace: Some(WORKFLOW_MODULE.to_owned()),
            name: "start".to_owned(),
            args: vec![json!("review")],
            kwargs: [("agent_budget".to_owned(), json!(3))]
                .into_iter()
                .collect(),
        };
        let ctx = stub_ctx(&AgentMode::Build);
        let Prepared::Tool(plan) = module.prepare(&ctx, call) else {
            panic!("a workflow call runs the workflow tool");
        };
        assert_eq!(plan.tool, WORKFLOW_TOOL_NAME);
        assert_eq!(
            plan.input,
            json!({"action": "start", "name": "review", "agent_budget": 3})
        );
        assert_eq!(plan.row.called_as, "workflow.start");
        assert_eq!(plan.row.input, json!({"name": "review", "agent_budget": 3}));
    }

    #[test]
    fn a_saved_image_reads_as_its_path() {
        let output = ToolOutput::SavedImage {
            path: "a.png".to_owned(),
            text: "saved".to_owned(),
            generated: None,
        };
        assert_eq!(
            output_value(&output),
            Some(json!({"path": "a.png", "text": "saved"}))
        );
    }

    #[test]
    fn a_generated_image_also_reads_as_its_model_and_cost() {
        let output = ToolOutput::SavedImage {
            path: "a.png".to_owned(),
            text: "saved".to_owned(),
            generated: Some(ImageProvenance {
                model: "openai/gpt-image-2.5-flare".to_owned(),
                cost: ImageCost::Reported(0.04),
            }),
        };
        let value = output_value(&output).unwrap();
        assert_eq!(value[MODEL_FIELD], "openai/gpt-image-2.5-flare");
        assert_eq!(value[COST_FIELD], 0.04);
    }
}
