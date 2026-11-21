import { expect, test } from "bun:test"
import { parser } from "@lezer/javascript"
import { classHighlighter, highlightTree } from "@lezer/highlight"
import type { Tree } from "@lezer/common"

import { LazySyntax } from "./lazy-syntax"

const LINES = 2000
const TEXT = Array.from({ length: LINES }, (_, line) => line % 7 === 0 ? `/* note ${line} */ const x${line} = "s${line}"` : `function f${line}(a) { return a + ${line} }`).join("\n")

function tokens(tree: Tree, from: number, to: number): string[] {
  const found: string[] = []
  highlightTree(tree, classHighlighter, (start, end, className) => found.push(`${start}-${end}:${className}`), from, to)
  return found
}

function lineRange(line: number): [number, number] {
  const lines = TEXT.split("\n")
  const from = lines.slice(0, line).reduce((sum, text) => sum + text.length + 1, 0)
  return [from, from + lines[line]!.length]
}

test("reading the first lines parses only near them", () => {
  const [, to] = lineRange(3)
  expect(new LazySyntax(parser, TEXT).upTo(to).length).toBeLessThan(TEXT.length / 2)
})

test.each([
  ["a line read first", [LINES - 3]],
  ["a line read after earlier ones", [2, 40, 700, LINES - 3]],
])("%s highlights as a full parse does", (_, lines) => {
  const full = parser.parse(TEXT)
  const syntax = new LazySyntax(parser, TEXT)
  for (const line of lines) {
    const [from, to] = lineRange(line)
    expect(tokens(full, from, to)).not.toEqual([])
    expect(tokens(syntax.upTo(to), from, to)).toEqual(tokens(full, from, to))
  }
})
