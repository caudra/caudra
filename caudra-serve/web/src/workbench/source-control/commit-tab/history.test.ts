import { expect, mock, test } from "bun:test"

import type { Client } from "../commit-detail"
import type { GitGraph, GraphQuery } from "@/workbench/schema"
import { AUTO_SOURCE } from "../graph/graph-source"
import { commitNeighbours, knownNeighbours } from "./history"

type Row = GitGraph["layout"]["rows"][number]

const row = (id: string | null, kind: Row["kind"] = "node"): Row => ({ id, kind, column: 0, color: "current", input: [], output: [] })

function page(ids: (string | null)[], next: number | null): GitGraph {
  return {
    commits: [], next, head: null, shallow: false, upstream: null,
    layout: { rows: ids.map(id => (id === null ? row(null, "incoming") : row(id))), max_lanes: 1 },
  } as unknown as GitGraph
}

const MISSING_REF = "No such branch"

/** A client whose graph serves each source's `pages`, each at the offset the
 * one before names, and refuses a source it has no pages for. */
function client(pages: Partial<Record<"auto" | "local" | "all", GitGraph[]>>) {
  const graph = mock(async (query: GraphQuery = {}) => {
    const served = pages[query.source as "auto" | "local" | "all"]
    if (!served) throw new Error(MISSING_REF)
    return served.find((_, index) => (index === 0 ? 0 : served[index - 1]!.next) === query.offset)!
  })
  return { client: { graph } as unknown as Client, graph }
}

test.each([
  ["a commit in the middle", "b", { newer: "a", older: "c" }],
  ["the newest commit", "a", { newer: null, older: "b" }],
  ["the oldest commit", "c", { newer: "b", older: null }],
])("%s has its neighbours", async (_, id, neighbours) => {
  const { client: graphClient } = client({ auto: [page(["a", "b", "c"], null)] })
  expect(await commitNeighbours(graphClient, id, 0, AUTO_SOURCE)).toEqual(neighbours)
})

test("an incoming or outgoing row is no neighbour", async () => {
  const { client: graphClient } = client({ auto: [page([null, "a", "b"], null)] })
  expect(await commitNeighbours(graphClient, "a", 0, AUTO_SOURCE)).toEqual({ newer: null, older: "b" })
})

test("the last commit of a page reads the next page for its older neighbour", async () => {
  const { client: graphClient, graph } = client({ auto: [page(["a", "b"], 2), page(["c"], null)] })
  expect(await commitNeighbours(graphClient, "b", 0, AUTO_SOURCE)).toEqual({ newer: "a", older: "c" })
  expect(graph.mock.calls.map(([query]) => query?.offset)).toEqual([0, 2])
})

test("a commit off the branch's history is looked for among every branch", async () => {
  const { client: graphClient } = client({ auto: [page(["a", "b"], null)], all: [page(["x", "a", "side", "b"], null)] })
  expect(await commitNeighbours(graphClient, "side", 0, AUTO_SOURCE)).toEqual({ newer: "a", older: "b" })
})

test("the neighbours follow the graph's own source", async () => {
  const { client: graphClient } = client({ local: [page(["a", "b", "c"], null)] })
  expect(await commitNeighbours(graphClient, "b", 0, { source: "local" })).toEqual({ newer: "a", older: "c" })
})

test("a source that cannot be read, as of a deleted branch, gives way to every branch", async () => {
  const { client: graphClient } = client({ all: [page(["a", "b", "c"], null)] })
  expect(await commitNeighbours(graphClient, "b", 0, { source: "ref", ref: "gone" })).toEqual({ newer: "a", older: "c" })
})

test("a commit found nowhere has no neighbours", async () => {
  const { client: graphClient } = client({ auto: [page(["a"], null)], all: [page(["a"], null)] })
  expect(await commitNeighbours(graphClient, "gone", 0, AUTO_SOURCE)).toEqual({ newer: null, older: null })
})

test("the graph is read once until git moves, and again after", async () => {
  const { client: graphClient, graph } = client({ auto: [page(["a", "b", "c"], null)] })
  await Promise.all([commitNeighbours(graphClient, "a", 0, AUTO_SOURCE), commitNeighbours(graphClient, "b", 0, AUTO_SOURCE)])
  await commitNeighbours(graphClient, "c", 0, AUTO_SOURCE)
  expect(graph).toHaveBeenCalledTimes(1)

  await commitNeighbours(graphClient, "b", 1, AUTO_SOURCE)
  expect(graph).toHaveBeenCalledTimes(2)
})

test("neighbours are known at once from the pages read since git last moved, and only then", async () => {
  const { client: graphClient } = client({ auto: [page(["a", "b", "c"], null)] })
  expect(knownNeighbours(graphClient, "b", 0, AUTO_SOURCE)).toBeNull()

  await commitNeighbours(graphClient, "a", 0, AUTO_SOURCE)
  expect(knownNeighbours(graphClient, "b", 0, AUTO_SOURCE)).toEqual({ newer: "a", older: "c" })
  expect(knownNeighbours(graphClient, "b", 1, AUTO_SOURCE)).toBeNull()
})

test("the last commit read so far has no known neighbours until the next page", async () => {
  const { client: graphClient } = client({ auto: [page(["a", "b"], 2), page(["c"], null)] })
  await commitNeighbours(graphClient, "a", 0, AUTO_SOURCE)
  expect(knownNeighbours(graphClient, "b", 0, AUTO_SOURCE)).toBeNull()
})
