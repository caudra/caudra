import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { formatShell } from "@/highlight/shell-format"

interface Case {
  name: string
  input: string
  output: string | null
}

const SHARED_CASES = new URL("../../../../../caudra-highlight/testdata/shell-format.json", import.meta.url)
const CASES: Case[] = JSON.parse(readFileSync(SHARED_CASES, "utf8"))
const LAID_OUT = CASES.filter((testCase) => testCase.output !== null)

test.each(CASES.map((testCase) => [testCase.name, testCase] as const))("%s lays out as the TUI does", (_name, { input, output }) => {
  expect(formatShell(input)).toBe(output)
})

test.each(LAID_OUT.map((testCase) => [testCase.name, testCase.output!] as const))("%s stays laid out", (_name, output) => {
  expect(formatShell(output) ?? output).toBe(output)
})

test("a source past the limit is left as written", () => {
  expect(formatShell("a; b ".repeat(4_000))).toBeNull()
})
