import { afterEach, expect, mock, test } from "bun:test"
import { act, useState } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { workbenchClient } from "@/workbench/client"
import type { GitGraph } from "@/workbench/schema"
import { useGraph, type GraphItem } from "./use-graph"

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
