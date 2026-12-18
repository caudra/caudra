import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { expect, test } from "bun:test"

import { currentStep, displacedHeader, historyOf, phaseOf } from "@/chat/children/history"
import { PHASE_WORDS } from "@/chat/children/words"
import { emptySession, reduce } from "@/chat/reducer"
import { headerOf } from "@/chat/tools/model"
import { toolEntry } from "@/chat/tools/registry"
import type { Turn } from "@/chat/turns"
import type { ChatEvent, ChatSession, ToolItem } from "@/chat/types"

const CHILD = "child"
const TITLE = "Tracing the callers"
const READ_TOOL = "file_read"
const LATER_TURN = "later"
const LATER_USAGE = "usage:later"
const LATER_PROMPT = "user:later"

const update = (update: SessionUpdate): ChatEvent => ({ type: "update", update })
const text = (sessionUpdate: "user_message_chunk" | "agent_message_chunk" | "agent_thought_chunk", messageId: string, value: string) => update({ sessionUpdate, messageId, content: { type: "text", text: value } } as SessionUpdate)
const tool = (toolCallId: string, status: "pending" | "in_progress" | "completed") => update({ sessionUpdate: "tool_call", toolCallId, title: "Read", status, _meta: { caudra: { toolName: READ_TOOL } } } as SessionUpdate)
const compaction = (type: "compacting" | "compaction_done"): ChatEvent => ({ type: "structured", notification: { sessionId: CHILD, runId: 1, event: { type } } as never })

const conversation = (events: readonly ChatEvent[], from = emptySession(CHILD, null)) => reduce(from, [...events])
const prompted = [text("user_message_chunk", "prompt", "Find the callers."), text("agent_thought_chunk", "thought", `**${TITLE}**\n\nFirst the reducer.`), tool("read", "completed"), text("agent_message_chunk", "reply", "Found them.")]

/** Each step's phase word, or its kind for a call, and which one the child is in. */
function steps(shown: ChatSession, working = true) {
  const current = currentStep(shown, working)
  return historyOf(shown).keys.map((key) => [phaseOf(shown, key, key === current)?.verb ?? shown.entities[key].type, key === current])
}

test("the history keeps thoughts, calls and replies in order, leaving out prompts, and counts only calls", () => {
  const shown = conversation(prompted)
  const history = historyOf(shown)

  expect(steps(shown)).toEqual([[PHASE_WORDS.thought.done, false], ["tool", false], [PHASE_WORDS.reply.now, true]])
  expect([history.calls, history.lastCall]).toEqual([1, historyOf(shown).keys[1]])
  expect(phaseOf(shown, history.keys[0], false)?.target).toBe(TITLE)
})

test("agent guidance is a finished step even at the start of a page", () => {
  const shown = conversation([text("user_message_chunk", "guide", "[Guidance from the agent that started this task]\n\nCheck the tests.")])
  expect(steps(shown)).toEqual([[PHASE_WORDS.guidance.done, false]])
  expect(phaseOf(shown, historyOf(shown).keys[0], false)?.target).toBe("Check the tests.")
})

test("a second chunk of a message keeps the history the same", () => {
  const first = conversation(prompted)
  const second = conversation([text("agent_message_chunk", "reply", " All three.")], first)

  expect(second.turns).not.toBe(first.turns)
  expect(historyOf(second)).toBe(historyOf(first))
})

test.each<[string, ChatEvent[], [string, boolean][]]>([
  ["a compaction after a reply is the one step the child is in", [compaction("compacting")], [[PHASE_WORDS.reply.done, false], [PHASE_WORDS.compaction.now, true]]],
  ["a call after an unfinished compaction is the one step the child is in", [compaction("compacting"), tool("next", "in_progress")], [[PHASE_WORDS.reply.done, false], [PHASE_WORDS.compaction.done, false], ["tool", true]]],
  ["a thought after a reply is the one step the child is in", [text("agent_thought_chunk", "next", "Now the tests.")], [[PHASE_WORDS.reply.done, false], [PHASE_WORDS.thought.now, true]]],
  ["a finished compaction leaves the child in no step", [compaction("compacting"), compaction("compaction_done")], [[PHASE_WORDS.reply.done, false], [PHASE_WORDS.compaction.done, false]]],
])("%s", (_, events, latest) => {
  const shown = conversation([...prompted, ...events])

  expect(steps(shown).slice(2)).toEqual(latest)
})

test.each<[string, (turn: Turn) => Turn, boolean]>([
  ["a later turn holding only a usage report leaves the open call the step the child is in", (turn) => ({ ...turn, prompt: null, items: [LATER_USAGE] }), true],
  ["a later turn a prompt started takes the open call's place", (turn) => ({ ...turn, prompt: LATER_PROMPT, items: [] }), false],
])("%s", (_, later, current) => {
  const shown = conversation([...prompted, tool("next", "in_progress")])
  const turn = later(shown.turns.byId[shown.turns.order[0]])
  const joined: ChatSession = {
    ...shown,
    entities: { ...shown.entities, [LATER_USAGE]: { type: "usage", key: LATER_USAGE, event: { type: "turnUsage" } as never } },
    turns: { ...shown.turns, order: [...shown.turns.order, LATER_TURN], byId: { ...shown.turns.byId, [LATER_TURN]: { ...turn, id: LATER_TURN } } },
  }

  expect(steps(joined).at(-1)).toEqual(["tool", current])
})

test("a child that ended is in no step, even where its last step never ended", () => {
  expect(steps(conversation([...prompted, compaction("compacting")]), false).map(([, now]) => now)).toEqual([false, false, false, false])
})

test.each<[string, "pending" | "in_progress", "plain" | "past"]>([
  ["a call that ran says it in the past", "in_progress", "past"],
  ["a call that never started says it plainly", "pending", "plain"],
])("%s once a later step took its place", (_, status, tense) => {
  const item = conversation([tool("read", status)]).entities[historyOf(conversation([tool("read", status)])).keys[0]] as ToolItem
  const parts = displacedHeader(item.call, headerOf(item.call))

  expect(parts.verb).toBe(toolEntry(null, READ_TOOL).verbs![tense])
  expect(parts.qualifier).toBeNull()
})
