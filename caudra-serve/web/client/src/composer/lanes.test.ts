import { expect, test } from "bun:test"

import type { OwnerQueue, OwnerQueueItem, QueueAttachments, QueueLane } from "@/acp/controls"
import { QUEUE_CONTENT_FEATURE, QUEUE_PLACE_FEATURE, QUEUE_REPLACE_FEATURE, QUEUE_SEND_FEATURE } from "@/acp/controls"
import {
  ACTION_LABELS,
  actionLabel,
  attachmentText,
  barredByCompact,
  dropTarget,
  legalSlots,
  moved,
  offersTogether,
  openLane,
  otherDelivery,
  positionLabel,
  positionText,
  promptDefers,
  queueActions,
  queueAbilities,
  rowMeta,
  runOf,
  stepPlace,
  stillApplies,
  traySections,
  STOP_WORK_LABEL,
  waitsForWork,
  type QueueAbilities,
  type QueueAction,
  type QueueMode,
  type QueueMove,
  type Section,
} from "@/composer/lanes"

const Q1 = 1
const S1 = 2
const Q2 = 3
const COMPACT = 4
const Q3 = 5
const S2 = 6
const HELD = 7
const REPLACING = 8
const NO_ATTACHMENTS: QueueAttachments = { images: 0, documents: 0, commits: 0, mentions: 0 }
const EVERY_ABILITY: QueueAbilities = { place: true, send: true, replace: true, content: true }
const REMOTE: QueueAbilities = { place: false, send: false, replace: false, content: false }
const NO_MODE: QueueMode = { selected: null, inForce: null }
const PLAN_WAITS: QueueMode = { selected: "plan", inForce: "build" }
const PLAN_IN_FORCE: QueueMode = { selected: "plan", inForce: null }
const BACK_IN_BUILD: QueueMode = { selected: "build", inForce: null }

test("each queue feature enables only its own ability", () => {
  for (const [ability, feature] of Object.entries({ place: QUEUE_PLACE_FEATURE, send: QUEUE_SEND_FEATURE, replace: QUEUE_REPLACE_FEATURE, content: QUEUE_CONTENT_FEATURE })) {
    expect(queueAbilities([feature])).toEqual({ ...REMOTE, [ability]: true })
  }
})

function entry(id: number, lane: QueueLane, extra: Partial<OwnerQueueItem> = {}): OwnerQueueItem {
  return { id, messageId: `m${id}`, lane, controller: null, summary: `prompt ${id}`, editing: false, ...extra }
}

test("row details describe waiting Plan work and attachments unless the TUI is editing the prompt", () => {
  const plan = entry(Q1, "queue", { mode: "plan", attachments: { ...NO_ATTACHMENTS, images: 1 } })
  expect(rowMeta(plan, PLAN_WAITS)).toEqual(["TUI", "Plan", "Waits for the work to end", "1 image"])
  expect(rowMeta({ ...plan, editing: true }, PLAN_WAITS)).toEqual(["Being edited in the TUI"])
})

/** Up next and Guide interleaved in raw order, a `/compact` between them, and a held prompt. */
const MIXED = [
  entry(Q1, "queue"),
  entry(S1, "steer"),
  entry(Q2, "queue"),
  entry(COMPACT, "compact"),
  entry(Q3, "queue"),
  entry(S2, "steer"),
  entry(HELD, "held"),
]
const QUEUE: OwnerQueue = { revision: 9, delivery: "separate", items: MIXED }

function ids(items: readonly OwnerQueueItem[]): number[] {
  return items.map((item) => item.id)
}

test("sections come in claim order, each in raw order, with a /compact inside Up next and sent prompts left out", () => {
  const sections = traySections([entry(REPLACING, "interrupt"), entry(9, "submitted"), ...MIXED])

  expect(sections.map(({ section, items }) => [section, ids(items)])).toEqual([
    ["replacing", [REPLACING]],
    ["guide", [S1, S2]],
    ["next", [Q1, Q2, COMPACT, Q3]],
    ["held", [HELD]],
  ])
})

