import type { DeferredOutput, StructuredTool, ToolOutput } from "@/acp/structured"
import type { ToolEntry } from "@/chat/tools/registry"

type Keys<T> = T extends unknown ? keyof T : never
export type OutputKind = Keys<ToolOutput>
export type OutputOf<K extends OutputKind> = K extends unknown ? Extract<ToolOutput, Record<K, unknown>>[K] : never

/** Past this many calls inside calls, a body names the depth instead of drawing it. */
export const MAX_NESTING = 8
export const TOO_DEEP = "Calls nested deeper than this are not shown."
export const PAGE_ENTRIES = 50
const RUNNING = { status: "running" } as const
const KIB = 1024
const MIB = KIB * KIB
export const COMMAND_LANGUAGE = "shellscript"
/** What a call's script names the shell, the shell tool's own `bash` among them. */
const SHELL_LANGUAGES = new Set([COMMAND_LANGUAGE, "bash", "sh", "zsh"])
/** The language a drafted script or result is written in, by tool. Anything else, an image prompt, is text. */
export const SCRIPT_LANGUAGES: Readonly<Record<string, string>> = { python_execution: "python", structured_output: "json" }
/** The language of text that is no code. */
export const PLAIN = "text"

export function isShellLanguage(language: string): boolean {
  return SHELL_LANGUAGES.has(language.toLowerCase())
}

export function kindOf(output: ToolOutput): OutputKind {
  return Object.keys(output)[0] as OutputKind
}

export function byteSize(bytes: number): string {
  if (bytes < KIB) return `${bytes} bytes`
  if (bytes < MIB) return `${Math.ceil(bytes / KIB).toLocaleString()} KiB`
  return `${(bytes / MIB).toFixed(1)} MiB`
}

/** The offer of the `remaining` entries a list holds past those it shows. */
export function moreEntries(remaining: number): string {
  return `Show more · ${remaining} remaining`
}

/** What a call's body shows: its output, else what the server previews of it
 * while the model writes it, in the shape its output will take, so the
 * preview becomes the result in place. */
export type Shown =
  | { kind: "deferred"; deferred: DeferredOutput }
  | { kind: "output"; output: ToolOutput; proposed: boolean }
  | { kind: "script"; text: string }
  | null

export function shownOf(structured: StructuredTool | undefined, drafts: ToolEntry["drafts"]): Shown {
  const output = structured?.output
  if (output) return "deferred" in output ? { kind: "deferred", deferred: output } : { kind: "output", output, proposed: false }
  const preview = structured?.preview
  if (!preview) return null
  if ("deferred" in preview) return { kind: "deferred", deferred: preview }
  if (preview.patch?.length) return { kind: "output", output: { Patch: { files: preview.patch } }, proposed: true }
  if (preview.todos) return { kind: "output", output: { TodoList: preview.todos }, proposed: true }
  if (preview.roster) return { kind: "output", output: { Batch: { entries: preview.roster, text: "" } }, proposed: true }
  if (!preview.body || drafts === "command") return null
  if (drafts === "snippet") return { kind: "output", output: { Code: { code: preview.body, outcome: RUNNING } }, proposed: true }
  return structured.card?.live === "markdown" ? { kind: "output", output: { Markdown: { text: preview.body } }, proposed: true } : { kind: "script", text: preview.body }
}
