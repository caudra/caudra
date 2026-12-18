import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import type { SubagentReport } from "@/acp/meta"
import { emptySession, itemsOf, reduce, unreadGuidanceText } from "@/chat/reducer"
import { turnFacts } from "@/chat/turn/facts"
import type { ChatEvent, ChatSession, Subagent } from "@/chat/types"
import type { Task, TranscriptPage } from "@/orchestration/model"
import { taskListResultSchema } from "@/sessions/meta"

import { childPath, childReads, childShown, delegatedAt, reduceChildren } from "./session"

const PARENT = "parent"
const CHILD = "tsk_find-the-callers"
const OTHER = "map-the-callees"
const DELEGATING_CALL = "delegate"
const SNAPSHOT = "snapshot-1"
const LABEL = "Find the callers"
const FIRST_GUIDANCE = "Look in the tests too."
const SECOND_GUIDANCE = "Skip the vendored code."
const THIRD_GUIDANCE = "Skip vendor/ and dist/."
const NOW = 1_000
const ENDED_AT = 4_500
const PROMPT_KEY = "user:prompt"

const listedTask = taskListResultSchema.parse(JSON.parse(readFileSync(new URL("../../../../src/sessions/fixtures/acp/task-list-result.json", import.meta.url), "utf8"))).tasks[0]
/** A task the root started. */
const fixtureTask: Task = { ...listedTask, owner: { kind: "main" } }

function spawned(more: Partial<SubagentReport> = {}): ChatEvent {
  return { type: "subagent", report: { sessionId: PARENT, subagentId: CHILD, label: LABEL, state: "working", ...more } }
}

/** The parent after `events` at `now`, as the machine applies them: the reducer, then the children. */
function after(events: readonly ChatEvent[], session: ChatSession = emptySession(PARENT, null), now = NOW): ChatSession {
  return reduceChildren(reduce(session, events, now), events, now, session.readiness === "ready")
}

/** A whole saved transcript of one message that the read `read` got. */
function wholePage(read: ChatSession["childConversations"][string]["history"]["reading"]): ChatEvent {
  const page: TranscriptPage = {
    taskId: CHILD,
    invocationId: "invocation-1",
    updates: [{ sessionUpdate: "user_message_chunk", messageId: "prompt", content: { type: "text", text: "List every caller." }, _meta: { caudra: { messageIndex: 0 } } }],
    nextCursor: null,
    prevCursor: null,
    total: 1,
    snapshotId: SNAPSHOT,
    snapshotChanged: false,
    stableIds: true,
    start: 0,
    end: 1,
    saved: [],
    settled: [],
    finished: false,
    dropped: false,
  }
  return { type: "child-page", subagentId: CHILD, read: read!, page }
}

