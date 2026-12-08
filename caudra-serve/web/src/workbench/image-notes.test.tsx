import { afterEach, beforeEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { toast } from "sonner"
import { toastsFromNow } from "#web/test/toasts"

import type { Mark } from "@/annotate/marks"
import { SIDECAR_FORMAT, SIDECAR_VERSION, describeSidecar, parseSidecar, sidecarPath, type Note, type Original, type Sidecar } from "@/annotate/sidecar"
import { UNSUPPORTED_IMAGE, WITH_MARKS } from "@/composer/draft"
import { toBase64 } from "@/lib/base64"
import { WorkbenchError } from "@/workbench/client"
import type { ImageMedia } from "@/media/model"
import * as editor from "#web/annotate/editor"
import "#web/media/image-viewer"
import { NOTES, NO_NOTES, deleteNoteLabel, noteLabel } from "#web/annotate/notes-list"
import { MARKS_FAILED } from "#web/annotate/render"
import { NOTES_NOT_SAVED } from "#web/annotate/use-sidecar"
import type { HostedWorkbench } from "./editors"
import ImageNotes, { ANNOTATE, NEWER_NOTES, NOTES_CHANGED, ORIGINAL_CHANGED, SAVE_NOTES, UNREADABLE_NOTES, notAttached, notesName } from "./image-notes"
import { mountInApp, unmountAll } from "./source-control/testing"
import { addToLabel, PICKER_TITLE } from "#web/sessions/send-to-session"
import { ADD_TO_TARGET, listTarget, targetFile } from "#web/test/send-target"
import type { Workbench } from "./use-workbench"

const PATH = "shots/photo.png"
const NOTES_PATH = sidecarPath(PATH)
const IMAGE_HASH = "a".repeat(64)
const OTHER_HASH = "b".repeat(64)
const NOTES_HASH = "c".repeat(64)
const WRITTEN_HASH = "d".repeat(64)
const SESSION = "s1"
const BITMAP = { width: 640, height: 480 }
const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47])
const MARKED_PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a])
const PNG_TYPE = "image/png"
/** A kind of image the tab shows and the chat does not take. */
const AVIF_TYPE = "image/avif"
const ITEM: ImageMedia = { kind: "image", title: "photo.png", source: { type: "base64", data: "iVBORw0KGgo=", media_type: "image/png" } }
const BOX = { kind: "rect", color: "red", size: "medium", x: 10, y: 20, width: 300, height: 80 } satisfies Mark
const SECOND_BOX = { kind: "rect", color: "blue", size: "medium", x: 400, y: 300, width: 100, height: 50 } satisfies Mark
const SECOND_NOTE: Note = { id: "n2", created: "2026-11-24T10:05:00.000Z", target: { type: "image", box: { x: 400, y: 300, width: 100, height: 50 } }, marks: [SECOND_BOX] }
const UNMARKED_NOTE: Note = { id: "n3", text: "too dark overall", created: "2026-11-24T10:06:00.000Z", target: { type: "image", box: { x: 0, y: 0, width: 640, height: 480 } }, marks: [] }
const NOTE_TEXT = "button misaligned"
const EDITED_TEXT = "button sits 4 px low"
const BATCH = { sequence: 0, moved: 0, paths: new Set<string>(), git: false, all: false }
const STALE = 412
const MISSING = 404
const SETTLE_ROUNDS = 50

let strokes: unknown[][] = []
/** The strokes drawn faintly, as the marks of a note other than the one in hand. */
let faint: unknown[][] = []
let restore: (() => void)[] = []

