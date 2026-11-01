import type { ChatItem, ToolItem } from "@/chat/types"

export type TimelineRow =
  | {
      kind:
        | "message"
        | "thinking"
        | "live-tool"
        | "turn-fold"
        | "compaction"
        | "notice"
        | "plan"
        | "subagent"
        | "ask"
        | "interruption"
      key: string
      item: ChatItem
    }
  | {
      kind: "work-group"
      key: string
      tools: ToolItem[]
      summary: string
      active: boolean
      failed: boolean
    }

const GROUP_LIMIT = 50
const PROMPT_KEY = "user:"
const WORK_LABELS: Record<string, [string, string, string]> = {
  file_read: ["Read", "file", "files"],
  file_grep: ["Searched", "time", "times"],
  file_glob: ["Listed", "directory", "directories"],
  file_index: ["Indexed", "file", "files"]
}

export function promptMessageId(key: string): string | null {
  return key.startsWith(PROMPT_KEY) ? key.slice(PROMPT_KEY.length) : null
}

export function workSummary(tools: readonly ToolItem[]): string {
  const counts = new Map<string, number>()
  for (const tool of tools) {
    const name = tool.call.toolName ?? "tool"
    counts.set(name, (counts.get(name) ?? 0) + 1)
  }
  return [...counts]
    .map(([name, count]) => {
      const label = WORK_LABELS[name]
      return label ? `${label[0]} ${count} ${label[count === 1 ? 1 : 2]}` : `${name} × ${count}`
    })
    .join(", ")
}

function kind(item: ChatItem): Exclude<TimelineRow["kind"], "work-group"> {
  if (item.type === "message") return item.role === "thought" ? "thinking" : "message"
  if (item.type === "tool") return "live-tool"
  if (item.type === "task") return "subagent"
  if (item.type === "usage") return "turn-fold"
  if (item.type === "deferred-event") return "notice"
  if (item.type === "notice" && item.text === "Stopped.") return "interruption"
  return item.type
}

export function timelineProjection() {
  const singles = new WeakMap<ChatItem, TimelineRow>()
  let previous = new Map<string, Extract<TimelineRow, { kind: "work-group" }>>()
  const grouping = new Map<string, string | null>()
  return (items: readonly ChatItem[]): TimelineRow[] => {
    const rows: TimelineRow[] = []
    const groups = new Map<string, Extract<TimelineRow, { kind: "work-group" }>>()
    let pending: ToolItem[] = []
    const flush = () => {
      if (!pending.length) return
      const key = grouping.get(pending[0].key)!
      const old = previous.get(key)
      const row =
        old &&
        old.tools.length === pending.length &&
        pending.every((item, index) => old.tools[index] === item)
          ? old
          : {
              kind: "work-group" as const,
              key,
              tools: pending,
              summary: workSummary(pending),
              active: pending.some(
                (item) => item.call.status === "pending" || item.call.status === "in_progress"
              ),
              failed: pending.some(
                (item) => item.call.status === "failed" || item.call.status === "interrupted"
              )
            }
      rows.push(row)
      groups.set(key, row)
      pending = []
    }
    for (const item of items) {
      if (!grouping.has(item.key))
        grouping.set(
          item.key,
          item.type === "tool" &&
            !!item.call.structured?.card?.collapsed &&
            !item.call.structured.card.write
            ? pending.length
              ? grouping.get(pending[0].key)!
              : `work:${item.key}`
            : null
        )
      const group = grouping.get(item.key)
      if (item.type === "tool" && group) {
        if (pending.length && grouping.get(pending[0].key) !== group) flush()
        pending.push(item)
        if (pending.length === GROUP_LIMIT) flush()
        continue
      }
      flush()
      let row = singles.get(item)
      if (!row) {
        row = { kind: kind(item), key: item.key, item }
        singles.set(item, row)
      }
      rows.push(row)
    }
    flush()
    previous = groups
    return rows
  }
}

export function rowText(row: TimelineRow): string {
  if (row.kind === "work-group")
    return `${row.summary} ${row.tools.map((tool) => tool.call.title).join(" ")}`
  const item = row.item
  if (item.type === "message" || item.type === "notice") return item.text
  if (item.type === "tool") return `${item.call.toolName} ${item.call.title}`
  if (item.type === "plan") return item.entries.map((entry) => entry.content).join(" ")
  if (item.type === "subagent") return `${item.subagent.label} ${item.subagent.activity ?? ""}`
  if (item.type === "task")
    return `${item.task.command ?? item.task.taskId} ${item.task.output ?? ""}`
  return ""
}
