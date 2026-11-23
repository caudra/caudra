import { beforeEach, describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { createElement } from "react"
import { renderToStaticMarkup } from "react-dom/server"

import type { SubagentReport } from "@/acp/meta"
import { childEnding, childStanding, type Ending } from "@/chat/children/standing"
import { vendorCardKey } from "@/chat/children/vendor/ids"
import { cardKind } from "@/chat/children/vendor/links"
import { CHILD_STATES, ENDINGS, IN_BACKGROUND } from "@/chat/children/words"
import { toolKey } from "@/chat/draft"
import { chatStory, effects, given, LOAD_SIDE_EFFECTS, message, model, opens, says, SELF, selfReady, SESSION, staysPut, type ChatStep } from "@/chat/machine/fixtures"
import type { ChatModel } from "@/chat/machine/model"
import { itemsOf } from "@/chat/reducer"
import { ConversationRunning, useStreaming } from "@/chat/streaming"
import { rowDeriver } from "@/chat/timeline"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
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

/** The cards that draw the child: its own row while no call shown draws it, and each delegating call that does. */
function cards(current: ChatModel): string[] {
  const session = current.sessions[SESSION]!
  const row = session.subagents.find((candidate) => candidate.id === CHILD)
  return itemsOf(session).flatMap((item) => {
    if (item.type === "subagent" && item.subagent.id === CHILD) return item.anchored ? [] : ["vendor"]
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

/** Answers the read a load starts and the one another child's `spawned` starts, as no call is known to have started that child. */
function answersBoth(tasks: Task[]): ChatStep[] {
  return [listsTasks(tasks), listsTasks(tasks)]
}

describe.each(TIERS)("a %s session's child draws the same card", (tier) => {
  /** A Vendor `spawned` names no call, so the page asks the task list which call started the child. */
  const linksLive: ChatStep[] = tier === "vendor" ? [listsTasks([task("running")]), ...flushed] : []

  test("live, as it runs and once it ends", () => {
    chatStory(
      given({}, LISTING),
      ...selfReady(),
      listsTasks([]),
      delegates("in_progress"),
      reports(tier, "working"),
      ...flushed,
      ...linksLive,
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
    chatStory(given({}, LISTING), ...reloads(delegates("in_progress")), listsTasks([task("running")]), ...flushed, reports(tier, "working"), ...flushed, ...linksLive, oneCard(tier))
  })
})

test("a session another child's spawned told draws a child whose spawned never came without reading its page", () => {
  chatStory(
    given({}, LISTING),
    ...reloads(delegates("completed")),
    otherSpawned,
    ...flushed,
    ...answersBoth([task("succeeded")]),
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
    ...answersBoth([task("running")]),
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
    model((current) => expect(current.sideViews).toEqual({ [SESSION]: { kind: "child", key: CHILD } })),
    message({ type: "ReleasedSession", request: "release-1", sessionId: SESSION }),
    effects.resolve("CloseSession", ({ request }) => ({ type: "CloseAnswered", request, sessionId: SESSION })),
    effects.expect("Done", { request: "release-1" }),
    effects.expect("CloseChat", { sessionId: SESSION }),
    effects.ignore("ScheduleFlush"),
    model((current) => expect(current.sideViews).toEqual({}))
  )
})

/** A Vendor session's child, as `caudra-acp/src/child_work.rs` sends it to a
 * session a terminal opened: a `spawned` that names no call (`announce`), and
 * each of its calls on the parent's transcript under `<subagentId>:<callId>`,
 * titled with its label and naming the child in `_meta` (`project`). */
describe("a Vendor child's calls", () => {
  const SIBLING = "map-the-callees"
  const SIBLING_CALL = "delegate-2"
  const CHILD_CALL = "fixture-3-0"
  const NEXT_PROMPT = "next-prompt"
  const GRANDCHILD = "trace-the-callers"
  const LABELS: Record<string, string> = { [CHILD]: "Find the callers", [SIBLING]: "Map the callees", [GRANDCHILD]: "Trace the callers" }

  const listed = (subagentId: string, callId: string): Task => ({ ...task("running"), task_id: subagentId, call_id: callId, root_call_id: callId })
  const startsChild = (subagentId: string, callId: string): ChatStep[] => [
    says(SESSION, { sessionUpdate: "tool_call", toolCallId: callId, title: LABELS[subagentId], status: "in_progress", _meta: { caudra: { toolName: "task" } } } as SessionUpdate),
    (run) => message({ type: "ReceivedSubagent", key: SELF, channel: run.model.links[SELF]!.channel!, report: { sessionId: SESSION, subagentId, label: LABELS[subagentId], state: "working" } })(run),
  ]
  const progresses = (subagentId: string): ChatStep => (run) =>
    message({ type: "ReceivedSubagent", key: SELF, channel: run.model.links[SELF]!.channel!, report: { sessionId: SESSION, subagentId, activity: "responding" } })(run)
  const calls = (subagentId: string, callId: string = CHILD_CALL): ChatStep =>
    says(SESSION, { sessionUpdate: "tool_call", toolCallId: `${subagentId}:${callId}`, title: `${LABELS[subagentId]}: fixture.txt`, status: "completed", _meta: { caudra: { toolName: "file_read", subagentId } } } as SessionUpdate)
  const PROMPT_TEXT = "Read the fixture."
  const prompts: ChatStep = says(SESSION, { sessionUpdate: "user_message_chunk", messageId: NEXT_PROMPT, content: { type: "text", text: PROMPT_TEXT } })

  const session = (current: ChatModel) => current.sessions[SESSION]!
  /** Derives rows step after step, as the page does, so each story also checks what a step changed. */
  let derive = rowDeriver()
  beforeEach(() => {
    derive = rowDeriver()
  })
  /** Every item key a row of the timeline shows, by turn. */
  const rowKeys = (current: ChatModel): string[][] => {
    const byTurn = new Map<string, string[]>()
    for (const row of derive(session(current))) byTurn.set(row.turn, [...(byTurn.get(row.turn) ?? []), ...(row.kind === "work-group" ? row.ids : [row.id])])
    return [...byTurn.values()]
  }
  /** Where the child's card shows: as a row of its own, or under the delegating call. */
  const placed = (subagentId: string, callId: string, where: "row" | "call"): ChatStep =>
    model((current) => {
      const shown = rowKeys(current).flat()
      expect({ row: shown.includes(vendorCardKey(subagentId)), call: shown.includes(toolKey(callId)) && session(current).delegations[callId] === subagentId }).toEqual({ row: where === "row", call: where === "call" })
    })
  const noCallRows: ChatStep = model((current) => expect(rowKeys(current).flat().filter((key) => key.includes(`${CHILD}:`) || key.includes(`${SIBLING}:`))).toEqual([]))

  test("live, its calls stay off the timeline, and its card leaves its own row for the call that started it once the task list names that call", () => {
    chatStory(
      given({}, LISTING),
      ...selfReady(),
      listsTasks([]),
      ...startsChild(CHILD, DELEGATING_CALL),
      calls(CHILD),
      ...flushed,
      placed(CHILD, DELEGATING_CALL, "row"),
      noCallRows,
      listsTasks([listed(CHILD, DELEGATING_CALL)]),
      ...flushed,
      placed(CHILD, DELEGATING_CALL, "call"),
      noCallRows,
      model((current) => expect(session(current).children[CHILD]).toEqual([toolKey(`${CHILD}:${CHILD_CALL}`)]))
    )
  })

  test("a background child's calls and reports after later turns join none of those turns", () => {
    chatStory(
      given({}, LISTING),
      ...selfReady(),
      listsTasks([]),
      ...startsChild(CHILD, DELEGATING_CALL),
      ...flushed,
      listsTasks([{ ...listed(CHILD, DELEGATING_CALL), background: true }]),
      ...flushed,
      prompts,
      calls(CHILD),
      progresses(CHILD),
      reports("vendor", "completed", false),
      ...flushed,
      effects.ignore("ListTasks"),
      placed(CHILD, DELEGATING_CALL, "call"),
      noCallRows,
      model((current) => expect(rowKeys(current).at(-1)).toEqual([`user:${NEXT_PROMPT}`]))
    )
  })

  test("after a reload, the task list draws it at its call, and calls it makes then stay off the timeline", () => {
    chatStory(
      given({}, LISTING),
      ...reloads(says(SESSION, { sessionUpdate: "tool_call", toolCallId: DELEGATING_CALL, title: LABELS[CHILD], status: "in_progress", _meta: { caudra: { toolName: "task" } } } as SessionUpdate), progresses(CHILD)),
      listsTasks([listed(CHILD, DELEGATING_CALL)]),
      ...flushed,
      placed(CHILD, DELEGATING_CALL, "call"),
      calls(CHILD),
      ...flushed,
      noCallRows,
      model((current) => expect(session(current).children[CHILD]).toHaveLength(1))
    )
  })

  test("a child whose call the page has not shown yet keeps its own row until that call arrives", () => {
    chatStory(
      given({}, LISTING),
      ...selfReady(),
      listsTasks([]),
      (run) => message({ type: "ReceivedSubagent", key: SELF, channel: run.model.links[SELF]!.channel!, report: { sessionId: SESSION, subagentId: CHILD, label: LABELS[CHILD], state: "working" } })(run),
      calls(CHILD),
      ...flushed,
      listsTasks([listed(CHILD, DELEGATING_CALL)]),
      ...flushed,
      placed(CHILD, DELEGATING_CALL, "row"),
      says(SESSION, { sessionUpdate: "tool_call", toolCallId: DELEGATING_CALL, title: LABELS[CHILD], status: "in_progress", _meta: { caudra: { toolName: "task" } } } as SessionUpdate),
      ...flushed,
      placed(CHILD, DELEGATING_CALL, "call"),
      noCallRows
    )
  })

  test("two children that number their calls alike each keep their own", () => {
    chatStory(
      given({}, LISTING),
      ...selfReady(),
      listsTasks([]),
      ...startsChild(CHILD, DELEGATING_CALL),
      ...startsChild(SIBLING, SIBLING_CALL),
      calls(CHILD),
      calls(SIBLING),
      ...flushed,
      listsTasks([listed(CHILD, DELEGATING_CALL), listed(SIBLING, SIBLING_CALL)]),
      ...flushed,
      placed(CHILD, DELEGATING_CALL, "call"),
      placed(SIBLING, SIBLING_CALL, "call"),
      noCallRows,
      model((current) => {
        expect(session(current).children[CHILD]).toEqual([toolKey(`${CHILD}:${CHILD_CALL}`)])
        expect(session(current).children[SIBLING]).toEqual([toolKey(`${SIBLING}:${CHILD_CALL}`)])
      })
    )
  })

  test("a reply streaming while a background child calls stays one message, and still streams", () => {
    const replies = (text: string) => says(SESSION, { sessionUpdate: "agent_message_chunk", content: { type: "text", text } })
    const streaming = (current: ChatModel) => {
      const [reply] = rowKeys(current).at(-1)!.filter((key) => key.startsWith("agent:"))
      const Probe = () => String(useStreaming(reply))
      const running = createElement(ConversationRunning, { value: session(current).turn !== null }, createElement(Probe))
      return renderToStaticMarkup(createElement(TranscriptContext, { value: fixedTranscript(session(current)) }, running))
    }
    chatStory(
      given({}, LISTING),
      ...selfReady(),
      listsTasks([]),
      ...startsChild(CHILD, DELEGATING_CALL),
      ...flushed,
      listsTasks([{ ...listed(CHILD, DELEGATING_CALL), background: true }]),
      ...flushed,
      message({ type: "SentPrompt", sessionId: SESSION, promptId: NEXT_PROMPT, messageId: NEXT_PROMPT, text: PROMPT_TEXT, content: [{ type: "text", text: PROMPT_TEXT }] }),
      effects.ignore("Send"),
      prompts,
      replies("Reading "),
      calls(CHILD),
      replies("the fixture."),
      ...flushed,
      model((current) => {
        expect(rowKeys(current).at(-1)).toHaveLength(2)
        expect(streaming(current)).toBe("true")
      })
    )
  })

  test("a linked child whose call ends while it works moves to the background once the task list says so, and keeps its card at that call", () => {
    chatStory(
      given({}, LISTING),
      ...selfReady(),
      listsTasks([]),
      ...startsChild(CHILD, DELEGATING_CALL),
      ...flushed,
      listsTasks([listed(CHILD, DELEGATING_CALL)]),
      ...flushed,
      says(SESSION, { sessionUpdate: "tool_call_update", toolCallId: DELEGATING_CALL, status: "completed" }),
      ...flushed,
      listsTasks([{ ...listed(CHILD, DELEGATING_CALL), background: true }]),
      ...flushed,
      model((current) => expect(childStanding(session(current).subagents.find((row) => row.id === CHILD), false).word).toBe(IN_BACKGROUND)),
      placed(CHILD, DELEGATING_CALL, "call")
    )
  })

  test("a child a child started draws under the call that started it, never as a row of its own", () => {
    const NESTED_CALL = "delegate-on"
    const CHILD_INVOCATION = "invocation-child"
    const nestedCall = `${CHILD}:${NESTED_CALL}`
    const tasks: Task[] = [
      { ...listed(CHILD, DELEGATING_CALL), owner: { kind: "main" }, invocation_id: CHILD_INVOCATION },
      { ...listed(GRANDCHILD, NESTED_CALL), owner: { kind: "child", invocation_id: CHILD_INVOCATION }, invocation_id: "invocation-grandchild" },
    ]
    chatStory(
      given({}, LISTING),
      ...selfReady(),
      listsTasks([]),
      ...startsChild(CHILD, DELEGATING_CALL),
      says(SESSION, { sessionUpdate: "tool_call", toolCallId: nestedCall, title: `${LABELS[CHILD]}: ${LABELS[GRANDCHILD]}`, status: "in_progress", _meta: { caudra: { toolName: "task", subagentId: CHILD } } } as SessionUpdate),
      (run) => message({ type: "ReceivedSubagent", key: SELF, channel: run.model.links[SELF]!.channel!, report: { sessionId: SESSION, subagentId: GRANDCHILD, label: LABELS[GRANDCHILD], state: "working" } })(run),
      calls(GRANDCHILD),
      ...flushed,
      listsTasks(tasks),
      ...flushed,
      placed(CHILD, DELEGATING_CALL, "call"),
      noCallRows,
      model((current) => {
        expect(rowKeys(current).flat()).not.toContain(vendorCardKey(GRANDCHILD))
        expect(rowKeys(current).flat().filter((key) => key.includes(`${GRANDCHILD}:`))).toEqual([])
        expect(session(current).delegations).toEqual({ [DELEGATING_CALL]: CHILD, [nestedCall]: GRANDCHILD })
      })
    )
  })

  /** Children a batch started, each under the id the batch ran its call
   * under, which no `tool_call` ever announces. */
  describe("started by a batch", () => {
    const BATCH = "batch-call"
    const batched = (index: number) => `${BATCH}:${index}`
    const batchStarts: ChatStep = says(SESSION, { sessionUpdate: "tool_call", toolCallId: BATCH, title: "Batching 2 tools", status: "in_progress", _meta: { caudra: { toolName: "batch" } } } as SessionUpdate)
    const batchRuns = (index: number, subagentId: string): ChatStep => (run) =>
      message({
        type: "ReceivedStructured",
        key: SELF,
        channel: run.model.links[SELF]!.channel!,
        notification: { sessionId: SESSION, runId: 1, event: { type: "batch_progress", id: BATCH, index, entry: { tool: "task", effect: "orchestrator", summary: LABELS[subagentId]!, status: "Running" } } },
      })(run)
    const spawns = (subagentId: string, parentToolCallId?: string): ChatStep => (run) =>
      message({
        type: "ReceivedSubagent",
        key: SELF,
        channel: run.model.links[SELF]!.channel!,
        report: { sessionId: SESSION, subagentId, label: LABELS[subagentId], state: "working", ...(parentToolCallId === undefined ? {} : { childSessionId: `${SESSION}/${subagentId}`, parentToolCallId }) },
      })(run)
    const listsBoth = listsTasks([listed(CHILD, batched(0)), listed(SIBLING, batched(1))])
    const atTheBatch: ChatStep = model((current) => {
      expect(rowKeys(current).flat().filter((key) => key !== toolKey(BATCH) && !key.startsWith("user:"))).toEqual([])
      expect(session(current).delegations).toEqual({ [batched(0)]: CHILD, [batched(1)]: SIBLING })
    })

    test("live, their cards leave their own rows for the batch once the task list names its calls", () => {
      chatStory(
        given({}, LISTING),
        ...selfReady(),
        listsTasks([]),
        prompts,
        batchStarts,
        batchRuns(0, CHILD),
        batchRuns(1, SIBLING),
        spawns(CHILD),
        spawns(SIBLING),
        ...flushed,
        listsBoth,
        ...flushed,
        atTheBatch
      )
    })

    test("attached mid-turn, cards sent ahead of the first prompt draw at the batch, after that prompt", () => {
      chatStory(
        given({}, LISTING),
        ...reloads(spawns(CHILD), spawns(SIBLING), prompts, batchStarts, batchRuns(0, CHILD), batchRuns(1, SIBLING)),
        listsBoth,
        ...flushed,
        atTheBatch,
        model((current) => expect(rowKeys(current)).toEqual([[`user:${NEXT_PROMPT}`, toolKey(BATCH)]]))
      )
    })

    test("children with sessions of their own draw at the batch from their spawned", () => {
      chatStory(
        given({}, LISTING),
        ...selfReady(),
        listsTasks([]),
        prompts,
        batchStarts,
        batchRuns(0, CHILD),
        batchRuns(1, SIBLING),
        spawns(CHILD, batched(0)),
        spawns(SIBLING, batched(1)),
        ...flushed,
        atTheBatch
      )
    })
  })
})
