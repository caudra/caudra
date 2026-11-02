import type { SessionConfigOption } from "@agentclientprotocol/sdk"
import { expect, test } from "bun:test"

import type { WorkflowRun } from "@/acp/controls"
import { mergedRuns, offersControls, optionChoices, runActions } from "@/controls/model"
import {
  ADOPTION_DOES_NOT_ADVERTISE_A_FORK_WITHOUT_OWNER_HANDOFF,
  HEADLESS_SESSION_FEATURES_EXCLUDE_CONTROLS_ITS_GATE_REFUSES,
} from "@/test/owner-agent"

const RUN_ID = "run-1"

function run(status: string, revision = 1, outbox_pending = false): WorkflowRun {
  return { run_id: RUN_ID, display_name: "Release", status, revision, outbox_pending }
}

test.each([
  [HEADLESS_SESSION_FEATURES_EXCLUDE_CONTROLS_ITS_GATE_REFUSES, false],
  [ADOPTION_DOES_NOT_ADVERTISE_A_FORK_WITHOUT_OWNER_HANDOFF, true],
  [["workflow"], true],
])("controls %p open the panel: %p", (features, offered) => {
  expect(offersControls(features)).toBe(offered)
})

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
