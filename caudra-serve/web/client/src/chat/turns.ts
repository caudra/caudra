/** What starts the timeline key of a prompt the server echoed, before its message id. */
export const PROMPT_KEY = "user:"

/** How a turn stands: `finished` is also what a replayed turn reads as,
 * since a replay never says how it ended. */
export type TurnState = "running" | "finished" | "failed" | "cancelled"

export interface UsageTotals {
  inputTokens: number
  outputTokens: number
  reasoningTokens?: number
  cacheReadTokens: number
  cacheWriteTokens: number
  costUsd: number
  /** How many of the reports named a price. */
  priced: number
  reports: number
}

/** What a load said a turn used, how long it ran, and its latest model, which its usage includes. */
export interface ReplayedTotals {
  usage: UsageTotals
  durationMs: number | null
  model: string
}

export interface Turn {
  id: string
  /** The key of the prompt that started it; null for work no prompt in the transcript started. */
  prompt: string | null
  /** Its work and answer, as item keys in the order they arrived. */
  items: readonly string[]
  state: TurnState
  /** When this page saw it start and end, where it did. */
  startedAt: number | null
  endedAt: number | null
  /** What the model requests this page saw it make used. */
  usage: UsageTotals
  /** What a load said it used before this page saw it, which `turnUsage` joins to `usage`. */
  replayed?: ReplayedTotals
}

export interface Turns {
  order: readonly string[]
  byId: Readonly<Record<string, Turn>>
  /** The turn each item belongs to, by item key. */
  owner: Readonly<Record<string, string>>
  /** How often each turn's items changed, which leaves the turn itself as it was. */
  revs: Readonly<Record<string, number>>
  minted: number
}

/** One pass of changes to `Turns`, which never changes the value it started from. */
export interface TurnsEdit {
  /** Starts a turn at the prompt `key`, ending the one before it. A turn
   * still waiting for both its prompt and its work takes the prompt instead. */
  begin(key: string, state: TurnState, at: number | null): void
  /** Adds an item to the last turn, which starts without a prompt when there is none. */
  append(key: string): void
  removeItem(key: string): void
  /** Notes that the item changed. */
  touch(key: string): void
  /** A run started: the last turn runs if it has not worked yet, else a turn without a prompt starts. */
  run(at: number | null): void
  /** Ends the turn running last. */
  end(state: Exclude<TurnState, "running">, at: number | null): void
  /** Joins one request's usage to the turn that holds the item, and returns the change to what the turn used. */
  addUsage(key: string, change: UsageTotals): UsageTotals
  /** Sets what a load said of the turn the prompt `key` started, in place of
   * what an earlier load said, and returns the change to what the turn used. */
  replay(key: string, totals: ReplayedTotals): UsageTotals
  done(): Turns
}

export const NO_USAGE: UsageTotals = {
  inputTokens: 0,
  outputTokens: 0,
  cacheReadTokens: 0,
  cacheWriteTokens: 0,
  costUsd: 0,
  priced: 0,
  reports: 0,
}

export const NO_TURNS: Turns = { order: [], byId: {}, owner: {}, revs: {}, minted: 0 }

const TURN_PREFIX = "turn:"

export function addUsage(totals: UsageTotals, change: UsageTotals, sign: 1 | -1 = 1): UsageTotals {
  const reasoningTokens = (totals.reasoningTokens ?? 0) + sign * (change.reasoningTokens ?? 0)
  return {
    inputTokens: totals.inputTokens + sign * change.inputTokens,
    outputTokens: totals.outputTokens + sign * change.outputTokens,
    ...(reasoningTokens ? { reasoningTokens } : {}),
    cacheReadTokens: totals.cacheReadTokens + sign * change.cacheReadTokens,
    cacheWriteTokens: totals.cacheWriteTokens + sign * change.cacheWriteTokens,
    costUsd: totals.costUsd + sign * change.costUsd,
    priced: totals.priced + sign * change.priced,
    reports: totals.reports + sign * change.reports,
  }
}

/** Usage joined across the requests of one turn: tokens and cost add up, the
 * turn counts once, and it is priced only while every request named a price. */
function joinUsage(usage: UsageTotals, change: UsageTotals): UsageTotals {
  if (change.reports === 0) return usage
  if (usage.reports === 0) return change
  return { ...addUsage(usage, change), reports: usage.reports, priced: Math.min(usage.priced, change.priced) }
}

/** What the turn used: what a load said of it, and what it used since. */
export function turnUsage(turn: Turn): UsageTotals {
  return turn.replayed === undefined ? turn.usage : joinUsage(turn.replayed.usage, turn.usage)
}

export function lastTurn(turns: Turns): Turn | null {
  const id = turns.order.at(-1)
  return id === undefined ? null : turns.byId[id]
}

/** The key of the transcript's last item. */
export function lastKey(turns: Turns): string | null {
  const turn = lastTurn(turns)
  return turn === null ? null : (turn.items.at(-1) ?? turn.prompt)
}

/** The turn's items with its prompt first. */
export function turnKeys(turn: Turn): readonly string[] {
  return turn.prompt === null ? turn.items : [turn.prompt, ...turn.items]
}

/** Every item key, in transcript order. */
export function transcriptKeys(turns: Turns): string[] {
  return turns.order.flatMap((id) => turnKeys(turns.byId[id]))
}

/** The key of the prompt that started the last turn a prompt started. */
export function lastPrompt(turns: Turns): string | null {
  for (let index = turns.order.length - 1; index >= 0; index--) {
    const { prompt } = turns.byId[turns.order[index]]
    if (prompt !== null) return prompt
  }
  return null
}

