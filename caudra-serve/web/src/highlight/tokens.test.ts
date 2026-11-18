import { beforeAll, expect, test } from "bun:test"

import { loadParser, syntaxName } from "./languages"
import { highlightCode, MAX_HIGHLIGHTED_LINE, SYNTAX_CLASSES, type SyntaxClass } from "./tokens"

const SCRIPT = `export function area(width: number, shape: Shape) {\n  const scale = "px"\n  return width * this.size(scale, /a+/, true)\n}`
const RUST = `fn main() {\n  let count = 1;\n  println!("a");\n}`
const COMMENTED = `a /* one\ntwo */ b`
const DIFF = `@@ -1 +1 @@\n-old\n+new\n same`
const PRELOADED = ["typescript", "rust", "python", "json", "yaml", "markdown"]

beforeAll(() => Promise.all(PRELOADED.map(loadParser)))

/** The class each piece of `code` gets, by its text. */
function classes(code: string, name: string): Map<string, SyntaxClass | null> {
  return new Map(highlightCode(code, name)!.pieces())
}

function lineClasses(runs: readonly number[]): SyntaxClass[] {
  return runs.filter((_, index) => index % 3 === 2).map((index) => SYNTAX_CLASSES[index])
}

test.each<[string, SyntaxClass | null]>([
  ["export", "keyword"],
  ["function", "keyword"],
  ["area", "entity"],
  ["width", "variable"],
  ["number", "entity"],
  ["Shape", "entity"],
  ["scale", "constant"],
  ["\"px\"", "string"],
  ["*", "keyword"],
  ["this", "constant"],
  ["size", "entity"],
  ["/a+/", "regexp"],
  ["true", "constant"],
])("script token %s takes the diff viewer's class %s", (token, expected) => {
  expect(classes(SCRIPT, "typescript").get(token)).toBe(expected)
})

test.each<[string, SyntaxClass | undefined]>([
  ["fn", "keyword"],
  ["main", "entity"],
  ["count", undefined],
  ["1", "constant"],
  ["println!", "entity"],
])("rust token %s takes the diff viewer's class", (token, expected) => {
  expect(classes(RUST, "rust").get(token)).toBe(expected)
})

test.each<[string, string, string, SyntaxClass]>([
  ["python", "def run():\n    return None", "def", "keyword"],
  ["json", `{"a": 1}`, "1", "constant"],
  ["yaml", "key: value # note", "# note", "comment"],
  ["markdown", "# Title\n[link](http://a)", "# Title", "constant"],
  ["markdown", "# Title\n[link](http://a)", "[link](http://a)", "string"],
])("%s colours a token of %j", (name, code, token, expected) => {
  expect(classes(code, name).get(token)).toBe(expected)
})

test.each<[string, string]>([
  [SCRIPT, "typescript"],
  [COMMENTED, "typescript"],
  [DIFF, "diff"],
  ["\n\nconst a = 1\n\n", "typescript"],
])("pieces of %j put back together are the text", (code, name) => {
  expect(highlightCode(code, name)!.pieces().map(([piece]) => piece).join("")).toBe(code)
})

test("a comment spanning lines is cut at the break with offsets in each line", () => {
  const highlighted = highlightCode(COMMENTED, "typescript")!
  expect(highlighted.lineCount).toBe(2)
  expect(highlighted.runs(0)).toEqual([2, 8, SYNTAX_CLASSES.indexOf("comment")])
  expect(highlighted.runs(1)).toEqual([0, 6, SYNTAX_CLASSES.indexOf("comment")])
})

test("pieces cover only the lines asked for", () => {
  expect(highlightCode(SCRIPT, "typescript")!.pieces(3, 4)).toEqual([["}", null]])
})

test.each<[number, boolean]>([
  [MAX_HIGHLIGHTED_LINE, true],
  [MAX_HIGHLIGHTED_LINE + 1, false],
])("a line of %i characters is coloured: %p", (length, coloured) => {
  const line = `"${"a".repeat(length - 2)}"`
  const highlighted = highlightCode(`1\n${line}`, "typescript")!
  expect(highlighted.runs(0).length > 0).toBe(true)
  expect(highlighted.runs(1).length > 0).toBe(coloured)
})

test("a diff colours whole lines by their first character", () => {
  const highlighted = highlightCode(DIFF, "diff")!
  expect([0, 1, 2, 3].map((line) => lineClasses(highlighted.runs(line)))).toEqual([["entity"], ["red"], ["green"], []])
})

test("a language stays plain until its parser loads", async () => {
  const code = "class A {}"
  expect(highlightCode(code, "java")).toBeNull()
  await loadParser("java")
  expect(classes(code, "java").get("class")).toBe("keyword")
})

test("a block worked on a slice at a time ends as one worked on at once", () => {
  const block = Array.from({ length: 100 }, () => SCRIPT).join("\n")
  let calls = 1
  let sliced = highlightCode(`${block}\n`, "typescript", 0)
  for (; !sliced; calls++) sliced = highlightCode(`${block}\n`, "typescript", 0)
  const whole = highlightCode(`${block}\n\n`, "typescript")!
  expect(calls).toBeGreaterThan(1)
  for (let line = 0; line < sliced.lineCount; line++) expect(sliced.runs(line)).toEqual(whole.runs(line))
})

test("a block tokenized again comes from the cache", () => {
  expect(highlightCode(RUST, "rust")).toBe(highlightCode(RUST, "rust")!)
})

test.each<[string | null, string | null]>([
  ["ts", "typescript"],
  ["TSX", "tsx"],
  ["py", "python"],
  ["patch", "diff"],
  ["c++", "cpp"],
  ["brainfuck", null],
  ["toString", null],
  ["", null],
  [null, null],
])("fence %p names the language %p", (fence, expected) => {
  expect(syntaxName(fence)).toBe(expected)
})
