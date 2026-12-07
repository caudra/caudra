import type { CardHints } from "@/acp/structured"

/** What a run of calls of one kind adds up to in a work summary. */
export type WorkKind = "read" | "search" | "fetch" | "command" | "lookup"

interface ToolMetadata {
  /** How a run of these calls is summed up. A call without one never joins a run. */
  work?: WorkKind
  /** Its target is a literal path, pattern, command or address, set in a mono face. */
  literal?: boolean
  /** What its arguments read as while the model writes them: the command it
   * will run, or a snippet the code body draws. */
  drafts?: "command" | "snippet"
  /** Its verb in each tense, as the server's card table has it, for a call that
   * comes without a card: one made inside a batch or a snippet. */
  verbs?: Verbs
  /** It can run long, so its row shows a clock while it runs and its time once done. */
  timed?: true
}

export type Verbs = NonNullable<CardHints["verbs"]>

const inflected = (plain: string, present: string, past: string): Verbs => ({ plain, present, past })
const READ = inflected("Read", "Reading", "Read")
const RUN = inflected("Run", "Running", "Ran")
const ASK = inflected("Ask", "Asking", "Asked")

/** By the family the server names a row with, or by tool name where it names none.
 * What a call's body draws is chosen by its output's kind, in `tools/bodies/registry.ts`. */
const ROWS = {
  file_read: { icon: "FileTextIcon", work: "read", literal: true, verbs: READ },
  file_glob: { icon: "FolderSearchIcon", work: "search", literal: true, verbs: inflected("Find", "Finding", "Found") },
  file_grep: { icon: "TextSearchIcon", work: "search", literal: true, verbs: inflected("Grep", "Grepping", "Grepped") },
  file_write: { icon: "FilePlusIcon", literal: true, verbs: inflected("Write", "Writing", "Wrote") },
  file_edit: { icon: "FilePenIcon", literal: true, verbs: inflected("Edit", "Editing", "Edited") },
  file_apply_patch: { icon: "FileDiffIcon", literal: true, verbs: inflected("Patch", "Patching", "Patched") },
  file_index: { icon: "ListTreeIcon", work: "read", literal: true, verbs: inflected("Index", "Indexing", "Indexed") },
  websearch: { icon: "SearchIcon", work: "search", verbs: inflected("Search", "Searching", "Searched") },
  webfetch: { icon: "GlobeIcon", work: "fetch", literal: true, verbs: inflected("Fetch", "Fetching", "Fetched") },
  tool_output: { icon: "ScrollTextIcon", work: "lookup", verbs: inflected("Retrieve output", "Retrieving output", "Retrieved output") },
  shell: { icon: "SquareTerminalIcon", work: "command", literal: true, drafts: "command", verbs: RUN, timed: true },
  python_execution: { icon: "SigmaIcon", verbs: inflected("Compute", "Computing", "Computed"), timed: true },
  source_code_context: { icon: "LocateIcon", work: "search", verbs: inflected("Locate", "Locating", "Located") },
  source_code_refs: { icon: "WaypointsIcon", work: "search", literal: true, verbs: inflected("Trace", "Tracing", "Traced") },
  execution_environment: { icon: "CpuIcon", work: "lookup", verbs: inflected("Inspect", "Inspecting", "Inspected") },
  task: { icon: "BotIcon", verbs: inflected("Delegate", "Delegating", "Delegated"), timed: true },
  task_control: { icon: "ActivityIcon" },
  // Transcripts from releases before hooks hold calls of the retired automation tool.
  automation: { icon: "RepeatIcon" },
  batch: { icon: "LayersIcon", verbs: inflected("Batch", "Batching", "Batched") },
  todo_write: { icon: "ListTodoIcon", verbs: inflected("Update", "Updating", "Updated") },
  skill: { icon: "BookOpenIcon", work: "lookup", verbs: inflected("Load skill", "Loading skill", "Skill loaded") },
  question: { icon: "MessageCircleQuestionIcon", verbs: ASK },
  request_secret: { icon: "KeyRoundIcon", verbs: ASK },
  report_to_parent: { icon: "FlagIcon", verbs: inflected("Report", "Reporting", "Reported") },
  structured_output: { icon: "CornerDownLeftIcon", verbs: inflected("Return result", "Returning result", "Returned result") },
  memory: { icon: "BookMarkedIcon", work: "lookup" },
  sessions: { icon: "HistoryIcon", work: "lookup" },
  list_sessions: { icon: "UsersIcon" },
  send_message: { icon: "UsersIcon" },
  publish_message: { icon: "UsersIcon" },
  read_topic: { icon: "UsersIcon" },
  work_assignment: { icon: "UsersIcon" },
  view_image: { icon: "ImageIcon", literal: true, verbs: inflected("View", "Viewing", "Viewed") },
  image_generate: { icon: "ImagePlusIcon", verbs: inflected("Generate image", "Generating image", "Generated image"), timed: true },
  code: { icon: "BracesIcon", drafts: "snippet", verbs: inflected("Run code", "Running code", "Ran code"), timed: true },
} as const satisfies Record<string, ToolMetadata & { icon: string }>

export type ToolEntry = ToolMetadata & { icon: (typeof ROWS)[keyof typeof ROWS]["icon"] | "WrenchIcon" | "PlugIcon" }
const ENTRIES: Readonly<Record<string, ToolEntry>> = ROWS
const GENERIC: ToolEntry = { icon: "WrenchIcon" }
const MCP: ToolEntry = { icon: "PlugIcon", timed: true }
/** How an MCP server's tool reaches the agent: `mcp__server__tool`, or `server.tool`. */
const MCP_NAME = /^mcp__|__|\./
const NAME_SEPARATORS = /[_\-.]+/g

/** The row entry for a call: by its family, else its tool name, else a generic one. */
export function toolEntry(family: string | null | undefined, toolName: string | null): ToolEntry {
  return (
    (family ? ENTRIES[family] : undefined) ??
    (toolName === null ? undefined : (ENTRIES[toolName] ?? (MCP_NAME.test(toolName) ? MCP : undefined))) ??
    GENERIC
  )
}

/** Whether `toolName` is one of Caudra's own tools, which has a row of its own. */
export function ownTool(toolName: string): boolean {
  return Object.hasOwn(ENTRIES, toolName)
}

/** Whether a call's `command` argument is a command it runs: a shell's, or one
 * of a tool without a row of its own. A known tool's `command` names an
 * action, as memory's `write` does. */
export function runsCommand(family: string | null | undefined, toolName: string | null): boolean {
  const entry = toolEntry(family, toolName)
  return entry.drafts === "command" || entry === GENERIC || entry === MCP
}

/** The verb a tool with no row of its own reads as: its name, said as words. */
export function fallbackVerb(toolName: string | null): string {
  const last = toolName?.split(/__|\./).findLast((part) => part !== "") ?? ""
  const words = last.replace(NAME_SEPARATORS, " ").trim()
  return words === "" ? "Tool call" : words[0].toUpperCase() + words.slice(1)
}
