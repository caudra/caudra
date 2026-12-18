import { expect, test } from "bun:test"

import type { Board, BoardCard } from "@/board/api"
import { launchDraft } from "@/board/launch"
import type { Integrations, Issue, IssueDetail } from "@/integrations/schema"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import {
  assignedIssues, CARD_GONE, createHandoffs, handoffSourceSchema, issueDraft, issueSource, queueCards, readHandoff,
  type Handoff, type HandoffReaders, type HandoffRun, type HandoffSource,
} from "@/dispatch/handoff"

const TODO = "todo"
const DOING = "doing"
const DONE = "done"
const CARD = "card-1"
const SESSION = "session-1"
const HOST = "github.com"
const REPO = "team/app"
const CONNECTION = "gh-1"
const ISSUE_URL = "https://github.com/team/app/issues/7"
const OFFLINE = "Network request failed"
const REMOTE_NODE = testNodeId("remote_node")
const SOURCE: HandoffSource = { kind: "card", place: { node: SELF_NODE, worktree: "main" }, card: CARD }
const ISSUE_SOURCE: HandoffSource = { kind: "issue", place: SOURCE.place, connection: CONNECTION, key: "#7", repo: REPO }
const SHOWN: Handoff = { title: CARD, text: "Fix it", stamp: "1:todo" }

function card(id: string, lane: string, fields: Partial<BoardCard> = {}): BoardCard {
  return { id, lane, title: id, description: "", labels: [], revision: 1, createdAt: 0, updatedAt: 0, archivedAt: null, sessions: [], refs: [], ...fields }
}

function board(cards: BoardCard[]): Board {
  return {
    repository: "/work/app/.git",
    clock: 1,
    lanes: [{ id: TODO, name: "Todo", done: false }, { id: DOING, name: "In progress", done: false }, { id: DONE, name: "Done", done: true }],
    cards,
  }
}

function issue(fields: Partial<IssueDetail> = {}): IssueDetail {
  return {
    key: "#7", title: "Crash on start", state: "open", done: false, kind: null, url: ISSUE_URL, assignee: null, updated_at: "2026-11-19T10:00:00Z", labels: [],
    body: "It crashes.", reporter: null, created_at: "2026-11-18T10:00:00Z", comments_list: [], ...fields,
  }
}

function readers(read: () => Board, detail: () => IssueDetail = issue): HandoffReaders {
  return { board: () => ({ board: async () => read() }), issue: async () => detail() }
}

function run(read: () => Promise<Handoff>, start: (text: string) => Promise<string> = async () => SESSION, proceed = () => true) {
  const started: string[] = []
  const starts: string[] = []
  const handoff: HandoffRun = {
    read,
    proceed,
    start: async (text) => {
      starts.push(text)
      return start(text)
    },
    started: (session) => void started.push(session),
  }
  return { handoff, started, starts }
}

function deferred<T>() {
  let resolve: (value: T) => void = () => undefined
  const promise = new Promise<T>((settle) => {
    resolve = settle
  })
  return { promise, resolve }
}

test("the queue lists open cards in lane order, without archived or done ones", () => {
  const cards = [card("later", DOING), card("first", TODO), card("finished", DONE), card("archived", TODO, { archivedAt: 1 }), card("second", TODO)]

  expect(queueCards(board(cards)).map(item => item.id)).toEqual(["first", "second", "later"])
  expect(queueCards(board(cards), 1).map(item => item.id)).toEqual(["first"])
})

test("an issue asks with its title, its link and its body", () => {
  expect(issueDraft(issue())).toBe(`#7: Crash on start\n\n${ISSUE_URL}\n\nIt crashes.`)
  expect(issueDraft(issue({ body: "  " }))).toBe(`#7: Crash on start\n\n${ISSUE_URL}`)
})

test("a card hands over the web's launch draft, stamped with its revision and lane", async () => {
  const shown = board([card(CARD, TODO, { title: "Fix it", revision: 4 })])

  const read = await readHandoff(SOURCE, readers(() => shown))

  expect(read).toEqual({ title: "Fix it", text: launchDraft([shown.cards[0]!], shown.lanes), stamp: `4:${TODO}` })
})