beforeEach(() => {
  strokes = []
  faint = []
  const noop = () => {}
  const strokeRect = function (this: { globalAlpha: number }, ...args: unknown[]) {
    strokes.push(args)
    if (this.globalAlpha < 1) faint.push(args)
  }
  const context = spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation((() =>
    new Proxy({ measureText: () => ({ width: 10 }), strokeRect }, { get: (target, key) => Reflect.get(target, key) ?? noop })) as unknown as HTMLCanvasElement["getContext"])
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, "createImageBitmap")
  Object.defineProperty(globalThis, "createImageBitmap", { configurable: true, writable: true, value: async () => ({ ...BITMAP, close: noop }) })
  // These tests save the editor's marks; the editor's own suite exercises drawing them.
  const dialog = spyOn(editor, "default").mockImplementation(({ initial, onConfirm, confirmLabel }) => (
    <button className="annotate-dialog" onClick={() => onConfirm(initial)}>{confirmLabel}</button>
  ))
  restore = [
    () => dialog.mockRestore(),
    () => context.mockRestore(),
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
    source: { name: "photo.png", sha256: IMAGE_HASH, media: "image", ...BITMAP },
    notes: [{ id: "n1", text: NOTE_TEXT, created: "2026-11-24T10:00:00.000Z", target: { type: "image", box: { x: 10, y: 20, width: 300, height: 80 } }, marks: [BOX] }],
    ...extra,
  }
}

/** A worktree whose image is `PATH` with hash `image` and media type `type`, with `notes` beside it
 * as the text of its notes file, or none. */
function fakeClient(notes: string | null, image: string, type: string) {
  const bytes = (text: string) => new TextEncoder().encode(text).buffer
  return {
    read: mock(async (path: string) => {
      if (path === PATH) return { status: 200, hash: image, etag: "", binary: true, contentType: type, contentRange: null, bytes: PNG.slice().buffer }
      if (notes === null) throw new WorkbenchError(MISSING, "missing")
      return { status: 200, hash: NOTES_HASH, etag: "", binary: false, contentType: "application/json", contentRange: null, bytes: bytes(notes) }
    }),
    write: mock(async (_path: string, _contents: string, _hash: string, _ignored: boolean) => ({ hash: WRITTEN_HASH })),
    createFile: mock(async (_path: string, _contents: string) => ({ hash: WRITTEN_HASH })),
  }
}

/** `hash` is the image's hash as the tab was given it, and `image` its hash as a read finds it. */
async function mount(notes: string | null, { hash = IMAGE_HASH, image = IMAGE_HASH, session = false, type = PNG_TYPE } = {}) {
  const client = fakeClient(notes, image, type)
  const workbench = { batch: BATCH } as unknown as Workbench
  const mounted = await mountInApp(<ImageNotes item={ITEM} path={PATH} hash={hash} client={client as unknown as HostedWorkbench["client"]} workbench={workbench} source={targetFile(PATH)} />, store => { if (session) listTarget(store, SESSION) })
  await until(() => !!button(ANNOTATE))
  return { client, ...mounted }
}

const settle = () => act(() => new Promise(resolve => setTimeout(resolve, 0)))
const button = (label: string) => [...document.querySelectorAll("button")].find(element => element.textContent === label)!
async function until(done: () => boolean) {
  for (let round = 0; round < SETTLE_ROUNDS && !done(); round++) await settle()
  expect(done()).toBe(true)
}
async function click(label: string) {
  await until(() => button(label)?.disabled === false)
  await act(async () => button(label).click())
}
const status = () => document.querySelector('[role="status"]')?.textContent ?? null
const field = (number: number) => document.querySelector<HTMLTextAreaElement>(`textarea[aria-label="${noteLabel(number)}"]`)!
const deleteButton = (number: number) => document.querySelector<HTMLButtonElement>(`button[aria-label="${deleteNoteLabel(number)}"]`)
const rect = ({ x, y, width, height }: typeof BOX | typeof SECOND_BOX) => [x, y, width, height]
const notesReads = (client: ReturnType<typeof fakeClient>) => client.read.mock.calls.filter(([path]) => path === NOTES_PATH).length
async function type(number: number, text: string) {
  await act(async () => {
    field(number).focus()
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field(number), text)
    field(number).dispatchEvent(new Event("input", { bubbles: true }))
  })
}
async function leave(number: number) {
  await act(async () => field(number).blur())
}

