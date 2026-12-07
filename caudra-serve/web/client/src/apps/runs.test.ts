import { expect, test } from "bun:test"

import { run } from "@/apps/fixture"
import { outcomeUnknown, runOutcome, withNewest, withOlder } from "@/apps/runs"

const key = (item: string) => item

test.each([
  ["a completed run", run(), false],
  ["an unknown_outcome error", run({ status: "failed", outcome: { error: { kind: "unknown_outcome", message: "timed out" }, logs: [] } }), true],
  ["a connection call with an unknown outcome", run({ effects: [{ kind: "connection", role: "tracker", connection: "acme", method: "POST", outcome: "unknown" }] }), true],
  ["a script error", run({ status: "failed", outcome: { error: { kind: "script", message: "boom", line: 3, column: 7 }, logs: ["x"] } }), false],
])("%s is unknown: %p", (_, recorded, unknown) => {
  expect(outcomeUnknown(recorded)).toBe(unknown)
})

test("reads the error a failed run recorded", () => {
  expect(runOutcome(run({ outcome: { error: { kind: "script", message: "boom", line: 3, column: 7 }, logs: ["x"] } }))).toEqual({
    error: { kind: "script", message: "boom", line: 3, column: 7 },
    resultBytes: null,
    logs: ["x"],
  })
})

test("a newer head goes in front and keeps the cursor the older pages reached", () => {
  const loaded = { items: ["r5", "r4", "r3", "r2"], next: "r2" }
  expect(withNewest(loaded, { items: ["r6", "r5", "r4"], next: "r4" }, key)).toEqual({ items: ["r6", "r5", "r4", "r3", "r2"], next: "r2" })
})

test("an older page goes at the tail, past what the list holds already", () => {
  const loaded = { items: ["r5", "r4"], next: "r4" }
  expect(withOlder(loaded, "r4", { items: ["r4", "r3", "r2"], next: "r2" }, key)).toEqual({ items: ["r5", "r4", "r3", "r2"], next: "r2" })
})

test("an older page read before the list started over is dropped", () => {
  const restarted = { items: ["r9", "r8"], next: "r8" }
  expect(withOlder(restarted, "r4", { items: ["r3", "r2"], next: "r2" }, key)).toBeNull()
})

test("a head that shares nothing with what was loaded starts the list over", () => {
  const loaded = { items: ["r2", "r1"], next: "r1" }
  const fresh = { items: ["r9", "r8"], next: "r8" }
  expect(withNewest(loaded, fresh, key)).toEqual(fresh)
})
