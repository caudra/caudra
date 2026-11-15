import { expect, test } from "bun:test"

import type { TaskQueue, TaskQueueItem } from "@/acp/controls"
import { dropTarget, runOf, traySections } from "@/composer/lanes"
import { asTray, guidanceIdOf, rowIdOf, stepOf, taskActions, type TaskAction } from "@/composer/task-lanes"

const REVISION = 4

function guidance(id: string, overrides: Partial<TaskQueueItem> = {}): TaskQueueItem {
  return { id, text: `say ${id}`, editing: false, lane: "steer", fromAgent: false, ...overrides }
}

function listed(items: TaskQueueItem[], revision = REVISION): TaskQueue {
  return { taskId: "task", revision, delivery: "separate", items }
}

/** Mine, then the agent's, then two more of mine. */
const AROUND_THE_AGENT = listed([guidance("a1"), guidance("a2", { fromAgent: true }), guidance("a3"), guidance("a4")])

const row = (id: string) => rowIdOf(id)

test("guidance lays out as Guide and the one replacing the turn as Replacing, keeping the agent's mark", () => {
  const tray = asTray(listed([guidance("t1"), guidance("t2", { lane: "replacing" }), guidance("t3", { fromAgent: true })]))

  expect(traySections(tray.items).map(({ section, items }) => [section, items.map((item) => item.summary)])).toEqual([
    ["replacing", ["say t2"]],
    ["guide", ["say t1", "say t3"]],
  ])
  expect(tray.items.map((item) => item.fromAgent)).toEqual([false, false, true])
})

test("a guidance id keeps its row number across listings, and the number names it back", () => {
  const first = asTray(listed([guidance("k1"), guidance("k2")]))
  const later = asTray(listed([guidance("k2"), guidance("k3"), guidance("k1")], REVISION + 1))

  expect(later.items.find((item) => item.summary === "say k1")?.id).toBe(first.items[0].id)
  expect(guidanceIdOf(first.items[1].id)).toBe("k2")
})

test("the same listing gives the same tray", () => {
  const queue = listed([guidance("s1")])

  expect(asTray(queue)).toBe(asTray(queue))
})

test.each<[string, TaskQueueItem[], string, TaskAction[]]>([
  ["the agent's guidance", AROUND_THE_AGENT.items, "a2", []],
  ["guidance open in the TUI", [guidance("e1", { editing: true }), guidance("e2")], "e1", []],
  ["the guidance replacing the turn", [guidance("r1", { lane: "replacing" }), guidance("r2")], "r1", ["delete"]],
  ["guidance between two of mine", [guidance("m1"), guidance("m2"), guidance("m3")], "m2", ["edit", "up", "down", "replace", "delete"]],
  ["guidance under the agent's", AROUND_THE_AGENT.items, "a3", ["edit", "down", "replace", "delete"]],
  ["guidance over the agent's", AROUND_THE_AGENT.items, "a1", ["edit", "replace", "delete"]],
])("the menu of %s", (_, items, id, actions) => {
  const tray = asTray(listed(items))

  expect(taskActions(tray.items, tray.items.find((item) => item.id === row(id))!)).toEqual(actions)
})

test("no guidance moves past the agent's", () => {
  const tray = asTray(AROUND_THE_AGENT)

  expect(runOf(tray.items, row("a4")).map((item) => item.id)).toEqual([row("a3"), row("a4")])
  expect(runOf(tray.items, row("a2"))).toEqual([])
  expect(dropTarget(tray.items, row("a4"), "guide", 0, { place: true })).toBeNull()
})

test.each<[string, string, string | null, boolean | null]>([
  ["above the one before it steps up", "a4", "a3", true],
  ["at the end steps down", "a3", null, false],
  ["where it stands takes no step", "a3", "a4", null],
  ["past the agent's guidance takes none", "a4", "a1", null],
])("a place %s", (_, moving, before, step) => {
  const tray = asTray(AROUND_THE_AGENT)

  expect(stepOf(tray.items, { kind: "place", id: row(moving), before: before === null ? null : row(before) })).toBe(step)
})
