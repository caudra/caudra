import { describe, expect, test } from "bun:test"
import { MAX_CONTEXT_BYTES, byteLength } from "@/composer/draft"
import {
  EMPTY_CONSOLE,
  MAX_CONSOLE_ENTRIES,
  consoleContext,
  consoleLevel,
  consoleLog,
  levelCounts,
  shownLines,
  type ConsoleAction,
  type ConsoleLog
} from "./console"

const TAB = "tab_github-pulls"
const OTHER = "9B2E"
const PAGE = "http://127.0.0.1:5173/"
const SCRIPT = "http://127.0.0.1:5173/main.js"

const entry = (level: string, text: string) => ({ level, text, url: SCRIPT, ts: 1 })
const run = (actions: ConsoleAction[], log: ConsoleLog = EMPTY_CONSOLE) =>
  actions.reduce(consoleLog, log)

describe("console log", () => {
  test.each([
    ["error", "error"],
    ["assert", "error"],
    ["warning", "warning"],
    ["warn", "warning"],
    ["log", "info"],
    ["debug", "info"],
    ["verbose", "info"]
  ] as const)("files %s as %s", (level, expected) => {
    expect(consoleLevel(level)).toBe(expected)
  })

  test("keeps the newest entries per tab up to the cap", () => {
    const log = run([
      ...Array.from({ length: MAX_CONSOLE_ENTRIES + 5 }, (_, index) => ({
        type: "add" as const,
        tab: TAB,
        entry: entry("log", `line ${index}`)
      })),
      { type: "add", tab: OTHER, entry: entry("error", "other tab") }
    ])
    expect(log.tabs[TAB]).toHaveLength(MAX_CONSOLE_ENTRIES)
    expect(log.tabs[TAB][0].text).toBe("line 5")
    expect(log.tabs[TAB].at(-1)!.text).toBe(`line ${MAX_CONSOLE_ENTRIES + 4}`)
    expect(log.tabs[OTHER].map((line) => line.text)).toEqual(["other tab"])
    expect(new Set([...log.tabs[TAB], ...log.tabs[OTHER]].map((line) => line.id)).size).toBe(
      MAX_CONSOLE_ENTRIES + 1
    )
  })

  test("clears one tab and forgets closed tabs", () => {
    const filled = run([
      { type: "add", tab: TAB, entry: entry("error", "boom") },
      { type: "add", tab: OTHER, entry: entry("warning", "careful") }
    ])
    expect(run([{ type: "clear", tab: TAB }], filled).tabs).toEqual({
      [TAB]: [],
      [OTHER]: filled.tabs[OTHER]
    })
    expect(Object.keys(run([{ type: "keep", tabs: [OTHER] }], filled).tabs)).toEqual([OTHER])
    expect(run([{ type: "keep", tabs: [TAB, OTHER] }], filled)).toBe(filled)
  })

  test.each([
    ["all", ["boom", "careful", "hello"]],
    ["error", ["boom"]],
    ["warning", ["careful"]],
    ["info", ["hello"]]
  ] as const)("filters %s", (filter, expected) => {
    const lines = run([
      { type: "add", tab: TAB, entry: entry("error", "boom") },
      { type: "add", tab: TAB, entry: entry("warning", "careful") },
      { type: "add", tab: TAB, entry: entry("log", "hello") }
    ]).tabs[TAB]
    expect(shownLines(lines, filter).map((line) => line.text)).toEqual([...expected])
    expect(levelCounts(lines)).toEqual({ error: 1, warning: 1, info: 1 })
  })

  test("cites an entry as a browser chip within the chip cap", () => {
    const [line] = run([
      {
        type: "add",
        tab: TAB,
        entry: entry("error", `Uncaught TypeError\n${"界".repeat(MAX_CONTEXT_BYTES)}`)
      }
    ]).tabs[TAB]
    const context = consoleContext(line, PAGE)
    expect(context.label).toStartWith("Console error: Uncaught TypeError")
    expect(context.label).not.toContain("\n")
    expect(context.text).toStartWith(`Browser console error from ${SCRIPT}:\nUncaught TypeError`)
    expect(byteLength(context.text)).toBeLessThanOrEqual(MAX_CONTEXT_BYTES)
    expect(context.source).toEqual({ kind: "browser", uri: PAGE })
  })
})
