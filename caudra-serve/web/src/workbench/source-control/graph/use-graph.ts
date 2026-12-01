import { useCallback, useEffect, useRef, useState } from "react"

import type { workbenchClient } from "@/workbench/client"
import { errorMessage } from "@/lib/error-message"
import { sharedBy } from "@/lib/share"
import type { GitGraph, GraphQuery } from "@/workbench/schema"
import { rowGraph, type GraphRow, type RowGraph } from "./lanes"
import { originTarget } from "./origin"
import type { OriginTarget } from "#web/sessions/origin-chip"

export const PAGE = 100
/** Rows a virtualized graph renders past each edge of its viewport. */
export const OVERSCAN = 10
/** How many pages a search or a jump to a commit reads looking for it before it gives up. */
export const MAX_SEEK_PAGES = 20
const MAX_PAGE = 200

export type GraphCommit = GitGraph["commits"][number]
/** A row of the graph and its commit, which an incoming or outgoing row lacks,
 * and the session that made the commit, where Caudra recorded one. */
export type GraphItem = { row: GraphRow; commit: GraphCommit | null; origin?: OriginTarget }
export type GraphState = {
  items: GraphItem[]
  next: number | null
  head: string | null
  upstream: GitGraph["upstream"]
  shallow: boolean
  loading: boolean
  error: string | null
  /** The query, as JSON, that the rows answer. */
  query: string
}

const EMPTY: GraphState = { items: [], next: null, head: null, upstream: null, shallow: false, loading: true, error: null, query: "" }

/** What names an item among the rows: its commit, or which marker row it is. */
export const itemKey = ({ commit, row }: GraphItem) => commit?.id ?? row.kind

const itemGraphs = new WeakMap<GraphItem, RowGraph>()

/** The lanes of `item`, the same object for as long as the item lives, so a
 * row a further page left alone keeps its props. */
export function itemGraph(item: GraphItem): RowGraph {
  let graph = itemGraphs.get(item)
  if (!graph) itemGraphs.set(item, graph = rowGraph(item.row, item.commit?.parents.length ?? 0, item.commit?.boundary, item.commit?.remote_only))
  return graph
}

/** The rows of `page`, each with its commit and the session that made it. */
export function graphItems(page: GitGraph, client: ReturnType<typeof workbenchClient>): GraphItem[] {
  const commits = new Map(page.commits.map(commit => [commit.id, commit]))
  return page.layout.rows.map(row => {
    const origin = row.id === null ? undefined : page.origins[row.id]
    return { row, commit: row.id === null ? null : commits.get(row.id) ?? null, ...origin ? { origin: originTarget(origin, client) } : {} }
  })
}

/** The graph of `query`, a page at a time. A change of `reload` reads it
 * again from the top, as many commits as were shown, so the scroll stays,
 * and keeps each item that reads back unchanged.
 * It reads as loading until the rows answer the latest query. */
export function useGraph(client: ReturnType<typeof workbenchClient>, query: GraphQuery, reload: string) {
  const [state, setState] = useState(EMPTY)
  const request = useRef(0)
  const shown = useRef(0)
  const key = JSON.stringify(query)
  const shownKey = useRef(key)
  useEffect(() => {
    const id = ++request.current
    if (shownKey.current === key) setState(previous => ({ ...previous, loading: true, error: null }))
    else { shownKey.current = key; shown.current = 0; setState({ ...EMPTY, query: key }) }
    const limit = Math.min(MAX_PAGE, Math.max(PAGE, shown.current))
    client.graph({ ...query, offset: 0, limit }).then(page => {
      if (id !== request.current) return
      const next = graphItems(page, client)
      shown.current = page.commits.length
      setState(previous => ({ items: sharedBy(previous.items, next, itemKey), next: page.next, head: page.head, upstream: page.upstream, shallow: page.shallow, loading: false, error: null, query: key }))
    }, error => { if (id === request.current) setState(previous => ({ ...previous, loading: false, error: errorMessage(error) })) })
  }, [client, key, reload])
  const more = useCallback(() => {
    if (state.loading || state.next === null) return
    const id = ++request.current
    setState(previous => ({ ...previous, loading: true }))
    client.graph({ ...query, offset: state.next, limit: PAGE }).then(page => {
      if (id !== request.current) return
      shown.current += page.commits.length
      setState(previous => ({ ...previous, items: [...previous.items, ...graphItems(page, client)], next: page.next, loading: false }))
    }, error => { if (id === request.current) setState(previous => ({ ...previous, loading: false, error: errorMessage(error) })) })
  }, [client, key, state.loading, state.next])
  return { ...state, loading: state.loading || state.query !== key, more }
}

/** Reads further pages while `seeking` names something the loaded rows lack,
 * up to `MAX_SEEK_PAGES` for each thing sought. True once it gave up. */
export function useSeek(seeking: string | null, graph: ReturnType<typeof useGraph>) {
  const [seek, setSeek] = useState({ key: "", pages: 0 })
  const pages = seek.key === seeking ? seek.pages : 0
  const { loading, next, more } = graph
  useEffect(() => {
    if (seeking === null || loading || next === null || pages >= MAX_SEEK_PAGES) return
    setSeek({ key: seeking, pages: pages + 1 })
    more()
  }, [seeking, loading, next, more, pages])
  return seeking !== null && (next === null || pages >= MAX_SEEK_PAGES) && !loading
}