test.each<[string, OwnerQueueItem[], number, Section | null]>([
  ["a prompt while Guide is empty", [entry(Q1, "queue"), entry(Q2, "queue"), entry(HELD, "held")], Q1, "guide"],
  ["guidance while Up next is empty", [entry(S1, "steer")], S1, "next"],
  ["guidance while Up next holds only a /compact", [entry(S1, "steer"), entry(COMPACT, "compact")], S1, null],
  ["a prompt while Guide holds guidance", MIXED, Q1, null],
  ["a held prompt", [entry(HELD, "held")], HELD, null],
  ["a prompt open in the TUI editor", [entry(Q1, "queue", { editing: true })], Q1, null],
])("a drag of %s draws the empty lane %p as a target", (_, items, id, lane) => {
  expect(openLane(items, id)).toBe(lane)
})

test("an empty lane drawn as a target takes its place in claim order", () => {
  const sections = traySections([entry(Q1, "queue")], "guide")

  expect(sections.map(({ section, items }) => [section, ids(items)])).toEqual([
    ["guide", []],
    ["next", [Q1]],
  ])
})

test.each<[string, number, Section, number, boolean]>([
  ["across the compact", Q1, "next", 3, true],
  ["within its run", Q1, "next", 2, false],
  ["onto the other lane", Q1, "guide", 0, false],
  ["of an entry that never moves", HELD, "next", 0, false],
])("a drop %s is barred by a compact: %p", (_, id, section, slot, barred) => {
  expect(barredByCompact(MIXED, id, section, slot)).toBe(barred)
})

test.each<[string, number, number[]]>([
  ["up next before the compact", Q1, [Q1, Q2]],
  ["up next after the compact", Q3, [Q3]],
  ["guide cut by a compact it never shows beside", S1, [S1]],
  ["held", HELD, []],
  ["the compact itself", COMPACT, []],
])("an entry in %s moves among %p", (_, id, run) => {
  expect(ids(runOf(MIXED, id))).toEqual(run)
})

test("an entry open in the TUI editor never moves", () => {
  expect(runOf([entry(Q1, "queue", { editing: true }), entry(Q2, "queue")], Q1)).toEqual([])
})

test.each<[number, boolean, number | null | undefined]>([
  [Q1, true, undefined],
  [Q1, false, null],
  [Q2, true, Q1],
  [Q2, false, undefined],
  [Q3, true, undefined],
  [HELD, true, undefined],
])("one step of %p up %p places it before %p", (id, up, before) => {
  expect(stepPlace(MIXED, id, up)).toBe(before)
})

test("a step down past the next entry goes before the one after it", () => {
  const items = [entry(Q1, "queue"), entry(Q2, "queue"), entry(Q3, "queue")]

  expect(stepPlace(items, Q1, false)).toBe(Q3)
})

test.each<[string, OwnerQueueItem, QueueAbilities, QueueAction[]]>([
  ["first in up next", MIXED[0], EVERY_ABILITY, ["edit", "down", "guide", "replace", "delete"]],
  ["second in up next", MIXED[2], EVERY_ABILITY, ["edit", "up", "guide", "replace", "delete"]],
  ["alone in guide", MIXED[1], EVERY_ABILITY, ["edit", "next", "replace", "delete"]],
  ["held", MIXED[6], EVERY_ABILITY, ["send", "edit", "delete"]],
  ["compact", MIXED[3], EVERY_ABILITY, ["delete"]],
  ["replacing", entry(REPLACING, "interrupt"), EVERY_ABILITY, ["delete"]],
  ["sent", entry(9, "submitted"), EVERY_ABILITY, []],
  ["open in the TUI editor", entry(Q1, "queue", { editing: true }), EVERY_ABILITY, []],
  ["remote with no attachments", entry(Q1, "queue", { attachments: NO_ATTACHMENTS }), REMOTE, ["edit", "down", "guide", "delete"]],
  ["remote with an image", entry(Q1, "queue", { attachments: { ...NO_ATTACHMENTS, images: 1 } }), REMOTE, ["down", "guide", "delete"]],
  ["remote held", entry(HELD, "held"), REMOTE, ["delete"]],
])("the menu of an entry %s offers what its lane allows", (_, item, abilities, actions) => {
  expect(queueActions(MIXED, item, abilities, NO_MODE)).toEqual(actions)
})

