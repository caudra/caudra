import { expect, test } from "bun:test"

import type { Computer, ComputerState, Lifecycle } from "@/computers/api"
import { ALREADY_RUNNING, ALREADY_STOPPED, DISCARD_INSTEAD, NOT_READY, powerOutcome, powerSkip, powerSummary, type PowerAction } from "@/computers/bulk"

function computer(state: ComputerState, kind: Lifecycle["kind"] = "independent"): Pick<Computer, "state" | "lifecycle"> {
  return { state, lifecycle: { kind, template: null, pinned: null, system: null, boot: 1, revision: 1, pending: null, deadline_ms: null } }
}

test.each<[string, Pick<Computer, "state" | "lifecycle">, PowerAction, string | null]>([
  ["stopped", computer("stopped"), "start", null],
  ["crashed", computer("crashed"), "start", null],
  ["running", computer("running"), "start", ALREADY_RUNNING],
  ["creating", computer("creating"), "start", NOT_READY],
  ["running", computer("running"), "stop", null],
  ["paused", computer("paused"), "stop", null],
  ["stopped", computer("stopped"), "stop", ALREADY_STOPPED],
  ["disposable", computer("running", "disposable"), "stop", DISCARD_INSTEAD],
  ["creating", computer("creating"), "stop", NOT_READY],
])("a %s computer asked to %s is skipped for %p", (_, chosen, action, reason) => {
  expect(powerSkip(chosen, action)).toBe(reason)
})

test("a bulk start reads as how many came out each way", () => {
  const outcomes = [powerOutcome("a", null), powerOutcome("b", { error: "no room", reason: null }), powerOutcome("c", null), { name: "d", outcome: "skipped" as const, reason: ALREADY_RUNNING }]
  expect(powerSummary("start", outcomes)).toBe("2 started, 1 failed, 1 skipped")
  expect(powerSummary("stop", outcomes.slice(0, 1))).toBe("1 stopped")
  expect(outcomes[1]).toEqual({ name: "b", outcome: "failed", reason: "no room" })
})
