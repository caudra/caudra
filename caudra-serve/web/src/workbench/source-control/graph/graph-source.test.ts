import { expect, test } from "bun:test"

import type { GraphSource } from "@/workbench/schema"
import { AUTO_SOURCE, keepSource, MAX_GRAPH_SOURCES, storedSource } from "./graph-source"

const HERE = "node/instance/here"
const THERE = "node/instance/there"
const TRACKED: GraphSource = { source: "tracked" }
const ALL_BUT_FORK: GraphSource = { source: "all", hide_remotes: ["fork"] }

test.each<[string, string | null]>([
  ["nothing stored", null],
  ["text that is not JSON", "{"],
  ["a source the graph does not take", JSON.stringify([[HERE, { source: "every" }]])],
  ["another worktree's source", JSON.stringify([[THERE, TRACKED]])],
])("%s reads as Auto", (_, text) => {
  expect(storedSource(text, HERE)).toEqual(AUTO_SOURCE)
})

test("each worktree keeps its own source", () => {
  const text = keepSource(keepSource(null, HERE, TRACKED), THERE, ALL_BUT_FORK)
  expect(storedSource(text, HERE)).toEqual(TRACKED)
  expect(storedSource(text, THERE)).toEqual(ALL_BUT_FORK)
})

test("choosing Auto forgets the worktree's source", () => {
  expect(JSON.parse(keepSource(keepSource(null, HERE, TRACKED), HERE, AUTO_SOURCE))).toEqual([])
})

test(`at most ${MAX_GRAPH_SOURCES} worktrees are kept, the least recently chosen dropped first`, () => {
  let text: string | null = null
  for (let index = 0; index <= MAX_GRAPH_SOURCES; index++) text = keepSource(text, `worktree-${index}`, TRACKED)
  text = keepSource(text, "worktree-1", ALL_BUT_FORK)
  text = keepSource(text, "worktree-last", TRACKED)

  const kept: [string, GraphSource][] = JSON.parse(text)
  expect(kept).toHaveLength(MAX_GRAPH_SOURCES)
  expect(kept.slice(0, 2).map(([key]) => key)).toEqual(["worktree-last", "worktree-1"])
  expect(storedSource(text, "worktree-0")).toEqual(AUTO_SOURCE)
  expect(storedSource(text, "worktree-2")).toEqual(AUTO_SOURCE)
})
