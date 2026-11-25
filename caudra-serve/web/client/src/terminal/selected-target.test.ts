import { expect, test } from "bun:test"

import { isWebLink, selectedTarget } from "@/terminal/selected-target"

test.each([
  ["https://caudra.ai/docs", true],
  ["HTTP://example.test", true],
  ["javascript:alert(1)", false],
  ["file:///etc/passwd", false],
  ["intent://scan#Intent;end", false],
  ["https://", false],
])("%s is a web link: %p", (url, web) => {
  expect(isWebLink(url)).toBe(web)
})

test.each([
  ["a web link", " https://caudra.ai/docs\n", { url: "https://caudra.ai/docs" }],
  ["a file at a line", "src/main.rs:4:2", { file: { path: "src/main.rs", line: 4, column: 2 } }],
  ["a file", "notes.md", { file: { path: "notes.md" } }],
  ["a word", "hello", null],
  ["two files", "a.rs b.rs", null],
  ["a file among words", "see a.rs", null],
  ["a link among words", "see https://caudra.ai", null],
  ["a script link", "javascript:alert(1)", null],
])("selected %s opens %j", (_, text, target) => {
  expect(selectedTarget(text)).toEqual(target)
})
