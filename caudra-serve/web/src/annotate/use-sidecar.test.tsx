import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { toastsFromNow } from "#web/test/toasts"

import { MAX_MARKS, type Mark } from "@/annotate/marks"
import { MARKS_FULL, NOTES_FULL } from "@/annotate/playback"
import { MAX_NOTE_CHARS, SIDECAR_FORMAT, SIDECAR_VERSION, parseSidecar, type Note, type Sidecar } from "@/annotate/sidecar"
import { WorkbenchError } from "@/workbench/client"
import type { HostedWorkbench } from "#web/workbench/editors"
import type { Workbench } from "#web/workbench/use-workbench"
import { NEWER_NOTES_UNCHANGED, UNREADABLE_CHANGE, useSidecar } from "./use-sidecar"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PATH = "shots/photo.png"
const READ_HASH = "a".repeat(64)
const SAVED_HASH = "b".repeat(64)
const CHANGED_HASH = "c".repeat(64)
const STALE = 412
const NOTE_TEXT = "button misaligned"
const EDITED_TEXT = "button sits 4 px low"
const WORKBENCH = { batch: { sequence: 0, moved: 0, paths: new Set<string>(), git: false, all: false }, includeIgnored: false } as unknown as Workbench
const READ: Sidecar = { format: SIDECAR_FORMAT, version: SIDECAR_VERSION, source: { name: "photo.png", sha256: READ_HASH, media: "image", width: 640, height: 480 }, notes: [] }
const NOTE: Note = { id: "n1", text: NOTE_TEXT, created: "2026-11-24T10:00:00.000Z", target: { type: "image", box: { x: 10, y: 20, width: 300, height: 80 } }, marks: [] }
const SAVED: Sidecar = { ...READ, notes: [NOTE] }
const NEWER: Sidecar = { ...SAVED, version: SIDECAR_VERSION + 1 }
const BOX: Mark = { kind: "rect", color: "red", size: "medium", x: 10, y: 20, width: 300, height: 80 }
const TOO_LONG = "x".repeat(MAX_NOTE_CHARS + 1)
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

/** The notes file holds `notes`, and each write answers the next of `answers`: a hash it took, or
 * an error it threw. */
async function probe(answers: (string | Error)[], notes = READ) {
  const client = {
    read: mock(async () => ({ status: 200, hash: READ_HASH, etag: "", binary: false, contentType: "application/json", contentRange: null, bytes: new TextEncoder().encode(JSON.stringify(notes)).buffer })),
    write: mock(async (_path: string, _contents: string, _hash: string, _ignored: boolean) => {
      const answer = answers[client.write.mock.calls.length - 1]!
      if (answer instanceof Error) throw answer
      return { hash: answer }
    }),
    createFile: mock(async (_path: string, _contents: string) => ({ hash: SAVED_HASH })),
  }
  const hook: { current?: ReturnType<typeof useSidecar> } = {}
  function Probe() {
    hook.current = useSidecar(client as unknown as HostedWorkbench["client"], WORKBENCH, PATH, "image")
    return null
  }
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<Probe />))
  return { client, sidecar: () => hook.current! }
}

const edited = (kept: Sidecar): Sidecar => ({ ...kept, notes: kept.notes.map((note) => ({ ...note, text: EDITED_TEXT })) })
/** `count` notes like `NOTE`, each carrying `marks` copies of `BOX`. */
const numbered = (count: number, marks = 0): Note[] => Array.from({ length: count }, (_, index) => ({ ...NOTE, id: `n${index + 1}`, marks: Array(marks).fill(BOX) }))
const writtenHashes = (client: Awaited<ReturnType<typeof probe>>["client"]) => client.write.mock.calls.map(([, , hash]) => hash)