test("the saved notes draw over the image", async () => {
  await mount(JSON.stringify(sidecar()))
  await until(() => strokes.length > 0)
  expect(strokes).toContainEqual([BOX.x, BOX.y, (BOX as Extract<Mark, { kind: "rect" }>).width, 80])
  expect(status()).toBeNull()
})

test.each([
  ["the image changed after the notes", JSON.stringify(sidecar()), OTHER_HASH, ORIGINAL_CHANGED, false],
  ["a newer Caudra wrote the notes", JSON.stringify(sidecar({ version: SIDECAR_VERSION + 1 })), IMAGE_HASH, NEWER_NOTES, true],
  ["the notes file is not one Caudra reads", "{\"format\": \"other\"}", IMAGE_HASH, UNREADABLE_NOTES, true],
  ["the notes are on another kind of file", JSON.stringify(sidecar({ source: { name: "photo.png", sha256: IMAGE_HASH, media: "pdf", pages: 3 }, notes: [] })), IMAGE_HASH, UNREADABLE_NOTES, true],
])("when %s, the tab says so", async (_case, notes, hash, message, locked) => {
  await mount(notes, { hash })
  expect(status()).toBe(message)
  expect(button(ANNOTATE).disabled).toBe(locked)
})

test("saving notes writes the notes file over the hash it read, never the image", async () => {
  const { client } = await mount(JSON.stringify(sidecar()))
  await click(ANNOTATE)
  await click(SAVE_NOTES)

  expect(client.write).toHaveBeenCalledTimes(1)
  const [path, contents, hash] = client.write.mock.calls[0]!
  expect([path, hash]).toEqual([NOTES_PATH, NOTES_HASH])
  expect(parseSidecar(contents)?.sidecar).toEqual(sidecar())
  expect(client.createFile).not.toHaveBeenCalled()
  expect(document.querySelector(".annotate-dialog")).toBeNull()
})

test("the first notes on an image create its notes file", async () => {
  const { client } = await mount(null)
  await click(ANNOTATE)
  await click(SAVE_NOTES)

  expect(client.createFile).toHaveBeenCalledTimes(1)
  const [path, contents] = client.createFile.mock.calls[0]!
  expect(path).toBe(NOTES_PATH)
  expect(parseSidecar(contents)?.sidecar).toEqual(sidecar({ notes: [] }))
})

test("notes that changed on disk while edited are not overwritten, and the editor stays open", async () => {
  const { client } = await mount(JSON.stringify(sidecar()))
  client.write.mockImplementation(async () => { throw new WorkbenchError(STALE, "stale") })
  const shown = toastsFromNow()
  await click(ANNOTATE)
  await click(SAVE_NOTES)

  expect(shown()).toMatchObject([{ type: "error", title: NOTES_CHANGED }])
  expect(document.querySelector(".annotate-dialog")).not.toBeNull()
})

test("adding adds the image and its notes in words to the session", async () => {
  const notes = sidecar({ notes: [{ ...sidecar().notes[0]!, marks: [] }] })
  const { store } = await mount(JSON.stringify(notes), { session: true })
  await click(ADD_TO_TARGET)

  const attachments = store.getState().drafts[SESSION]?.attachments ?? []
  expect(attachments.map(item => [item.kind, item.name])).toEqual([["image", "photo.png"], ["text", notesName("photo.png")]])
  const text = attachments[1]
  expect(text?.kind === "text" && text.text).toContain(NOTE_TEXT)
})

test("without a session to add to, adding opens the picker", async () => {
  await mount(null)
  await click(addToLabel(null))
  expect(document.querySelector(`[aria-label="${PICKER_TITLE}"]`)).not.toBeNull()
})

