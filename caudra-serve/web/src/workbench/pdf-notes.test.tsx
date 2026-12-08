import { afterEach, beforeEach, expect, mock, spyOn, test } from "bun:test"
import { act, useEffect, type ComponentProps } from "react"
import { toast } from "sonner"
import { toastsFromNow } from "#web/test/toasts"

import { PDF_FEATURE } from "@/acp/composer"
import { MAX_MARKS, type Mark } from "@/annotate/marks"
import { PDF_CHANGED, SHOW_NOTE, UNREADABLE_PDF_NOTES, pageName, type PageView } from "@/annotate/pdf"
import { MARKS_FULL } from "@/annotate/playback"
import { SIDECAR_FORMAT, SIDECAR_VERSION, describeSidecar, parseSidecar, sidecarPath, type Note, type Original, type Sidecar } from "@/annotate/sidecar"
import { MAX_PDF_BYTES, WITH_MARKS } from "@/composer/draft"
import { toBase64 } from "@/lib/base64"
import type { PdfMedia } from "@/media/model"
import { WorkbenchError } from "@/workbench/client"
import { goNoteLabel, noteLabel } from "#web/annotate/notes-list"
import type PdfViewer from "#web/media/pdf-viewer"
import { dragOnEditor, editorOpen } from "#web/test/annotate"
import type { HostedWorkbench } from "./editors"
import { ANNOTATE, NEWER_NOTES, SAVE_NOTES, notesName } from "./image-notes"
import { ADD_TO_TARGET, listTarget, targetFile } from "#web/test/send-target"
import PdfNotes from "./pdf-notes"
import { mountInApp, unmountAll } from "./source-control/testing"
import type { Workbench } from "./use-workbench"

const PATH = "docs/spec.pdf"
const NAME = "spec.pdf"
const NOTES_PATH = sidecarPath(PATH)
const PROBED = "v1"
const STREAMED = "v2"
const REWRITTEN = "v3"
const HASHES: Record<string, string> = { [PROBED]: "a".repeat(64), [STREAMED]: "e".repeat(64), [REWRITTEN]: "f".repeat(64) }
const OTHER_HASH = "b".repeat(64)
const NOTES_HASH = "c".repeat(64)
const WRITTEN_HASH = "d".repeat(64)
const SESSION = "s1"
const PAGES = 3
const PDF_BYTES = new Uint8Array([0x25, 0x50, 0x44, 0x46])
const LARGE_BYTES = MAX_PDF_BYTES + 1
const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47])
const BITMAP = { width: 200, height: 400 }
/** A page 100 units wide and 200 tall drawn at twice its size, as the editor draws it. */
const VIEW: PageView = { viewBox: [0, 0, 100, 200], transform: [2, 0, 0, -2, 0, 400], ...BITMAP }
const ITEM: PdfMedia = { kind: "pdf", title: NAME, source: { type: "file", path: PATH, worktreeId: "w1" }, pages: 0 }
const BOX = { kind: "rect", color: "red", size: "medium", x: 10, y: 20, width: 30, height: 40 } satisfies Mark
const SECOND_BOX = { kind: "rect", color: "blue", size: "medium", x: 50, y: 60, width: 20, height: 10 } satisfies Mark
/** `BOX` as the view draws it. */
const SHOWN_BOX = [20, 40, 60, 80]
const NOTE_TEXT = "the total is wrong"
const EDITED_TEXT = "the total leaves out March"
const CREATED = "2026-11-24T10:00:00.000Z"
const ON_FIRST: Note = { id: "n1", text: NOTE_TEXT, created: CREATED, target: { type: "pdf", page: 1, box: { x: 10, y: 20, width: 30, height: 40 } }, marks: [BOX] }
const ON_SECOND: Note = { id: "n2", created: CREATED, target: { type: "pdf", page: 2, box: { x: 50, y: 60, width: 20, height: 10 } }, marks: [SECOND_BOX] }
const BATCH = { sequence: 0, moved: 0, paths: new Set<string>(), git: false, all: false }
const CHANGED = 412
const MISSING = 404
const SETTLE_ROUNDS = 50

type Shown = { version: string; bytes: number }

/** What the viewer was last handed. */
let viewer: ComponentProps<typeof PdfViewer> | null = null
let strokes: unknown[][] = []
let restore: (() => void)[] = []

/** The viewer as far as the notes reach it: it loads a PDF of `PAGES` pages at the version its
 * item names, and draws each page as `VIEW` says. */