test("a change made while a save is in flight edits the saved notes over the hash the save left", async () => {
  const { client, sidecar } = await probe([SAVED_HASH, CHANGED_HASH])
  const { notes, save, change } = sidecar()

  let took: boolean | undefined
  await act(async () => {
    const saved = save(notes, SAVED)
    const changed = change(edited)
    await saved
    took = await changed
  })

  expect(took).toBe(true)
  expect(writtenHashes(client)).toEqual([READ_HASH, SAVED_HASH])
  expect(parseSidecar(client.write.mock.calls[1]![1])?.sidecar).toEqual(edited(SAVED))
  expect(sidecar().notes).toEqual({ kind: "read", hash: CHANGED_HASH, sidecar: edited(SAVED), readOnly: false })
})

test("a refused save throws and the changes after it still write", async () => {
  const refusal = new WorkbenchError(STALE, "stale")
  const { client, sidecar } = await probe([refusal, CHANGED_HASH])
  const { notes, save, change } = sidecar()

  let thrown: unknown
  let took: boolean | undefined
  await act(async () => {
    const saved = save(notes, SAVED).catch((error: unknown) => (thrown = error))
    took = await change(edited)
    await saved
  })

  expect(thrown).toBe(refusal)
  expect(took).toBe(true)
  expect(writtenHashes(client)).toEqual([READ_HASH, READ_HASH])
  expect(sidecar().notes).toEqual({ kind: "read", hash: CHANGED_HASH, sidecar: edited(READ), readOnly: false })
})

test.each<[string, Sidecar, string]>([
  ["more notes than a file takes", { ...READ, notes: numbered(MAX_MARKS + 1) }, NOTES_FULL],
  ["more marks than the notes on a file take in all", { ...READ, notes: numbered(2, MAX_MARKS / 2 + 1) }, MARKS_FULL],
  ["a note longer than a note takes", { ...READ, notes: [{ ...NOTE, text: TOO_LONG }] }, UNREADABLE_CHANGE],
])("a save of %s, which would leave the notes unreadable, is refused with why, and writes nothing", async (_case, next, refusal) => {
  const { client, sidecar } = await probe([SAVED_HASH])
  const { notes, save } = sidecar()

  let thrown: unknown
  await act(async () => {
    await save(notes, next).catch((error: unknown) => (thrown = error))
  })

  expect(thrown).toEqual(new Error(refusal))
  expect(client.write).not.toHaveBeenCalled()
  expect(sidecar().notes).toEqual({ kind: "read", hash: READ_HASH, sidecar: READ, readOnly: false })
})

test("a change that would leave the notes unreadable is refused with why, and writes nothing", async () => {
  const { client, sidecar } = await probe([SAVED_HASH])
  const shown = toastsFromNow()

  let took: boolean | undefined
  await act(async () => {
    took = await sidecar().change((kept) => ({ ...kept, notes: [{ ...NOTE, text: TOO_LONG }] }))
  })

  expect(took).toBe(false)
  expect(client.write).not.toHaveBeenCalled()
  expect(shown()).toMatchObject([{ type: "error", title: UNREADABLE_CHANGE }])
})

test("a change to notes a newer Caudra wrote is refused with why, and writes nothing", async () => {
  const { client, sidecar } = await probe([SAVED_HASH], NEWER)
  const shown = toastsFromNow()

  let took: boolean | undefined
  await act(async () => {
    took = await sidecar().change(edited)
  })

  expect(took).toBe(false)
  expect(client.write).not.toHaveBeenCalled()
  expect(shown()).toMatchObject([{ type: "error", title: NEWER_NOTES_UNCHANGED }])
})

test("a save over notes a newer Caudra wrote is refused with why, and writes nothing", async () => {
  const { client, sidecar } = await probe([SAVED_HASH], NEWER)
  const { notes, save } = sidecar()

  let thrown: unknown
  await act(async () => {
    await save(notes, edited(NEWER)).catch((error: unknown) => (thrown = error))
  })

  expect(thrown).toEqual(new Error(NEWER_NOTES_UNCHANGED))
  expect(client.write).not.toHaveBeenCalled()
})
