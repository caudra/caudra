import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { subagentReport } from "./meta"

const NESTED = JSON.parse(readFileSync(new URL("../../../src/acp/fixtures/subagent-spawned-nested.json", import.meta.url), "utf8")).params
const STARTED_SECONDS = 1_763_020_800

test("a nested child's spawned names the delegating child's session and its start in milliseconds", () => {
  expect(subagentReport(NESTED)).toMatchObject({ parentSessionId: "s1/task_a", parentToolCallId: "call_9", startedAt: STARTED_SECONDS * 1000 })
})

test.each<[string, unknown]>([
  ["absent", undefined],
  ["negative", -1],
  ["fractional", 1.5],
  ["a string", "1763020800"],
])("a start that is %s reads as unknown", (_name, startedAt) => {
  expect(subagentReport({ ...NESTED, startedAt })?.startedAt).toBeUndefined()
})