function FakeViewer(props: ComponentProps<typeof PdfViewer>) {
  viewer = props
  const { item, onLoad, actions } = props
  const version = item.source?.type === "file" ? item.source.version : undefined
  useEffect(() => {
    const draw = async () => {
      const canvas = document.createElement("canvas")
      canvas.width = VIEW.width
      canvas.height = VIEW.height
      return { canvas, view: VIEW }
    }
    onLoad?.({ pages: PAGES, draw })
    return () => onLoad?.(null)
  }, [version])
  return <div>{actions}</div>
}
/** Bun keeps one mock of a module across test files and cannot add exports to it, so every mock of
 * the viewer names the same exports. */
void mock.module("#web/media/pdf-viewer", () => ({ default: FakeViewer, PdfPage: () => null }))

beforeEach(() => {
  viewer = null
  strokes = []
  const noop = () => {}
  const strokeRect = (...args: unknown[]) => void strokes.push(args)
  const context = spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation((() =>
    new Proxy({ measureText: () => ({ width: 10 }), strokeRect }, { get: (target, key) => Reflect.get(target, key) ?? noop })) as unknown as HTMLCanvasElement["getContext"])
  const encode = spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((done: BlobCallback, type?: string) => done(new Blob([PNG], { type })))
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, "createImageBitmap")
  Object.defineProperty(globalThis, "createImageBitmap", { configurable: true, writable: true, value: async () => ({ ...BITMAP, close: noop }) })
  restore = [
    () => context.mockRestore(),
    () => encode.mockRestore(),
    () => descriptor ? Object.defineProperty(globalThis, "createImageBitmap", descriptor) : Reflect.deleteProperty(globalThis, "createImageBitmap"),
  ]
})

afterEach(() => {
  unmountAll()
  toast.dismiss()
  for (const undo of restore.splice(0)) undo()
})

function sidecar(extra: Partial<Sidecar> = {}): Sidecar {
  return {
    format: SIDECAR_FORMAT,
    version: SIDECAR_VERSION,
    source: { name: NAME, sha256: HASHES[PROBED]!, media: "pdf", pages: PAGES },
    notes: [ON_FIRST, ON_SECOND],
    ...extra,
  }
}

/** A worktree whose PDF a probe finds at `PROBED`, `bytes` long, with `notes` beside it as the text
 * of its notes file, or none. */
function fakeClient(notes: string | null, bytes: number) {
  return {
    read: mock(async (_path: string) => {
      if (notes === null) throw new WorkbenchError(MISSING, "missing")
      return { status: 200, hash: NOTES_HASH, etag: "", binary: false, contentType: "application/json", contentRange: null, bytes: new TextEncoder().encode(notes).buffer }
    }),
    write: mock(async (_path: string, _contents: string, _hash: string, _ignored: boolean) => ({ hash: WRITTEN_HASH })),
    createFile: mock(async (_path: string, _contents: string) => ({ hash: WRITTEN_HASH })),
    probe: mock(async (_path: string, _ignored: boolean) => ({ contentType: "application/pdf", bytes, version: PROBED })),
    hash: mock(async (_path: string, version: string, _ignored: boolean) => ({ version, bytes, sha256: HASHES[version]! })),
    previewUrl: (path: string, version: string) => `preview?path=${path}&v=${version}`,
    send: mock(async (_url: string) => new Response(PDF_BYTES)),
  }
}

async function mount(notes: string | null, { stream, changed, session = false, pdf = true, bytes = PDF_BYTES.length }: { stream?: Shown; changed?: () => void; session?: boolean; pdf?: boolean; bytes?: number } = {}) {
  const client = fakeClient(notes, bytes)
  const workbench = { batch: BATCH } as unknown as Workbench
  const mounted = await mountInApp(
    <PdfNotes item={ITEM} path={PATH} client={client as unknown as HostedWorkbench["client"]} workbench={workbench} stream={stream} changed={changed} source={targetFile(PATH)} />,
    (store) => {
      store.setState({ serverFeatures: pdf ? [PDF_FEATURE] : [] })
      if (session) listTarget(store, SESSION)
    }
  )
  await settle()
  return { client, ...mounted }
}

const settle = () => act(() => new Promise(resolve => setTimeout(resolve, 0)))
const button = (label: string) => [...document.querySelectorAll("button")].find(element => element.textContent === label || element.getAttribute("aria-label") === label)
async function until(done: () => boolean) {
  for (let round = 0; round < SETTLE_ROUNDS && !done(); round++) await settle()
}
async function click(label: string) {
  await until(() => !!button(label) && !button(label)!.disabled)
  await act(async () => button(label)!.click())
  await settle()
}
const status = () => document.querySelector('[role="status"]')?.textContent ?? null
const attached = async (store: Awaited<ReturnType<typeof mount>>["store"]) => {
  await until(() => !!store.getState().drafts[SESSION]?.attachments.length)
  return store.getState().drafts[SESSION]?.attachments ?? []
}

