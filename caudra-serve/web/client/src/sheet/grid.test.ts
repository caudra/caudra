import { describe, expect, test } from "bun:test"

import cases from "./grid-cases.json"
import { parseGrid } from "./grid"

type GridCase = { name: string; text: string } & ({ rows: string[][] } | { unclosed: true })

describe("parseGrid", () => {
  test.each((cases as GridCase[]).map((gridCase) => [gridCase.name, gridCase] as const))("%s", (_name, gridCase) => {
    const grid = parseGrid(gridCase.text)
    if ("unclosed" in gridCase) expect(grid.unclosed).toBe(true)
    else expect(grid).toEqual({ rows: gridCase.rows, unclosed: false })
  })

  test("a quoted cell still being written holds what came so far", () => {
    expect(parseGrid('a,b\n"two\nli')).toEqual({ rows: [["a", "b"], ["two\nli"]], unclosed: true })
  })
})