/** The turns before the one the prompt `key` started, or null when no turn starts there. */
export function turnsBefore(turns: Turns, key: string): Turns | null {
  const id = turns.owner[key]
  const at = id === undefined || turns.byId[id].prompt !== key ? -1 : turns.order.indexOf(id)
  if (at < 0) return null
  const order = turns.order.slice(0, at)
  const byId: Record<string, Turn> = {}
  const owner: Record<string, string> = {}
  const revs: Record<string, number> = {}
  for (const kept of order) {
    byId[kept] = turns.byId[kept]
    revs[kept] = turns.revs[kept]
    for (const item of turnKeys(byId[kept])) owner[item] = kept
  }
  return { order, byId, owner, revs, minted: turns.minted }
}

/** The turns without the prompt `key`, or null when no turn starts there. Its
 * turn keeps what else arrived in it, prompt-less and ended at `endedAt` when
 * that is set, and goes when nothing else did. */
export function turnsWithout(turns: Turns, key: string, endedAt?: number | null): Turns | null {
  const id = turns.owner[key]
  const turn = id === undefined ? undefined : turns.byId[id]
  if (turn === undefined || turn.prompt !== key) return null
  const owner = { ...turns.owner }
  const byId = { ...turns.byId }
  const revs = { ...turns.revs }
  delete owner[key]
  if (turn.items.length === 0) {
    delete byId[id]
    delete revs[id]
    return { ...turns, order: turns.order.filter((kept) => kept !== id), byId, owner, revs }
  }
  const ends = endedAt !== undefined && turn.state === "running"
  byId[id] = { ...turn, prompt: null, ...(ends ? { state: "finished" as const, endedAt } : {}) }
  revs[id] = (revs[id] ?? 0) + 1
  return { ...turns, byId, owner, revs }
}

export function editTurns(turns: Turns): TurnsEdit {
  let order = turns.order as string[]
  let byId = turns.byId as Record<string, Turn>
  let owner = turns.owner as Record<string, string>
  let revs = turns.revs as Record<string, number>
  let minted = turns.minted
  const own = { order: false, byId: false, owner: false, revs: false }
  const ownItems = new Set<string>()

  function change(id: string, next: Partial<Turn>) {
    if (!own.byId) {
      byId = { ...byId }
      own.byId = true
    }
    byId[id] = { ...byId[id], ...next }
  }

  function bump(id: string) {
    if (!own.revs) {
      revs = { ...revs }
      own.revs = true
    }
    revs[id] = (revs[id] ?? 0) + 1
  }

  function assign(key: string, id: string | null) {
    if (!own.owner) {
      owner = { ...owner }
      own.owner = true
    }
    if (id === null) delete owner[key]
    else owner[key] = id
  }

  function items(id: string): string[] {
    if (!ownItems.has(id)) {
      change(id, { items: byId[id].items.slice() })
      ownItems.add(id)
    }
    return byId[id].items as string[]
  }

  function changeUsage(id: string, next: Pick<Turn, "usage"> | Pick<Turn, "replayed">): UsageTotals {
    const before = turnUsage(byId[id])
    change(id, next)
    return addUsage(turnUsage(byId[id]), before, -1)
  }

  function last(): Turn | null {
    const id = order.at(-1)
    return id === undefined ? null : byId[id]
  }

  function start(prompt: string | null, state: TurnState, at: number | null): string {
    const id = `${TURN_PREFIX}${minted++}`
    if (!own.order) {
      order = order.slice()
      own.order = true
    }
    order.push(id)
    if (!own.byId) {
      byId = { ...byId }
      own.byId = true
    }
    byId[id] = { id, prompt, items: [], state, startedAt: state === "running" ? at : null, endedAt: null, usage: NO_USAGE }
    ownItems.add(id)
    bump(id)
    if (prompt !== null) assign(prompt, id)
    return id
  }

  return {
    begin(key, state, at) {
      const open = last()
      if (open !== null && open.prompt === null && open.items.length === 0) {
        const runs = state === "running" && open.state !== "running"
        change(open.id, runs ? { prompt: key, state, startedAt: at, endedAt: null } : { prompt: key })
        assign(key, open.id)
        bump(open.id)
        return
      }
      if (open?.state === "running") change(open.id, { state: "finished", endedAt: at })
      start(key, state, at)
    },
    append(key) {
      const id = last()?.id ?? start(null, "finished", null)
      items(id).push(key)
      assign(key, id)
      bump(id)
    },
    removeItem(key) {
      const id = owner[key]
      change(id, { items: byId[id].items.filter((kept) => kept !== key) })
      ownItems.add(id)
      assign(key, null)
      bump(id)
    },
    touch(key) {
      const id = owner[key]
      if (id !== undefined) bump(id)
    },
    run(at) {
      const open = last()
      if (open?.state === "running") return
      if (open !== null && open.items.length === 0) change(open.id, { state: "running", startedAt: at, endedAt: null })
      else start(null, "running", at)
    },
    end(state, at) {
      const open = last()
      if (open?.state === "running") change(open.id, { state, endedAt: at })
    },
    addUsage(key, usage) {
      const id = owner[key]
      return id === undefined ? NO_USAGE : changeUsage(id, { usage: joinUsage(byId[id].usage, usage) })
    },
    replay(key, replayed) {
      const id = owner[key]
      return id === undefined || byId[id].prompt !== key ? NO_USAGE : changeUsage(id, { replayed })
    },
    done() {
      return own.order || own.byId || own.owner || own.revs ? { order, byId, owner, revs, minted } : turns
    },
  }
}
