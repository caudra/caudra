import { expect, test } from "bun:test"

import type { BatchEntry, StructuredTool, ToolPreview } from "@/acp/structured"

import { kindOf, moreEntries, shownOf, type Shown } from "./output"

const NOTHING: ToolPreview = { preview: null, size: null, body: null, roster: null, todos: null, patch: null, delegations: [], complete: false }
const ENTRY: BatchEntry = { tool: "shell", effect: "mutating", summary: "cargo build", status: "Running" }
const BODY = "return 1"
const PLAIN = { Plain: { text: "done" } }
const MARKDOWN_CARD = { collapsed: false, compact: false, write: true, row: false, live: "markdown", label: "Plan" } as const

test.each<[string, StructuredTool | undefined, "command" | "snippet" | undefined, Shown]>([
  ["no structure", undefined, undefined, null],
  ["a settled output", { output: PLAIN }, undefined, { kind: "output", output: PLAIN, proposed: false }],
  ["a batch's roster", { preview: { ...NOTHING, roster: [ENTRY] } }, undefined, { kind: "output", output: { Batch: { entries: [ENTRY], text: "" } }, proposed: true }],
  ["a snippet being written", { preview: { ...NOTHING, body: BODY } }, "snippet", { kind: "output", output: { Code: { code: BODY, outcome: { status: "running" } } }, proposed: true }],
  ["a command being written", { preview: { ...NOTHING, body: BODY } }, "command", null],
  ["a script being written", { preview: { ...NOTHING, body: BODY } }, undefined, { kind: "script", text: BODY }],
  ["a Markdown draft", { preview: { ...NOTHING, body: BODY }, card: MARKDOWN_CARD }, undefined, { kind: "output", output: { Markdown: { text: BODY } }, proposed: true }],
])("%s shows as its output would", (_, structured, drafts, shown) => {
  expect(shownOf(structured, drafts)).toEqual(shown)
})

test("an output's kind is its one key, and more entries say how many remain", () => {
  expect(kindOf(PLAIN)).toBe("Plain")
  expect(moreEntries(3)).toBe("Show more · 3 remaining")
})