test.each<[string, OwnerQueueItem, QueueMode, boolean, string | null]>([
  ["a Plan prompt while the switch into Plan waits", entry(Q1, "queue", { mode: "plan" }), PLAN_WAITS, true, STOP_WORK_LABEL],
  ["Plan guidance while the switch into Plan waits", entry(S1, "steer", { mode: "plan" }), PLAN_WAITS, true, STOP_WORK_LABEL],
  ["a held Plan prompt while the switch into Plan waits", entry(HELD, "held", { mode: "plan" }), PLAN_WAITS, false, null],
  ["a Build prompt while the switch into Plan waits", entry(Q1, "queue", { mode: "build" }), PLAN_WAITS, false, ACTION_LABELS.replace],
  ["a Plan prompt with Plan in force", entry(Q1, "queue", { mode: "plan" }), PLAN_IN_FORCE, false, ACTION_LABELS.replace],
  ["a Plan prompt kept through a switch back to Build", entry(Q1, "queue", { mode: "plan" }), BACK_IN_BUILD, false, null],
  ["a Build prompt back in Build", entry(Q1, "queue", { mode: "build" }), BACK_IN_BUILD, false, ACTION_LABELS.replace],
])("%s waits for the work: %p, and its takeover reads %p", (_, item, mode, waits, label) => {
  const replace = queueActions([item], item, EVERY_ABILITY, mode).includes("replace")

  expect(waitsForWork(item, mode)).toBe(waits)
  expect(replace ? actionLabel("replace", item, mode) : null).toBe(label)
})

test.each<[string, OwnerQueueItem, QueueMode, boolean]>([
  ["a held Plan prompt kept through a switch back to Build", entry(HELD, "held", { mode: "plan" }), BACK_IN_BUILD, false],
  ["a held Plan prompt while the switch into Plan waits", entry(HELD, "held", { mode: "plan" }), PLAN_WAITS, true],
  ["a held Build prompt back in Build", entry(HELD, "held", { mode: "build" }), BACK_IN_BUILD, true],
])("%s offers Send now: %p", (_, item, mode, offered) => {
  expect(queueActions([item], item, EVERY_ABILITY, mode).includes("send")).toBe(offered)
})

test.each<[number, ReturnType<typeof legalSlots>]>([
  [Q1, { section: "next", first: 0, last: 2 }],
  [Q3, { section: "next", first: 3, last: 4 }],
  [S2, { section: "guide", first: 1, last: 2 }],
  [HELD, null],
  [COMPACT, null],
])("the drop slot for %p stays in %p", (id, slots) => {
  expect(legalSlots(MIXED, id)).toEqual(slots)
})

test.each<[string, number, Section, number | null, ReturnType<typeof dropTarget>]>([
  ["to the end of its run", Q1, "next", 2, { kind: "place", section: "next", slot: 2, before: null, unchanged: false }],
  ["back where it was", Q1, "next", 1, { kind: "place", section: "next", slot: 1, before: Q2, unchanged: true }],
  ["before the first", Q2, "next", 0, { kind: "place", section: "next", slot: 0, before: Q1, unchanged: false }],
  ["across the compact", Q1, "next", 3, null],
  ["onto the compact's other side", Q3, "next", 2, null],
  ["onto Guide ahead of later guidance", Q1, "guide", null, { kind: "lane", section: "guide", slot: 0, admission: "steer" }],
  ["onto Up next after earlier prompts", S1, "next", 0, { kind: "lane", section: "next", slot: 1, admission: "queue" }],
  ["onto Up next at its end", S2, "next", 0, { kind: "lane", section: "next", slot: 4, admission: "queue" }],
  ["onto Replacing", Q1, "replacing", 0, null],
  ["onto Held", Q1, "held", 0, null],
  ["a held prompt anywhere", HELD, "next", 0, null],
  ["a compact anywhere", COMPACT, "next", 0, null],
  ["on its section's header", Q1, "next", null, null],
])("a drop %s does %p", (_, id, section, slot, target) => {
  expect(dropTarget(MIXED, id, section, slot, EVERY_ABILITY)).toEqual(target)
})

test("without queue/place a drop only changes lanes", () => {
  expect(dropTarget(MIXED, Q1, "next", 2, { place: false })).toBeNull()
  expect(dropTarget(MIXED, Q1, "guide", null, { place: false })).toEqual({ kind: "lane", section: "guide", slot: 0, admission: "steer" })
})

