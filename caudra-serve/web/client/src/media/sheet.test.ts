import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { Refused, type Send } from "@/lib/api"
import type { FileSource, MediaSource, SheetMedia } from "./model"
import {
  cellKey,
  cellNumbers,
  columnName,
  CONVERT_ROUTE,
  convertWorkbook,
  copyPath,
  EXPECTED_HASH_FIELD,
  fileSheet,
  freeCopyPath,
  liveSheet,
  loadWorkbook,
  previewAxes,
  previewRange,
  previewText,
  rangeAt,
  SAVE_CONFLICTS,
  saveConflict,
  saveWorkbook,
  SHEET_DROPPED_HEADER,
  SHEET_HASH_HEADER,
  SHEET_NUMBERS_HEADER,
  SHEET_READ_ONLY_HEADER,
  SHEET_SAVE_REFUSED_HEADER,
  sheetUrl,
  writeFileBytes,
  type SheetTarget
} from "./sheet"

const HASH = "a".repeat(64)
const OTHER_HASH = "b".repeat(64)
const PATH = "/project/books/budget.xlsx"
const RELATIVE_PATH = "books/budget.xlsx"
const FIRST_COPY = "books/budget (copy).xlsx"
const SECOND_COPY = "books/budget (copy 2).xlsx"
const SESSION = "session-1"
const INSTANCE = "second"
const TREE = { id: "tree 1", root: "/project" }
const TARGET: SheetTarget = { tree: TREE, session: SESSION }
const FILE: FileSource = { type: "file", path: RELATIVE_PATH, worktreeId: TREE.id }
const FILE_SHEET = `/api/n/self/worktrees/tree%201/sheet?path=books%2Fbudget.xlsx`
const BYTES = [1, 2, 3]
const DROPPED = "charts, pivot tables"
/** Why a save of the workbook would be refused, and the same text form-encoded as the server sends it. */
const SAVE_REFUSAL = "the formula in 'Q+1'!A1 is 9359 characters as a save writes it"
const SAVE_REFUSAL_FORM = "the+formula+in+%27Q%2B1%27%21A1+is+9359+characters+as+a+save+writes+it"
/** Why a workbook is a read-only copy, and the same text form-encoded as the server sends it. */
const READ_ONLY = "formulas too deep: Q1!A1, the defined name Deep"
const READ_ONLY_FORM = "formulas+too+deep%3A+Q1%21A1%2C+the+defined+name+Deep"
const NOT_FOUND = "No such media"
const DENIED = "Not this session's media"
const PREVIEW = { sheet: "Q1", range: "A1:B2", rows: [["Item", "Cost"], ["Rent\nmonthly", "1200"]] }
const STORED: SheetMedia = { kind: "sheet", title: "budget.xlsx", source: { type: "media", sha256: HASH, bytes: 1 }, path: PATH, preview: PREVIEW }
const SHARED_RANGES = new URL("../../../../../caudra-workcell/testdata/annotation-ranges.json", import.meta.url)
const RANGES: { valid: string[] } = JSON.parse(readFileSync(SHARED_RANGES, "utf8"))

function workbook(hash: string): Response {
  return new Response(new Uint8Array(BYTES), { headers: { [SHEET_HASH_HEADER]: hash, [SHEET_DROPPED_HEADER]: DROPPED } })
}

/** A server that answers each request with the next of `answers`, and the paths it was asked for
 * with what each request sent. */
function server(...answers: (Response | Error)[]): { send: Send; paths: string[]; sent: (RequestInit | undefined)[] } {
  const paths: string[] = []
  const sent: (RequestInit | undefined)[] = []
  const send: Send = async (path, init) => {
    paths.push(path)
    sent.push(init)
    const answer = answers.shift()!
    if (answer instanceof Error) throw answer
    return answer
  }
  return { send, paths, sent }
}

describe("sheetUrl", () => {
  test("a stored version converts under its media path, in the session that shows it", () => {
    expect(sheetUrl(STORED.source, TARGET)).toBe(`/api/n/self/media/${HASH}/sheet?in_session=${SESSION}`)
  })

  test("a worktree file converts beside where it is read, keeping its query", () => {
    const source: MediaSource = { type: "file", path: "books/budget.xlsx", worktreeId: TREE.id, instance: INSTANCE }
    expect(sheetUrl(source, TARGET)).toBe(`/api/n/self/worktrees/tree%201/sheet?path=books%2Fbudget.xlsx&instance=${INSTANCE}`)
  })

  test("a workbook in a revision has no converted form", () => {
    expect(() => sheetUrl({ type: "revision", path: "budget.xlsx", worktreeId: TREE.id, target: "working", side: "new" }, TARGET)).toThrow()
  })
})

