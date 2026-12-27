use caudra_agent::code::hosted::module_call;
use caudra_agent::template::Vars;
use caudra_agent::tools::profile_policy::PLAN_REQUIRED;
use caudra_agent::tools::report::REASON_CODE_MODULE;
use caudra_agent::tools::{DescriptionContext, ToolAudience, ToolFilter, ToolRegistry, ToolSource};
use caudra_config::{CODE_HOSTED_TOOLS, ProfileToolPolicy};
use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::sync::Arc;

use crate::{page_header, repository_path};

const DATE_PLACEHOLDER: &str = "YYYY-MM-DD";
/// The reference documents `plan`, which is only offered with a session plan.
const WITH_SESSION_PLAN: bool = true;
const CODE_INTELLIGENCE: &str = "Code Intelligence";

const SECTIONS: &[(&str, &[&str])] = &[
    (
        "File Operations",
        &[
            "file_read",
            "file_write",
            "file_edit",
            "file_apply_patch",
            "file_index",
            "file_glob",
            "file_grep",
            "tool_output",
            "view_image",
        ],
    ),
    (
        CODE_INTELLIGENCE,
        &["source_code_context", "source_code_refs", "code_intel"],
    ),
    (
        "Execution & Control",
        &[
            "batch",
            "shell",
            "code",
            "execution_environment",
            "computer",
            "question",
            "request_secret",
        ],
    ),
    (
        "Agent & Knowledge",
        &[
            "task",
            "task_control",
            "list_sessions",
            "send_message",
            "publish_message",
            "read_topic",
            "work_assignment",
            "commission",
            "todo_write",
            "plan",
            "memory",
            "skill",
        ],
    ),
    (
        "Media",
        &[
            "image_generate",
            "html_render",
            "sheet",
            "drawing",
            "graph",
            "typst",
            "pdf",
            "docs",
        ],
    ),
    ("Web", &["webfetch", "websearch", "browser"]),
];

struct ToolInfo {
    def: Value,
    source: ToolSource,
}

/// Hand-written prose that belongs with the generated tool list. Kept here so
/// the page stays a single generated file.
fn write_disabling_section(out: &mut String) {
    let companions = code_list(caudra_config::INTERNAL_COMPANION_TOOL_NAMES);
    let (verb, pronoun) = match caudra_config::INTERNAL_COMPANION_TOOL_NAMES.len() {
        1 => ("stays", "it"),
        _ => ("stay", "them"),
    };
    writeln!(
        out,
        "\n## Disabling tools\n\n\
         `agent.disabled_tools` hides tools from the model.\n\n\
         Use built-in or experimental Lua tool names, `server.tool` for MCP tools, or `server.*` for a whole server. \
         Unknown names stop startup and list valid names. Projects can extend the global list but cannot restore disabled tools.\n\n\
         ```toml\n\
         [agent]\n\
         disabled_tools = [\"shell\", \"file_write\", \"github.*\"]\n\
         ```\n\n\
         - `--disallowed-tools` takes the same names for one run. `plugins.<name>.enabled = false` disables the corresponding tools, such as `shell` for `plugins.bash`.\n\
         - {companions} {verb} available whatever these lists say. The agent calls {pronoun} to page through truncated results.\n\
         - To keep tools visible but check every call, set a `deny` or `prompt` default in [Permissions](/docs/permissions/).\n\n\
         [`caudra tools`](/docs/cli/) lists tools and disabling rules. `/tools` shows the [current mode](/docs/context/#inspect-the-active-window).\n\n\
         [System prompt profiles](/docs/system-prompts/#choose-tool-availability) can mark eligible tools eager or disabled for one agent. \
         Config, CLI, mode, and runtime restrictions still apply. Inspect a profile with `--system-prompt-profile NAME` on `caudra tools` or `caudra prompt --tools`."
    )
    .unwrap();
}

fn code_list(names: &[&str]) -> String {
    let quoted: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
    match quoted.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, [first])) => format!("{first} and {last}"),
        Some((last, rest)) => format!("{}, and {last}", rest.join(", ")),
        None => String::new(),
    }
}