test.each([
  ["deleted", []],
  ["archived", [card(CARD, TODO, { archivedAt: 1 })]],
])("a card that was %s cannot be handed over", async (_, cards) => {
  await expect(readHandoff(SOURCE, readers(() => board(cards)))).rejects.toThrow(CARD_GONE)
})

test("an issue's stamp follows what it asks, not a comment or a label", async () => {
  const before = await readHandoff(ISSUE_SOURCE, readers(() => board([])))
  const commented = await readHandoff(ISSUE_SOURCE, readers(() => board([]), () => issue({ updated_at: "2026-11-19T11:00:00Z", labels: ["bug"] })))
  const edited = await readHandoff(ISSUE_SOURCE, readers(() => board([]), () => issue({ body: "It crashes on Android." })))

  expect(before).toEqual({ title: "#7: Crash on start", text: issueDraft(issue()), stamp: issueDraft(issue()) })
  expect(commented).toEqual(before)
  expect(edited.stamp).not.toBe(before.stamp)
})

test("a change during worktree creation requires another review before sending", async () => {
  const start = createHandoffs()
  const changed = { ...SHOWN, stamp: "updated" }
  let current = SHOWN
  const { handoff, starts } = run(async () => current)
  const result = await start(SOURCE, SHOWN, { ...handoff, prepare: async () => { current = changed } })
  expect(result).toEqual({ kind: "changed", current: changed })
  expect(starts).toEqual([])
  expect(await start(SOURCE, changed, handoff)).toEqual({ kind: "started", session: SESSION })
})

test("a second tap while the first start is on its way starts nothing", async () => {
  const startHandoff = createHandoffs()
  const created = deferred<string>()
  const { handoff, started, starts } = run(async () => SHOWN, () => created.promise)

  const first = startHandoff(SOURCE, SHOWN, handoff)
  const second = await startHandoff(SOURCE, SHOWN, handoff)
  await Promise.resolve()
  created.resolve(SESSION)

  expect(second).toEqual({ kind: "busy" })
  expect(await first).toEqual({ kind: "started", session: SESSION })
  expect(starts).toEqual([SHOWN.text])
  expect(started).toEqual([SESSION])
})

test("a source that started a session refuses another start, as from a second screen", async () => {
  const startHandoff = createHandoffs()
  const { handoff, starts } = run(async () => SHOWN)

  expect(await startHandoff(SOURCE, SHOWN, handoff)).toEqual({ kind: "started", session: SESSION })
  expect(await startHandoff(SOURCE, SHOWN, handoff)).toEqual({ kind: "done" })
  expect(starts).toHaveLength(1)
})

test.each([
  ["edited", { ...SHOWN, text: "Fix it now", stamp: "2:todo" }],
  ["moved", { ...SHOWN, stamp: "1:doing" }],
])("a card %s since it was shown answers its new text and starts nothing", async (_, current) => {
  const startHandoff = createHandoffs()
  const { handoff, starts } = run(async () => current)

  expect(await startHandoff(SOURCE, SHOWN, handoff)).toEqual({ kind: "changed", current })
  expect(starts).toEqual([])
  expect(await startHandoff(SOURCE, current, handoff)).toEqual({ kind: "started", session: SESSION })
})

test("a screen closed or a connection dropped while the text was read again starts nothing, and a later tap can", async () => {
  const startHandoff = createHandoffs()
  const read = deferred<Handoff>()
  let open = true
  const { handoff, starts, started } = run(() => read.promise, async () => SESSION, () => open)

  const interrupted = startHandoff(SOURCE, SHOWN, handoff)
  open = false
  read.resolve(SHOWN)

  expect(await interrupted).toEqual({ kind: "interrupted" })
  expect(starts).toEqual([])
  open = true
  expect(await startHandoff(SOURCE, SHOWN, run(async () => SHOWN).handoff)).toEqual({ kind: "started", session: SESSION })
  expect(started).toEqual([])
})

