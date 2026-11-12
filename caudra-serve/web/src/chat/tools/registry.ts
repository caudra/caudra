import {
  ActivityIcon,
  BookMarkedIcon,
  BookOpenIcon,
  BotIcon,
  BracesIcon,
  CornerDownLeftIcon,
  CpuIcon,
  FileDiffIcon,
  FilePenIcon,
  FilePlusIcon,
  FileTextIcon,
  FlagIcon,
  FolderSearchIcon,
  GlobeIcon,
  HistoryIcon,
  ImageIcon,
  ImagePlusIcon,
  KeyRoundIcon,
  LayersIcon,
  ListTodoIcon,
  ListTreeIcon,
  LocateIcon,
  MessageCircleQuestionIcon,
  PlugIcon,
  RepeatIcon,
  ScrollTextIcon,
  SearchIcon,
  SigmaIcon,
  SquareTerminalIcon,
  TextSearchIcon,
  UsersIcon,
  WaypointsIcon,
  WorkflowIcon,
  WrenchIcon,
  type LucideIcon,
} from "lucide-react"

/** What a run of calls of one kind adds up to in a work summary. */
export type WorkKind = "read" | "search" | "fetch" | "command" | "lookup"

export interface ToolEntry {
  icon: LucideIcon
  /** How a run of these calls is summed up. A call without one never joins a run. */
  work?: WorkKind
  /** Its target is a literal path, pattern, command or address, set in a mono face. */
  literal?: boolean
}

/** By the family the server names a row with, or by tool name where it names none. */
const ENTRIES: Readonly<Record<string, ToolEntry>> = {
  file_read: { icon: FileTextIcon, work: "read", literal: true },
  file_glob: { icon: FolderSearchIcon, work: "search", literal: true },
  file_grep: { icon: TextSearchIcon, work: "search", literal: true },
  file_write: { icon: FilePlusIcon, literal: true },
  file_edit: { icon: FilePenIcon, literal: true },
  file_apply_patch: { icon: FileDiffIcon, literal: true },
  file_index: { icon: ListTreeIcon, work: "read", literal: true },
  websearch: { icon: SearchIcon, work: "search" },
  webfetch: { icon: GlobeIcon, work: "fetch", literal: true },
  tool_output: { icon: ScrollTextIcon, work: "lookup" },
  shell: { icon: SquareTerminalIcon, work: "command", literal: true },
  python_execution: { icon: SigmaIcon },
  source_code_context: { icon: LocateIcon, work: "search" },
  source_code_refs: { icon: WaypointsIcon, work: "search", literal: true },
  execution_environment: { icon: CpuIcon, work: "lookup" },
  task: { icon: BotIcon },
  task_control: { icon: ActivityIcon },
  workflow: { icon: WorkflowIcon },
  automation: { icon: RepeatIcon },
  batch: { icon: LayersIcon },
  todo_write: { icon: ListTodoIcon },
  skill: { icon: BookOpenIcon, work: "lookup" },
  question: { icon: MessageCircleQuestionIcon },
  request_secret: { icon: KeyRoundIcon },
  report_to_parent: { icon: FlagIcon },
  structured_output: { icon: CornerDownLeftIcon },
  memory: { icon: BookMarkedIcon, work: "lookup" },
  sessions: { icon: HistoryIcon, work: "lookup" },
  list_sessions: { icon: UsersIcon },
  send_message: { icon: UsersIcon },
  publish_message: { icon: UsersIcon },
  read_topic: { icon: UsersIcon },
  work_assignment: { icon: UsersIcon },
  view_image: { icon: ImageIcon, literal: true },
  image_generate: { icon: ImagePlusIcon },
  code: { icon: BracesIcon },
}
const GENERIC: ToolEntry = { icon: WrenchIcon }
const MCP: ToolEntry = { icon: PlugIcon }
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

/** The verb a tool with no row of its own reads as: its name, said as words. */
export function fallbackVerb(toolName: string | null): string {
  const last = toolName?.split(/__|\./).findLast((part) => part !== "") ?? ""
  const words = last.replace(NAME_SEPARATORS, " ").trim()
  return words === "" ? "Tool call" : words[0].toUpperCase() + words.slice(1)
}
