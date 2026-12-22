import { brief } from "@/chat/budget"
import { isOpen, isUnstarted } from "@/chat/calls"
import { PHASE_WORDS } from "@/chat/children/words"
import { liveReasoningSummary, reasoningSummary } from "@/chat/reasoning-summary"
import { verbFor, type HeaderParts } from "@/chat/tools/model"
import { toolEntry } from "@/chat/tools/registry"
import type { ChatItem, ToolCallState, Transcript } from "@/chat/types"
import type { Turns } from "@/chat/turns"

/** What a child's Details list, in order: its calls, its thoughts, its
 * replies and its compactions; how many of them are calls; and its latest call. */
export interface History {
  keys: readonly string[]
  calls: number
  lastCall: string | null
}

/** A step of a child's history that is not a call: what it is, the words
 * that name it, and whether the child is in it now. */
export interface Phase {
  kind: keyof typeof PHASE_WORDS
  verb: string
  target: string
  now: boolean
}

const NO_HISTORY: History = { keys: [], calls: 0, lastCall: null }
const AGENT_GUIDANCE = "[Guidance from the agent that started this task]"
/** Each turn's steps by its items, which stay the same array while no item joins it. */
const stepsByItems = new WeakMap<readonly string[], { prompt: string | null; steps: History }>()
const historyByTurns = new WeakMap<Turns, History>()
/** The steps each turn made and what they add up to, by the turns' order, for
 * turns that changed only by an item being written to. */
const historyByOrder = new WeakMap<readonly string[], { turns: readonly History[]; history: History }>()

function isStep(item: ChatItem | undefined): boolean {
  return item?.type === "tool" || item?.type === "compaction" || (item?.type === "message" && item.role !== "user")
}

/** The steps among `items`, kept only once every one of them has its item. */
function turnSteps(entities: Transcript["entities"], items: readonly string[], prompt: string | null): History {
  const known = stepsByItems.get(items)
  if (known?.prompt === prompt) return known.steps
  const keys = items.filter((key) => isStep(entities[key]))
  if (prompt !== null) keys.unshift(prompt)
  const calls = keys.filter((key) => entities[key]?.type === "tool")
  const steps = { keys, calls: calls.length, lastCall: calls.at(-1) ?? null }
  if (items.every((key) => entities[key] !== undefined)) stepsByItems.set(items, { prompt, steps })
  return steps
}

function joined(turns: readonly History[]): History {
  if (turns.length < 2) return turns[0] ?? NO_HISTORY
  return {
    keys: turns.flatMap((turn) => turn.keys),
    calls: turns.reduce((sum, turn) => sum + turn.calls, 0),
    lastCall: turns.findLast((turn) => turn.lastCall !== null)?.lastCall ?? null,
  }
}

/** A conversation's history, the same object while no item joins it. */
export function historyOf(transcript: Transcript | undefined): History {
  if (transcript === undefined) return NO_HISTORY
  const { turns, entities } = transcript
  const known = historyByTurns.get(turns)
  if (known !== undefined) return known
  let started = false
  const steps = turns.order.map((id) => {
    const { items, prompt } = turns.byId[id]
    const message = prompt === null ? undefined : entities[prompt]
    const guidance = message?.type === "message" && message.role === "user" && !message.aside && (started || message.text.startsWith(AGENT_GUIDANCE))
    const turn = turnSteps(entities, items, guidance ? prompt : null)
    started ||= prompt !== null || turn.keys.length > 0
    return turn
  })
  const before = historyByOrder.get(turns.order)
  const history = before !== undefined && before.turns.every((turn, index) => turn === steps[index]) ? before.history : joined(steps)
  historyByOrder.set(turns.order, { turns: steps, history })
  historyByTurns.set(turns, history)
  return history
}

/** Whether the step `item` is still under way: a call not settled, a reply
 * or thought not told done, or a compaction not done. */
function stillOpen(item: ChatItem | undefined): boolean {
  if (item?.type === "tool") return isOpen(item.call.execution)
  if (item?.type === "compaction") return !item.complete
  return item?.type === "message" && item.role !== "user" && item.durationMs === undefined && item.thinkingProgress !== "done"
}

/** The turn running last: the latest with a prompt or a step. A turn holding
 * neither, such as the usage report a page joining mid-message draws after
 * the saved turns, runs nothing. */
function runningTurn({ turns, entities }: Transcript): string | undefined {
  return turns.order.findLast((id) => turns.byId[id].prompt !== null || turns.byId[id].items.some((key) => isStep(entities[key])))
}

/** The one step the child is in now: its latest, while it works, that step
 * is still under way, and it belongs to the turn running last. A child that
 * ended is in none, even where a step's end never came. */
export function currentStep(transcript: Transcript | undefined, working: boolean): string | null {
  if (!working || transcript === undefined) return null
  const key = historyOf(transcript).keys.at(-1)
  if (key === undefined || transcript.turns.owner[key] !== runningTurn(transcript)) return null
  return stillOpen(transcript.entities[key]) ? key : null
}

/** How the history row `key` reads where it is not a call, `now` where it is the step the child is in. */
export function phaseOf(transcript: Transcript, key: string, now: boolean): Phase | null {
  const item = transcript.entities[key]
  if (item?.type === "compaction") return phase("compaction", "", now)
  if (item?.type !== "message") return null
  if (item.role === "user") {
    const text = item.text.startsWith(AGENT_GUIDANCE) ? item.text.slice(AGENT_GUIDANCE.length) : item.text
    return phase("guidance", brief(text.trim()), false)
  }
  if (item.role === "agent") return phase("reply", "", now)
  const { title } = now ? liveReasoningSummary(item.text) : reasoningSummary(item.text)
  return phase("thought", title === null ? "" : brief(title), now)
}

export function samePhase(a: Phase | null, b: Phase | null): boolean {
  return a === b || (a !== null && b !== null && a.kind === b.kind && a.target === b.target && a.now === b.now)
}

function phase(kind: Phase["kind"], target: string, now: boolean): Phase {
  return { kind, verb: now ? PHASE_WORDS[kind].now : PHASE_WORDS[kind].done, target, now }
}

/** Whether a later step took the place of the call `parts` heads while its run stayed open. */
export function isDisplaced(call: ToolCallState, parts: HeaderParts, current: boolean): boolean {
  return !current && isOpen(call.execution) && !parts.abandoned
}

/** The header of a displaced call as the TUI's history says it: the past for
 * one that ran and the plain verb for one that never started. Its row draws
 * no state, since the call is not known to have settled. */
export function displacedHeader(call: ToolCallState, parts: HeaderParts): HeaderParts {
  const card = call.structured?.card
  const verbs = card?.verbs ?? toolEntry(card?.family, call.toolName).verbs
  const verb = verbFor(isUnstarted(call.execution) ? "queued" : "succeeded", call.toolName, verbs, card?.label)
  return { ...parts, verb, qualifier: null, clock: null }
}
