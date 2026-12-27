import { expect, test } from "bun:test"

import { emptySession } from "@/chat/reducer"
import type { Ask, ChatSession } from "@/chat/types"
import { PLACE_SEPARATOR, placeLabel } from "@/projects/api"
import { listedSession, type ListedSession } from "@/sessions/api"
import {
  activity,
  age,
  attention,
  attentionLabel,
  byWorkingOrder,
  heldInPlace,
  JUST_NOW,
  organize,
  placeOf,
  pinOrder,
  hiddenSteps,
  lineageWindow,
  MAX_LINEAGE_STEPS,
  planLine,
  planOf,
  planWindow,
  stackMarks,
  stepRange,
  railRows,
  recentGroup,
  recentGroups,
  rollUp,
  section,
  sessionMode,
  shownOrder,
  stepped,
  workingLabel,
  workingOrder,
  PLANNING,
  ATTENTION_LABELS,
  type Attention,
  type PlanLine,
  type PlanMetrics,
  type PlanWindow,
  type Place,
  type RecentGroup,
  type Section,
} from "@/sessions/organization"
import { focusOf } from "@/chat/todos/model"
import type { AgentMode, BlockKind, SessionStatus, TodoSummary } from "@/events/stream"
import { MODE_OPTION } from "@/acp/wire"

const ROW: ListedSession = { id: "session", cwd: "/work/app", title: "Title", name: "Prompt" }
const status = (state: SessionStatus["state"]): SessionStatus => ({
  session: ROW.id,
  state,
  holder: "server",
  subagents: [],
  more: 0,
})

test.each([
  [{ blocked: "permission" }, "approval"],
  [{ blocked: "question" }, "input"],
  [{ blocked: "secret" }, "secret"],
  [{ blocked: "auth" }, "input"],
  [{ blocked: "someday" as BlockKind }, "input"],
  [{ blocked: "plan" }, "plan"],
  [{ blocked: "provider" }, "provider"],
  ["working", "working"],
  ["error", "failed"],
  ["idle", "unseen"],
] as const)("attention priority for %j", (state, expected) => {
  expect(attention(status(state), undefined, true)).toBe(expected)
})

test("approval wins over working, failure and unseen completion, and an unfinished plan asks for nothing", () => {
  const session = {
    ...emptySession(ROW.id, ROW.cwd),
    failure: "failed",
    plan: [{ content: "Review", priority: "high" as const, status: "pending" as const }],
  }
  expect(attention(status({ blocked: "permission" }), session, true)).toBe("approval")
  expect(attention(status("working"), session, true)).toBe("working")
  expect(attention(status("idle"), session, true)).toBe("failed")
  expect(attention(status("idle"), { ...session, failure: null }, true)).toBe("unseen")
  expect(attention(status("idle"), { ...session, failure: null }, false)).toBeNull()
})

const modeOption = (currentValue: string) => ({
  id: MODE_OPTION,
  name: "Mode",
  type: "select" as const,
  currentValue,
  options: [
    { value: "build", name: "Build" },
    { value: "plan", name: "Plan" },
  ],
})

test.each<[string, AgentMode | undefined, Partial<ChatSession> | null, AgentMode]>([
  ["the status's mode while the chat is not loaded", "plan", null, "plan"],
  ["build where nothing says", undefined, null, "build"],
  ["the loaded chat's selected mode over the status's", "build", { configOptions: [modeOption("plan")] }, "plan"],
  ["the mode in force while a switch waits", "plan", { configOptions: [modeOption("plan")], inForce: "build" }, "build"],
  ["the status's mode where the loaded chat lists no mode", "plan", {}, "plan"],
])("a session's mode reads %s", (_, told, loaded, expected) => {
  const sessions = loaded ? { [ROW.id]: { ...emptySession(ROW.id, ROW.cwd), ...loaded } } : {}

  expect(sessionMode({ statuses: { [ROW.id]: { ...status("working"), mode: told } }, sessions }, ROW.id)).toBe(expected)
})

test.each<[AgentMode, string]>([
  ["build", ATTENTION_LABELS.working],
  ["plan", PLANNING],
])("a session working in %s mode is said to be %s", (mode, expected) => {
  expect(workingLabel(mode)).toBe(expected)
  expect(attentionLabel("working", mode)).toBe(expected)
  expect(attentionLabel("approval", mode)).toBe(ATTENTION_LABELS.approval)
})