// happy-dom has no canvas encoder. Its toBlob answers an empty PNG a frame later, so this test
// encodes the copy with the marks drawn in.
test("attaching notes with marks adds the original, a copy with the marks drawn in, and the notes in words", async () => {
  const encode = spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((done: BlobCallback, type?: string) => done(new Blob([MARKED_PNG], { type })))
  restore.push(() => encode.mockRestore())
  const { store } = await mount(JSON.stringify(sidecar()), { session: true })
  strokes = []
  await click(ADD_TO_TARGET)
  await until(() => !!store.getState().drafts[SESSION]?.attachments.length)

  const attachments = store.getState().drafts[SESSION]?.attachments ?? []
  expect(attachments.map(item => [item.kind, item.name])).toEqual([["image", "photo.png"], ["image", `photo.png${WITH_MARKS}`], ["text", notesName("photo.png")]])
  const [original, marked, words] = attachments
  expect(original?.kind === "image" && original.data).toBe(toBase64(PNG))
  expect(marked?.kind === "image" && [marked.mimeType, marked.data, marked.size]).toEqual(["image/png", toBase64(MARKED_PNG), MARKED_PNG.length])
  expect(strokes).toEqual([rect(BOX)])
  expect(words?.kind === "text" && words.text).toBe(describeSidecar(sidecar(), "matches"))
})

test.each<[string, string, string, Original, string[]]>([
  ["the image changed since the tab showed it", IMAGE_HASH, OTHER_HASH, "changed", []],
  ["the tab showed an image older than the notes", OTHER_HASH, IMAGE_HASH, "matches", [`photo.png${WITH_MARKS}`]],
])("attaching after %s draws the marks only on the image they were made on", async (_case, hash, image, original, marked) => {
  const encode = spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((done: BlobCallback, type?: string) => done(new Blob([MARKED_PNG], { type })))
  restore.push(() => encode.mockRestore())
  const { store } = await mount(JSON.stringify(sidecar()), { hash, image, session: true })
  await click(ADD_TO_TARGET)
  await until(() => !!store.getState().drafts[SESSION]?.attachments.length)

  const attachments = store.getState().drafts[SESSION]?.attachments ?? []
  expect(attachments.map(item => item.name)).toEqual(["photo.png", ...marked, notesName("photo.png")])
  const words = attachments.at(-1)
  expect(words?.kind === "text" && words.text).toBe(describeSidecar(sidecar(), original))
})

test.each<[string, string | null, string, boolean, string[], string, string]>([
  ["an image the chat does not take", JSON.stringify(sidecar()), AVIF_TYPE, true, [`photo.png${WITH_MARKS}`, notesName("photo.png")], "photo.png", UNSUPPORTED_IMAGE],
  ["an image whose marks the browser cannot draw", JSON.stringify(sidecar()), PNG_TYPE, false, ["photo.png", notesName("photo.png")], `photo.png${WITH_MARKS}`, MARKS_FAILED],
  ["an image with no notes that the chat does not take", null, AVIF_TYPE, true, [], "photo.png", UNSUPPORTED_IMAGE],
])("attaching %s adds what the chat takes, and a toast names what it left out and why", async (_case, notes, media, drawn, attached, leftOut, reason) => {
  const encode = spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((done: BlobCallback, type?: string) => done(drawn ? new Blob([MARKED_PNG], { type }) : null))
  restore.push(() => encode.mockRestore())
  const { store } = await mount(notes, { session: true, type: media })
  const shown = toastsFromNow()
  const refusals = () => shown().filter(entry => "type" in entry && entry.type === "error")
  await click(ADD_TO_TARGET)
  await until(() => refusals().length > 0)

  expect((store.getState().drafts[SESSION]?.attachments ?? []).map(item => item.name)).toEqual(attached)
  expect(refusals()).toMatchObject([{ title: notAttached(leftOut), description: reason }])
})

