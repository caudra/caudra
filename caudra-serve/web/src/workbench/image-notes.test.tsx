import { afterEach, beforeEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { toast } from "sonner"

import type { Mark } from "@/annotate/marks"
import { SIDECAR_FORMAT, SIDECAR_VERSION, parseSidecar, sidecarPath, type Sidecar } from "@/annotate/sidecar"
import { WorkbenchError } from "@/workbench/client"
import type { ImageMedia } from "@/media/model"
import type { HostedWorkbench } from "./editors"
import ImageNotes, { ANNOTATE, ATTACH_TO_CHAT, NEWER_NOTES, NOTES_CHANGED, ORIGINAL_CHANGED, SAVE_NOTES, UNREADABLE_NOTES, notesName } from "./image-notes"
import { mountInApp, unmountAll } from "./source-control/testing"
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
const ITEM: ImageMedia = { kind: "image", title: "photo.png", source: { type: "base64", data: "iVBORw0KGgo=", media_type: "image/png" } }
const BOX: Mark = { kind: "rect", color: "red", size: "medium", x: 10, y: 20, width: 300, height: 80 }
const NOTE_TEXT = "button misaligned"
const BATCH = { sequence: 0, moved: 0, paths: new Set<string>(), git: false, all: false }
const STALE = 412
const MISSING = 404
const SETTLE_ROUNDS = 50

let strokes: unknown[][] = []
let restore: (() => void)[] = []

beforeEach(() => {
  strokes = []
  const noop = () => {}
  const context = spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation((() =>
    new Proxy({ measureText: () => ({ width: 10 }), strokeRect: (...args: unknown[]) => void strokes.push(args) }, { get: (target, key) => Reflect.get(target, key) ?? noop })) as unknown as HTMLCanvasElement["getContext"])
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, "createImageBitmap")
  Object.defineProperty(globalThis, "createImageBitmap", { configurable: true, writable: true, value: async () => ({ ...BITMAP, close: noop }) })
  restore = [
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

/** A worktree whose image is `PATH`, with `notes` beside it as the text of its notes file, or none. */
function fakeClient(notes: string | null) {
  const bytes = (text: string) => new TextEncoder().encode(text).buffer
  return {
    read: mock(async (path: string) => {
      if (path === PATH) return { status: 200, hash: IMAGE_HASH, etag: "", binary: true, contentType: "image/png", contentRange: null, bytes: PNG.slice().buffer }
      if (notes === null) throw new WorkbenchError(MISSING, "missing")
      return { status: 200, hash: NOTES_HASH, etag: "", binary: false, contentType: "application/json", contentRange: null, bytes: bytes(notes) }
    }),
    write: mock(async (_path: string, _contents: string, _hash: string, _ignored: boolean) => ({ hash: WRITTEN_HASH })),
    createFile: mock(async (_path: string, _contents: string) => ({ hash: WRITTEN_HASH })),
  }
}

async function mount(notes: string | null, { hash = IMAGE_HASH, session = false } = {}) {
  const client = fakeClient(notes)
  const workbench = { batch: BATCH, includeIgnored: false } as unknown as Workbench
  const mounted = await mountInApp(<ImageNotes item={ITEM} path={PATH} hash={hash} client={client as unknown as HostedWorkbench["client"]} workbench={workbench} />)
  if (session) await act(() => mounted.router.navigate({ to: "/sessions/$sessionId", params: { sessionId: SESSION } } as never))
  await settle()
  return { client, ...mounted }
}

const settle = () => act(() => new Promise(resolve => setTimeout(resolve, 0)))
const button = (label: string) => [...document.querySelectorAll("button")].find(element => element.textContent === label)!
async function click(label: string) {
  for (let round = 0; round < SETTLE_ROUNDS && !button(label); round++) await settle()
  await act(async () => button(label).click())
  await settle()
}
const status = () => document.querySelector('[role="status"]')?.textContent ?? null

test("the saved notes draw over the image", async () => {
  await mount(JSON.stringify(sidecar()))
  expect(strokes).toContainEqual([BOX.x, BOX.y, (BOX as Extract<Mark, { kind: "rect" }>).width, 80])
  expect(status()).toBeNull()
})

test.each([
  ["the image changed after the notes", JSON.stringify(sidecar()), OTHER_HASH, ORIGINAL_CHANGED, false],
  ["a newer Caudra wrote the notes", JSON.stringify(sidecar({ version: SIDECAR_VERSION + 1 })), IMAGE_HASH, NEWER_NOTES, true],
  ["the notes file is not one Caudra reads", "{\"format\": \"other\"}", IMAGE_HASH, UNREADABLE_NOTES, true],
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
  const before = toast.getHistory().length
  await click(ANNOTATE)
  await click(SAVE_NOTES)

  expect(toast.getHistory().slice(before)).toMatchObject([{ type: "error", title: NOTES_CHANGED }])
  expect(document.querySelector(".annotate-dialog")).not.toBeNull()
})

test("attaching adds the image and its notes in words to the chat", async () => {
  const notes = sidecar({ notes: [{ ...sidecar().notes[0]!, marks: [] }] })
  const { store } = await mount(JSON.stringify(notes), { session: true })
  await click(ATTACH_TO_CHAT)

  const attachments = store.getState().drafts[SESSION]?.attachments ?? []
  expect(attachments.map(item => [item.kind, item.name])).toEqual([["image", "photo.png"], ["text", notesName("photo.png")]])
  const text = attachments[1]
  expect(text?.kind === "text" && text.text).toContain(NOTE_TEXT)
})

test("attaching needs an open session", async () => {
  await mount(null)
  expect(button(ATTACH_TO_CHAT).disabled).toBe(true)
})