/// Derived from `CODE_HOSTED_TOOLS` so the page cannot drift from the set the
/// model reaches only through `code`.
fn write_code_hosted_section(out: &mut String) {
    writeln!(
        out,
        "\n## Reached from `code`\n\n\
         The model calls these tools through modules in [`code`](/docs/code/#tools-reached-from-code).\n\n\
         - A direct call fails with the module call to use instead.\n\
         - Tool cards, [permission rules](/docs/permissions/), and `agent.disabled_tools` use the same tool keys. Disable the tool group to disable the module.\n\
         - [`caudra tools`](/docs/cli/) lists enabled tools as `on` with ``{REASON_CODE_MODULE}``.\n\n\
         | Tool | Module call |\n|------|-------------|"
    )
    .unwrap();
    for tool in CODE_HOSTED_TOOLS {
        let call = module_call(tool).expect("every hosted tool names its module call");
        writeln!(out, "| `{tool}` | `{call}` |").unwrap();
    }
}

struct Param {
    name: String,
    ty: String,
    required: bool,
    default: String,
    description: String,
}

fn extract_default(desc: &str) -> (String, String) {
    for pattern in ["(default: ", "(default "] {
        if let Some(start) = desc.find(pattern) {
            let after = &desc[start + pattern.len()..];
            if let Some(end) = after.find(')') {
                let default_val = after[..end].to_string();
                let cleaned = format!(
                    "{}{}",
                    desc[..start].trim_end(),
                    &desc[start + pattern.len() + end + 1..]
                )
                .trim()
                .to_string();
                return (default_val, cleaned);
            }
        }
    }
    (String::new(), desc.to_string())
}

fn first_paragraph(desc: &str) -> &str {
    desc.split("\n\n").next().unwrap_or(desc)
}