const TOLD_TODOS: TodoSummary = {
  items: [
    { text: "Read", status: "completed" },
    { text: "Edit", status: "in_progress" },
    { text: "Test", status: "pending" },
    { text: "Ship", status: "pending" },
  ],
  first: 0,
  done: 1,
  total: 4,
  cancelled: 0,
  focus: 1,
}
const LOADED_PLAN = [
  { content: "Review", priority: "high" as const, status: "completed" as const },
  { content: "Merge", priority: "high" as const, status: "pending" as const },
]

test.each<[string, Partial<SessionStatus>, boolean, { done: number; total: number } | null]>([
  ["the loaded transcript's list over the status's", { todos: TOLD_TODOS }, true, { done: 1, total: 2 }],
  ["the status's list while the transcript is not loaded", { todos: TOLD_TODOS }, false, { done: 1, total: 4 }],
  ["nothing from a holder that went offline", { todos: TOLD_TODOS, offline: true }, false, null],
  ["nothing for a list the agent emptied", { todos: { ...TOLD_TODOS, items: [], done: 0, total: 0 } }, false, null],
  ["nothing where neither has a list", {}, false, null],
])("plan progress reads %s", (_, told, loaded, expected) => {
  const sessions = loaded ? { [ROW.id]: { ...emptySession(ROW.id, ROW.cwd), plan: LOADED_PLAN } } : {}

  expect(planOf({ statuses: { [ROW.id]: { ...status("working"), ...told } }, sessions }, ROW.id)).toEqual(expected)
})

const LONG_PLAN_STEPS = 20
const LONG_PLAN_FOCUS = 15
const longPlan = Array.from({ length: LONG_PLAN_STEPS }, (_, index) => ({
  content: `Step ${index}`,
  priority: "high" as const,
  status: index < LONG_PLAN_FOCUS ? ("completed" as const) : index === LONG_PLAN_FOCUS ? ("in_progress" as const) : ("pending" as const),
}))
const loadedWith = (plan: ChatSession["plan"]) => ({ [ROW.id]: { ...emptySession(ROW.id, ROW.cwd), plan } })

test("a loaded plan's line names its steps, and keeps one object while the list stays", () => {
  const state = { statuses: { [ROW.id]: { ...status("working"), todos: TOLD_TODOS } }, sessions: loadedWith(LOADED_PLAN) }
  const line = planLine(state, ROW.id)

  expect(line).toEqual({
    steps: [
      { text: "Review", status: "completed" },
      { text: "Merge", status: "pending" },
    ],
    before: 0,
    after: 0,
    done: 1,
    total: 2,
  })
  expect(planLine(state, ROW.id)).toBe(line!)
})

test("a long loaded plan's line holds every step, and its lineage a window around the step in progress", () => {
  const line = planLine({ statuses: {}, sessions: loadedWith(longPlan) }, ROW.id)!
  const lineage = lineageWindow(line)

  expect([line.steps.length, line.before, line.after, line.done]).toEqual([LONG_PLAN_STEPS, 0, 0, LONG_PLAN_FOCUS])
  expect(lineage).toEqual({ first: LONG_PLAN_STEPS - MAX_LINEAGE_STEPS, count: MAX_LINEAGE_STEPS })
})

const METRICS: PlanMetrics = { dot: 10, link: 5, stack: 20 }
const STACK_ROOM = METRICS.stack + METRICS.link
const dotsWidth = (count: number) => count * METRICS.dot + (count - 1) * METRICS.link
const planOfSteps = (steps: number, focus: number, told: Partial<PlanLine> = {}): PlanLine => ({
  steps: Array.from({ length: steps }, (_, index) => ({
    text: `Step ${index}`,
    status: index < focus ? "completed" : index === focus ? "in_progress" : "pending",
  })),
  before: 0,
  after: 0,
  done: focus,
  total: steps,
  ...told,
})

