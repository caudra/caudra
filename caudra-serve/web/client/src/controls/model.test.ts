import type { SessionConfigOption } from "@agentclientprotocol/sdk"
import { expect, test } from "bun:test"

import type { WorkflowRun } from "@/acp/controls"

import { mergedRuns, optionChoices, pendingMode, retryWaitText, runActions } from "@/controls/model"

const RUN_ID = "run-1"

test("the retry wait rounds a partial second up and explains the failed attempt", () => {
  expect(retryWaitText({ attempt: 2, delayMs: 1200, message: "overloaded" })).toBe("Attempt 2 failed: overloaded. Trying again in 2s.")
})

test("a grouped select option lists every value", () => {
  const options = [
    {
      id: "model",
      name: "Model",
      type: "select",
      currentValue: "a",
      options: [
        { group: "one", name: "One", options: [{ value: "a", name: "A" }] },
        { group: "two", name: "Two", options: [{ value: "b", name: "B" }] },
      ],
    },
  ] as SessionConfigOption[]

  expect(optionChoices(options, "model")).toEqual([
    { value: "a", name: "A" },
    { value: "b", name: "B" },
  ])
  expect(optionChoices(options, "effort")).toEqual([])
})

const MODES = (currentValue: string): SessionConfigOption[] => [
  { id: "mode", name: "Mode", type: "select", currentValue, options: [{ value: "build", name: "Build" }, { value: "plan", name: "Plan" }] },
]

test.each<[string, SessionConfigOption[], string | null, ReturnType<typeof pendingMode>]>([
  ["a switch waiting for the work names both modes", MODES("plan"), "build", { selected: "Plan", inForce: "Build" }],
  ["no mode in force named shows nothing", MODES("plan"), null, null],
  ["the selected mode in force shows nothing", MODES("build"), "build", null],
  ["a session without a mode option shows nothing", [], "build", null],
])("%s", (_, options, inForce, expected) => {
  expect(pendingMode(options, inForce)).toEqual(expected)
})


function run(status: string, revision = 1, outbox_pending = false): WorkflowRun {
  return { run_id: RUN_ID, display_name: "Release", status, revision, outbox_pending }
}

test.each([
  ["active", { cancel: true, resume: false, ack: false }],
  ["paused", { cancel: true, resume: true, ack: false }],
  ["budget_limited", { cancel: true, resume: false, ack: false }],
  ["interrupted", { cancel: false, resume: false, ack: false }],
  ["failed", { cancel: false, resume: true, ack: false }],
])("a %s workflow run offers %p", (status, actions) => {
  expect(runActions(run(status))).toEqual(actions)
})

test("a settled run its launcher was not told of awaits an ack", () => {
  expect(runActions(run("completed", 1, true)).ack).toBe(true)
})

test("a runtime snapshot replaces an older listed run but not a newer one", () => {
  expect(mergedRuns([run("active", 2)], { [RUN_ID]: run("completed", 3) })).toEqual([run("completed", 3)])
  expect(mergedRuns([run("completed", 3)], { [RUN_ID]: run("active", 2) })).toEqual([run("completed", 3)])
})
