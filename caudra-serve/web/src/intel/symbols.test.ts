import { expect, test } from "bun:test"
import { enclosingSymbols, flattenSymbols } from "./symbols"
import { symbolQuery } from "./symbol-search"
import type { DocumentSymbol } from "@/intel/schema"

const symbol = (name: string, start: number, end: number, children: DocumentSymbol[] = []): DocumentSymbol => ({ name, kind: "function", range: { start: { line: start, character: 0 }, end: { line: end, character: 0 } }, selectionRange: { start: { line: start, character: 3 }, end: { line: start, character: 7 } }, children, exactness: "exact", provider: "graph" })

test("outline flattening keeps hierarchy and enclosing ranges are half open", () => {
  const inner = symbol("inner", 2, 5)
  const outer = symbol("outer", 0, 8, [inner])
  const next = symbol("next", 9, 12)
  const symbols = [outer, next]
  expect(flattenSymbols(symbols).map(row => [row.symbol.name, row.depth])).toEqual([["outer", 0], ["inner", 1], ["next", 0]])
  expect(enclosingSymbols(symbols, { line: 3, character: 0 })).toEqual([outer, inner])
  expect(enclosingSymbols(symbols, { line: 5, character: 0 })).toEqual([outer])
  expect(enclosingSymbols(symbols, { line: 8, character: 0 })).toEqual([])
})

test.each([
  [" @ total ", { scope: "document", text: "total" }],
  ["#main", { scope: "workspace", text: "main" }],
  ["@", { scope: "document", text: "" }],
  ["email@example.org", null],
  [">open", null],
] as const)("palette prefix %s", (query, expected) => expect(symbolQuery(query)).toEqual(expected))