describe("a parent's children", () => {
  test("a child draws on the call that started it, with no row of its own", () => {
    const streaming = after([spawned({ childSessionId: `${PARENT}/${CHILD}`, parentToolCallId: DELEGATING_CALL })])

    expect(itemsOf(streaming)).toEqual([])
    expect(streaming.delegations[DELEGATING_CALL]).toBe(CHILD)
  })

  test("a child that ends reads its saved tail again, to learn whether the transcript is whole", () => {
    let session = after([spawned({ childSessionId: `${PARENT}/${CHILD}`, parentToolCallId: DELEGATING_CALL })])
    session = { ...session, readiness: "ready" }
    const first = childReads(session)
    session = after([wholePage(first.reads[0].read)], first.session)
    expect(childReads(session).reads).toEqual([])

    session = after([spawned({ state: "completed" })], session)

    expect(childReads(session).reads.map(({ subagentId }) => subagentId)).toEqual([CHILD])
  })

  test("a child's prompt runs its turn from when it streamed until the child ends", () => {
    const prompt: ChatEvent = { type: "child", subagentId: CHILD, event: { type: "update", update: { sessionUpdate: "user_message_chunk", messageId: "prompt", content: { type: "text", text: LABEL } } } }
    const ready: ChatSession = { ...emptySession(PARENT, null), readiness: "ready" }
    const running = after([spawned({ childSessionId: `${PARENT}/${CHILD}`, parentToolCallId: DELEGATING_CALL }), prompt], ready)
    const ended = after([spawned({ state: "completed" })], running, ENDED_AT)

    expect(turnFacts(running.childConversations[CHILD].shown, PROMPT_KEY)).toMatchObject({ running: true, sentAt: NOW })
    expect(turnFacts(ended.childConversations[CHILD].shown, PROMPT_KEY)).toMatchObject({ running: false, durationMs: ENDED_AT - NOW })
  })

  test("the task list gives a child its start by the server's clock, how it ended, and what it reported", () => {
    const streaming = after([spawned({ childSessionId: `${PARENT}/${CHILD}`, parentToolCallId: DELEGATING_CALL })], { ...emptySession(PARENT, null), readiness: "ready" })
    const replayed = reduceChildren(reduce(emptySession(PARENT, null), [spawned()], null), [spawned()], null, false)
    const blocked = { ...fixtureTask, task_id: CHILD, call_id: DELEGATING_CALL, background: false, state: "blocked" }

    const listed = after([{ type: "tasks", tasks: [blocked] }], { ...replayed, subagents: replayed.subagents.map((row) => ({ ...row, childSessionId: `${PARENT}/${CHILD}` })) })

    expect(streaming.subagents[0].startedAt).toBe(NOW)
    expect(replayed.subagents[0].startedAt).toBeUndefined()
    expect(listed.subagents[0]).toMatchObject({ state: "completed", blocked: true, startedAt: fixtureTask.created_at * 1000, reports: fixtureTask.reports })
  })

  test.each([
    ["succeeded", "completed"],
    ["failed", "failed"],
    ["interrupted", "failed"],
    ["cancelled", "stopped"],
    ["running", "working"],
  ] as const)("a listed task %s is a child %s", (state, expected) => {
    const session = after([{ type: "tasks", tasks: [{ ...fixtureTask, task_id: CHILD, background: false, state }] }])

    expect(session.subagents[0].state).toBe(expected)
  })

  test("guidance stays queued until the child's conversation shows it taking it, and a later one supersedes it", () => {
    const queued = (id: number, text: string, superseded: number | null = null): ChatEvent => ({
      type: "structured",
      notification: { sessionId: PARENT, runId: null, event: { type: "task_guidance_queued", task_id: CHILD, id, text, interrupt: false, superseded } },
    })
    const takes = (text: string): ChatEvent => ({ type: "child", subagentId: CHILD, event: { type: "update", update: { sessionUpdate: "user_message_chunk", messageId: "guided", content: { type: "text", text } } } })
    let session = after([spawned({ childSessionId: `${PARENT}/${CHILD}`, parentToolCallId: DELEGATING_CALL })])

    session = after([queued(1, FIRST_GUIDANCE), queued(2, SECOND_GUIDANCE)], session)
    expect(session.subagents[0].queuedGuidance?.map(({ id }) => id)).toEqual([1, 2])
    session = after([queued(3, THIRD_GUIDANCE, 2)], session)
    expect(session.subagents[0].queuedGuidance?.map(({ id }) => id)).toEqual([1, 3])
    session = after([takes(FIRST_GUIDANCE), takes(THIRD_GUIDANCE)], session)
    expect(session.subagents[0].queuedGuidance).toBeUndefined()
  })

  test("only confirmed unread guidance adds a notice, once and by child label", () => {
    const session = after([
      spawned(),
      { type: "structured", notification: { sessionId: PARENT, runId: null, event: { type: "task_guidance_queued", task_id: CHILD, id: 1, text: FIRST_GUIDANCE, interrupt: false, superseded: null } } },
    ])

    expect(itemsOf(session)).toEqual([])
    const finished = after([spawned({ state: "completed" })], session)
    expect(itemsOf(finished)).toEqual([])
    const unread = { type: "guidance-unread", taskId: CHILD } as const
    const page = wholePage({ position: "end", have: [] })
    if (page.type !== "child-page") throw new Error("Expected a child page")
    const replay = { ...page, page: { ...page.page, finished: true, unreadGuidance: true } }
    const expected = [{ type: "notice", text: unreadGuidanceText(LABEL) }]
    const past = { ...replay, read: { ...page.read, run: { taskId: CHILD, invocationId: page.page.invocationId } } }
    expect(itemsOf(reduce(finished, [past], null))).toEqual([])
    expect(itemsOf(reduce(finished, [replay], null))).toMatchObject(expected)
    expect(itemsOf(reduce(finished, [unread, replay, unread], NOW))).toMatchObject(expected)
  })

  test("a stop shows until the child ends or the stop is refused, and never once it ended", () => {
    const stopping = (value: boolean): ChatEvent => ({ type: "child-stopping", subagentId: CHILD, stopping: value })
    const working = after([spawned()])

    expect(after([stopping(true)], working).subagents[0].stopping).toBe(true)
    expect(after([stopping(true), stopping(false)], working).subagents[0].stopping).toBeUndefined()
    expect(after([stopping(true), spawned({ state: "stopped" })], working).subagents[0].stopping).toBeUndefined()
    expect(after([spawned({ state: "stopped" }), stopping(true)], working).subagents[0].stopping).toBeUndefined()
  })

  test("a background agent task stays on the task surface, and a foreground one gets its card", () => {
    const background = { ...fixtureTask, task_id: "background", call_id: "background-call", background: true }
    const foreground = { ...fixtureTask, task_id: "foreground", call_id: "foreground-call", background: false }

    const session = after([{ type: "tasks", tasks: [background, foreground] }])

    expect(session.delegations).toEqual({ "foreground-call": "foreground" })
    expect(Object.keys(session.childConversations)).toEqual(["foreground"])
  })

  test("a listed grandchild is linked to the call of the child that started it, apart from another child's call of the same id", () => {
    const reused = "call-1"
    const child = (id: string): Task => ({ ...fixtureTask, task_id: id, call_id: `delegate-${id}`, invocation_id: `invocation-${id}`, background: false })
    const grandchild = (id: string, owner: string): Task => ({ ...fixtureTask, task_id: id, call_id: reused, invocation_id: `invocation-${id}`, background: false, owner: { kind: "child", invocation_id: `invocation-${owner}` } })
    const orphan: Task = { ...grandchild("orphan", "unlisted"), call_id: "call-2" }
    const session = after([{ type: "tasks", tasks: [child(CHILD), child(OTHER), grandchild("first", CHILD), grandchild("second", OTHER), orphan] }])
    const row = (id: string) => session.subagents.find((candidate) => candidate.id === id)

    expect([delegatedAt(session, `${PARENT}/${CHILD}`, reused), delegatedAt(session, `${PARENT}/${OTHER}`, reused), delegatedAt(session, PARENT, reused)]).toEqual(["first", "second", undefined])
    expect(row("second")).toMatchObject({ parentSessionId: `${PARENT}/${OTHER}`, parentToolCallId: reused })
    expect(Object.values(session.delegations)).not.toContain("orphan")
    expect(row("orphan")?.parentSessionId).toBeUndefined()
  })

  test("a child only an end report named reads its saved pages once the task list names it", () => {
    const ready: ChatSession = { ...emptySession(PARENT, null), readiness: "ready" }
    const ended = after([{ type: "subagent", report: { sessionId: PARENT, subagentId: CHILD, state: "completed" } }], ready)
    const listed = after([{ type: "tasks", tasks: [{ ...fixtureTask, task_id: CHILD, call_id: DELEGATING_CALL, background: false, state: "succeeded" }] }], ended)

    expect(childReads(ended).reads).toEqual([])
    expect(childReads(listed).reads.map(({ subagentId }) => subagentId)).toEqual([CHILD])
    expect(listed.delegations).toEqual({ [DELEGATING_CALL]: CHILD })
  })

  test("a listed child no spawned told of draws at its call on its own session's pages, and keeps them when a read fails", () => {
    const listed = { ...fixtureTask, task_id: CHILD, call_id: DELEGATING_CALL, background: false, state: "succeeded" }
    const waiting = after([{ type: "tasks", tasks: [listed] }], { ...emptySession(PARENT, null), readiness: "ready" })
    const { session: reading } = childReads(waiting)

    const failed = after([{ type: "child-page-failed", subagentId: CHILD }], reading)

    expect(waiting.delegations).toEqual({ [DELEGATING_CALL]: CHILD })
    expect(waiting.childConversations[CHILD].sessionId).toBe(`${PARENT}/${CHILD}`)
    expect(failed.childConversations[CHILD].history.failed).toBe(true)
  })
})

