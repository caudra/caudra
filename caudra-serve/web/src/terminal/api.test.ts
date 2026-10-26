import { expect, test } from "bun:test"

import { resumeCommand, shellQuote } from "@/terminal/api"

const UUID = "0b5e6f1c-2d3a-4b5c-8d9e-0f1a2b3c4d5e"

test.each([
  [UUID, UUID],
  ["two words", "'two words'"],
  ["it's", `'it'\\''s'`],
  ["$(rm -rf ~)", "'$(rm -rf ~)'"],
])("%p reaches the shell as one word: %p", (word, quoted) => {
  expect(shellQuote(word)).toBe(quoted)
})

test("a session opens in Caudra by its id, with no quotes cmd.exe would keep", () => {
  expect(resumeCommand(UUID)).toBe(`caudra --session ${UUID}`)
})