test.each<[string, PlanLine, number, PlanWindow]>([
  ["every step when they all fit", planOfSteps(20, 15), dotsWidth(20), { first: 0, count: 20 }],
  ["the step in focus mid-window, with a stack at each end", planOfSteps(21, 10), dotsWidth(5) + 2 * STACK_ROOM, { first: 8, count: 5 }],
  ["no stack before a focus near the start, its room spent on a step", planOfSteps(21, 1), dotsWidth(5) + 2 * STACK_ROOM, { first: 0, count: 6 }],
  ["one step short of all, the stack taking its room and more", planOfSteps(20, 15), dotsWidth(20) - 1, { first: 2, count: 18 }],
  ["a stack for steps the status left out, though the window starts at the first known", planOfSteps(4, 1, { before: 3, total: 7 }), dotsWidth(4) + STACK_ROOM, { first: 0, count: 4 }],
  ["the step in focus alone when nothing else fits", planOfSteps(20, 15), 1, { first: 15, count: 1 }],
  ["a few steps around the focus before the line is measured", planOfSteps(30, 20), 0, { first: 15, count: 12 }],
])("a plan line shows %s", (_, line, width, expected) => {
  const window = planWindow(line, width, METRICS)

  expect(window).toEqual(expected)
  expect(window.first <= focusOf(line.steps)! && focusOf(line.steps)! < window.first + window.count).toBe(true)
})

test("the steps a window hides at each end say where they sit, and how many this page never saw", () => {
  const line = planOfSteps(6, 3, { before: 2, after: 4, total: 12 })
  const window = { first: 2, count: 3 }

  expect(hiddenSteps(line, window, "before")).toEqual({ steps: line.steps.slice(0, 2), unknown: 2, from: 1, to: 4 })
  expect(hiddenSteps(line, window, "after")).toEqual({ steps: line.steps.slice(5), unknown: 4, from: 8, to: 12 })
  expect(hiddenSteps(planOfSteps(3, 0), { first: 0, count: 3 }, "before")).toBeNull()
  expect(hiddenSteps(planOfSteps(3, 0), { first: 0, count: 3 }, "after")).toBeNull()
})

test("a stack draws the hidden steps nearest the window first, then those this page never saw", () => {
  const line = planOfSteps(6, 3, { before: 2, after: 1, total: 9 })
  const window = { first: 2, count: 3 }

  expect(stackMarks(hiddenSteps(line, window, "before")!, "before", 3)).toEqual(["completed", "completed", "unknown"])
  expect(stackMarks(hiddenSteps(line, window, "after")!, "after", 3)).toEqual(["pending", "unknown"])
})

test.each([
  [1, 5, 20, "Steps 1–5 of 20"],
  [7, 7, 9, "Step 7 of 9"],
])("steps %i to %i of %i read %s", (from, to, total, expected) => {
  expect(stepRange(from, to, total)).toBe(expected)
})

test.each<[string, Partial<TodoSummary>, number, number]>([
  ["at the start", { first: 0, total: 4 }, 0, 0],
  ["in the middle", { first: 3, total: 10 }, 3, 3],
])("a told plan's line %s keeps what the status windowed", (_, window, before, after) => {
  const todos = { ...TOLD_TODOS, ...window }
  const line = planLine({ statuses: { [ROW.id]: { ...status("working"), todos } }, sessions: {} }, ROW.id)!

  expect(line.steps.map((step) => step.text)).toEqual(["Read", "Edit", "Test", "Ship"])
  expect([line.before, line.after, line.done, line.total]).toEqual([before, after, TOLD_TODOS.done, window.total!])
})

test.each<[string, Partial<SessionStatus>]>([
  ["a holder that went offline", { todos: TOLD_TODOS, offline: true }],
  ["an emptied list", { todos: { ...TOLD_TODOS, items: [], total: 0 } }],
  ["no list", {}],
])("%s draws no plan line", (_, told) => {
  expect(planLine({ statuses: { [ROW.id]: { ...status("working"), ...told } }, sessions: {} }, ROW.id)).toBeNull()
})

const PERMISSION: Ask = { kind: "permission", requestId: 1, toolCall: { toolCallId: "tool" }, options: [], replaced: false }

test("a finished plan waits behind an open ask and a turn this page started, and before failure", () => {
  const asking = { ...emptySession(ROW.id, ROW.cwd), failure: "failed" }
  expect(attention(status({ blocked: "plan" }), asking, true)).toBe("plan")
  expect(attention(status({ blocked: "plan" }), { ...asking, asks: [PERMISSION] }, true)).toBe("approval")
  expect(attention(status({ blocked: "plan" }), { ...asking, turn: { promptId: null } }, true)).toBe("working")
})

const SECRET: Ask = {
  kind: "question",
  requestId: 2,
  nativeId: "secret",
  message: "API token",
  questions: [{ question: "API token", header: "Token", options: [], multiple: false, optional: false, default: [], answer: { kind: "secret", name: "API_TOKEN" } }],
  source: null,
  subagentId: null,
}

