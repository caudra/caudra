import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import type { SubagentReport } from "@/acp/meta"
import { childEnding, childStanding, type Ending } from "@/chat/children/standing"
import { cardKind } from "@/chat/children/vendor/links"
import { CHILD_STATES, ENDINGS, IN_BACKGROUND } from "@/chat/children/words"
import { chatStory, effects, given, LOAD_SIDE_EFFECTS, message, model, opens, says, SELF, selfReady, SESSION, staysPut, type ChatStep } from "@/chat/machine/fixtures"
import type { ChatModel } from "@/chat/machine/model"
import { itemsOf } from "@/chat/reducer"
import type { ChildBackground, ChildTier, Subagent } from "@/chat/types"
import { LIST_FEATURE, type Task, type TranscriptPage } from "@/orchestration/model"
import { taskListResultSchema } from "@/sessions/meta"
import { NO_CONTROLS } from "@/store/controls"

const CHILD = "tsk_find-the-callers"
const DELEGATING_CALL = "delegate"
const LISTING = { sessionControls: { [SESSION]: { ...NO_CONTROLS, features: [LIST_FEATURE] } } }

const listedTask = taskListResultSchema.parse(JSON.parse(readFileSync(new URL("../../sessions/fixtures/acp/task-list-result.json", import.meta.url), "utf8"))).tasks[0]

function task(state: string): Task {
  return { ...listedTask, task_id: CHILD, call_id: DELEGATING_CALL, root_call_id: DELEGATING_CALL, background: false, state }
}

function delegates(status: "in_progress" | "completed"): ChatStep {
  return says(SESSION, { sessionUpdate: "tool_call", toolCallId: DELEGATING_CALL, title: "Find the callers", status, _meta: { caudra: { toolName: "task" } } } as SessionUpdate)
}

/** A child's report. A `spawned`, which alone names the label, names the
 * child's own session where the session's children have sessions. */
function reports(tier: ChildTier, state: SubagentReport["state"], spawned = true): ChatStep {
  const session = tier === "sessions" ? { childSessionId: `${SESSION}/${CHILD}`, parentToolCallId: DELEGATING_CALL } : {}
  const report: SubagentReport = { sessionId: SESSION, subagentId: CHILD, state, ...(spawned ? { label: "Find the callers", ...session } : {}) }
  return (run) => message({ type: "ReceivedSubagent", key: SELF, channel: run.model.links[SELF]!.channel!, report })(run)
}

function listsTasks(tasks: Task[]): ChatStep {
  return effects.resolve("ListTasks", ({ key, channel }) => ({ type: "TasksListed", key, channel, sessionId: SESSION, tasks }))
}

const flushed: ChatStep[] = [message({ type: "FlushDue" }), effects.ignore("ScheduleFlush", "ReadChildPage")]

/** A saved page as each tier answers it: one for a child with a session of its own says whether its transcript was dropped. */
const PAGES: Record<ChildTier, TranscriptPage> = {
  vendor: { taskId: CHILD, invocationId: "invocation-1", updates: [], nextCursor: null, prevCursor: null, total: 0 },
  sessions: { taskId: CHILD, invocationId: "invocation-1", updates: [], nextCursor: null, prevCursor: null, total: 0, snapshotId: "snapshot-1", stableIds: true, start: 0, end: 0, saved: [], settled: [], finished: true, dropped: false },
}

/** Applies what was queued, and answers the first page read with the page `tier` answers. */
function readsPage(tier: ChildTier): ChatStep[] {
  return [
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush"),
    effects.resolve("ReadChildPage", ({ key, channel, subagentId, read }) => ({ type: "ChildPageRead", key, channel, sessionId: SESSION, subagentId, read, page: PAGES[tier] })),
    ...flushed,
  ]
}

/** The cards that draw the child: its timeline row, and each delegating call that draws it in its place. */
function cards(current: ChatModel): string[] {
  const session = current.sessions[SESSION]!
  const row = session.subagents.find((candidate) => candidate.id === CHILD)
  return itemsOf(session).flatMap((item) => {
    if (item.type === "subagent" && item.subagent.id === CHILD) return ["vendor"]
    if (item.type === "tool" && item.call.toolName === "task" && session.delegations[item.id] === CHILD) return [cardKind(row)]
    return []
  })
}