test.each<[string, QueueMove, number[], QueueLane]>([
  ["before an earlier entry", { kind: "place", id: Q2, before: Q1 }, [Q2, Q1, S1, COMPACT, Q3, S2, HELD], "queue"],
  ["to the end of its run", { kind: "place", id: Q1, before: null }, [S1, Q2, Q1, COMPACT, Q3, S2, HELD], "queue"],
  ["to the end it is at", { kind: "place", id: Q3, before: null }, ids(MIXED), "queue"],
  ["to another lane in place", { kind: "lane", id: Q1, admission: "steer", from: "queue" }, ids(MIXED), "steer"],
  ["one step down its run", { kind: "step", id: Q1, up: false }, [S1, Q2, Q1, COMPACT, Q3, S2, HELD], "queue"],
  ["one step up past its run's start", { kind: "step", id: Q1, up: true }, ids(MIXED), "queue"],
])("a move %s reads as the owner orders it", (_, move, order, lane) => {
  const after = moved(QUEUE, move)

  expect(ids(after.items)).toEqual(order)
  expect(after.items.find((item) => item.id === move.id)?.lane).toBe(lane)
  expect(after.revision).toBe(QUEUE.revision)
})

test.each<[string, QueueMove, OwnerQueueItem[], boolean]>([
  ["entry and anchor still wait", { kind: "place", id: Q2, before: Q1 }, [entry(Q1, "queue"), entry(9, "queue"), entry(Q2, "queue")], true],
  ["the anchor started", { kind: "place", id: Q2, before: Q1 }, [entry(Q2, "queue")], false],
  ["the entry started", { kind: "place", id: Q2, before: Q1 }, [entry(Q1, "queue")], false],
  ["a compact now parts them", { kind: "place", id: Q2, before: Q1 }, [entry(Q1, "queue"), entry(COMPACT, "compact"), entry(Q2, "queue")], false],
  ["the anchor changed lanes", { kind: "place", id: Q2, before: Q1 }, [entry(Q1, "steer"), entry(Q2, "queue")], false],
  ["the end of a run still there", { kind: "place", id: Q1, before: null }, [entry(Q1, "queue")], true],
  ["a lane change still from its lane", { kind: "lane", id: Q1, admission: "steer", from: "queue" }, [entry(Q1, "queue")], true],
  ["step's entry still waits", { kind: "step", id: Q1, up: false }, [entry(Q1, "queue")], true],
  ["step's entry started", { kind: "step", id: Q1, up: false }, [entry(Q2, "queue")], false],
  ["a lane change someone else made", { kind: "lane", id: Q1, admission: "steer", from: "queue" }, [entry(Q1, "steer")], false],
])("a stale move whose %s retries: %p", (_, move, items, retries) => {
  expect(stillApplies(items, move)).toBe(retries)
})

test.each<[number, string | null]>([
  [Q1, positionLabel(1, 3, "next")],
  [Q3, positionLabel(3, 3, "next")],
  [S2, positionLabel(2, 2, "guide")],
  [HELD, positionLabel(1, 1, "held")],
  [99, null],
])("entry %p reads as %p", (id, text) => {
  expect(positionText(MIXED, id)).toBe(text)
})

test.each<[boolean, OwnerQueue | null, boolean]>([
  [true, null, true],
  [false, null, false],
  [false, { ...QUEUE, items: [entry(HELD, "held")] }, false],
  [false, { ...QUEUE, items: [entry(Q1, "queue")] }, true],
  [false, { ...QUEUE, items: [entry(9, "submitted")] }, true],
])("running %p with %p, a prompt sent now waits: %p", (running, queue, defers) => {
  expect(promptDefers(running, queue)).toBe(defers)
})

test("the Together switch shows only while Up next holds a prompt", () => {
  expect(offersTogether(MIXED)).toBe(true)
  expect(offersTogether([entry(S1, "steer"), entry(COMPACT, "compact")])).toBe(false)
})

test.each<[QueueAttachments | undefined, string | null]>([
  [undefined, null],
  [NO_ATTACHMENTS, null],
  [{ images: 1, documents: 2, commits: 0, mentions: 1 }, "1 image, 2 documents, 1 mention"],
])("attachments %p read %p", (attachments, text) => {
  expect(attachmentText(attachments)).toBe(text)
})

test("the delivery mode switches between separate turns and one together", () => {
  expect(otherDelivery("separate")).toBe("batch")
  expect(otherDelivery("batch")).toBe("separate")
})
