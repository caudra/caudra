import type { OutputOf } from "@/chat/tools/output"

export const PICKED = "Picked"
export const NOT_PICKED = "Not picked"
export const AUTOPILOT = "Autopilot"
export const NOTE = "Note"
export const ARGUMENTS = "Arguments"
export const NO_TASKS = "No tasks."
export const NO_COMMISSIONS = "No commissions."
export const PARSE_ERROR = "Some syntax could not be parsed."
export const INDEX_TRUNCATED = "Index truncated."
const AVAILABLE_MARK = "✓"
const MISSING_MARK = "×"

type McpMedia = Extract<OutputOf<"Mcp">["blocks"][number], { kind: "image" | "audio" }>
type Task = OutputOf<"Tasks">[number]

/** The language a file's name says it is written in, by its extension. */
export function languageOf(path: string): string | undefined {
  return path.split(".").at(-1)
}

/** The range a read covers, and of how much. */
export function rangeLine(start: number, count: number, total: number): string {
  if (count === 0) return `${total.toLocaleString()} lines in file`
  return `Lines ${start.toLocaleString()}–${(start + count - 1).toLocaleString()} of ${total.toLocaleString()}`
}

/** A memory note by its name and its size. */
export function noteTitle(note: { name: string; tokens: number }): string {
  return `${note.name} · ${note.tokens} tokens`
}

export function memorySearch(query: string): string {
  return `Search · ${query}`
}

/** Where a search hit lives: nothing for the project's own memory, else its shared collection. */
export function hitCollection(collection: string | undefined): string {
  return collection === undefined ? "" : ` · in ${collection}`
}

/** A command the environment looked for: whether it is there, and its version. */
export function commandLine(command: OutputOf<"Environment">["commands"][number]): string {
  return `${command.available ? AVAILABLE_MARK : MISSING_MARK} ${command.id} ${command.version ?? ""}`
}

export function taskIds(task: Task): string {
  return `${task.task_id} · ${task.root_call_id}`
}

/** What a task printed, by its length, ahead of the handle it reads under. */
export function taskOutput(ref: NonNullable<Task["output_ref"]>): string {
  return `Output · ${ref.line_count} lines`
}

/** An image or a sound an MCP tool answered with, by its kind and size. */
export function mediaBlockLine(block: McpMedia): string {
  return `${block.kind} · ${block.bytes.toLocaleString()} bytes${block.mime_type ? ` · ${block.mime_type}` : ""}`
}

/** Whether an MCP call was given any arguments worth showing. */
export function hasArguments(input: unknown): boolean {
  return input != null && (typeof input !== "object" || Object.keys(input).length > 0)
}
