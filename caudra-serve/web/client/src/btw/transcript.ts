import { UNSEEN_QUESTION, type BtwExchange, type BtwThread } from "@/btw/reducer"
import { NO_USAGE, turnKeys, type Turn } from "@/chat/turns"
import type { AsidePrompt, ChatItem, MessageItem, Transcript } from "@/chat/types"

const KEY_SEPARATOR = "/"
const QUESTION_KEY = "question"
const ASK_TURN = "ask"

/** One exchange's share of the thread's transcript, every key in it led by the exchange's. */
export interface BtwPart {
  exchange: BtwExchange
  threadBreak: boolean
  prompt: MessageItem
  entities: Readonly<Record<string, ChatItem>>
  turns: readonly Turn[]
  revs: Readonly<Record<string, number>>
  children: Readonly<Record<string, readonly string[]>>
  openCalls: readonly string[]
}

/** A side thread read as one conversation, with the parts it was joined from. */
export interface BtwTranscript extends Transcript {
  parts: readonly BtwPart[]
}

function sameAside(a: AsidePrompt | undefined, b: AsidePrompt): boolean {
  if (a === undefined) return false
  const fields = new Set([...Object.keys(a), ...Object.keys(b)]) as Set<keyof AsidePrompt>
  return [...fields].every((field) => a[field] === b[field])
}

/** The exchange's question as a prompt: what was asked, or a stand-in until
 * this tab hears it, and who asked it, about what, and how it ended. A
 * question this tab asked counts as sent here, so the list follows it. */
function promptOf(exchange: BtwExchange, threadBreak: boolean, key: string, old: MessageItem | undefined): MessageItem {
  const aside: AsidePrompt = {
    outcome: exchange.outcome,
    ...(exchange.from !== undefined && { from: exchange.from }),
    ...(exchange.taskId !== undefined && { taskId: exchange.taskId }),
    ...(exchange.clarifying && { clarifying: true }),
    ...(threadBreak && { threadBreak: true }),
    ...(exchange.question === null && { unseen: true }),
  }
  const text = exchange.question ?? UNSEEN_QUESTION
  if (old !== undefined && old.text === text && sameAside(old.aside, aside)) return old
  return { type: "message", key, role: "user", text, aside, ...(exchange.from === undefined && { local: "accepted" }) }
}

function partOf(exchange: BtwExchange, threadBreak: boolean, old: BtwPart | undefined): BtwPart {
  const prefix = `${exchange.key}${KEY_SEPARATOR}`
  const qualify = (key: string) => prefix + key
  const { answer } = exchange
  const prompt = promptOf(exchange, threadBreak, qualify(QUESTION_KEY), old?.prompt)
  const entities: Record<string, ChatItem> = { [prompt.key]: prompt }
  for (const [key, item] of Object.entries(answer.entities)) {
    const qualified = qualify(key)
    entities[qualified] = (old?.exchange.answer.entities[key] === item ? old.entities[qualified] : undefined) ?? { ...item, key: qualified }
  }
  const revs: Record<string, number> = {}
  const turns: Turn[] = answer.turns.order.map((id, index) => {
    const turn = answer.turns.byId[id]
    revs[qualify(id)] = answer.turns.revs[id] ?? 0
    const asked = index === 0 && turn.prompt === null
    return { ...turn, id: qualify(id), prompt: asked ? prompt.key : turn.prompt === null ? null : qualify(turn.prompt), items: turn.items.map(qualify) }
  })
  if (turns[0]?.prompt !== prompt.key) {
    const id = qualify(ASK_TURN)
    turns.unshift({ id, prompt: prompt.key, items: [], state: "finished", startedAt: null, endedAt: null, usage: NO_USAGE })
    revs[id] = 0
  }
  const children = Object.fromEntries(Object.entries(answer.children).map(([id, keys]) => [id, keys.map(qualify)]))
  return { exchange, threadBreak, prompt, entities, turns, revs, children, openCalls: answer.openCalls.map(qualify) }
}

function joined(parts: readonly BtwPart[], revision: number): BtwTranscript {
  const entities: Record<string, ChatItem> = {}
  const children: Record<string, readonly string[]> = {}
  const openCalls: string[] = []
  const order: string[] = []
  const byId: Record<string, Turn> = {}
  const owner: Record<string, string> = {}
  const revs: Record<string, number> = {}
  for (const part of parts) {
    Object.assign(entities, part.entities)
    Object.assign(children, part.children)
    Object.assign(revs, part.revs)
    openCalls.push(...part.openCalls)
    for (const turn of part.turns) {
      order.push(turn.id)
      byId[turn.id] = turn
      for (const key of turnKeys(turn)) owner[key] = turn.id
    }
  }
  return { parts, entities, children, openCalls, turns: { order, byId, owner, revs, minted: 0 }, revision }
}

/**
 * The side thread as one transcript: each exchange's question is the prompt
 * that starts its answer's turn, and every key is led by the exchange's, so
 * ids the answers repeat never meet. An exchange that did not change since
 * `previous` keeps its part, and an item that did not change keeps its
 * object, so a chunk streaming into the last answer redraws only that.
 */
export function btwTranscript(thread: BtwThread, previous: BtwTranscript | null = null): BtwTranscript {
  let same = previous !== null && previous.parts.length === thread.exchanges.length
  const parts = thread.exchanges.map((exchange, index) => {
    const before = thread.exchanges[index - 1]?.threadId
    const threadBreak = before !== undefined && exchange.threadId !== undefined && before !== exchange.threadId
    const old = previous?.parts[index]?.exchange.key === exchange.key
      ? previous.parts[index]
      : previous?.parts.find((part) => part.exchange.key === exchange.key)
    const part = old?.exchange === exchange && old.threadBreak === threadBreak ? old : partOf(exchange, threadBreak, old)
    same &&= part === previous!.parts[index]
    return part
  })
  return same ? previous! : joined(parts, (previous?.revision ?? 0) + 1)
}
