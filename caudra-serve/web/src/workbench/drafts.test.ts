import { expect, test } from "bun:test"

import { readDrafts, writeDrafts } from "./drafts"
import type { Document } from "@/workbench/model"

const ORIGINAL = "original"
const DRAFT = "draft"
const HASH = "a".repeat(64)
const doc: Document = { path: "a.txt", draft: DRAFT, revision: 0, snapshot: { kind: "text", contents: ORIGINAL, hash: HASH }, saving: true, issue: "conflict", error: null }
const storage = () => {
  const data = new Map<string, string>()
  return { getItem: (key: string) => data.get(key) ?? null, setItem: (key: string, value: string) => { data.set(key, value) }, removeItem: (key: string) => { data.delete(key) } }
}

test("draft backups retain the expected hash across layout changes without persisting transient save state", () => {
  const saved = storage()
  expect(writeDrafts("tree", { "a.txt": doc }, saved)).toBe(true)
  expect(readDrafts("tree", saved)).toEqual({ "a.txt": { ...doc, saving: false, issue: null } })
  expect(readDrafts("another-tree", saved)).toEqual({})
  writeDrafts("tree", { "a.txt": { ...doc, draft: ORIGINAL, saving: false } }, saved)
  expect(readDrafts("tree", saved)).toEqual({})
})

test("unavailable browser storage does not throw away the in-memory draft", () => {
  const unavailable = { ...storage(), setItem: () => { throw new Error("Quota exceeded") } }
  expect(writeDrafts("tree", { "a.txt": doc }, unavailable)).toBe(false)
})