const KIND: Record<ChildTier, string> = { sessions: "delegation", vendor: "vendor" }

function oneCard(tier: ChildTier): ChatStep {
  return model((current) => expect(cards(current)).toEqual([KIND[tier]]))
}

/** Opens the session with `replayed` arriving before its load is answered, as a reload replays it. */
function reloads(...replayed: ChatStep[]): ChatStep[] {
  return [
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: "/proj", title: null }, placement: "retarget" }),
    effects.expect("ShowSession", { sessionId: SESSION }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    staysPut(SESSION),
    ...replayed,
    effects.ignore("Held"),
    effects.resolve("Load", ({ restoration }) => ({ type: "LoadAnswered", restoration, configOptions: [], meta: undefined }), { sessionId: SESSION }),
    effects.ignore(...LOAD_SIDE_EFFECTS),
  ]
}

const TIERS: ChildTier[] = ["vendor", "sessions"]

/** A Vendor `spawned` of another child, which tells the session's tier. */
const otherSpawned: ChatStep = (run) =>
  message({ type: "ReceivedSubagent", key: SELF, channel: run.model.links[SELF]!.channel!, report: { sessionId: SESSION, subagentId: "other", label: "Other" } })(run)

describe.each(TIERS)("a %s session's child draws the same card", (tier) => {
  test("live, as it runs and once it ends", () => {
    chatStory(
      given({}, LISTING),
      ...selfReady(),
      listsTasks([]),
      delegates("in_progress"),
      reports(tier, "working"),
      ...flushed,
      oneCard(tier),
      reports(tier, "completed", false),
      delegates("completed"),
      ...flushed,
      listsTasks([task("succeeded")]),
      ...flushed,
      oneCard(tier)
    )
  })

  test("after a reload where it ended, which its saved page tells", () => {
    chatStory(given({}, LISTING), ...reloads(delegates("completed")), listsTasks([task("succeeded")]), ...readsPage(tier), oneCard(tier))
  })

  test("after a reload where it still runs and its spawned was kept", () => {
    chatStory(given({}, LISTING), ...reloads(delegates("in_progress"), reports(tier, "working")), listsTasks([task("running")]), ...flushed, oneCard(tier))
  })

  test("where the task list links it before its spawned arrives", () => {
    chatStory(given({}, LISTING), ...reloads(delegates("in_progress")), listsTasks([task("running")]), ...flushed, reports(tier, "working"), ...flushed, oneCard(tier))
  })
})

test("a session another child's spawned told draws a child whose spawned never came without reading its page", () => {
  chatStory(
    given({}, LISTING),
    ...reloads(delegates("completed")),
    otherSpawned,
    ...flushed,
    listsTasks([task("succeeded")]),
    message({ type: "FlushDue" }),
    effects.ignore("ScheduleFlush"),
    effects.expectNo("ReadChildPage"),
    oneCard("vendor")
  )
})

test("a Vendor child the task list drew at its call keeps one card once its own spawned arrives", () => {
  chatStory(
    given({}, LISTING),
    ...reloads(delegates("in_progress")),
    otherSpawned,
    ...flushed,
    listsTasks([task("running")]),
    ...flushed,
    oneCard("vendor"),
    reports("vendor", "working"),
    ...flushed,
    oneCard("vendor")
  )
})

describe("a child that ends live", () => {
  test("never asks a server that lists no tasks", () => {
    chatStory(
      given(),
      ...selfReady(),
      delegates("in_progress"),
      reports("sessions", "working"),
      ...flushed,
      reports("sessions", "completed", false),
      message({ type: "FlushDue" }),
      effects.ignore("ScheduleFlush", "ReadChildPage"),
      effects.expectNo("ListTasks")
    )
  })

  test.each<[string, Task["state"], SubagentReport["state"], Ending["title"]]>([
    ["blocked", "blocked", "completed", ENDINGS.blocked],
    ["stopped with reports", "cancelled", "stopped", ENDINGS.update],
  ])("reads the task list once, so one %s shows its ending without a reload", (_name, taskState, state, title) => {
    chatStory(
      given({}, LISTING),
      ...selfReady(),
      listsTasks([]),
      delegates("in_progress"),
      reports("sessions", "working"),
      ...flushed,
      reports("sessions", state, false),
      reports("sessions", state, false),
      message({ type: "FlushDue" }),
      effects.ignore("ScheduleFlush"),
      listsTasks([task(taskState)]),
      effects.expectNo("ListTasks"),
      ...flushed,
      reports("sessions", state, false),
      ...flushed,
      effects.expectNo("ListTasks"),
      model((current) => {
        const row = current.sessions[SESSION]!.subagents.find((candidate) => candidate.id === CHILD)!
        expect(childStanding(row, false).word).toBe(taskState === "blocked" ? ENDINGS.blocked : CHILD_STATES.stopped)
        expect(childEnding(row)?.title).toBe(title)
      })
    )
  })
})