test("the notes draw over every page they are on, and Show goes to a note's page", async () => {
  await mount(JSON.stringify(sidecar()))
  expect(viewer?.page).toBe(1)
  expect(viewer?.marks?.get(1)).toMatchObject({ list: [BOX] })
  expect(viewer?.marks?.get(2)).toMatchObject({ list: [SECOND_BOX] })

  await click(goNoteLabel(SHOW_NOTE, 2))
  expect(viewer?.page).toBe(2)
  expect(viewer?.marks?.get(1)).toMatchObject({ list: [BOX] })
})

test.each<[string, Shown | undefined, string]>([
  ["a probe found", undefined, PROBED],
  ["the tab streams", { version: STREAMED, bytes: LARGE_BYTES }, STREAMED],
])("the first notes on a PDF record the hash of the version %s, which the viewer shows", async (_case, stream, version) => {
  const { client } = await mount(null, { stream })
  await click(ANNOTATE)
  await click(SAVE_NOTES)

  expect(viewer?.item.source).toMatchObject({ type: "file", path: PATH, version })
  expect(client.probe).toHaveBeenCalledTimes(stream ? 0 : 1)
  expect(client.hash.mock.calls as unknown[][]).toEqual([[PATH, version]])
  const [path, contents] = client.createFile.mock.calls[0]!
  expect(path).toBe(NOTES_PATH)
  expect(parseSidecar(contents)?.sidecar).toEqual(sidecar({ source: { name: NAME, sha256: HASHES[version]!, media: "pdf", pages: PAGES }, notes: [] }))
})

test("the editor on a page takes as many marks as the notes on the other pages leave the file, and says so at the next", async () => {
  const crowded: Note = { ...ON_SECOND, marks: Array.from({ length: MAX_MARKS - 1 }, () => SECOND_BOX) }
  const { client } = await mount(JSON.stringify(sidecar({ notes: [crowded] })))
  await click(ANNOTATE)
  await until(editorOpen)
  await settle()
  const shown = toastsFromNow()
  dragOnEditor([10, 10], [30, 30])
  dragOnEditor([40, 40], [60, 60])
  expect(shown()).toMatchObject([{ type: "error", title: MARKS_FULL }])

  await click(SAVE_NOTES)
  expect(parseSidecar(client.write.mock.calls[0]![1])?.sidecar.notes.map((note) => [note.target.type === "pdf" && note.target.page, note.marks.length])).toEqual([
    [2, MAX_MARKS - 1],
    [1, 1],
  ])
})

test("Annotate while a note's text saves opens on the notes that save leaves, so saving the marks keeps the text and writes over its hash", async () => {
  const { client } = await mount(JSON.stringify(sidecar()))
  let release = () => {}
  client.write.mockImplementationOnce(() => new Promise((resolve) => (release = () => resolve({ hash: WRITTEN_HASH }))))
  const field = document.querySelector<HTMLTextAreaElement>(`textarea[aria-label="${noteLabel(1)}"]`)!
  await act(async () => {
    field.focus()
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field, EDITED_TEXT)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => field.blur())
  await click(ANNOTATE)
  await act(async () => release())
  await click(SAVE_NOTES)

  expect(client.write.mock.calls.map(([, , hash]) => hash)).toEqual([NOTES_HASH, WRITTEN_HASH])
  expect(parseSidecar(client.write.mock.calls[1]![1])?.sidecar.notes[0]?.text).toBe(EDITED_TEXT)
})

test("saving the notes on one page keeps those on the others", async () => {
  const { client } = await mount(JSON.stringify(sidecar()))
  await click(goNoteLabel(SHOW_NOTE, 2))
  await click(ANNOTATE)
  await click(SAVE_NOTES)

  const [path, contents, hash] = client.write.mock.calls[0]!
  expect([path, hash]).toEqual([NOTES_PATH, NOTES_HASH])
  expect(parseSidecar(contents)?.sidecar).toEqual(sidecar())
})