test("a session that started after its screen closed still owes its link", async () => {
  const startHandoff = createHandoffs()
  const created = deferred<string>()
  let open = true
  const { handoff, started } = run(async () => SHOWN, () => created.promise, () => open)

  const starting = startHandoff(SOURCE, SHOWN, handoff)
  await Promise.resolve()
  await Promise.resolve()
  open = false
  created.resolve(SESSION)

  expect(await starting).toEqual({ kind: "started", session: SESSION })
  expect(started).toEqual([SESSION])
})

test("a start the lost connection cut short owes no link, and a retry starts one session", async () => {
  const startHandoff = createHandoffs()
  let online = false
  const { handoff, started, starts } = run(async () => SHOWN, async () => {
    if (!online) throw new TypeError(OFFLINE)
    return SESSION
  })

  await expect(startHandoff(SOURCE, SHOWN, handoff)).rejects.toThrow(OFFLINE)
  expect(started).toEqual([])
  online = true

  expect(await startHandoff(SOURCE, SHOWN, handoff)).toEqual({ kind: "started", session: SESSION })
  expect(starts).toHaveLength(2)
  expect(started).toEqual([SESSION])
})

test("the same card on two machines starts on each separately", async () => {
  const startHandoff = createHandoffs()
  const other: HandoffSource = { ...SOURCE, place: { ...SOURCE.place, node: REMOTE_NODE } }
  const created = deferred<string>()
  const { handoff } = run(async () => SHOWN, () => created.promise)

  const first = startHandoff(SOURCE, SHOWN, handoff)
  const second = startHandoff(other, SHOWN, run(async () => SHOWN).handoff)

  expect(await second).toEqual({ kind: "started", session: SESSION })
  created.resolve(SESSION)
  expect(await first).toEqual({ kind: "started", session: SESSION })
})

test("a project's issues come from a repository forge on its remote's host, never from a tracker without repositories", () => {
  const catalog = {
    integrations: [{ id: "github", capabilities: { issues: true, repositories: true } }, { id: "jira", capabilities: { issues: true, repositories: false } }],
    connections: [{ id: "jira-1", integration: "jira", host: HOST }, { id: CONNECTION, integration: "github", host: "GitHub.com" }],
  } as unknown as Integrations

  expect(issueSource(catalog, { host: HOST, path: REPO })).toEqual({ connection: CONNECTION, repo: REPO })
  expect(issueSource({ ...catalog, connections: [catalog.connections[0]!] }, { host: HOST, path: REPO })).toBeNull()
  expect(issueSource(catalog, { host: "gitlab.com", path: REPO })).toBeNull()
  expect(issueSource(catalog, null)).toBeNull()
})

test("a project's open issues follow the pages until the queue is full", async () => {
  const asked: unknown[] = []
  const open = (key: string): Issue => ({ ...issue(), key })
  const pages: Record<string, { items: Issue[]; next_cursor: string | null }> = {
    first: { items: [open("#1"), { ...open("#2"), done: true }], next_cursor: "2" },
    "2": { items: [open("#1"), open("#3"), open("#4")], next_cursor: "3" },
  }
  const list = async (connection: string, query: { query: string; repo?: string; cursor?: string }) => {
    asked.push([connection, query])
    return pages[query.cursor ?? "first"]!
  }

  expect((await assignedIssues(list, { connection: CONNECTION, repo: REPO }, 3)).map(item => item.key)).toEqual(["#1", "#3", "#4"])
  expect(asked).toEqual([[CONNECTION, { query: "", repo: REPO }], [CONNECTION, { query: "", repo: REPO, cursor: "2" }]])
})

test("a handoff link names a well formed source only", () => {
  expect(handoffSourceSchema.safeParse(SOURCE).success).toBe(true)
  expect(handoffSourceSchema.safeParse({ ...SOURCE, place: { ...SOURCE.place, node: "not a node" } }).success).toBe(false)
  expect(handoffSourceSchema.safeParse({ kind: "issue", place: SOURCE.place, key: "#7" }).success).toBe(false)
})
