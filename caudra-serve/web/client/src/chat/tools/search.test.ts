import { expect, test } from "bun:test"

import type { OutputOf } from "@/chat/tools/output"

import { graphRowDetail, grepPage, markedPieces, matcherOf, MAX_MARKED_LINE, searchCounts } from "./search"

const LINE = "follow the Follow button"

test.each<[string, string, boolean]>([
  ["a literal", "follow", true],
  ["a case-blind literal", "(?i)follow", true],
  ["a quantifier", "fol+ow", false],
  ["a backreference", "(f)\\1", false],
  ["an invalid pattern", "(?P<name>follow", false],
  ["no pattern", "", false],
])("%s reads as a matcher only where it stays quick", (_name, pattern, readable) => {
  expect(matcherOf({ pattern }) !== null).toBe(readable)
})

test("a line splits around what a case-blind pattern matched, keeping where each mark starts", () => {
  expect(markedPieces(LINE, matcherOf({ pattern: "(?i)follow" })!)).toEqual(["", { mark: "follow", at: 0 }, " the ", { mark: "Follow", at: 11 }, " button"])
})

test.each<[string, string]>([
  ["matches nothing in", "b"],
  ["matches in a line too long to read", "a".repeat(MAX_MARKED_LINE + 1)],
])("a line the pattern %s stays whole", (_name, text) => {
  expect(markedPieces(text, /a/g)).toEqual([text])
})

test("a capped search counts its matching lines and files, and where it stopped", () => {
  const value: OutputOf<"GrepResult"> = {
    entries: [{ path: "a.rs", groups: [{ lines: [{ line_nr: 1, text: "a", is_match: true }, { line_nr: 2, text: "b", is_match: false }] }] }],
    capped: { files_scanned: 2, files_listed: 1 },
  }
  expect(searchCounts(value)).toBe("1 match in 1 file · capped after 2 files searched")
})

test("a page of a search spends one line budget across its files and groups, keeping each line it shows", () => {
  const line = (line_nr: number) => ({ line_nr, text: "a", is_match: true })
  const value: OutputOf<"GrepResult"> = {
    entries: [
      { path: "a.rs", groups: [{ lines: [line(1), line(2)] }, { lines: [line(5), line(6)] }] },
      { path: "b.rs", groups: [{ lines: [line(1)] }] },
    ],
  }
  const page = grepPage(value, 3)
  expect(page.entries.map((entry) => [entry.path, entry.groups.map((group) => group.lines.map((shown) => shown.line_nr))])).toEqual([["a.rs", [[1, 2], [5]]]])
  expect(page.entries[0]!.groups[0]!.lines[0]).toBe(value.entries[0]!.groups[0]!.lines[0]!)
  expect(page.hidden).toBe(2)
  expect(grepPage(value, 5).hidden).toBe(0)
})

test("a graph row names its range, its callers and calls, and a test scope", () => {
  const row = { name: "run", kind: "fn", path: "src/a.rs", line_start: 3, line_end: 9, inbound: 1, outbound: 2, test_scope: true }
  expect(graphRowDetail(row)).toBe("src/a.rs:3–9 · 1 caller · 2 calls · test")
})
