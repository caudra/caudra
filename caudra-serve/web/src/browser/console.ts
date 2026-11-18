import { MAX_CONTEXT_BYTES, type Context } from "@/composer/draft"
import { clip, clipBytes, oneLine } from "@/lib/clip"
import type { ServerMessage } from "@/browser/schema"

export const MAX_CONSOLE_ENTRIES = 300
const MAX_CONSOLE_TEXT_CHARS = 8000
const MAX_CITE_LABEL_CHARS = 48
const ERROR_LEVELS = new Set(["error", "assert"])
const WARNING_LEVELS = new Set(["warning", "warn"])

export type ConsoleLevel = "error" | "warning" | "info"
export type ConsoleFilter = ConsoleLevel | "all"
type Entry = Extract<ServerMessage, { type: "console" }>["entry"]
export interface ConsoleLine {
  id: number
  level: ConsoleLevel
  text: string
  url: string | null
  ts: number
}
export interface ConsoleLog {
  next: number
  tabs: Record<string, ConsoleLine[]>
}
export type ConsoleAction =
  | { type: "add"; tab: string; entry: Entry }
  | { type: "clear"; tab: string }
  | { type: "keep"; tabs: string[] }

export const EMPTY_CONSOLE: ConsoleLog = { next: 0, tabs: {} }

export function consoleLevel(level: string): ConsoleLevel {
  return ERROR_LEVELS.has(level) ? "error" : WARNING_LEVELS.has(level) ? "warning" : "info"
}

export function consoleLog(log: ConsoleLog, action: ConsoleAction): ConsoleLog {
  switch (action.type) {
    case "add": {
      const { level, text, url, ts } = action.entry
      const line = {
        id: log.next,
        level: consoleLevel(level),
        text: clip(text, MAX_CONSOLE_TEXT_CHARS),
        url,
        ts
      }
      const lines = [...(log.tabs[action.tab] ?? []), line].slice(-MAX_CONSOLE_ENTRIES)
      return { next: log.next + 1, tabs: { ...log.tabs, [action.tab]: lines } }
    }
    case "clear":
      return { ...log, tabs: { ...log.tabs, [action.tab]: [] } }
    case "keep": {
      const kept = Object.entries(log.tabs).filter(([tab]) => action.tabs.includes(tab))
      return kept.length === Object.keys(log.tabs).length
        ? log
        : { ...log, tabs: Object.fromEntries(kept) }
    }
  }
}

export function shownLines(lines: ConsoleLine[], filter: ConsoleFilter) {
  return filter === "all" ? lines : lines.filter((line) => line.level === filter)
}

export function levelCounts(lines: ConsoleLine[]) {
  const counts: Record<ConsoleLevel, number> = { error: 0, warning: 0, info: 0 }
  for (const line of lines) counts[line.level]++
  return counts
}

export function consoleContext(line: ConsoleLine, page: string): Context {
  return {
    label: oneLine(`Console ${line.level}: ${line.text}`, MAX_CITE_LABEL_CHARS),
    text: clipBytes(
      `Browser console ${line.level}${line.url ? ` from ${line.url}` : ""}:\n${line.text}`,
      MAX_CONTEXT_BYTES
    ),
    source: { kind: "browser", uri: page }
  }
}
