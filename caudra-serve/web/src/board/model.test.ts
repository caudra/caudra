import { describe, expect, test } from "bun:test"

import type { Project, Worktree } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import type { Board, BoardCard, BoardLane } from "@/board/api"
import { boardInstruction, cardDraft, launchDraft } from "@/board/launch"
import {
  BOARD_READ_TRIES, boardLabels, boardRepositories, boardSessions, bulkChanged, changeRequestRef, commitGroups, checkoutNameAt, checkoutSessions, dropPlace, filtering,
  LABEL_TONES, labelSuggestions, labelTone, movedCard, movedLane, NO_FILTER, readAgain, shows, stepPlace, withLabel,
} from "./model"

const TODO = "todo"
const DONE = "done"
const SESSION = "session-1"
const OTHER_SESSION = "session-2"
const REMOTE = { host: "GitHub.com", path: "team/app" }

function link(session: string, linkedAt: number, title = session) {
  return { session, how: "manual" as const, linkedAt, title, cwd: "/work/repo" }
}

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
  const upload = card("u", TODO, { title: "Retry the upload", description: "Fails on **slow** links", labels: ["bug"], sessions: [link(SESSION, 1)] })
  const archived = card("x", TODO, { archivedAt: 5 })

  test.each([
    ["every word in title or description", { query: "UPLOAD slow" }, true],
    ["a word in neither", { query: "upload fast" }, false],
    ["any picked label", { labels: ["docs", "bug"] }, true],
    ["no picked label", { labels: ["docs"] }, false],
    ["the linked session", { session: SESSION }, true],
    ["another session", { session: "other" }, false],
    ["a linked session at work", { working: true }, true],
  ])("%s", (_, filter, expected) => {
    expect(shows({ ...NO_FILTER, ...filter }, upload, session => session === SESSION)).toBe(expected)
  })

  test("working hides cards whose sessions all rest", () => {
    expect(shows({ ...NO_FILTER, working: true }, upload, () => false)).toBe(false)
    expect(filtering({ ...NO_FILTER, working: true })).toBe(true)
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

describe("bulkChanged", () => {
  const order = (board: Board) => board.cards.map(item => `${item.id}:${item.lane}`)

  test("moves cards to the end of a lane in the order given, leaving those already there", () => {
    expect(order(bulkChanged(BOARD, ["b", "c", "a"], { action: "move", lane: DONE }))).toEqual(["c:done", "b:done", "a:done"])
  })

  test("adds a label once and removes it", () => {
    const board = { ...BOARD, cards: [card("a", TODO, { labels: ["bug"] }), card("b", TODO)] }
    const added = bulkChanged(board, ["a", "b"], { action: "addLabel", label: " bug " })
    expect(added.cards.map(item => item.labels)).toEqual([["bug"], ["bug"]])
    expect(bulkChanged(added, ["a"], { action: "removeLabel", label: "bug" }).cards.map(item => item.labels)).toEqual([[], ["bug"]])
  })

  test("archives keeping an earlier archive time, and restores", () => {
    const board = { ...BOARD, cards: [card("a", TODO, { archivedAt: 5 }), card("b", TODO)] }
    const archived = bulkChanged(board, ["a", "b"], { action: "archive" })
    expect(archived.cards[0]!.archivedAt).toBe(5)
    expect(archived.cards[1]!.archivedAt).not.toBeNull()
    expect(bulkChanged(archived, ["a", "b"], { action: "unarchive" }).cards.map(item => item.archivedAt)).toEqual([null, null])
  })

  test("deletes only the chosen cards", () => {
    expect(order(bulkChanged(BOARD, ["a", "c"], { action: "delete" }))).toEqual(["b:todo"])
  })
})

test("commitGroups groups commits by session, the group with the newest commit first", () => {
  const made = (commit: string, session: string) => ({ commit, session, title: session, cwd: "/work/repo" })
  expect(commitGroups([made("c3", SESSION), made("c2", OTHER_SESSION), made("c1", SESSION)])).toEqual([
    { session: SESSION, title: SESSION, cwd: "/work/repo", commits: ["c3", "c1"] },
    { session: OTHER_SESSION, title: OTHER_SESSION, cwd: "/work/repo", commits: ["c2"] },
  ])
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

describe("boardSessions", () => {
  test("lists each linked session once, oldest link first", () => {
    const cards = [card("a", TODO, { sessions: [link(OTHER_SESSION, 5), link(SESSION, 9)] }), card("b", DONE, { sessions: [link(SESSION, 2)] })]
    expect(boardSessions(cards).map(session => [session.session, session.linkedAt])).toEqual([[SESSION, 2], [OTHER_SESSION, 5]])
  })
})

describe("cardDraft", () => {
  test.each([
    ["title and description", { title: " Fix it ", description: "Steps\n" }, "Fix it\n\nSteps"],
    ["title alone", { title: "Fix it", description: "  " }, "Fix it"],
  ])("%s", (_, card, expected) => {
    expect(cardDraft(card)).toBe(expected)
  })
})

const lane = (id: string, name: string, done = false): BoardLane => ({ id, name, done })
const DEFAULT_LANES = [lane("backlog", "Backlog"), lane("todo", "Todo"), lane("doing", "In progress"), lane("review", "Review"), lane(DONE, "Done", true)]
const KEEP_CURRENT = "Keep board card `card_1` current with the `board` module of the `code` tool"

describe("boardInstruction", () => {
  test.each([
    ["the default lanes", DEFAULT_LANES, `${KEEP_CURRENT}: move it to "In progress" when you start and to "Review" when you finish. Never move it to a done lane.`],
    ["lanes named in other cases and spellings", [lane("wip", "WIP"), lane("check", "code-review"), lane(DONE, "Shipped", true)], `${KEEP_CURRENT}: move it to "WIP" when you start and to "code-review" when you finish. Never move it to a done lane.`],
    ["no review lane, the lane before the done lane", [lane("doing", "Doing"), lane("qa", "QA"), lane(DONE, "Done", true)], `${KEEP_CURRENT}: move it to "Doing" when you start and to "QA" when you finish. Never move it to a done lane.`],
    ["the lane before the done lane is the working lane", [lane("todo", "Todo"), lane("doing", "In progress"), lane(DONE, "Done", true)], `${KEEP_CURRENT}: move it to "In progress" when you start. Never move it to a done lane.`],
    ["no working lane", [lane("todo", "Todo"), lane("next", "Next"), lane(DONE, "Done", true)], `${KEEP_CURRENT}. Never move it to a done lane.`],
    ["a review lane flagged done", [lane("doing", "In progress"), lane("review", "Review", true)], `${KEEP_CURRENT}: move it to "In progress" when you start. Never move it to a done lane.`],
  ])("%s", (_, lanes, expected) => {
    expect(boardInstruction(["card_1"], lanes)).toBe(expected)
  })

  test("names several cards", () => {
    expect(boardInstruction(["a", "b", "c"], [])).toBe("Keep board cards `a`, `b` and `c` current with the `board` module of the `code` tool. Never move them to a done lane.")
  })
})

test("launchDraft asks for each card, then how to keep them current", () => {
  const cards: [BoardCard, ...BoardCard[]] = [card("card_1", TODO, { title: "Fix it", description: "Steps" }), card("card_2", TODO, { title: "Test it" })]
  expect(launchDraft(cards, DEFAULT_LANES)).toBe(`Fix it\n\nSteps\n\nTest it\n\n${boardInstruction(["card_1", "card_2"], DEFAULT_LANES)}`)
})

describe("labelSuggestions", () => {
  const cards = [{ labels: ["ui", "Bug"] }, { labels: ["bug", "Bug"] }, { labels: ["Bug", "docs"] }]

  test.each([
    ["every label, the most used first, then by name", [], "", ["Bug", "bug", "docs", "ui"]],
    ["less those on the card", ["Bug", "docs"], "", ["bug", "ui"]],
    ["holding the query in any case", [], " BU", ["Bug", "bug"]],
    ["none when nothing matches", [], "perf", []],
  ])("%s", (_, taken, query, expected) => {
    expect(labelSuggestions(cards, taken, query)).toEqual(expected)
  })
})

describe("checkoutSessions", () => {
  const listed = (id: string, updatedAt?: string): ListedSession => ({ id, cwd: "/work/app", title: id, name: id, ...(updatedAt === undefined ? {} : { updatedAt }) })

  test("merges the checkouts' sessions once each, the newest first", () => {
    const merged = checkoutSessions([
      { checkout: "main", sessions: [listed("old", "2026-01-01T00:00:00Z"), listed("undated")] },
      { checkout: "login", sessions: [listed("new", "2026-03-01T00:00:00Z"), listed("old", "2026-01-01T00:00:00Z")] },
    ])
    expect(merged.map(({ session, checkout }) => [session.id, checkout])).toEqual([["new", "login"], ["old", "main"], ["undated", "main"]])
  })

  test("keeps at most the limit", () => {
    expect(checkoutSessions([{ checkout: "main", sessions: [listed("a"), listed("b")] }], 1)).toHaveLength(1)
  })
})

describe("changeRequestRef", () => {
  test.each([
    ["a GitHub pull request", "https://github.com/team/app/pull/12", { host: "github.com", repo: "team/app", number: 12 }],
    ["a Gitea pull request", "https://codeberg.org/team/app/pulls/3/", { host: "codeberg.org", repo: "team/app", number: 3 }],
    ["a GitLab merge request in a subgroup", "https://gitlab.example.com:8443/group/sub/app/-/merge_requests/7", { host: "gitlab.example.com:8443", repo: "group/sub/app", number: 7 }],
    ["owner/repo#n on the worktree's host", "other/lib#4", { host: "github.com", repo: "other/lib", number: 4 }],
    ["#n in the worktree's repository", "#9", { host: "github.com", repo: "team/app", number: 9 }],
    ["an issue page", "https://github.com/team/app/issues/12", null],
    ["plain text", "PR 12", null],
  ])("%s", (_, value, expected) => {
    expect(changeRequestRef(value, REMOTE)).toEqual(expected)
  })

  test("a short reference needs the worktree's remote", () => {
    expect(changeRequestRef("#9")).toBeNull()
  })
})

describe("reading a board again", () => {
  const READ = 4
  const LATER = 5

  test.each([
    ["the stream told of a later clock", LATER, READ, false, 0, true],
    ["a read finished still behind", LATER, READ, false, BOARD_READ_TRIES - 1, true],
    ["the board was read at the told clock", READ, READ, false, 0, false],
    ["the stream told of no clock yet", undefined, READ, false, 0, false],
    ["nothing was read yet", LATER, undefined, false, 0, false],
    ["a read is on its way", LATER, READ, true, 0, false],
    ["every try failed", LATER, READ, false, BOARD_READ_TRIES, false],
  ] as const)("%s", (_, told, read, reading, failures, expected) => {
    expect(readAgain(told, read, reading, failures)).toBe(expected)
  })
})

const checkout = (id: string, root: string, main: boolean): Worktree => ({ id, root, branch: id, main, sessions: [] })
const APP: Project = { id: "app", root: "/work/app", name: "app", sessions: [], worktrees: [checkout("app", "/work/app", true), checkout("login", "/elsewhere/login", false)] }
const DOCS: Project = { id: "docs", root: "/work/docs", name: "docs", sessions: [], worktrees: [checkout("docs", "/work/docs", true)] }
const NOTES: Project = { id: "notes", root: "/work/notes", name: "notes", sessions: [], worktrees: null }

test.each([
  ["a linked worktree", "login", "app"],
  ["a main checkout", "docs", "docs"],
  ["a folder outside the listed projects", "loose", undefined],
])("a board of %s offers the git repositories of its node, and marks its own", (_, tree, current) => {
  const { repositories, current: own } = boardRepositories([APP, NOTES, DOCS], { id: tree })
  expect(repositories.map(({ project, main }) => [project.id, main.id])).toEqual([["app", "app"], ["docs", "docs"]])
  expect(own?.project.id).toBe(current)
})

test.each([
  ["a linked worktree outside the main checkout", "/elsewhere/login/src", "login"],
  ["the main checkout", "/work/app", "app"],
  ["no checkout", "/tmp/scratch", null],
])("checkoutNameAt names %s", (_, cwd, expected) => {
  expect(checkoutNameAt(cwd, [APP, NOTES])).toBe(expected)
})
