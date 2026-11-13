import { expect, test } from "bun:test"

import { laneLines, paint, rowGraph, type GraphRow, type LaneColor } from "./lanes"

const CURRENT: LaneColor = "current"
const FIRST: LaneColor = { palette: 0 }
const SECOND: LaneColor = { palette: 1 }
const lane = (id: string, color: LaneColor = CURRENT) => ({ id, color })
const row = (change: Partial<GraphRow>): GraphRow => ({ id: "c", kind: "node", column: 0, color: CURRENT, input: [], output: [], ...change })

test("a commit with lanes passing beside it draws them straight, and its own line in and out", () => {
  const graph = rowGraph(row({ input: [lane("c"), lane("x", FIRST)], output: [lane("p"), lane("x", FIRST)] }), 1)

  expect(graph.paths).toEqual([
    { d: "M 22 0 V 22", color: FIRST },
    { d: "M 11 0 V 11", color: CURRENT },
    { d: "M 11 11 V 22", color: CURRENT },
  ])
  expect(graph.width).toBe(33)
  expect(graph.cx).toBe(11)
  expect(graph.circles).toEqual([{ r: 4, fill: CURRENT, stroke: "background", strokeWidth: 2 }])
})

test("a root commit ends its lane, and the lane right of it shifts left over two arcs", () => {
  const graph = rowGraph(row({ input: [lane("c"), lane("x", FIRST)], output: [lane("x", FIRST)] }), 0)

  expect(graph.paths).toEqual([
    { d: "M 22 0 V 6 A 5 5 0 0 1 17 11 H 16 A 5 5 0 0 0 11 16 V 22", color: FIRST },
    { d: "M 11 0 V 11", color: CURRENT },
  ])
})

test("a commit at a shallow clone's edge ends its lane in a dashed stub, and the lane right of it shifts left", () => {
  const graph = rowGraph(row({ input: [lane("c"), lane("x", FIRST)], output: [lane("x", FIRST)] }), 1, true)

  expect(graph.paths).toEqual([
    { d: "M 22 0 V 6 A 5 5 0 0 1 17 11 H 16 A 5 5 0 0 0 11 16 V 22", color: FIRST },
    { d: "M 11 0 V 11", color: CURRENT },
    { d: "M 11 11 V 22", color: CURRENT, dashed: true },
  ])
})

test("two lanes waiting for one commit converge into its node", () => {
  const graph = rowGraph(row({ input: [lane("c"), lane("c", FIRST)], output: [lane("p")] }), 1)

  expect(graph.paths).toEqual([
    { d: "M 22 0 A 11 11 0 0 1 11 11 H 11", color: FIRST },
    { d: "M 11 0 V 11", color: CURRENT },
    { d: "M 11 11 V 22", color: CURRENT },
  ])
})

test("a merge opens its second parent's lane down and to the right, and draws a double ring", () => {
  const graph = rowGraph(row({ kind: "merge", input: [lane("c")], output: [lane("p"), lane("q", SECOND)] }), 2)

  expect(graph.paths).toContainEqual({ d: "M 11 11 A 11 11 0 0 1 22 22 M 11 11 H 11", color: SECOND })
  expect(graph.circles).toEqual([{ r: 5, fill: "background", stroke: CURRENT, strokeWidth: 2 }, { r: 2, fill: CURRENT }])
})

test("an incoming row sits on the lane it passes, with a dashed ring", () => {
  const graph = rowGraph(row({ id: null, kind: "incoming", column: 1, color: "remote", input: [lane("a"), lane("b", "remote")], output: [lane("a"), lane("b", "remote")] }), 0)

  expect(graph.paths).toEqual([{ d: "M 11 0 V 22", color: CURRENT }, { d: "M 22 0 V 22", color: "remote" }])
  expect(graph.circles).toEqual([{ r: 5, fill: "background", stroke: "remote", strokeWidth: 1, dashed: true }])
})

test("an outgoing row on a new lane draws its line only below the ring", () => {
  const graph = rowGraph(row({ id: null, kind: "outgoing", column: 1, input: [lane("a", FIRST)], output: [lane("a", FIRST), lane("h")] }), 0)

  expect(graph.paths).toEqual([{ d: "M 11 0 V 22", color: FIRST }, { d: "M 22 11 V 22", color: CURRENT }])
})

test("a commit only remote branches reach has a hollow node, and the lanes to such commits are dashed", () => {
  const remoteOnly = { ...lane("p", FIRST), remote_only: true }
  const graph = rowGraph(row({ color: FIRST, input: [{ ...lane("c", FIRST), remote_only: true }, lane("x")], output: [remoteOnly, lane("x")] }), 1, false, true)

  expect(graph.paths).toEqual([
    { d: "M 22 0 V 22", color: CURRENT },
    { d: "M 11 0 V 11", color: FIRST, dashed: true },
    { d: "M 11 11 V 22", color: FIRST, dashed: true },
  ])
  expect(graph.circles).toEqual([{ r: 4, fill: "background", stroke: FIRST, strokeWidth: 1 }])
  expect(laneLines([remoteOnly])).toEqual([{ d: "M 11 0 V 22", color: FIRST, dashed: true }])
})

test("lane lines and paints", () => {
  expect(laneLines([lane("a"), lane("b", SECOND)])).toEqual([{ d: "M 11 0 V 22", color: CURRENT }, { d: "M 22 0 V 22", color: SECOND }])
  expect(paint("base")).toBe("var(--graph-base)")
  expect(paint({ palette: 6 })).toBe("var(--graph-7)")
  expect(paint({ palette: 12 })).toBe("var(--graph-3)")
})
