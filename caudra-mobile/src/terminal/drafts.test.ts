import { expect, spyOn, test } from "bun:test"

import type { TokenStorage } from "@/store"
import { DRAFTS_KEY, keepTerminalDraft, MAX_DRAFT_LENGTH, MAX_DRAFTS, terminalDraft } from "~/terminal/drafts"

const KEY = "node/3"
const OTHER = "node/4"
const DRAFT = "echo draft"

function memoryStorage(): TokenStorage & { items: Map<string, string> } {
  const items = new Map<string, string>()
  return {
    items,
    getItem: (key) => items.get(key) ?? null,
    setItem: (key, value) => void items.set(key, value),
    removeItem: (key) => void items.delete(key),
  }
}

test("a draft reads back for its own terminal only", () => {
  const storage = memoryStorage()
  keepTerminalDraft(storage, KEY, DRAFT)
  expect(terminalDraft(storage, KEY)).toBe(DRAFT)
  expect(terminalDraft(storage, OTHER)).toBe("")
})

test("an emptied draft leaves nothing stored", () => {
  const storage = memoryStorage()
  keepTerminalDraft(storage, KEY, DRAFT)
  keepTerminalDraft(storage, KEY, "")
  expect(storage.items.has(DRAFTS_KEY)).toBe(false)
})

test("a draft too long to store drops the older one instead of keeping it stale", () => {
  const storage = memoryStorage()
  keepTerminalDraft(storage, KEY, DRAFT)
  keepTerminalDraft(storage, KEY, "x".repeat(MAX_DRAFT_LENGTH + 1))
  expect(terminalDraft(storage, KEY)).toBe("")
})

test("past the limit, the terminal written longest ago loses its draft", () => {
  const storage = memoryStorage()
  const keys = Array.from({ length: MAX_DRAFTS + 1 }, (_, index) => `node/${index}`)
  for (const key of keys) keepTerminalDraft(storage, key, DRAFT)
  keepTerminalDraft(storage, keys[1]!, DRAFT)
  keepTerminalDraft(storage, "node/fresh", DRAFT)
  expect(keys.filter((key) => terminalDraft(storage, key) === "")).toEqual([keys[0], keys[2]])
})

test("unreadable drafts read as none and are replaced by the next one", () => {
  using warning = spyOn(console, "warn").mockImplementation(() => {})
  const storage = memoryStorage()
  storage.setItem(DRAFTS_KEY, "{")
  expect(terminalDraft(storage, KEY)).toBe("")
  keepTerminalDraft(storage, KEY, DRAFT)
  expect(terminalDraft(storage, KEY)).toBe(DRAFT)
  expect(warning.mock.calls).toEqual(Array(2).fill(["Caudra could not read the terminal drafts", expect.any(SyntaxError)]))
})
