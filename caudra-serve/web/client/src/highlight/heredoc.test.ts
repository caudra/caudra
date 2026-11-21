import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { closes, openedBy } from "@/highlight/heredoc"

interface Case {
  name: string
  line: string
  opens: { delimiter: string; strip_tabs: boolean; language: string | null } | null
}

const SHARED_CASES = new URL("../../../../../caudra-highlight/testdata/heredoc.json", import.meta.url)
const CASES: Case[] = JSON.parse(readFileSync(SHARED_CASES, "utf8"))

test.each(CASES.map((testCase) => [testCase.name, testCase] as const))("%s matches the TUI's rule", (_name, { line, opens }) => {
  expect(openedBy(line)).toEqual(opens && { delimiter: opens.delimiter, stripTabs: opens.strip_tabs, language: opens.language })
})

test.each([
  ["PY", false, "PY\r\n", true],
  ["PY", false, "\tPY", false],
  ["PY", true, "\t\tPY\n", true],
  ["PY", true, " PY", false],
  ["PY", false, "PY ", false],
])("delimiter %p (strip tabs %p) closed by %p: %p", (delimiter, stripTabs, line, closed) => {
  expect(closes({ delimiter, stripTabs, language: null }, line)).toBe(closed)
})