test("a note's text saves over the hash the notes were read at once its field is left", async () => {
  const { client } = await mount(JSON.stringify(sidecar()))
  await type(1, EDITED_TEXT)
  expect(client.write).not.toHaveBeenCalled()
  await leave(1)

  expect(client.write).toHaveBeenCalledTimes(1)
  const [path, contents, hash] = client.write.mock.calls[0]!
  expect([path, hash]).toEqual([NOTES_PATH, NOTES_HASH])
  expect(parseSidecar(contents)?.sidecar).toEqual(sidecar({ notes: [{ ...sidecar().notes[0]!, text: EDITED_TEXT }] }))
})

test("Annotate while a note's text saves opens on the notes that save leaves, so saving the marks keeps the text and writes over its hash", async () => {
  const { client } = await mount(JSON.stringify(sidecar()))
  let release = () => {}
  client.write.mockImplementationOnce(() => new Promise(resolve => { release = () => resolve({ hash: WRITTEN_HASH }) }))
  await type(1, EDITED_TEXT)
  await leave(1)
  await click(ANNOTATE)
  await act(async () => release())
  await click(SAVE_NOTES)

  expect(client.write.mock.calls.map(([, , hash]) => hash)).toEqual([NOTES_HASH, WRITTEN_HASH])
  expect(parseSidecar(client.write.mock.calls[1]![1])?.sidecar.notes[0]?.text).toBe(EDITED_TEXT)
})

test("a note deleted while its text saves goes once the text is written, over the hash that write left", async () => {
  const { client } = await mount(JSON.stringify(sidecar()))
  let release = () => {}
  client.write.mockImplementationOnce(() => new Promise(resolve => { release = () => resolve({ hash: WRITTEN_HASH }) }))
  await type(1, EDITED_TEXT)
  await leave(1)
  await act(async () => deleteButton(1)!.click())
  expect(client.write).toHaveBeenCalledTimes(1)
  await act(async () => release())

  expect(client.write).toHaveBeenCalledTimes(2)
  const [, contents, hash] = client.write.mock.calls[1]!
  expect(hash).toBe(WRITTEN_HASH)
  expect(parseSidecar(contents)?.sidecar.notes).toEqual([])
  expect(document.body.textContent).toContain(NO_NOTES)
  expect(document.activeElement?.textContent).toBe(NOTES)
})

test("a text refused because the notes changed on disk stays in its field, and the notes are read again", async () => {
  const { client } = await mount(JSON.stringify(sidecar()))
  client.write.mockImplementation(async () => { throw new WorkbenchError(STALE, "stale") })
  const reads = notesReads(client)
  const shown = toastsFromNow()
  await type(1, EDITED_TEXT)
  await leave(1)

  expect(shown()).toMatchObject([{ type: "error", title: NOTES_NOT_SAVED }])
  expect(field(1).value).toBe(EDITED_TEXT)
  expect(notesReads(client)).toBe(reads + 1)
})

test.each([
  ["a note with marks fades the others'", 1, [rect(SECOND_BOX)]],
  ["a note without marks fades them all", 3, [rect(BOX), rect(SECOND_BOX)]],
])("focusing %s until it is left", async (_case, number, faded) => {
  await mount(JSON.stringify(sidecar({ notes: [...sidecar().notes, SECOND_NOTE, UNMARKED_NOTE] })))
  expect(faint).toEqual([])
  await act(async () => field(number).focus())
  expect(faint).toEqual(faded)

  faint = []
  strokes = []
  await leave(number)
  expect(strokes).toEqual([rect(BOX), rect(SECOND_BOX)])
  expect(faint).toEqual([])
})

test("notes a newer Caudra wrote list their text read-only, with nothing to delete", async () => {
  await mount(JSON.stringify(sidecar({ version: SIDECAR_VERSION + 1 })))
  expect(field(1).readOnly).toBe(true)
  expect(field(1).value).toBe(NOTE_TEXT)
  expect(deleteButton(1)).toBeNull()
})
