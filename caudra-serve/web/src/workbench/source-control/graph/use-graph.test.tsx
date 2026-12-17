import { afterEach, expect, mock, test } from "bun:test"
import { act, Activity, useState } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { workbenchClient } from "@/workbench/client"
import type { GitGraph, GraphQuery } from "@/workbench/schema"
import { MAX_PAGE, useGraph, type GraphItem } from "./use-graph"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true

const COMMIT = { author: "Ada", email: "ada@example.invalid", body: null, committed: 1_700_000_000, refs: [], boundary: false, remote_only: false }
const QUERY = { source: "local" as const }
const page = (ids: string[]): GitGraph => ({
  origins: {}, next: null, head: ids[0]!, shallow: false, upstream: null,
  commits: ids.map((id, index) => ({ ...COMMIT, id, summary: id, parents: ids.slice(index + 1, index + 2) })),
  layout: { rows: ids.map((id, index) => ({ id, kind: "node", column: 0, color: "current", input: [], output: ids.slice(index + 1, index + 2).map(parent => ({ id: parent, color: "current" as const })) })), max_lanes: 1 },
})
const mounted: Root[] = []
const DEEP = MAX_PAGE * 2 + 50
const SHOWN = MAX_PAGE + 150

function history(count: number) {
  const ids = Array.from({ length: count }, (_, index) => `h${index}`)
  return (query: GraphQuery & { offset?: number; limit?: number }): GitGraph => {
    const offset = query.offset ?? 0
    const end = Math.min(ids.length, offset + query.limit!)
    return { ...page(ids.slice(offset, end)), next: end < ids.length ? end : null, head: ids[0]! }
  }
}

type Shown = ReturnType<typeof useGraph>

function mountGraph(client: ReturnType<typeof workbenchClient>) {
  const view: { graph: Shown | null; reload: () => void; show: (shown: boolean) => void } = { graph: null, reload: () => {}, show: () => {} }
  function Host() {
    const [generation, setGeneration] = useState(0)
    const [shown, setShown] = useState(true)
    view.reload = () => setGeneration(next => next + 1)
    view.show = setShown
    return <Activity mode={shown ? "visible" : "hidden"}><Reloaded generation={generation} /></Activity>
  }
  function Reloaded({ generation }: { generation: number }) {
    view.graph = useGraph(client, QUERY, String(generation))
    return null
  }
  const root = createRoot(document.createElement("div"))
  mounted.push(root)
  return { view, render: () => act(async () => root.render(<Host />)) }
}

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

test("a graph read again keeps the items that read back unchanged", async () => {
  const pages = [page(["c2", "c1"]), page(["c3", "c2", "c1"])]
  const client = { graph: mock(async () => pages.shift()!) } as unknown as ReturnType<typeof workbenchClient>
  let shown: GraphItem[] = []
  let reload = () => {}
  function Graph() {
    const [generation, setGeneration] = useState(0)
    reload = () => setGeneration(next => next + 1)
    shown = useGraph(client, QUERY, String(generation)).items
    return null
  }
  const root = createRoot(document.createElement("div"))
  mounted.push(root)
  await act(async () => root.render(<Graph />))
  const [first, second] = shown

  await act(async () => reload())

  expect(shown.map(item => item.commit?.id)).toEqual(["c3", "c2", "c1"])
  expect(shown[0]).not.toBe(first)
  expect(shown[1]).toBe(first)
  expect(shown[2]).toBe(second)
})

const clientOf = (graph: (query: GraphQuery) => GitGraph | Promise<GitGraph>) => {
  const read = mock(async (query: GraphQuery) => graph(query))
  return { read, client: { graph: read } as unknown as ReturnType<typeof workbenchClient> }
}

test("a reload past the largest page reads back every commit shown, a page at a time, and stops there", async () => {
  const { read, client } = clientOf(history(DEEP))
  const { view, render } = mountGraph(client)
  await render()
  while (view.graph!.items.length < SHOWN) await act(async () => view.graph!.more())
  const shown = view.graph!.items.length
  read.mockClear()

  await act(async () => view.reload())

  expect(view.graph!.items).toHaveLength(shown)
  const limits = read.mock.calls.map(([query]) => (query as { limit: number }).limit)
  expect(Math.max(...limits)).toBeLessThanOrEqual(MAX_PAGE)
  expect(limits.reduce((sum, limit) => sum + limit, 0)).toBe(shown)
})

test("showing the graph again reads nothing until the repository moved", async () => {
  const { read, client } = clientOf(history(3))
  const { view, render } = mountGraph(client)
  await render()
  read.mockClear()

  await act(async () => view.show(false))
  await act(async () => view.show(true))
  expect(read).not.toHaveBeenCalled()

  await act(async () => view.show(false))
  await act(async () => view.reload())
  await act(async () => view.show(true))
  expect(read).toHaveBeenCalledTimes(1)
})

test("moves while a reload reads are read once after it, never abandoning it", async () => {
  const pending: ReturnType<typeof Promise.withResolvers<GitGraph>>[] = []
  const answer = history(3)
  const { read, client } = clientOf(() => { const next = Promise.withResolvers<GitGraph>(); pending.push(next); return next.promise })
  const { view, render } = mountGraph(client)
  await render()
  await act(async () => pending.shift()!.resolve(answer({ ...QUERY, limit: MAX_PAGE })))

  await act(async () => view.reload())
  await act(async () => view.reload())
  await act(async () => view.reload())
  expect(read).toHaveBeenCalledTimes(2)
  await act(async () => pending.shift()!.resolve(answer({ ...QUERY, limit: MAX_PAGE })))
  expect(read).toHaveBeenCalledTimes(3)
  await act(async () => pending.shift()!.resolve(answer({ ...QUERY, limit: MAX_PAGE })))

  expect(read).toHaveBeenCalledTimes(3)
  expect(view.graph!.loading).toBe(false)
})
