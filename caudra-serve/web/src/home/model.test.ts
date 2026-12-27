import { expect, test } from "bun:test"

import { emptySession, reduce } from "@/chat/reducer"
import type { PaneState, SessionStatus } from "@/events/stream"
import { homePlaces, homeSessionRows, homeSessions, scopeName, type HomeState } from "#web/home/model"
import { projectGroup, worktreeGroup, type Project, type Worktree } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import { CLIENT, RELEASE } from "@/test/spaces"

const MAIN: Worktree = { id: "main", root: "/work/app", branch: "main", main: true, sessions: [{ id: "old", title: "Old work", cwd: "/work/app", updated_at: 100 }] }
const FEATURE: Worktree = { id: "feature", root: "/work/app-feature", branch: "feature", main: false, sessions: [{ id: "new", title: "New work", cwd: "/work/app-feature", updated_at: 300 }] }
const APP: Project = { id: "app", root: "/work/app", name: "app", worktrees: [MAIN, FEATURE], sessions: [] }
const NOTES: Project = { id: "notes", root: "/notes", name: "notes", worktrees: null, sessions: [{ id: "notes-session", title: "Notes", cwd: "/notes", updated_at: 200 }] }

function row(id: string, cwd: string, updatedAt: string, extra: Partial<ListedSession> = {}): ListedSession {
  return { id, cwd, title: id, name: id, updatedAt, ...extra }
}

function status(session: string, state: PaneState): SessionStatus {
  return { session, state, subagents: [], more: 0, holder: "server" }
}

function homeState(fields: Partial<HomeState> = {}): HomeState {
  return {
    statuses: {},
    sessions: {},
    unseenSessions: {},
    known: {},
    listed: null,
    projectTree: [APP, NOTES],
    nodeProjects: {},
    group: null,
    space: null,
    spaces: null,
    nodeListing: { kind: "listed", nodes: [] },
    workingOrder: [],
    ...fields,
  }
}

const ids = (rows: ListedSession[]) => rows.map((each) => each.id)

