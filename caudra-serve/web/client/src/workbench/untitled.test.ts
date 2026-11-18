import { expect, test } from "bun:test"

import type { TokenStorage } from "@/store/shell"
import { UNTITLED_KEY, untitledDrafts } from "@/workbench/untitled"

const KEPT = "kept"
const GONE = "gone"
const OTHER = "other"
const TEXT = "hello"

function memory(initial: Record<string, string> = {}): TokenStorage & { items: Map<string, string> } {
  const items = new Map(Object.entries(initial))
  return {
    items,
    getItem: (key) => items.get(key) ?? null,
    setItem: (key, value) => void items.set(key, value),
    removeItem: (key) => void items.delete(key),
  }
}

const stored = (storage: { items: Map<string, string> }) => JSON.parse(storage.items.get(UNTITLED_KEY) ?? "{}")

test("drafts of untitled files no tab names are dropped on load", () => {
  const storage = memory({ [UNTITLED_KEY]: JSON.stringify({ [KEPT]: TEXT, [GONE]: "old" }) })
  const drafts = untitledDrafts(storage, new Set([KEPT]))
  expect(drafts.text(KEPT)).toBe(TEXT)
  expect(drafts.text(GONE)).toBe("")
  expect(stored(storage)).toEqual({ [KEPT]: TEXT })
})

test("a flushed draft merges with what another page kept, and a dropped one leaves", () => {
  const storage = memory()
  const drafts = untitledDrafts(storage, new Set())
  drafts.set(KEPT, TEXT)
  expect(storage.items.has(UNTITLED_KEY)).toBe(false)
  storage.items.set(UNTITLED_KEY, JSON.stringify({ [OTHER]: "theirs" }))
  drafts.flush()
  expect(stored(storage)).toEqual({ [KEPT]: TEXT, [OTHER]: "theirs" })
  drafts.drop(KEPT)
  expect(stored(storage)).toEqual({ [OTHER]: "theirs" })
})

test("storage that refuses a draft marks it unkept until it takes one", () => {
  const storage = memory()
  let full = true
  const drafts = untitledDrafts({ ...storage, setItem: (key, value) => { if (full) throw new Error("quota"); storage.setItem(key, value) } }, new Set())
  let notified = 0
  drafts.subscribe(() => notified++)
  drafts.set(KEPT, TEXT)
  drafts.flush()
  expect(drafts.unkept(KEPT)).toBe(true)
  full = false
  drafts.set(KEPT, `${TEXT}!`)
  drafts.flush()
  expect(drafts.unkept(KEPT)).toBe(false)
  expect(notified).toBe(3)
})