test("a secret the page holds asks for a secret, and an approval still comes first", () => {
  const session = { ...emptySession(ROW.id, ROW.cwd), asks: [SECRET] }
  expect(attention(status("working"), session)).toBe("secret")
  expect(attention(status({ blocked: "question" }), session)).toBe("secret")
  expect(attention(status({ blocked: "secret" }), { ...session, asks: [PERMISSION, SECRET] })).toBe("approval")
})

test("a holder that went offline says nothing of what its session does", () => {
  expect(attention({ ...status({ blocked: "permission" }), offline: true })).toBeNull()
})

test.each<[Partial<ListedSession>, Attention | null, Section]>([
  [{ pinned: true }, "approval", "needs"],
  [{ pinned: true }, "secret", "needs"],
  [{ pinned: true }, "input", "needs"],
  [{ pinned: true }, "plan", "needs"],
  [{ pinned: true }, "provider", "needs"],
  [{ pinned: true }, "failed", "needs"],
  [{ pinned: true }, "working", "pinned"],
  [{ pinned: true }, "unseen", "pinned"],
  [{}, "working", "working"],
  [{}, "unseen", "done"],
  [{}, null, "recent"],
  [{ archivedAt: 123, pinned: true }, "working", "archived"],
])("each session has one attention section", (fields, pill, expected) => {
  expect(section({ ...ROW, ...fields }, pill)).toBe(expected)
})

test("pins sort by persisted order without mutating input", () => {
  const rows = [
    { ...ROW, id: "last", pinOrder: 9 },
    { ...ROW, id: "first", pinOrder: -2 },
    { ...ROW, id: "unset", pinOrder: null },
  ]
  expect([...rows].sort(pinOrder).map((row) => row.id)).toEqual(["first", "last", "unset"])
  expect(rows[0]?.id).toBe("last")
})

test("a session is placed by the longest root that holds it, not a shared path prefix", () => {
  const projects = [
    {
      id: "app",
      name: "App",
      root: "/work/app",
      sessions: [],
      worktrees: [
        { id: "main", root: "/work/app", branch: "main", main: true, sessions: [] },
        { id: "linked", root: "/work/app/linked", branch: "feature", main: false, sessions: [] },
        { id: "detached", root: "/work/detached", branch: null, main: false, sessions: [] },
      ],
    },
    { id: "notes", name: "Notes", root: "/work/notes", sessions: [], worktrees: null },
  ]
  expect(
    ["/work/app", "/work/app/linked/src", "/work/detached", "/work/notes/a", "/work/apple"].map((cwd) =>
      placeLabel(cwd, projects)
    )
  ).toEqual([
    `App${PLACE_SEPARATOR}main`,
    `App${PLACE_SEPARATOR}feature`,
    `App${PLACE_SEPARATOR}detached`,
    "Notes",
    "apple",
  ])
})

const NOW = Date.parse("2026-11-10T12:00:00Z")
test.each([
  ["2026-11-10T11:59:30Z", JUST_NOW],
  ["2026-11-10T11:55:00Z", "5m"],
  ["2026-11-10T09:00:00Z", "3h"],
  ["2026-11-08T12:00:00Z", "2d"],
  ["2026-10-20T12:00:00Z", "3w"],
  ["2024-11-10T12:00:00Z", "2y"],
  ["not a time", null],
])("a session updated at %s is aged %p", (updatedAt, expected) => {
  expect(age(updatedAt, NOW)).toBe(expected)
})

test("ACP arrangements accept the discovery contract and tolerate old servers", () => {
  const base = { sessionId: ROW.id, cwd: ROW.cwd }
  expect(
    listedSession({
      ...base,
      _meta: { caudra: { pinned: true, pinOrder: -2, archivedAt: "2026-01-01T00:00:00Z" } },
    })
  ).toMatchObject({ pinned: true, pinOrder: -2, archivedAt: 1767225600 })
  expect(section(listedSession(base), null)).toBe("recent")
  expect(
    listedSession({
      ...base,
      _meta: { caudra: { pinned: true, pinOrder: "bad", archivedAt: "bad" } },
    })
  ).toMatchObject({ pinned: true, pinOrder: null, archivedAt: null })
})