test("Home tracks a turn starting and a title changing but not its reply growing", () => {
  const select = homeSessionRows()
  const idle = emptySession("s", MAIN.root)
  const running = reduce(idle, [{ type: "turn-started", promptId: "prompt" }])
  const writing = reduce(running, [{ type: "update", update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Working" } } }])
  const before = select({ s: idle })
  const started = select({ s: running })
  expect(started).not.toBe(before)
  expect(select({ s: writing })).toBe(started)
  expect(select({ s: { ...writing, title: "A new name" } })).not.toBe(started)
  expect(select({})).toEqual({})
})

test("sessions waiting on the user come first, the most pressing first, then those working, then the newest of the rest", () => {
  const known = Object.fromEntries(
    [
      row("failed", "/work/app", "2026-11-17T10:00:00Z"),
      row("asks", "/work/app", "2026-11-17T09:00:00Z"),
      row("approves", "/work/app", "2026-11-17T08:00:00Z"),
      row("runs", "/work/app", "2026-11-17T07:00:00Z"),
    ].map((each) => [each.id, each])
  )
  const statuses = {
    failed: status("failed", "error"),
    asks: status("asks", { blocked: "question" }),
    approves: status("approves", { blocked: "permission" }),
    runs: status("runs", "working"),
  }

  const sessions = homeSessions(homeState({ known, statuses }))

  expect(ids(sessions.needs)).toEqual(["approves", "asks", "failed"])
  expect(ids(sessions.working)).toEqual(["runs"])
  expect(ids(sessions.recent)).toEqual(["new", "notes-session", "old"])
})

test("working sessions list the latest to start first, however recently each changed", () => {
  const known = Object.fromEntries(
    [row("early", "/work/app", "2026-11-17T10:00:00Z"), row("late", "/work/app", "2026-11-17T07:00:00Z")].map((each) => [each.id, each])
  )
  const statuses = { early: status("early", "working"), late: status("late", "working") }

  const sessions = homeSessions(homeState({ known, statuses, workingOrder: ["late", "early"] }))

  expect(ids(sessions.working)).toEqual(["late", "early"])
})

test("a session no list showed yet is asked about rather than shown", () => {
  const sessions = homeSessions(homeState({ statuses: { stranger: status("stranger", "working") } }))

  expect(sessions.working).toEqual([])
  expect(sessions.unknown).toEqual(["stranger"])
})

test("archived sessions and those past the limit stay off Home", () => {
  const known = { archived: row("archived", "/work/app", "2026-11-17T10:00:00Z", { archivedAt: 1 }) }

  const sessions = homeSessions(homeState({ known }), 2)

  expect(ids(sessions.recent)).toEqual(["new", "notes-session"])
})

test.each<[string, Partial<HomeState>]>([
  ["only its project lists", {}],
  ["another list has from before it moved", { known: { "notes-session": row("notes-session", "/notes", new Date(200_000).toISOString(), { space: RELEASE }) } }],
])("a session that %s is in the space the project's list names", (_, fields) => {
  const listed = { ...NOTES, sessions: [{ ...NOTES.sessions[0]!, space: CLIENT }] }

  const { recent } = homeSessions(homeState({ projectTree: [APP, listed], ...fields }))

  expect(recent.map(({ id, space }) => [id, space])).toEqual([["new", undefined], ["notes-session", CLIENT], ["old", undefined]])
})

test("a picked worktree shows only its own sessions and checkout", () => {
  const group = worktreeGroup(FEATURE)
  const listed = [row("new", FEATURE.root, "2026-11-17T10:00:00Z")]
  const statuses = { elsewhere: status("elsewhere", "working") }
  const known = { elsewhere: row("elsewhere", "/notes", "2026-11-17T09:00:00Z") }
  const state = homeState({ group, listed, statuses, known })

  const sessions = homeSessions(state)

  expect(sessions.working).toEqual([])
  expect(ids(sessions.recent)).toEqual(["new"])
  expect(homePlaces(state).map((place) => place.group.root)).toEqual([FEATURE.root])
  expect(scopeName(state)).toBe("app · feature")
})

test("checkouts list the most recently worked in first, and a picked project lists each of its own", () => {
  expect(homePlaces(homeState()).map((place) => place.label)).toEqual(["app · feature", "notes", "app · main"])
  expect(homePlaces(homeState({ group: projectGroup(APP) })).map((place) => place.label)).toEqual(["app · feature", "app · main"])
})

test("a worktree a session added follows the checkout the session works in, which lists as recently as anything under it", () => {
  const madeIn = (cwd: string) => ({ session: "maker", title: "Maker", cwd, added_in: cwd })
  const linked = (id: string, updated: number, origin: string): Worktree => ({
    id,
    root: `/work/app-${id}`,
    branch: id,
    main: false,
    sessions: [{ id: `in-${id}`, title: id, cwd: `/work/app-${id}`, updated_at: updated }],
    origin: madeIn(origin),
  })
  const nesting: Project = {
    ...APP,
    worktrees: [MAIN, FEATURE, linked("split", 50, FEATURE.root), linked("fix", 400, "/work/app-split/src"), linked("typo", 150, MAIN.root)],
  }

  const places = homePlaces(homeState({ projectTree: [nesting, NOTES] }))

  expect(places.map((place) => [place.label, place.depth])).toEqual([
    ["app · feature", 0],
    ["app · split", 1],
    ["app · fix", 2],
    ["notes", 0],
    ["app · typo", 0],
    ["app · main", 0],
  ])
  expect(homePlaces(homeState({ projectTree: [nesting], group: worktreeGroup(nesting.worktrees![3]!) })).map((place) => [place.label, place.depth])).toEqual([["app · fix", 0]])
})
