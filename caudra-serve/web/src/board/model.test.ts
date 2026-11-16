import { describe, expect, test } from "bun:test"

import type { Board, BoardCard } from "./api"
import { boardLabels, dropPlace, filtering, LABEL_TONES, labelTone, movedCard, movedLane, NO_FILTER, shows, stepPlace, withLabel } from "./model"

const TODO = "todo"
const DONE = "done"
const SESSION = "session-1"

function card(id: string, lane: string, fields: Partial<BoardCard> = {}): BoardCard {
  return { id, lane, title: id, description: "", labels: [], revision: 1, createdAt: 0, updatedAt: 0, archivedAt: null, sessions: [], refs: [], ...fields }
}

const BOARD: Board = {
  repository: "/work/repo/.git",
  clock: 3,
  lanes: [{ id: TODO, name: "Todo", done: false }, { id: DONE, name: "Done", done: true }],
  cards: [card("a", TODO), card("b", TODO), card("c", DONE)],
}

describe("labelTone", () => {
  test("is stable and ignores case", () => {
    expect(labelTone("Bug")).toBe(labelTone("bug"))
    expect(LABEL_TONES).toContain(labelTone("bug"))
  })

  test("spreads labels over the tones", () => {
    const tones = new Set(["bug", "docs", "ui", "backend", "perf", "infra", "test", "design"].map(labelTone))
    expect(tones.size).toBeGreaterThan(1)
  })
})

describe("shows", () => {
  const upload = card("u", TODO, { title: "Retry the upload", description: "Fails on **slow** links", labels: ["bug"], sessions: [{ session: SESSION, how: "manual", linkedAt: 1 }] })
  const archived = card("x", TODO, { archivedAt: 5 })

  test.each([
    ["every word in title or description", { query: "UPLOAD slow" }, true],
    ["a word in neither", { query: "upload fast" }, false],
    ["any picked label", { labels: ["docs", "bug"] }, true],
    ["no picked label", { labels: ["docs"] }, false],
    ["the linked session", { session: SESSION }, true],
    ["another session", { session: "other" }, false],
  ])("%s", (_, filter, expected) => {
    expect(shows({ ...NO_FILTER, ...filter }, upload)).toBe(expected)
  })

  test("hides archived cards unless asked", () => {
    expect(shows(NO_FILTER, archived)).toBe(false)
    expect(shows({ ...NO_FILTER, archived: true }, archived)).toBe(true)
  })

  test("filtering tells whether a filter hides anything", () => {
    expect(filtering(NO_FILTER)).toBe(false)
    expect(filtering({ ...NO_FILTER, query: "  " })).toBe(false)
    expect(filtering({ ...NO_FILTER, labels: ["bug"] })).toBe(true)
  })
})

test("boardLabels lists each label once, sorted", () => {
  expect(boardLabels([card("a", TODO, { labels: ["ui", "bug"] }), card("b", TODO, { labels: ["bug"] })])).toEqual(["bug", "ui"])
})

describe("dropPlace", () => {
  const ids = ["a", "b", "c"]

  test.each([
    ["onto itself", "b", 1, null],
    ["just below itself", "b", 2, null],
    ["to the top", "c", 0, { before: "a" }],
    ["down past one", "a", 2, { before: "c" }],
    ["to the end", "a", 3, { after: "c" }],
    ["from another lane", "x", 1, { before: "b" }],
    ["from another lane to the end", "x", 3, { after: "c" }],
  ])("%s", (_, moving, index, expected) => {
    expect(dropPlace(ids, moving as string, index as number)).toEqual(expected)
  })

  test("into an empty lane places at the end", () => {
    expect(dropPlace([], "x", 0)).toEqual({})
  })
})

test.each([
  ["up", "b", -1, { before: "a" }],
  ["down", "b", 1, { after: "c" }],
  ["up at the top", "a", -1, null],
  ["down at the bottom", "c", 1, null],
] as const)("stepPlace %s", (_, id, step, expected) => {
  expect(stepPlace(["a", "b", "c"], id, step)).toEqual(expected)
})

describe("movedCard", () => {
  const order = (board: Board) => board.cards.map(item => `${item.id}:${item.lane}`)

  test("moves before a sibling in another lane", () => {
    expect(order(movedCard(BOARD, "a", DONE, { before: "c" }))).toEqual(["b:todo", "a:done", "c:done"])
  })

  test("moves after a sibling", () => {
    expect(order(movedCard(BOARD, "a", TODO, { after: "b" }))).toEqual(["b:todo", "a:todo", "c:done"])
  })

  test("goes to the end of its new lane", () => {
    expect(order(movedCard(BOARD, "c", TODO, {}))).toEqual(["a:todo", "b:todo", "c:todo"])
  })

  test("goes into an empty lane", () => {
    const board = { ...BOARD, lanes: [...BOARD.lanes, { id: "new", name: "New", done: false }] }
    expect(order(movedCard(board, "a", "new", {})).at(-1)).toBe("a:new")
  })
})

test("movedLane moves a lane before another", () => {
  expect(movedLane(BOARD, DONE, { before: TODO }).lanes.map(lane => lane.id)).toEqual([DONE, TODO])
})

test.each([
  ["adds a trimmed label", ["bug"], " ui ", ["bug", "ui"]],
  ["skips a blank one", ["bug"], "  ", ["bug"]],
  ["skips one already there", ["bug"], "bug", ["bug"]],
])("withLabel %s", (_, labels, label, expected) => {
  expect(withLabel(labels, label)).toEqual(expected)
})