test.each<[(Attention | null)[], Attention | null]>([
  [["working", "unseen", "failed", "input", "approval"], "approval"],
  [["working", "unseen", "failed", "input", "plan"], "input"],
  [["working", "unseen", "failed", "provider", "plan"], "plan"],
  [["working", "unseen", "failed", "provider"], "provider"],
  [["working", "unseen", "failed"], "failed"],
  [["working", null, "unseen"], "unseen"],
  [[null, "working"], "working"],
  [[null], null],
  [[], null],
])("many sessions %j roll up to %s", (pills, expected) => {
  expect(rollUp(pills)).toBe(expected)
})

test("many sessions mark what the most pressing of them want and count what the reachable ones run", () => {
  const running = (session: string, state: SessionStatus["state"], offline = false): SessionStatus => ({
    ...status(state),
    session,
    subagents: [{ id: `${session}-task`, name: "task", started_at_ms: 0 }],
    more: 1,
    shells: 1,
    offline,
  })
  const statuses = { a: running("a", "working"), b: running("b", "working"), gone: running("gone", "working", true) }

  expect(activity({ statuses, sessions: {}, unseenSessions: {} }, ["a", "b", "gone", "idle"])).toEqual({
    pill: "working",
    count: 2,
    subagents: 4,
    shells: 2,
  })
  expect(activity({ statuses, sessions: {}, unseenSessions: {} }, [])).toEqual({ pill: null, count: 0, subagents: 0, shells: 0 })
})

test("rows show what needs the user, the pins in their order, what works, what finished unseen and then the rest", () => {
  const row = (id: string, fields: Partial<ListedSession> = {}): ListedSession => ({ ...ROW, id, ...fields })
  const pills: Record<string, Attention> = { busy: "working", asks: "input", done: "unseen", "done-pin": "unseen" }
  const rows = [
    row("idle"),
    row("done"),
    row("busy"),
    row("late-pin", { pinned: true, pinOrder: 2 }),
    row("asks"),
    row("gone", { archivedAt: 1 }),
    row("early-pin", { pinned: true, pinOrder: 1 }),
    row("done-pin", { pinned: true, pinOrder: 3 }),
  ]

  const shown = shownOrder(organize(rows, (id) => pills[id] ?? null))

  expect(shown.map((shownRow) => shownRow.id)).toEqual(["asks", "early-pin", "late-pin", "done-pin", "busy", "done", "idle"])
})

test.each<[string, Record<string, Attention>, [Section, string[]][]]>([
  [
    "marks what needs the user, the pins in their order, what works and what finished unseen",
    { asks: "input", done: "unseen", busy: "working", gone: "unseen" },
    [
      ["needs", ["asks"]],
      ["pinned", ["early-pin", "late-pin"]],
      ["working", ["busy"]],
      ["done", ["done"]],
    ],
  ],
  ["marks only the pins while every session rests", {}, [["pinned", ["early-pin", "late-pin"]]]],
])("a collapsed sidebar %s", (_, pills, expected) => {
  const row = (id: string, fields: Partial<ListedSession> = {}): ListedSession => ({ ...ROW, id, ...fields })
  const rows = [
    row("idle"),
    row("done"),
    row("busy"),
    row("late-pin", { pinned: true, pinOrder: 2 }),
    row("asks"),
    row("gone", { archivedAt: 1 }),
    row("early-pin", { pinned: true, pinOrder: 1 }),
  ]
  const pill = (id: string) => pills[id] ?? null

  const groups = railRows(organize(rows, pill))

  expect(groups.map((group) => [group.section, group.rows.map((marked) => marked.id)])).toEqual(expected)
})

test.each<[string, string[], string[], string[]]>([
  ["a session that starts working goes first", ["a", "b"], ["b", "c", "a"], ["c", "a", "b"]],
  ["a session that stops working leaves, and the rest keep their order", ["a", "b", "c"], ["c", "a"], ["a", "c"]],
  ["sessions that start together keep their given order", [], ["b", "a"], ["b", "a"]],
  ["sessions that start as others stop go first", ["a", "b"], ["d", "b", "c"], ["d", "c", "b"]],
])("%s", (_, previous, working, expected) => {
  expect(workingOrder(previous, working)).toEqual(expected)
})

test.each([
  ["the same sessions in another order", ["b", "a"]],
  ["no session at all", []],
])("the working order stays the same array for %s", (_, working) => {
  const previous = working.toSorted()

  expect(workingOrder(previous, working)).toBe(previous)
})

const HELD_ROWS = ["first", "held", "idle"]
const BOTH_WORK: Record<string, Attention> = { first: "working", held: "working" }

