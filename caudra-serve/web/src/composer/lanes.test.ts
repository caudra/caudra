import { expect, test } from "bun:test"

import type { OwnerQueueItem, QueueLane } from "@/acp/controls"
import { laneActions, otherDelivery } from "@/composer/lanes"

function entry(lane: QueueLane, editing = false): OwnerQueueItem {
  return { id: 1, messageId: "m1", lane, controller: null, summary: "next", editing }
}

test.each<[QueueLane, boolean, boolean, string[]]>([
  ["queue", true, true, ["steer", "interrupt"]],
  ["steer", true, true, ["queue", "interrupt"]],
  ["held", true, true, []],
  ["interrupt", false, false, []],
  ["compact", false, false, []],
  ["submitted", false, false, []],
])("an entry in %p edits %p, moves %p, and changes to %p", (lane, edit, move, admissions) => {
  expect(laneActions(entry(lane))).toMatchObject({ edit, move, admissions })
})

test.each<QueueLane>(["queue", "steer", "held", "interrupt", "compact"])("an entry in %p still waiting can be deleted", (lane) => {
  expect(laneActions(entry(lane)).remove).toBe(true)
})

test("an entry open in the TUI editor offers nothing", () => {
  expect(laneActions(entry("queue", true))).toEqual({ edit: false, move: false, remove: false, admissions: [] })
})

test("the delivery mode switches between separate turns and one together", () => {
  expect(otherDelivery("separate")).toBe("batch")
  expect(otherDelivery("batch")).toBe("separate")
})