describe("a spawned that names the start and the delegating session", () => {
  const SERVER_START = 400

  test.each<[string, Partial<SubagentReport>, number | null, number | undefined]>([
    ["live, the server's start wins over this page's clock", { startedAt: SERVER_START }, NOW, SERVER_START],
    ["on a replay, the server's start is known at once", { startedAt: SERVER_START }, null, SERVER_START],
    ["live, an older server's child starts by this page's clock", {}, NOW, NOW],
    ["on a replay, an older server's start waits for the task list", {}, null, undefined],
  ])("%s", (_name, more, now, started) => {
    const events = [spawned(more)]
    expect(reduceChildren(reduce(emptySession(PARENT, null), events, now), events, now, false).subagents[0].startedAt).toBe(started)
  })

  test.each<[string, string | undefined, string, string | undefined]>([
    ["a nested child is found at its call in the delegating child's session", `${PARENT}/${OTHER}`, `${PARENT}/${OTHER}`, CHILD],
    ["a nested child is not found at a root call of the same id", `${PARENT}/${OTHER}`, PARENT, undefined],
    ["a first-level child is found at the root's call", PARENT, PARENT, CHILD],
    ["an older server's child is found at its call in any session", undefined, `${PARENT}/${OTHER}`, CHILD],
  ])("%s", (_name, parentSessionId, shownIn, found) => {
    const session = after([spawned({ childSessionId: `${PARENT}/${CHILD}`, parentToolCallId: DELEGATING_CALL, parentSessionId })])

    expect(delegatedAt(session, shownIn, DELEGATING_CALL)).toBe(found)
  })
})

