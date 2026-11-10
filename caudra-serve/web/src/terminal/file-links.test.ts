import { expect, test } from "bun:test"

import { fileLinks, lineText, type CellLine, type FileRef } from "@/terminal/file-links"

test.each<[string, string, FileRef]>([
  ["a bare file", "edited README.md", { path: "README.md" }],
  ["a path at a line", "src/lib.rs:42", { path: "src/lib.rs", line: 42 }],
  ["a path at a line and column", "  --> src/main.rs:3:7", { path: "src/main.rs", line: 3, column: 7 }],
  ["a compiler's (line,column)", "app.cs(12,5): error CS1002", { path: "app.cs", line: 12, column: 5 }],
  ["an absolute path without an extension", "cat /etc/hosts", { path: "/etc/hosts" }],
  ["a path before a full stop", "see notes/todo.md.", { path: "notes/todo.md" }],
  ["a quoted relative path", 'open "../web/a.ts:3"', { path: "../web/a.ts", line: 3 }],
])("output names %s", (_, text, file) => {
  expect(fileLinks(text).map(({ start: _start, end: _end, ...found }) => found)).toEqual([file])
})

test("a link spans the path and its position", () => {
  const text = "error at src/lib.rs:42:7 here"

  const [found] = fileLinks(text)

  expect(text.slice(found!.start, found!.end)).toBe("src/lib.rs:42:7")
})

test.each([
  ["plain words", "nothing to see here"],
  ["a version", "released 1.5"],
  ["a web address", "docs at https://caudra.ai/docs/serve.md"],
  ["a word glued to another", "foo:bar.rs"],
])("output with %s names no file", (_, text) => {
  expect(fileLinks(text)).toEqual([])
})

test("a line's text maps each character to its cell, past wide characters and blanks", () => {
  const row = [["界", 2], ["", 0], ["a", 1], ["", 1], ["b", 1]] as const
  const line: CellLine = { getCell: (x) => (x < row.length ? { getChars: () => row[x]![0], getWidth: () => row[x]![1] } : undefined) }

  expect(lineText(line, row.length + 1)).toEqual({ text: "界a b", cells: [0, 2, 3, 4] })
})

test("every file on a line is found, in order", () => {
  expect(fileLinks("a.ts b/c.ts:2").map(({ path }) => path)).toEqual(["a.ts", "b/c.ts"])
})