fn extract_params(schema: &Value) -> Vec<Param> {
    let properties = match schema.get("properties").and_then(|p| p.as_object()) {
        Some(p) => p,
        None => return Vec::new(),
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(|r| r.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();

    let mut params = Vec::new();
    for (name, prop) in properties {
        let raw_type = prop
            .get("type")
            .and_then(|t| t.as_str())
            .unwrap_or("any (JSON)");
        let raw_desc = prop
            .get("description")
            .and_then(|d| d.as_str())
            .unwrap_or("");
        let is_required = required.contains(&name.as_str());
        let (default, description) = extract_default(raw_desc);
        params.push(Param {
            name: name.clone(),
            ty: raw_type.to_string(),
            required: is_required,
            default,
            description,
        });
    }
    params
}

fn write_param_table(out: &mut String, params: &[Param]) {
    let has_defaults = params.iter().any(|p| !p.default.is_empty());
    let header = if has_defaults {
        "| Parameter | Type | Required | Default | Description |\n|-----------|------|----------|---------|-------------|"
    } else {
        "| Parameter | Type | Required | Description |\n|-----------|------|----------|-------------|"
    };
    writeln!(out, "{header}").unwrap();
    for p in params {
        let desc = p.description.replace('|', "\\|").replace('\n', "<br>");
        let required = if p.required { "yes" } else { "no" };
        if has_defaults {
            writeln!(
                out,
                "| `{}` | {} | {} | {} | {} |",
                p.name, p.ty, required, p.default, desc
            )
            .unwrap();
        } else {
            writeln!(out, "| `{}` | {} | {} | {} |", p.name, p.ty, required, desc).unwrap();
        }
    }
}

fn write_tool_entry(out: &mut String, name: &str, info: &ToolInfo) {
    let description = info
        .def
        .get("description")
        .and_then(|d| d.as_str())
        .unwrap_or("");
    let schema = info.def.get("input_schema").cloned().unwrap_or(Value::Null);
    let params = extract_params(&schema);
    let summary = first_paragraph(description);

    writeln!(out).unwrap();
    let mut badges = String::new();
    if matches!(info.source, ToolSource::Mcp { .. }) {
        badges.push_str(" <span class=\"badge\">mcp</span>");
    }
    if CODE_HOSTED_TOOLS.contains(&name) {
        badges.push_str(" <span class=\"badge\">via code</span>");
    }
    writeln!(out, "### `{name}`{badges} {{#{name}}}").unwrap();
    writeln!(out).unwrap();
    writeln!(out, "{summary}").unwrap();
    writeln!(out).unwrap();
    for note in tool_notes(name) {
        writeln!(out, "{note}").unwrap();
        writeln!(out).unwrap();
    }
    write_param_table(out, &params);
}

/// Paragraphs written under a section heading, before its first tool.
fn section_notes(section: &str) -> &'static [&'static str] {
    match section {
        CODE_INTELLIGENCE => &[
            "Code tools and `file_index` read 39 languages and formats.",
            "Rust, Python, TypeScript, JavaScript, Gleam, Go, HTML, Java, C, C++, CUDA, Objective-C, C#, Ruby, PHP, Swift, Kotlin, Scala, Bash, Lua, Elixir, Markdown, Typst, Bazel/Starlark, Zig, Nix, Dart, TOML, YAML, SQL, CSS, JSON, HCL, Containerfile, Make, CMake, Protobuf, XML, and TLA+.",
            "Counts and reach are lower bounds. A call through dynamic dispatch or a callback, or one a macro generates, adds no edge, so zero means none was found. A symbol name that matches nothing is refused with up to five close matches. A name that files use but the tree never defines, such as a library function, is refused as external, with a few of the files that use it.",
        ],
        "File Operations" => &["File tools search, read, and change workspace files."],
        "Execution & Control" => &["Execution tools run commands and manage ongoing work."],
        "Agent & Knowledge" => {
            &["The agent uses these tools to delegate work and manage session knowledge."]
        }
        "Media" => &["Media tools work with images and documents."],
        "Web" => &["Web tools search, fetch pages, and interact with a browser."],
        _ => &[],
    }
}

/// Paragraphs a tool's entry carries between its summary and its parameters.
fn tool_notes(name: &str) -> &'static [&'static str] {
    match name {
        "task" => &[r#"Tasks wait for a final result by default.

- In the TUI, ACP, and persistent stream-JSON SDK, `background: true` returns a receipt for independent work. See [background tasks](/docs/sessions/background-tasks/) for continuation, inspection, and shutdown.
- `--print` always waits and omits `background`. `batch` alone never returns waiting calls early.
- Resume a task ID only after its current run ends.
- A task does not start on a model without quota, and moves to the background when its provider [stops answering](/docs/sessions/background-tasks/#tasks-waiting-for-a-model-provider)."#],
        "file_edit" | "file_apply_patch" => &[
            "Each model gets one editor. GPT-5 and later GPT models, o3, o4, and Codex get `file_apply_patch`. Other models get `file_edit`.",
        ],
        "file_glob" | "file_grep" => &[
            r#"At a search limit, results report omitted matches and the card shows how far the scan reached.

Directory searches skip these names regardless of case:

- Directories: `.git`, `.ssh`, `.workcell`
- Credential files: `.env`, `.env.*`, `.npmrc`, `.pypirc`, `.netrc`, `*.key`
- SSH keys: `id_rsa`, `id_dsa`, `id_ecdsa`, `id_ed25519`

Explicit file paths still work subject to [permissions](/docs/permissions/)."#,
        ],
        "view_image" => &["Only models that accept images are offered `view_image`."],
        "code_intel" => &[
            "`code_intel` is off by default. Enable it with `tool = true` under [`[code_intel]`](/docs/configuration/#code-intel).",
        ],
        "code" => &[
            r#"Every session supports local JavaScript and TypeScript [snippets](/docs/code/), including [history search](/docs/code/#search-past-conversations) and decision helpers, with or without [MCP](/docs/mcp/#code-mode).

- Variables last one run. `store()` keeps JSON for later runs in the conversation.
- Snippets must pass type checks and have time and memory limits. They lack direct filesystem, network, environment, timer, and subprocess access. Local computations need no prompt.
- Reloading after interruption resumes without repeating completed calls. The result arrives as a report.
- `# MCP servers` updates the model's server list without changing tool definitions. Each call follows [MCP permissions](/docs/permissions/rules/#mcp-tool-calls) separately. Resource reads ask first."#,
        ],
        "shell" => &[
            r#"In the TUI, ACP, and persistent stream-JSON SDK, `shell` waits up to `agent.shell_foreground_limit_secs` (10 minutes by default).

- Longer commands continue in the background without restarting. The receipt includes output so far under the final result's filter. The result arrives at exit or `timeoutSec`.
- `background: true` starts in the background immediately. `--print` always waits without a foreground limit. See [execution policies](/docs/sessions/background-tasks/#execution-policies) for clients and subagent results.
- The status line shows the exit code and durations of at least one second to help set `timeoutSec`.
- Commands start with a cleared environment and receive [configured variables](/docs/cli/#shell-host-configuration)."#,
            r#"The TUI shows live output unfiltered and switches to the model's filtered result on completion.

- The footer lists reductions and switches between raw and filtered views. `[filtered: …]` names the changes. Most rules come from [RTK](https://github.com/rtk-ai/rtk).
- Filtering defaults to on. `agent.shell_output_filter = false` or `--no-rtk` disables it. The reviewed command and structured capture stay unchanged.
- Only exit code zero permits a success summary. At a line limit, failures keep their first and last lines. Filtered results never exceed the original size.
- A progress bar shows as one updating row in live and captured output, so it never pushes earlier lines out. `--no-rtk` leaves this on. The footer counts the absorbed frames."#,
        ],
        "webfetch" => &[
            r#"`webfetch` checks each URL before connecting and follows up to 5 redirects under the same rules.

- By default it rejects private, loopback, link-local, and carrier-grade NAT addresses, including mapped IPv6 forms, and special-use names such as `localhost`, `.local`, and `home.arpa`. Every resolved address must pass. Connections use only checked addresses. A proxy resolves names itself, but local URL checks still apply. List local or tailnet servers in [`[web]`](/docs/configuration/#web).
- Across origins, only `Accept`, `Accept-Language`, `Cache-Control`, `Pragma`, `Range`, and `User-Agent` headers follow redirects.
- `webfetch` and `websearch` send a desktop browser's `User-Agent`. A Cloudflare challenge triggers one retry with Caudra's header. `user_agent` overrides the default.
- A byte-order mark, `Content-Type`, or HTML `<meta>` specifies the text encoding. The fallback is UTF-8. Caudra reads up to 5 MiB and sends at most 2,000 lines or 50 KiB. Truncation names the limit, as in `[truncated: showing 1999 of 2105 lines]`.
- With `web.render_fallback` enabled and a running `caudra serve` browser available, [sparse HTML](/docs/web-search/#pages-that-need-javascript) loads again under the same private-network checks. A more readable result shows `rendered: true`."#,
            r#"`pdfMode` controls delivery of [fetched PDFs](/docs/sessions/#fetched-pdfs).

- `extract` (default) returns text from up to 6 MiB and 200 pages. Scans yield little text without OCR.
- `attachment` sends the file to Claude through an Anthropic key, subscription, or Bedrock, or to custom `anthropic` and `openai-responses` models with [`supports_pdf`](/docs/providers/#model-fields). Anthropic's terms limit Pro and Max subscriptions to official clients.
- PDFs share a quarter of the request window at 4,500 tokens per page, up to 100 pages. A note names displaced older PDFs. Oversized files and unsupported models get extracted text with the reason first.
- Saved sessions keep only the URL, name, and page count."#,
        ],
        _ => &[],
    }
}

/// Replace `target` with `placeholder`. Empty `target` is a no-op.
fn redact_path(input: &str, target: &str, placeholder: &str) -> String {
    if target.is_empty() {
        input.to_string()
    } else {
        input.replace(target, placeholder)
    }
}

/// Scrubs registration-time paths and dates. Use the registry's fixed root, not
/// the process cwd: running from `/` must not replace every slash in the docs.
fn redact_env_and_dates(input: &str) -> String {
    let root = repository_path("");
    let mut out = redact_path(input, &root.to_string_lossy(), "<cwd>");
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        out = redact_path(&out, &home, "~");
    }
    DATE_RE.replace_all(&out, DATE_PLACEHOLDER).into_owned()
}

fn redact_def(def: &Value) -> Value {
    let Some(d) = def.get("description").and_then(|v| v.as_str()) else {
        return def.clone();
    };
    let redacted = redact_env_and_dates(d);
    if redacted == d {
        def.clone()
    } else {
        let mut out = def.clone();
        out["description"] = Value::String(redacted);
        out
    }
}

fn collect_tool_info(
    def_map: &HashMap<String, &Value>,
    entry: &caudra_agent::tools::RegisteredTool,
) -> Option<ToolInfo> {
    let name = entry.name();
    let def = def_map.get(name)?;
    Some(ToolInfo {
        def: redact_def(def),
        source: entry.source.clone(),
    })
}

fn load_builtin_registry() -> Arc<ToolRegistry> {
    let registry = Arc::new(ToolRegistry::new());
    let workcell = caudra_workcell::WorkcellHost::new(repository_path("")).expect("Workcell host");
    workcell.register(&registry).expect("Workcell tools");
    caudra_agent::tools::native::register(&registry).expect("native Caudra tools");
    registry
}

pub fn generate() -> String {
    let vars = Vars::new()
        .set("{cwd}", "<cwd>")
        .set("{platform}", "linux")
        .set("{date}", "YYYY-MM-DD");

    let registry = load_builtin_registry();
    let defs = registry.definitions_split_with_policy(
        &vars,
        &DescriptionContext {
            filter: &ToolFilter::All,
            audience: ToolAudience::MAIN,
            permissions: None,
            space: None,
        },
        false,
        &ProfileToolPolicy::default(),
        WITH_SESSION_PLAN,
    );
    let def_map: HashMap<String, &Value> = defs
        .declared
        .as_array()
        .expect("definitions should be an array")
        .iter()
        .filter_map(|t| {
            t.get("name")
                .and_then(|n| n.as_str())
                .map(|n| (n.to_string(), t))
        })
        .collect();

    let snapshot = registry.iter();
    let mut tools: HashMap<&str, ToolInfo> = HashMap::new();
    for entry in snapshot.iter() {
        if let Some(info) = collect_tool_info(&def_map, entry) {
            tools.insert(entry.name(), info);
        }
    }

    let total = tools.len();
    let mut out = page_header("Tools", "Every built-in tool and its parameters.");
    writeln!(
        out,
        r#"Caudra includes {total} built-in tools, with availability depending on the workspace backend.

`plan` reads or replaces the current session's plan.

- `{{"action":"read"}}` reads it. `{{"action":"write","content":"Complete plan document"}}` replaces it. The tool accepts no path, reference, or session selector. It cannot patch, approve, or switch modes.
- Entering `Plan` creates the plan. It survives `Implement` and mode changes, and returning to `Plan` revises the same document.
- The main agent can read and replace the plan in `Plan` and `Build` subject to its profile and [permissions](/docs/permissions/#plan-mode). Foreground and background subagents, including tasks, can only read it.
- Without a plan, `/tools` and `caudra tools` show `plan` as `off` with `{PLAN_REQUIRED}`.

`Implement` and `Clear-and-Implement` capture the validated plan before switching modes or clearing the session. The model receives a `Build` request starting with "Implement the plan from `<path>`." followed by the plan, so no read call is needed. If capture fails, the plan stays available and implementation does not start. `Clear-and-Implement` moves the plan to the new session at the same path and leaves none in the old session.

`memory` reads, writes, and deletes named notes. [`view`, `zoom`, and `search`](/docs/memory/#zoom-and-search) find notes. Writes replace whole notes. Workbench saves check for conflicting revisions."#
    )
    .unwrap();
    write_disabling_section(&mut out);
    write_code_hosted_section(&mut out);

    let mut rendered: HashSet<&str> = HashSet::new();

    for (section_name, tool_names) in SECTIONS {
        let present: Vec<&str> = tool_names
            .iter()
            .copied()
            .filter(|n| tools.contains_key(*n))
            .collect();
        if present.is_empty() {
            continue;
        }
        writeln!(out).unwrap();
        writeln!(out, "## {section_name}").unwrap();
        for note in section_notes(section_name) {
            writeln!(out).unwrap();
            writeln!(out, "{note}").unwrap();
        }
        for name in present {
            let info = tools.get(name).expect("checked above");
            write_tool_entry(&mut out, name, info);
            rendered.insert(name);
        }
    }

    let mut leftovers: Vec<&str> = tools
        .keys()
        .filter(|n| !rendered.contains(*n))
        .copied()
        .collect();
    leftovers.sort_unstable();
    if !leftovers.is_empty() {
        writeln!(out).unwrap();
        writeln!(out, "## Additional tools").unwrap();
        for name in leftovers {
            let info = tools.get(name).expect("checked above");
            write_tool_entry(&mut out, name, info);
        }
    }

    if out.ends_with('\n') {
        out.pop();
    }
    out
}

static DATE_RE: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"\d{4}-\d{2}-\d{2}").expect("valid date regex"));

#[cfg(test)]
mod tests {
    use super::{
        CODE_HOSTED_TOOLS, DATE_PLACEHOLDER, DATE_RE, PLAN_REQUIRED, SECTIONS, extract_default,
        extract_params, generate, load_builtin_registry, module_call, redact_path,
    };
    use serde_json::{Value, json};
    use std::collections::HashSet;
    use test_case::test_case;

    #[test_case(json!({}), "any (JSON)"; "unconstrained_json")]
    #[test_case(json!({"type": "object"}), "object"; "object")]
    #[test_case(json!({"type": "string"}), "string"; "string")]
    #[test_case(json!({"type": "boolean"}), "boolean"; "boolean")]
    fn extracts_parameter_type(mut property: Value, expected: &str) {
        const DESCRIPTION: &str = "JSON Schema (object)";
        property["description"] = json!(DESCRIPTION);
        let schema = json!({"properties": {"output_schema": property, "other": property}});
        let params = extract_params(&schema);
        assert_eq!(params.len(), 2);
        for param in params {
            assert_eq!(param.ty, expected);
            assert_eq!(param.description, DESCRIPTION);
        }
    }

    #[test]
    fn task_reference_preserves_async_guidance_and_schema_contract() {
        const TASK_HEADING: &str = "### `task` {#task}";
        const EXPECTED: &[&str] = &[
            "Delegate a bounded task to an autonomous subagent",
            "`background: true` returns a receipt for independent work",
            "`--print` always waits and omits `background`",
            "[background tasks](/docs/sessions/background-tasks/)",
            "`batch` alone never returns waiting calls early",
            "Resume a task ID only after its current run ends",
            "| `output_schema` | any (JSON) | no | JSON Schema (object)",
        ];
        let page = generate();
        let task = page
            .split_once(TASK_HEADING)
            .expect("task reference")
            .1
            .split("\n### ")
            .next()
            .unwrap();
        for expected in EXPECTED {
            assert!(task.contains(expected), "missing task guidance: {expected}");
        }
    }

    #[test]
    fn plan_reference_preserves_session_plan_and_named_memory() {
        const PLAN_HEADING: &str = "### `plan`";
        const PLAN_ANCHOR: &str = " {#plan}";
        const EXPECTED: &[&str] = &[
            "no path, reference, or session selector",
            "returning to `Plan` revises the same document",
            "The main agent can read and replace the plan in `Plan` and `Build`",
            "Foreground and background subagents, including tasks, can only read it",
            PLAN_REQUIRED,
            "The model receives a `Build` request starting with",
            "If capture fails, the plan stays available and implementation does not start",
            "`Clear-and-Implement` moves the plan to the new session",
            "`memory` reads, writes, and deletes named notes",
            "Workbench saves check for conflicting revisions",
        ];
        let page = generate();
        assert!(
            page.lines()
                .any(|line| line.starts_with(PLAN_HEADING) && line.ends_with(PLAN_ANCHOR))
        );
        for expected in EXPECTED {
            assert!(
                page.contains(expected),
                "missing plan or document contract: {expected}"
            );
        }
        assert!(!page.contains("local_document_"));
        assert!(!page.contains("## Local Documents"));
    }

    #[test]
    fn every_code_hosted_tool_names_its_module_call() {
        let page = generate();
        for tool in CODE_HOSTED_TOOLS {
            let row = format!("| `{tool}` | `{}` |", module_call(tool).unwrap());
            assert!(page.contains(&row), "missing {row}");
        }
    }

    #[test_case("2026-07-05", "YYYY-MM-DD"; "simple date")]
    #[test_case("today is 2026-07-05 here", "today is YYYY-MM-DD here"; "embedded date")]
    #[test_case("v2024-01-15", "vYYYY-MM-DD"; "prefix embedded")]
    #[test_case("2026-7-5", "2026-7-5"; "single digit not matched")]
    #[test_case("no date here", "no date here"; "no date")]
    #[test_case("2026-07-05 and 2025-12-31", "YYYY-MM-DD and YYYY-MM-DD"; "two dates")]
    fn redacts_date(input: &str, expected: &str) {
        // redact_env_and_dates also scrubs HOME/cwd; isolate date logic by
        // calling the regex replacement directly.
        assert_eq!(
            DATE_RE.replace_all(input, DATE_PLACEHOLDER).as_ref(),
            expected
        );
    }

    #[test_case("/home/user/repo", "/home/user", "~", "~/repo"; "path under home")]
    #[test_case("/home/user", "/home/user", "~", "~"; "exact home")]
    #[test_case("/elsewhere", "/home/user", "~", "/elsewhere"; "unrelated path")]
    #[test_case("any", "", "<cwd>", "any"; "empty target no-op")]
    #[test_case("", "/home/user", "~", ""; "empty input")]
    fn redacts_path(input: &str, target: &str, placeholder: &str, expected: &str) {
        assert_eq!(redact_path(input, target, placeholder), expected);
    }

    #[test_case("$(default: foo)", "foo", "$"; "colon form")]
    #[test_case("desc (default bar) suffix", "bar", "desc suffix"; "space form")]
    #[test_case("prefix (default: baz) extra", "baz", "prefix extra"; "in middle")]
    #[test_case("plain description", "", "plain description"; "no default")]
    fn extracts_default(input: &str, expected_default: &str, remaining_prefix: &str) {
        let (default, cleaned) = extract_default(input);
        assert_eq!(default, expected_default);
        assert!(cleaned.starts_with(remaining_prefix), "cleaned: {cleaned}");
    }

    #[test]
    fn sections_partition_registered_tools() {
        let registry = load_builtin_registry();
        let snapshot = registry.iter();
        let registered: HashSet<&str> = snapshot.iter().map(|e| e.name()).collect();

        let mut sectioned: HashSet<&str> = HashSet::new();
        for (_, names) in SECTIONS {
            for &n in *names {
                assert!(
                    registered.contains(n),
                    "SECTIONS references \"{n}\" which isn't a registered tool"
                );
                assert!(sectioned.insert(n), "\"{n}\" appears in multiple sections");
            }
        }

        let unsectioned: Vec<&str> = registered.difference(&sectioned).copied().collect();
        assert!(
            unsectioned.is_empty(),
            "registered tools missing from SECTIONS: {unsectioned:?}"
        );
    }
}