describe("a child's prefill", () => {
  const frame: ChatEvent = { type: "child", subagentId: CHILD, event: { type: "prefill", progress: { processed: 1_000, total: 4_000, cache: 0 }, at: NOW } }

  test.each<[string, ChatEvent[], boolean]>([
    ["a frame keeps its own key", [frame], true],
    ["a reload after a frame in the same batch starts without it", [frame, { type: "reset" }], false],
  ])("%s", (_name, events, kept) => {
    expect(Object.hasOwn(after(events).childPrefill, CHILD)).toBe(kept)
  })
})

describe("the path to a child", () => {
  const NESTED = "read-the-tests"
  const DEEPEST = "grep-the-tests"
  const row = (id: string, parentSessionId?: string, childSessionId?: string): Subagent => ({
    id,
    label: id,
    state: "working",
    tokens: null,
    activity: null,
    error: null,
    ...(parentSessionId === undefined ? {} : { parentSessionId }),
    ...(childSessionId === undefined ? {} : { childSessionId }),
  })
  const listing = (...subagents: Subagent[]): ChatSession => ({ ...emptySession(PARENT, null), subagents })
  const ids = (session: ChatSession, subagentId: string) => childPath(session, subagentId).map((step) => step.id)

  test.each<[string, Subagent[], string, string[]]>([
    ["a child the root started is a path of itself", [row(CHILD)], CHILD, [CHILD]],
    ["a child the root names as its parent is a path of itself", [row(CHILD, PARENT)], CHILD, [CHILD]],
    ["a nested child follows each parent's session to the root", [row(CHILD), row(NESTED, `${PARENT}/${CHILD}`), row(DEEPEST, `${PARENT}/${NESTED}`)], DEEPEST, [CHILD, NESTED, DEEPEST]],
    ["a parent's session found by the session its row names", [row(CHILD, undefined, "elsewhere"), row(NESTED, "elsewhere")], NESTED, [CHILD, NESTED]],
    ["a parent the root does not list ends the path", [row(NESTED, `${PARENT}/${CHILD}`)], NESTED, [NESTED]],
    ["parents that loop end the path", [row(CHILD, `${PARENT}/${NESTED}`), row(NESTED, `${PARENT}/${CHILD}`)], NESTED, [CHILD, NESTED]],
    ["a child the root does not list has no path", [row(CHILD)], OTHER, []],
  ])("%s", (_name, subagents, subagentId, path) => {
    expect(ids(listing(...subagents), subagentId)).toEqual(path)
  })
})

describe("what a child's view shows", () => {
  const opened = () => childReads(after([{ type: "child-opened", subagentId: CHILD }], { ...emptySession(PARENT, null), readiness: "ready" })).session
  const answered = (session: ChatSession, page: Partial<TranscriptPage> = {}) => {
    const event = wholePage(session.childConversations[CHILD].history.reading)
    return after([event.type === "child-page" ? { ...event, page: { ...event.page, ...page } } : event], session)
  }
  const failed = (session: ChatSession) => after([{ type: "child-page-failed", subagentId: CHILD }], session)

  test("a saved conversation loads, then shows its rows, or why it shows none", () => {
    const loading = opened()

    expect(childShown(loading, CHILD, true)).toBe("loading")
    expect(childShown(answered(loading), CHILD, true)).toBe("rows")
    expect(childShown(answered(loading, { updates: [], total: 0, end: 0, snapshotId: null }), CHILD, true)).toBe("empty")
    expect(childShown(failed(loading), CHILD, true)).toBe("failed")
    expect(childShown(loading, CHILD, false)).toBe("needs-update")
    expect(childShown(loading, OTHER, true)).toBe("unavailable")
  })
})
