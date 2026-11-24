import type { SessionConfigOption } from "@agentclientprotocol/sdk"
import { expect, test } from "bun:test"

import { optionChoices, pendingMode, retryWaitText } from "@/controls/model"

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