describe("convertWorkbook", () => {
  test("bytes the page holds post to the page's node and load as a workbook it serves", async () => {
    const { send, paths, sent } = server(new Response(new Uint8Array(BYTES), { headers: { [SHEET_HASH_HEADER]: HASH, [SHEET_READ_ONLY_HEADER]: READ_ONLY_FORM } }))
    const xlsx = new Uint8Array([9, 8, 7])
    const converted = await convertWorkbook(xlsx, send, new AbortController().signal)

    expect([paths, sent[0]?.method, sent[0]?.body]).toEqual([[`/api/n/self${CONVERT_ROUTE}`], "POST", xlsx])
    expect([[...converted.bytes], converted.hash, converted.readOnly]).toEqual([BYTES, HASH, READ_ONLY])
  })

  test("a conversion that asks for numbers splits every bit of each one from the encoding", async () => {
    const exact = 0.1 + 0.2
    const record = new DataView(new ArrayBuffer(20))
    record.setUint32(0, 1, true)
    record.setInt32(4, 2, true)
    record.setInt32(8, 3, true)
    record.setFloat64(12, exact, true)
    const { send, paths } = server(new Response(new Uint8Array([...BYTES, ...new Uint8Array(record.buffer)]), { headers: { [SHEET_HASH_HEADER]: HASH, [SHEET_NUMBERS_HEADER]: "1" } }))
    const converted = await convertWorkbook(new Uint8Array([9]), send, new AbortController().signal, true)

    expect([paths, [...converted.bytes], [...cellNumbers(converted.numbers)]]).toEqual([[`/api/n/self${CONVERT_ROUTE}?numbers=true`], BYTES, [[cellKey(1, 2, 3), exact]]])
  })
})

