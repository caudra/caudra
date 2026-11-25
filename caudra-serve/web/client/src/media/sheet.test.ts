import { describe, expect, test } from "bun:test"

import { Refused, type Send } from "@/lib/api"
import type { MediaSource, SheetMedia } from "./model"
import { columnName, loadWorkbook, previewAxes, previewRange, previewText, SHEET_DROPPED_HEADER, SHEET_HASH_HEADER, sheetUrl, type SheetTarget } from "./sheet"

const HASH = "a".repeat(64)
const OTHER_HASH = "b".repeat(64)
const PATH = "/project/books/budget.xlsx"
const SESSION = "session-1"
const INSTANCE = "second"
const TREE = { id: "tree 1", root: "/project" }
const TARGET: SheetTarget = { tree: TREE, session: SESSION }
const BYTES = [1, 2, 3]
const DROPPED = "charts, pivot tables"
const NOT_FOUND = "No such media"
const DENIED = "Not this session's media"
const PREVIEW = { sheet: "Q1", range: "A1:B2", rows: [["Item", "Cost"], ["Rent\nmonthly", "1200"]] }
const STORED: SheetMedia = { kind: "sheet", title: "budget.xlsx", source: { type: "media", sha256: HASH, bytes: 1 }, path: PATH, preview: PREVIEW }

function workbook(hash: string): Response {
  return new Response(new Uint8Array(BYTES), { headers: { [SHEET_HASH_HEADER]: hash, [SHEET_DROPPED_HEADER]: DROPPED } })
}

/** A server that answers each request with the next of `answers`, and the paths it was asked for. */
function server(...answers: (Response | Error)[]): { send: Send; paths: string[] } {
  const paths: string[] = []
  const send: Send = async (path) => {
    paths.push(path)
    const answer = answers.shift()!
    if (answer instanceof Error) throw answer
    return answer
  }
  return { send, paths }
}

describe("sheetUrl", () => {
  test("a stored version converts under its media path, in the session that shows it", () => {
    expect(sheetUrl(STORED.source, TARGET)).toBe(`/api/n/self/media/${HASH}/sheet?in_session=${SESSION}`)
  })

  test("a worktree file converts beside where it is read, keeping its query", () => {
    const source: MediaSource = { type: "file", path: "books/budget.xlsx", worktreeId: TREE.id, includeIgnored: true, instance: INSTANCE }
    expect(sheetUrl(source, TARGET)).toBe(`/api/n/self/worktrees/tree%201/sheet?path=books%2Fbudget.xlsx&include_ignored=true&instance=${INSTANCE}`)
  })

  test("a workbook in a revision has no converted form", () => {
    expect(() => sheetUrl({ type: "revision", path: "budget.xlsx", worktreeId: TREE.id, target: "working", side: "new" }, TARGET)).toThrow()
  })
})

describe("loadWorkbook", () => {
  test("a stored version loads with what the engine left out", async () => {
    const { send, paths } = server(workbook(HASH))
    const loaded = await loadWorkbook(STORED, TARGET, send, new AbortController().signal)

    expect([...loaded.bytes]).toEqual(BYTES)
    expect(loaded.dropped).toBe(DROPPED)
    expect(paths).toEqual([sheetUrl(STORED.source, TARGET)])
  })

  test("a version no saved session names yet loads from its file while the file holds it", async () => {
    const { send, paths } = server(new Refused(NOT_FOUND, 404), workbook(HASH))
    const loaded = await loadWorkbook(STORED, TARGET, send, new AbortController().signal)

    expect([...loaded.bytes]).toEqual(BYTES)
    expect(paths[1]).toBe("/api/n/self/worktrees/tree%201/sheet?path=books%2Fbudget.xlsx")
  })

  test("once the file holds another version the media store's refusal stands", async () => {
    const { send } = server(new Refused(NOT_FOUND, 404), workbook(OTHER_HASH))

    await expect(loadWorkbook(STORED, TARGET, send, new AbortController().signal)).rejects.toThrow(NOT_FOUND)
  })

  test("a refusal other than not found never reads the file", async () => {
    const { send, paths } = server(new Refused(DENIED, 403), workbook(HASH))

    await expect(loadWorkbook(STORED, TARGET, send, new AbortController().signal)).rejects.toThrow(DENIED)
    expect(paths).toHaveLength(1)
  })
})

test.each([
  [1, "A"],
  [26, "Z"],
  [27, "AA"],
  [52, "AZ"],
  [702, "ZZ"],
  [703, "AAA"]
])("column %p is %p", (column, name) => {
  expect(columnName(column)).toBe(name)
})

test("a preview's axes count from its top left", () => {
  expect(previewAxes({ sheet: "Q1", range: "$c$5:E6", rows: [["a", "b", "c"], ["d"]] })).toEqual({ columns: ["C", "D", "E"], rows: [5, 6] })
})

test.each([
  ["Q1", "Q1!A1:B2"],
  ["Q1 2026", "'Q1 2026'!A1:B2"],
  ["Bob's", "'Bob''s'!A1:B2"],
  ["2026", "'2026'!A1:B2"]
])("sheet %p names its cells as %p", (sheet, range) => {
  expect(previewRange({ ...PREVIEW, sheet })).toBe(range)
})

test("a preview reads as tab-separated rows under the workbook and range it shows", () => {
  expect(previewText(STORED)).toBe(`${PATH} Q1!A1:B2\nItem\tCost\nRent monthly\t1200`)
  expect(previewText({ ...STORED, preview: undefined })).toBeNull()
})