/** `HELD_ROWS` in their sections as `pills` place them, the rest resting. */
function organizedBy(pills: Record<string, Attention>) {
  return organize(HELD_ROWS.map((id): ListedSession => ({ ...ROW, id })), (id) => pills[id] ?? null)
}

const idsBySection = (organized: ReturnType<typeof organize>) =>
  Object.fromEntries(Object.entries(organized).map(([name, rows]) => [name, rows.map((row) => row.id)]))

test.each<[string, Record<string, Attention>]>([
  ["stops working", { first: "working" }],
  ["starts asking", { first: "working", held: "input" }],
  ["finishes unseen", { first: "working", held: "unseen" }],
])("a held row that %s stays where it was among the working rows", (_, pills) => {
  const place = placeOf(organizedBy(BOTH_WORK), "held")!

  const kept = heldInPlace(organizedBy(pills), new Map([["held", place]]))

  expect(place).toEqual({ section: "working", index: 1 })
  expect(idsBySection(kept)).toEqual({ needs: [], pinned: [], working: ["first", "held"], done: [], recent: ["idle"], archived: [] })
})

test.each<[string, string, Place]>([
  ["its section still lists", "held", { section: "working", index: 0 }],
  ["is no longer listed", "gone", { section: "working", index: 0 }],
])("a held row that %s leaves the sections as they are", (_, id, place) => {
  const organized = organizedBy(BOTH_WORK)

  expect(heldInPlace(organized, new Map([[id, place]]))).toBe(organized)
})

test("rows follow the working order, and rows it lacks go last in their own order", () => {
  const rows = ["late", "first", "unknown", "second", "other"].map((id): ListedSession => ({ ...ROW, id }))

  const ordered = byWorkingOrder(rows, ["first", "second", "late"])

  expect(ordered.map((row) => row.id)).toEqual(["first", "second", "late", "unknown", "other"])
})

test.each<[string | null, -1 | 1, string]>([
  ["a", 1, "b"],
  ["c", 1, "a"],
  ["a", -1, "c"],
  [null, 1, "a"],
  ["elsewhere", -1, "c"],
])("from %s, a step of %d opens %s", (from, direction, expected) => {
  const rows = ["a", "b", "c"].map((id) => ({ ...ROW, id }))

  expect(stepped(rows, from, direction)?.id).toBe(expected)
  expect(stepped([], from, direction)).toBeNull()
})

const LOCAL_NOW = new Date(2026, 10, 16, 0, 30).getTime()

test.each<[string, string | undefined, RecentGroup]>([
  ["later today", new Date(2026, 10, 16, 23, 0).toISOString(), "Today"],
  ["just after midnight", new Date(2026, 10, 16, 0, 0).toISOString(), "Today"],
  ["just before midnight", new Date(2026, 10, 15, 23, 59).toISOString(), "Yesterday"],
  ["two days back", new Date(2026, 10, 14, 12, 0).toISOString(), "This week"],
  ["eight days back", new Date(2026, 10, 8, 0, 0).toISOString(), "This week"],
  ["nine days back", new Date(2026, 10, 7, 23, 59).toISOString(), "Older"],
  ["no time", undefined, "Older"],
  ["an unreadable time", "soon", "Older"],
])("a row updated %s lists under its day group", (_case, updatedAt, group) => {
  expect(recentGroup(updatedAt, LOCAL_NOW)).toBe(group)
})

test("rows group in runs of their order", () => {
  const at = (id: string, day: number): ListedSession => ({ id, cwd: "/work/app", title: null, name: id, updatedAt: new Date(2026, 10, day, 12).toISOString() })
  const rows = [at("a", 16), at("b", 16), at("c", 15), at("d", 1), at("e", 16)]

  expect(recentGroups(rows, LOCAL_NOW).map(({ group, rows }) => [group, rows.map((row) => row.id)])).toEqual([
    ["Today", ["a", "b"]],
    ["Yesterday", ["c"]],
    ["Older", ["d"]],
    ["Today", ["e"]],
  ])
})

test("a session's listing parses its latest prompt and model", () => {
  const listed = listedSession({
    sessionId: "s1",
    cwd: "/work/app",
    _meta: { caudra: { model: "a/b", firstPrompt: "first", lastPrompt: "last" } },
  })

  expect([listed.firstPrompt, listed.lastPrompt, listed.model]).toEqual(["first", "last", "a/b"])
})