describe("loadWorkbook", () => {
  test("a stored version loads with its file's hash and what the engine left out", async () => {
    const { send, paths } = server(workbook(HASH))
    const loaded = await loadWorkbook(STORED, TARGET, send, new AbortController().signal)

    expect([...loaded.bytes]).toEqual(BYTES)
    expect(loaded.hash).toBe(HASH)
    expect(loaded.dropped).toBe(DROPPED)
    expect(loaded.saveRefused).toBe("")
    expect(paths).toEqual([sheetUrl(STORED.source, TARGET)])
  })

  test("a workbook whose save the server would refuse loads with why, decoded from the form the server sends", async () => {
    const { send } = server(new Response(new Uint8Array(BYTES), { headers: { [SHEET_HASH_HEADER]: HASH, [SHEET_SAVE_REFUSED_HEADER]: SAVE_REFUSAL_FORM } }))
    const loaded = await loadWorkbook(STORED, TARGET, send, new AbortController().signal)

    expect(loaded.saveRefused).toBe(SAVE_REFUSAL)
  })

  test("a read-only copy loads with why, decoded from the form the server sends", async () => {
    const { send } = server(new Response(new Uint8Array(BYTES), { headers: { [SHEET_HASH_HEADER]: HASH, [SHEET_READ_ONLY_HEADER]: READ_ONLY_FORM } }))
    const loaded = await loadWorkbook(STORED, TARGET, send, new AbortController().signal)

    expect([loaded.readOnly, loaded.saveRefused]).toEqual([READ_ONLY, ""])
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

describe("liveSheet", () => {
  test("a stored version shows its file as it is now when the file lies in the worktree", () => {
    expect(liveSheet(STORED, TREE)).toEqual({ file: FILE, path: PATH, hash: HASH })
  })

  test.each<[string, SheetMedia, typeof TREE | null]>([
    ["lies outside the worktree", { ...STORED, path: "/elsewhere/budget.xlsx" }, TREE],
    ["shares only the worktree's name", { ...STORED, path: "/project-old/budget.xlsx" }, TREE],
    ["names no path", { ...STORED, path: undefined }, TREE],
    ["has no worktree", STORED, null],
    ["is a file already", { ...STORED, source: FILE }, TREE],
  ])("a workbook that %s has no live file", (_name, item, tree) => {
    expect(liveSheet(item, tree)).toBeNull()
  })
})

describe("fileSheet", () => {
  test("a worktree file is live at its absolute path, as the page last read it", () => {
    expect(fileSheet({ ...STORED, source: FILE }, `${TREE.root}/`, OTHER_HASH)).toEqual({ file: FILE, path: PATH, hash: OTHER_HASH })
  })

  test("a stored version is no worktree file", () => {
    expect(fileSheet(STORED, TREE.root, HASH)).toBeNull()
  })
})

describe("saveWorkbook", () => {
  const saved = (hash: string, status: number) => Response.json({ hash }, { status, headers: { [SHEET_HASH_HEADER]: hash } })

  test("a save replaces the version it names, and answers the hash of what it wrote", async () => {
    const { send, paths, sent } = server(saved(OTHER_HASH, 200))
    const bytes = new Uint8Array(BYTES)

    expect(await saveWorkbook(FILE, TARGET, bytes, HASH, send)).toBe(OTHER_HASH)
    expect(paths).toEqual([`${FILE_SHEET}&${EXPECTED_HASH_FIELD}=${HASH}`])
    expect(sent[0]).toMatchObject({ method: "PUT", body: bytes })
  })

  test("a save that names no version makes a new file", async () => {
    const { send, paths } = server(saved(HASH, 201))

    expect(await saveWorkbook({ ...FILE, path: FIRST_COPY }, TARGET, new Uint8Array(BYTES), null, send)).toBe(HASH)
    expect(paths).toEqual(["/api/n/self/worktrees/tree%201/sheet?path=books%2Fbudget+%28copy%29.xlsx"])
  })

  test.each([...SAVE_CONFLICTS].map((status) => [status]))("a save refused with %p conflicts with the file", (status) => {
    expect(saveConflict(new Refused(DENIED, status))).toBe(true)
  })

  test.each<[string, Error]>([
    ["a server error", new Refused(DENIED, 500)],
    ["a missing file", new Refused(NOT_FOUND, 404)],
    ["a lost connection", new Error(DENIED)],
  ])("%s is no conflict", (_name, error) => {
    expect(saveConflict(error)).toBe(false)
  })
})

describe("a copy's name", () => {
  test.each<[string, string[], string]>([
    [RELATIVE_PATH, [], FIRST_COPY],
    [RELATIVE_PATH, [RELATIVE_PATH, FIRST_COPY], SECOND_COPY],
    ["budget.xlsx", ["budget (copy).xlsx", "budget (copy 2).xlsx"], "budget (copy 3).xlsx"],
    ["v1.2/budget", [], "v1.2/budget (copy)"],
    ["books/.xlsx", [], "books/.xlsx (copy)"],
  ])("a copy of %p beside %p is %p", (path, taken, copy) => {
    expect(copyPath(path, new Set(taken))).toBe(copy)
  })

  test("a copy takes a name its folder lacks", async () => {
    const listing = { entries: [RELATIVE_PATH, FIRST_COPY].map((path) => ({ path, kind: "file", symlink: false, bytes: 1, ignored: false })), truncated: false }
    const { send, paths } = server(Response.json(listing))

    expect(await freeCopyPath(FILE, TARGET, send)).toBe(SECOND_COPY)
    expect(paths).toEqual(["/api/n/self/worktrees/tree%201/tree?path=books"])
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

test("bytes written as they are replace the version they name, and answer the hash of what was written", async () => {
  const { send, paths, sent } = server(Response.json({ hash: OTHER_HASH }))
  const bytes = new Uint8Array(BYTES)

  expect(await writeFileBytes(FILE, TARGET, bytes, HASH, send)).toEqual({ hash: OTHER_HASH })
  expect(paths).toEqual([`/api/n/self/worktrees/tree%201/write-bytes?path=books%2Fbudget.xlsx&${EXPECTED_HASH_FIELD}=${HASH}`])
  expect(sent[0]).toMatchObject({ method: "PUT", body: bytes })
})

test("bytes written without a version to replace go to a new file", async () => {
  const { send, paths } = server(Response.json({ hash: OTHER_HASH }))

  expect(await writeFileBytes(FILE, TARGET, new Uint8Array(BYTES), null, send)).toEqual({ hash: OTHER_HASH })
  expect(paths).toEqual(["/api/n/self/worktrees/tree%201/write-bytes?path=books%2Fbudget.xlsx"])
})

test.each<[string, ReturnType<typeof rangeAt>]>([
  ["Q1!B2:D9", { sheet: "Q1", rect: { top: 2, left: 2, bottom: 9, right: 4 } }],
  ["'Bob''s'!$C$3", { sheet: "Bob's", rect: { top: 3, left: 3, bottom: 3, right: 3 } }],
  ["D9:B2", { sheet: null, rect: { top: 2, left: 2, bottom: 9, right: 4 } }],
  ["Q1!", null],
  ["Q1!B2:", null],
  ["budget", null],
])("the range %p names %p", (range, named) => {
  expect(rangeAt(range)).toEqual(named)
})

test.each(RANGES.valid)("the range %p a note may hold names cells a view can select", (range) => {
  expect(rangeAt(range)).not.toBeNull()
})