describe("a child moved to the background", () => {
  const moves = (standing: ChildBackground): ChatStep[] => [message({ type: "BackgroundingChild", sessionId: SESSION, subagentId: CHILD, standing }), ...flushed]
  const row = (current: ChatModel) => current.sessions[SESSION]!.subagents.find((candidate) => candidate.id === CHILD)!
  const backgroundTask: Task = { ...task("running"), background: true }

  test.each<[string, ChildBackground[], Pick<Subagent, "backgrounding" | "background">, string]>([
    ["waits for the answer", ["asked"], { backgrounding: true }, CHILD_STATES.working],
    ["moves once the server says so", ["asked", "moved"], { background: true }, IN_BACKGROUND],
    ["stays in its turn on any other answer", ["asked", "kept"], {}, CHILD_STATES.working],
  ])("%s", (_name, standings, fields, word) => {
    chatStory(
      given(),
      ...selfReady(),
      delegates("in_progress"),
      reports("sessions", "working"),
      ...flushed,
      ...standings.flatMap(moves),
      model((current) => {
        const { backgrounding, background } = row(current)
        expect({ ...(backgrounding && { backgrounding }), ...(background && { background }) }).toEqual(fields)
        expect(childStanding(row(current), false).word).toBe(word)
      })
    )
  })

  test("a confirmed move reads the task surface again", () => {
    chatStory(
      given(),
      ...selfReady(),
      reports("sessions", "working"),
      ...flushed,
      model((current) => expect(current.orchestrationRevision[SESSION]).toBe(1)),
      ...moves("moved"),
      model((current) => expect(current.orchestrationRevision[SESSION]).toBe(2))
    )
  })

  test("a move another page asked shows once the call that waited on it finishes and the task list says so", () => {
    chatStory(
      given({}, LISTING),
      ...selfReady(),
      listsTasks([]),
      delegates("in_progress"),
      reports("sessions", "working"),
      ...flushed,
      says(SESSION, { sessionUpdate: "tool_call_update", toolCallId: DELEGATING_CALL, status: "completed" }),
      message({ type: "FlushDue" }),
      effects.ignore("ScheduleFlush", "ReadChildPage"),
      listsTasks([backgroundTask]),
      ...flushed,
      model((current) => expect(childStanding(row(current), false).word).toBe(IN_BACKGROUND))
    )
  })

  test("after a reload, the task list tells it", () => {
    chatStory(
      given({}, LISTING),
      ...reloads(delegates("completed"), reports("sessions", "working")),
      listsTasks([backgroundTask]),
      ...flushed,
      model((current) => expect(row(current).background).toBe(true))
    )
  })
})

test("a closed session forgets the child it showed, so reopening it shows the parent alone", () => {
  chatStory(
    given(),
    ...selfReady(),
    message({ type: "OpenedChild", sessionId: SESSION, subagentId: CHILD }),
    model((current) => expect(current.openChildren).toEqual({ [SESSION]: CHILD })),
    message({ type: "ReleasedSession", request: "release-1", sessionId: SESSION }),
    effects.resolve("CloseSession", ({ request }) => ({ type: "CloseAnswered", request, sessionId: SESSION })),
    effects.expect("Done", { request: "release-1" }),
    effects.expect("CloseChat", { sessionId: SESSION }),
    effects.ignore("ScheduleFlush"),
    model((current) => expect(current.openChildren).toEqual({}))
  )
})
