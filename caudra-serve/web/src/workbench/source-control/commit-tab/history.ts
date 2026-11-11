import { useEffect, useState } from "react"

import type { Client } from "../commit-detail"
import { MAX_SEEK_PAGES, PAGE } from "../graph/use-graph"

/** The sources a commit is looked for in, in turn: the graph tab's own first, then every branch. */
const SOURCES = ["auto", "all"] as const

type Source = (typeof SOURCES)[number]
/** The commits beside one in the graph's order, newest first. */
export type Neighbours = { newer: string | null; older: string | null }
type Walk = { ids: string[]; next: number | null; pages: number; reading: Promise<void> | null }
type History = { moved: number; walks: Record<Source, Walk> }

const NONE: Neighbours = { newer: null, older: null }
const MISSING = "missing"
const histories = new WeakMap<Client, History>()

const walk = (): Walk => ({ ids: [], next: 0, pages: 0, reading: null })

function historyOf(client: Client, moved: number): History {
  const known = histories.get(client)
  if (known?.moved === moved) return known
  const fresh = { moved, walks: { auto: walk(), all: walk() } }
  histories.set(client, fresh)
  return fresh
}

/** Reads the walk's next page, or waits for the read already under way. */
function readPage(client: Client, source: Source, walk: Walk): Promise<void> {
  walk.reading ??= client.graph({ source, offset: walk.next!, limit: PAGE }).then(page => {
    walk.ids.push(...page.layout.rows.flatMap(row => (row.id === null ? [] : [row.id])))
    walk.next = page.next
    walk.pages += 1
  }).finally(() => { walk.reading = null })
  return walk.reading
}

/** The commits beside `id` in the graph tab's order, read a page at a time
 * and shared by every commit tab of the worktree until git moves. A commit
 * off the graph's own history is looked for among every branch, and one
 * found nowhere has no neighbours. */
export async function commitNeighbours(client: Client, id: string, moved: number): Promise<Neighbours> {
  const history = historyOf(client, moved)
  for (const source of SOURCES) {
    const walk = history.walks[source]
    for (let found = find(walk, id); found !== MISSING; found = find(walk, id)) {
      if (found) return found
      await readPage(client, source, walk)
    }
  }
  return NONE
}

/** The neighbours of `id` in what `walk` read so far, null when it must read
 * on to tell, or `MISSING` when it read all it will without finding it. */
function find(walk: Walk, id: string): Neighbours | typeof MISSING | null {
  const index = walk.ids.indexOf(id)
  const complete = walk.next === null || walk.pages >= MAX_SEEK_PAGES
  if (index >= 0 && (index + 1 < walk.ids.length || complete)) return { newer: walk.ids[index - 1] ?? null, older: walk.ids[index + 1] ?? null }
  return complete ? MISSING : null
}

/** The neighbours of `id` if the pages read since git last moved already tell them. */
export function knownNeighbours(client: Client, id: string, moved: number): Neighbours | null {
  const history = histories.get(client)
  if (history?.moved !== moved) return null
  for (const source of SOURCES) {
    const found = find(history.walks[source], id)
    if (found !== MISSING) return found
  }
  return NONE
}

/** The neighbours of commit `id`, read while `enabled`. Null while they
 * load or when they could not be read, unless pages read before tell them. */
export function useCommitNeighbours(client: Client, id: string, moved: number, enabled: boolean): Neighbours | null {
  const key = `${moved}:${id}`
  const [state, setState] = useState<{ key: string; neighbours: Neighbours } | null>(null)
  useEffect(() => {
    if (!enabled) return
    let live = true
    commitNeighbours(client, id, moved).then(neighbours => { if (live) setState({ key, neighbours }) }, () => undefined)
    return () => { live = false }
  }, [client, id, moved, enabled, key])
  return state?.key === key ? state.neighbours : knownNeighbours(client, id, moved)
}