test.each([
  ["the PDF changed after the notes", JSON.stringify(sidecar({ source: { name: NAME, sha256: OTHER_HASH, media: "pdf", pages: PAGES } })), PDF_CHANGED, false],
  ["a newer Caudra wrote the notes", JSON.stringify(sidecar({ version: SIDECAR_VERSION + 1 })), NEWER_NOTES, true],
  ["the notes file is not one Caudra reads", "{\"format\": \"other\"}", UNREADABLE_PDF_NOTES, true],
  ["the notes are on another kind of file", JSON.stringify(sidecar({ source: { name: NAME, sha256: HASHES[PROBED]!, media: "image", width: 1, height: 1 }, notes: [] })), UNREADABLE_PDF_NOTES, true],
])("when %s, the tab says so", async (_case, notes, message, locked) => {
  await mount(notes)
  await until(() => status() !== null)
  expect(status()).toBe(message)
  expect(button(ANNOTATE)?.disabled).toBe(locked)
})

test.each<[string, string, Original, unknown[][], string]>([
  ["made on the version shown", HASHES[PROBED]!, "matches", [SHOWN_BOX], `${pageName(NAME, 1)}${WITH_MARKS}`],
  ["made before the PDF changed", OTHER_HASH, "changed", [], pageName(NAME, 1)],
])("attaching notes %s adds the PDF, the page shown, and the notes in words", async (_case, sha256, original, drawn, shot) => {
  const notes = sidecar({ source: { name: NAME, sha256, media: "pdf", pages: PAGES } })
  const { client, store } = await mount(JSON.stringify(notes), { session: true })
  strokes = []
  await click(ADD_TO_TARGET)

  const attachments = await attached(store)
  expect(attachments.map(item => [item.kind, item.name])).toEqual([["resource", NAME], ["image", shot], ["text", notesName(NAME)]])
  const [pdf, page, words] = attachments
  expect(client.send.mock.calls).toEqual([[client.previewUrl(PATH, PROBED)]])
  expect(pdf?.kind === "resource" && pdf.block.type === "resource" && "blob" in pdf.block.resource && pdf.block.resource.blob).toBe(toBase64(PDF_BYTES))
  expect(page?.kind === "image" && [page.mimeType, page.data]).toEqual(["image/png", toBase64(PNG)])
  expect(strokes).toEqual(drawn)
  expect(words?.kind === "text" && words.text).toBe(describeSidecar(notes, original))
})

test.each([
  ["too large for a message", { bytes: LARGE_BYTES }],
  ["for a session that takes no PDFs", { pdf: false }],
])("a PDF %s stays out of what attaching adds", async (_case, options) => {
  const { client, store } = await mount(JSON.stringify(sidecar()), { session: true, ...options })
  await click(ADD_TO_TARGET)

  expect((await attached(store)).map(item => item.name)).toEqual([`${pageName(NAME, 1)}${WITH_MARKS}`, notesName(NAME)])
  expect(client.send).not.toHaveBeenCalled()
})

test("a streamed PDF whose file left the version shown tells the tab", async () => {
  const changed = mock(() => {})
  const client = fakeClient(JSON.stringify(sidecar()), LARGE_BYTES)
  client.hash.mockImplementation(async () => { throw new WorkbenchError(CHANGED, "changed") })
  const workbench = { batch: BATCH } as unknown as Workbench
  await mountInApp(<PdfNotes item={ITEM} path={PATH} client={client as unknown as HostedWorkbench["client"]} workbench={workbench} stream={{ version: STREAMED, bytes: LARGE_BYTES }} changed={changed} source={targetFile(PATH)} />)
  await until(() => changed.mock.calls.length > 0)

  expect(changed).toHaveBeenCalledTimes(1)
  expect(client.probe).not.toHaveBeenCalled()
})

test("a PDF that left the version a probe found is probed again and shown at the new one", async () => {
  const client = fakeClient(JSON.stringify(sidecar()), PDF_BYTES.length)
  client.probe.mockImplementationOnce(async () => ({ contentType: "application/pdf", bytes: PDF_BYTES.length, version: PROBED }))
  client.probe.mockImplementation(async () => ({ contentType: "application/pdf", bytes: PDF_BYTES.length, version: REWRITTEN }))
  client.hash.mockImplementation(async (_path, version) => {
    if (version === PROBED) throw new WorkbenchError(CHANGED, "changed")
    return { version, bytes: PDF_BYTES.length, sha256: HASHES[version]! }
  })
  const workbench = { batch: BATCH } as unknown as Workbench
  await mountInApp(<PdfNotes item={ITEM} path={PATH} client={client as unknown as HostedWorkbench["client"]} workbench={workbench} source={targetFile(PATH)} />)
  await until(() => status() === PDF_CHANGED)

  expect(client.probe).toHaveBeenCalledTimes(2)
  expect(viewer?.item.source).toMatchObject({ version: REWRITTEN })
  expect(status()).toBe(PDF_CHANGED)
})
