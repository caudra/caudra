import { expect, test } from "bun:test"

import type { OutputOf } from "@/chat/tools/output"

import { commandLine, hasArguments, mediaBlockLine, phaseLine, rangeLine } from "./bodies"

const RUN: OutputOf<"WorkflowRun"> = {
  run_id: "run-1", display_name: "Review", workflow_name: "review", status: "active", phase: "Check", phases: ["Plan", "Check"],
  phase_history: [{ title: "Plan", started_at: 1 }], agent_budget: 4, usage: { agents_admitted: 1, tokens_used: 10 }, roster: [], logs: [], created_at: 1, updated_at: 2,
}

test.each<[string, number, number, number, string]>([
  ["a range", 12, 4, 88, "Lines 12–15 of 88"],
  ["an empty read", 1, 0, 1200, `${(1200).toLocaleString()} lines in file`],
])("%s says what it covers of the file", (_name, start, count, total, expected) => {
  expect(rangeLine(start, count, total)).toBe(expected)
})

test("a command the environment lacks is marked missing, with no version", () => {
  expect(commandLine({ id: "rg", available: false, version: null })).toBe("× rg ")
})

test("a workflow phase is marked once the run reached it", () => {
  expect(RUN.phases.map((phase) => phaseLine(RUN, phase))).toEqual(["✓ Plan", "○ Check"])
})

test("an MCP image names its size and type, and a sound without a type its size alone", () => {
  expect([mediaBlockLine({ kind: "image", bytes: 2048, mime_type: "image/png" }), mediaBlockLine({ kind: "audio", bytes: 5 })]).toEqual([`image · ${(2048).toLocaleString()} bytes · image/png`, "audio · 5 bytes"])
})

test.each<[string, unknown, boolean]>([
  ["no input", undefined, false],
  ["an empty object", {}, false],
  ["an object with a key", { query: "x" }, true],
  ["a bare string", "x", true],
])("%s counts as arguments only when it says something", (_name, input, shown) => {
  expect(hasArguments(input)).toBe(shown)
})
