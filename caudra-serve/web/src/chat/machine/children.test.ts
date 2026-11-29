import { beforeEach, describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import type { SubagentReport } from "@/acp/meta"
import { childEnding, childStanding, type Ending } from "@/chat/children/standing"
import { CHILD_STATES, ENDINGS, IN_BACKGROUND } from "@/chat/children/words"
import { toolKey } from "@/chat/draft"
import { chatStory, effects, given, LOAD_SIDE_EFFECTS, message, model, opens, says, SELF, selfReady, SESSION, staysPut, type ChatStep } from "@/chat/machine/fixtures"
import type { ChatModel } from "@/chat/machine/model"
import { itemsOf } from "@/chat/reducer"
import { rowDeriver, rowIds } from "@/chat/timeline"
import type { ChildBackground, Subagent } from "@/chat/types"
import { LIST_FEATURE, type Task, type TranscriptPage } from "@/orchestration/model"
import { taskListResultSchema } from "@/sessions/meta"
import { NO_CONTROLS } from "@/store/controls"

const CHILD = "tsk_find-the-callers"
const DELEGATING_CALL = "delegate"
const LISTING = { sessionControls: { [SESSION]: { ...NO_CONTROLS, features: [LIST_FEATURE] } } }

const listedTask = taskListResultSchema.parse(JSON.parse(readFileSync(new URL("../../sessions/fixtures/acp/task-list-result.json", import.meta.url), "utf8"))).tasks[0]

function task(state: string): Task {
  return { ...listedTask, task_id: CHILD, call_id: DELEGATING_CALL, root_call_id: DELEGATING_CALL, background: false, state, owner: { kind: "main" } }
}

function delegates(status: "in_progress" | "completed"): ChatStep {
  return says(SESSION, { sessionUpdate: "tool_call", toolCallId: DELEGATING_CALL, title: "Find the callers", status, _meta: { caudra: { toolName: "task" } } } as SessionUpdate)
}

/** A child's report. A `spawned`, which alone names the label, names the
 * child's own session and the call that started it. */
function reports(state: SubagentReport["state"], spawned = true): ChatStep {
  const session = { childSessionId: `${SESSION}/${CHILD}`, parentToolCallId: DELEGATING_CALL }
  const report: SubagentReport = { sessionId: SESSION, subagentId: CHILD, state, ...(spawned ? { label: "Find the callers", ...session } : {}) }
  return (run) => message({ type: "ReceivedSubagent", key: SELF, channel: run.model.links[SELF]!.channel!, report })(run)
}

function listsTasks(tasks: Task[]): ChatStep {
  return effects.resolve("ListTasks", ({ key, channel }) => ({ type: "TasksListed", key, channel, sessionId: SESSION, tasks }))
}

const flushed: ChatStep[] = [message({ type: "FlushDue" }), effects.ignore("ScheduleFlush", "ReadChildPage")]

const SAVED_PAGE: TranscriptPage = {
  taskId: CHILD, invocationId: "invocation-1", updates: [], nextCursor: null, prevCursor: null, total: 0,
  snapshotId: "snapshot-1", stableIds: true, start: 0, end: 0, saved: [], settled: [], finished: true, dropped: false,
}

/** Applies what was queued, and answers the first page read with the child's saved page. */
const readsPage: ChatStep[] = [
  message({ type: "FlushDue" }),
  effects.ignore("ScheduleFlush"),
  effects.resolve("ReadChildPage", ({ key, channel, subagentId, read }) => ({ type: "ChildPageRead", key, channel, sessionId: SESSION, subagentId, read, page: SAVED_PAGE })),
  ...flushed,
]

/** The delegating calls whose card draws the child. */
function cards(current: ChatModel): string[] {
  const session = current.sessions[SESSION]!
  return itemsOf(session).flatMap((item) => (item.type === "tool" && item.call.toolName === "task" && session.delegations[item.id] === CHILD ? [item.id] : []))
}

const oneCard: ChatStep = model((current) => expect(cards(current)).toEqual([DELEGATING_CALL]))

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

describe("a child draws one card at the call that started it", () => {
  test("live, as it runs and once it ends", () => {
    chatStory(
      given({}, LISTING),
      ...selfReady(),
      listsTasks([]),
      delegates("in_progress"),
      reports("working"),
      ...flushed,
      oneCard,
      reports("completed", false),
      delegates("completed"),
      ...flushed,
      listsTasks([task("succeeded")]),
      ...flushed,
      oneCard
    )
  })

  test("after a reload where it ended, which its saved page tells", () => {
    chatStory(given({}, LISTING), ...reloads(delegates("completed")), listsTasks([task("succeeded")]), ...readsPage, oneCard)
  })

  test("after a reload where it still runs and its spawned was kept", () => {
    chatStory(given({}, LISTING), ...reloads(delegates("in_progress"), reports("working")), listsTasks([task("running")]), ...flushed, oneCard)
  })

  test("where the task list links it before its spawned arrives", () => {
    chatStory(given({}, LISTING), ...reloads(delegates("in_progress")), listsTasks([task("running")]), ...flushed, reports("working"), ...flushed, oneCard)
  })
})

describe("a child that ends live", () => {
  test("never asks a server that lists no tasks", () => {
    chatStory(
      given(),
      ...selfReady(),
      delegates("in_progress"),
      reports("working"),
      ...flushed,
      reports("completed", false),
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
      reports("working"),
      ...flushed,
      reports(state, false),
      reports(state, false),
      message({ type: "FlushDue" }),
      effects.ignore("ScheduleFlush"),
      listsTasks([task(taskState)]),
      effects.expectNo("ListTasks"),
      ...flushed,
      reports(state, false),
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
      reports("working"),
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
      reports("working"),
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
      reports("working"),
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
      ...reloads(delegates("completed"), reports("working")),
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
    model((current) => expect(current.sideViews).toEqual({ [SESSION]: { kind: "child", key: CHILD } })),
    message({ type: "ReleasedSession", request: "release-1", sessionId: SESSION }),
    effects.resolve("CloseSession", ({ request }) => ({ type: "CloseAnswered", request, sessionId: SESSION })),
    effects.expect("Done", { request: "release-1" }),
    effects.expect("CloseChat", { sessionId: SESSION }),
    effects.ignore("ScheduleFlush"),
    model((current) => expect(current.sideViews).toEqual({}))
  )
})

/** Children a batch started, each under the id the batch ran its call
 * under, which no `tool_call` ever announces. */
describe("children a batch started", () => {
  const SIBLING = "map-the-callees"
  const NEXT_PROMPT = "next-prompt"
  const PROMPT_TEXT = "Read the fixture."
  const LABELS: Record<string, string> = { [CHILD]: "Find the callers", [SIBLING]: "Map the callees" }
  const BATCH = "batch-call"
  const batched = (index: number) => `${BATCH}:${index}`

  const listed = (subagentId: string, callId: string): Task => ({ ...task("running"), task_id: subagentId, call_id: callId, root_call_id: callId })
  const prompts: ChatStep = says(SESSION, { sessionUpdate: "user_message_chunk", messageId: NEXT_PROMPT, content: { type: "text", text: PROMPT_TEXT } })
  const batchStarts: ChatStep = says(SESSION, { sessionUpdate: "tool_call", toolCallId: BATCH, title: "Batching 2 tools", status: "in_progress", _meta: { caudra: { toolName: "batch" } } } as SessionUpdate)
  const batchRuns = (index: number, subagentId: string): ChatStep => (run) =>
    message({
      type: "ReceivedStructured",
      key: SELF,
      channel: run.model.links[SELF]!.channel!,
      notification: { sessionId: SESSION, runId: 1, event: { type: "batch_progress", id: BATCH, index, entry: { tool: "task", effect: "orchestrator", summary: LABELS[subagentId]!, status: "Running" } } },
    })(run)
  const spawns = (subagentId: string, index: number): ChatStep => (run) =>
    message({
      type: "ReceivedSubagent",
      key: SELF,
      channel: run.model.links[SELF]!.channel!,
      report: { sessionId: SESSION, subagentId, label: LABELS[subagentId], state: "working", childSessionId: `${SESSION}/${subagentId}`, parentToolCallId: batched(index) },
    })(run)

  const session = (current: ChatModel) => current.sessions[SESSION]!
  /** Derives rows step after step, as the page does, so each story also checks what a step changed. */
  let derive = rowDeriver()
  beforeEach(() => {
    derive = rowDeriver()
  })
  /** Every item key a row of the timeline shows, by turn. */
  const rowKeys = (current: ChatModel): string[][] => {
    const byTurn = new Map<string, string[]>()
    for (const row of derive(session(current))) byTurn.set(row.turn, [...(byTurn.get(row.turn) ?? []), ...rowIds(row)])
    return [...byTurn.values()]
  }
  const atTheBatch: ChatStep = model((current) => {
    expect(rowKeys(current).flat().filter((key) => key !== toolKey(BATCH) && !key.startsWith("user:"))).toEqual([])
    expect(session(current).delegations).toEqual({ [batched(0)]: CHILD, [batched(1)]: SIBLING })
  })

  test("draw at the batch from their spawned", () => {
    chatStory(given({}, LISTING), ...selfReady(), listsTasks([]), prompts, batchStarts, batchRuns(0, CHILD), batchRuns(1, SIBLING), spawns(CHILD, 0), spawns(SIBLING, 1), ...flushed, atTheBatch)
  })

  test("attached mid-turn, spawned sent ahead of the first prompt draw at the batch, after that prompt", () => {
    chatStory(
      given({}, LISTING),
      ...reloads(spawns(CHILD, 0), spawns(SIBLING, 1), prompts, batchStarts, batchRuns(0, CHILD), batchRuns(1, SIBLING)),
      listsTasks([listed(CHILD, batched(0)), listed(SIBLING, batched(1))]),
      ...flushed,
      atTheBatch,
      model((current) => expect(rowKeys(current)).toEqual([[`user:${NEXT_PROMPT}`, toolKey(BATCH)]]))
    )
  })
})
