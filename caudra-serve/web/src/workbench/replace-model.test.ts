import { describe, expect, test } from "bun:test"

import type { Document } from "@/workbench/model"
import { defaultSelection, hasDraft, replacementResult, selectedFiles, selectedMatches } from "./replace-model"
import type { ReplaceApply, ReplacePreview } from "@/workbench/schema"

const HASH = "a".repeat(64)
const NEXT_HASH = "b".repeat(64)
const ORIGINAL = "hello"
const REPLACEMENT = "welcome"
const FAILURE = "The disk is full."
const PREVIEW: ReplacePreview = {
  files: ["clean.txt", "dirty.txt", "saving.txt", "__proto__"].map(path => ({ path, hash: HASH, matches: [{ line: 1, column: 1, before: ORIGINAL, after: REPLACEMENT }] })),
  limit: 1000, byte_limit: 1_048_576, truncated: false,
}
const document = (path: string, draft = ORIGINAL, saving = false): Document => ({ path, snapshot: { kind: "text", hash: HASH, contents: ORIGINAL }, draft, revision: 0, saving, issue: null, error: null })

describe("replacement file selection", () => {
  test("excludes dirty and saving tabs, not unopened paths or clean tabs", () => {
    const documents = { "clean.txt": document("clean.txt"), "dirty.txt": document("dirty.txt", "my draft"), "saving.txt": document("saving.txt", ORIGINAL, true) }
    expect([...defaultSelection(PREVIEW, documents)]).toEqual(["clean.txt", "__proto__"])
    expect(hasDraft(documents, "__proto__")).toBe(false)
    expect(hasDraft(documents, "dirty.txt")).toBe(true)
  })

  test("uses only selected preview files and their original hashes", () => {
    const state = { request: { query: ORIGINAL, replacement: REPLACEMENT }, preview: PREVIEW, selected: new Set(["dirty.txt", "unknown.txt"]) }
    expect(selectedFiles(state)).toEqual([{ path: "dirty.txt", expected_hash: HASH }])
    expect(selectedMatches(state)).toBe(1)
    expect(selectedFiles({ ...state, selected: new Set() })).toEqual([])
    expect(selectedMatches({ ...state, selected: new Set() })).toBe(0)
  })

  test("counts all selected preview matches without claiming a truncated total", () => {
    const preview = { ...PREVIEW, truncated: true }
    const state = { request: { query: ORIGINAL, replacement: REPLACEMENT }, preview, selected: defaultSelection(preview, {}) }
    expect(selectedFiles(state)).toHaveLength(4)
    expect(selectedMatches(state)).toBe(4)
  })
})

describe("replacement results", () => {
  test.each([
    [{ path: "a", status: "replaced", hash: NEXT_HASH, count: 1 }, "Replaced 1 match."],
    [{ path: "a", status: "replaced", hash: NEXT_HASH, count: 2 }, "Replaced 2 matches."],
    [{ path: "a", status: "stale" }, "The file changed since the preview. Preview replacements again."],
    [{ path: "a", status: "failed", error: FAILURE }, `Failed. ${FAILURE} Reload the file and preview replacements again.`],
  ] satisfies [ReplaceApply["files"][number], string][])("explains %j", (file, expected) => {
    expect(replacementResult(file)).toBe(expected)
  })

  test.each([
    ["binary", "binary or not UTF-8"], ["too_large", "size limit"], ["vanished", "no longer exists"],
    ["ignored", "ignored by the search rules"], ["excluded", "excluded by the search filters"],
    ["no_matches", "no matching text"], ["unavailable", "could not be read"],
  ] as const)("explains skipped %s in words", (reason, expected) => {
    expect(replacementResult({ path: "a", status: "skipped", reason })).toContain(expected)
  })
})
