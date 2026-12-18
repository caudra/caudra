import { ASSISTANT_LABEL, USER_LABEL, THINKING_LABEL, TOOL_CALL_LABEL, TOOL_RESULT_LABEL, type ReviewSource } from "@/chat/review"
import { copyValue, shownCommand, toolContentText } from "@/chat/tools/model"
import type { MessageItem, ToolItem } from "@/chat/types"

export function reviewOutput(item: ToolItem): string {
  const { call } = item
  const structured = call.structured?.output
  if (structured && "Shell" in structured) {
    const shell = structured.Shell
    return shell.filter ? shell.model_text : [shell.stdout, shell.stderr].filter(Boolean).map((text) => text.replace(/\n$/, "")).join("\n")
  }
  const content = toolContentText(call)
  if (content) return content
  if (call.toolName === "shell" && typeof call.rawOutput === "object" && call.rawOutput !== null) {
    const raw = call.rawOutput as Record<string, unknown>
    return [raw.stdout, raw.stderr].filter((text): text is string => typeof text === "string" && text !== "").map((text) => text.replace(/\n$/, "")).join("\n")
  }
  if (structured && "Plain" in structured) return structured.Plain.text
  return copyValue(call.rawOutput ?? call.tail)
}

export function reviewSources(item: MessageItem | ToolItem, sessionId: string): ReviewSource[] {
  const key = `${sessionId}:${item.key}`
  if (item.type === "message") return [{ key, label: item.role === "user" ? USER_LABEL : item.role === "thought" ? THINKING_LABEL : ASSISTANT_LABEL, text: item.text }]
  const command = item.call.toolName === "shell" ? shownCommand(item.call) : null
  return [
    { key: `${key}:input`, label: TOOL_CALL_LABEL, text: copyValue(command ?? item.call.rawInput) },
    { key: `${key}:output`, label: TOOL_RESULT_LABEL, text: reviewOutput(item), limited: true },
  ]
}
