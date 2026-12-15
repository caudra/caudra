import { afterEach, beforeEach, expect, mock, spyOn, test, type Mock } from "bun:test"
import { act } from "react"
import { toast } from "sonner"
import { toastsFromNow } from "#web/test/toasts"

import { MAX_MARKS, type Mark } from "@/annotate/marks"
import { ADD_NOTE, MARK_FRAME, MARKS_FULL, NOTES_FULL, PLAY_NOTE, frameName, frameTitle, markingPhrase, playbackChanged, unreadablePlaybackNotes } from "@/annotate/playback"
import { SIDECAR_FORMAT, SIDECAR_VERSION, describeSidecar, parseSidecar, sidecarPath, type Note, type Sidecar, type SidecarSource } from "@/annotate/sidecar"
import { WITH_MARKS } from "@/composer/draft"
import { framePath } from "@/lib/node"
import type { FileMedia } from "@/media/model"
import { DEVICE_TOKEN } from "@/store/shell"
import { WorkbenchError } from "@/workbench/client"
import { goNoteLabel, noteLabel } from "#web/annotate/notes-list"
import { NOTES_NOT_SAVED } from "#web/annotate/use-sidecar"
import { dragOnEditor, editorOpen } from "#web/test/annotate"
import type { HostedWorkbench } from "./editors"
import { NEWER_NOTES, SAVE_NOTES, notesName } from "./image-notes"
import { ADD_TO_TARGET, listTarget, targetFile } from "#web/test/send-target"
import PlaybackNotes from "./playback-notes"
import { mountInApp, unmountAll } from "./source-control/testing"
import type { Workbench } from "./use-workbench"

const VIDEO_PATH = "clips/demo.webm"
const AUDIO_PATH = "clips/talk.wav"
const NAME = "demo.webm"
const PROBED = "1".repeat(32)
const STREAMED = "2".repeat(32)
const REWRITTEN = "3".repeat(32)
const HASHES: Record<string, string> = { [PROBED]: "a".repeat(64), [STREAMED]: "e".repeat(64), [REWRITTEN]: "f".repeat(64) }
const OTHER_HASH = "b".repeat(64)
const NOTES_HASH = "c".repeat(64)
const WRITTEN_HASH = "d".repeat(64)
const SESSION = "s1"
const TOKEN = "device-token"
const TICKET = "t".repeat(43)
const TICKET_LIFETIME = 600_000
const CHANGED = 412
const MISSING = 404
const FRAME = { width: 160, height: 80 }
const DURATION = 12.5
/** `HTMLMediaElement.HAVE_ENOUGH_DATA`. */
const HAVE_ENOUGH_DATA = 4
/** A time whose frame no player can read. */
const UNREADABLE_TIME = 9
const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47])
const CREATED = "2026-11-24T10:00:00.000Z"
const VIDEO: FileMedia = { kind: "video", title: NAME, source: { type: "file", path: VIDEO_PATH, worktreeId: "w1" } }
const AUDIO: FileMedia = { kind: "audio", title: "talk.wav", source: { type: "file", path: AUDIO_PATH, worktreeId: "w1" } }
const BOX = { kind: "rect", color: "red", size: "medium", x: 10, y: 20, width: 30, height: 40 } satisfies Mark
const BOX_STROKE = [BOX.x, BOX.y, BOX.width, BOX.height]
const STRETCH = { start: 2, end: 4 }
/** How far from a stretch's end the frames just before and after it are. */
const FRAME_SECONDS = 0.02
const MARKED: Note = { id: "n1", text: "logo flickers", created: CREATED, target: { type: "video", ...STRETCH, box: { x: 10, y: 20, width: 30, height: 40 } }, marks: [BOX] }
const PLAIN: Note = { id: "n2", created: CREATED, target: { type: "video", start: 6, end: 6 }, marks: [] }
const SETTLE_ROUNDS = 50
const WORKBENCH = { batch: { sequence: 0, moved: 0, paths: new Set<string>(), git: false, all: false } } as unknown as Workbench

let restore: (() => void)[] = []
let strokes: unknown[][] = []
let frameCallbacks: VideoFrameRequestCallback[] = []
/** Frames players out of the page have yet to show while the test holds them, or `null` when they
 * show each frame a moment after asking. */
let heldFrames: (() => void)[] | null = null
/** What the notes drew on canvases. */
let drawn: CanvasImageSource[] = []
let tickets: Mock<typeof globalThis.fetch>
const times = new WeakMap<object, number>()

function stub(target: object, key: string, descriptor: PropertyDescriptor) {
  const original = Object.getOwnPropertyDescriptor(target, key)
  Object.defineProperty(target, key, { configurable: true, ...descriptor })
  restore.push(() => (original ? Object.defineProperty(target, key, original) : Reflect.deleteProperty(target, key)))
}

/** Players as far as the notes reach them: each knows its media at once and seeks in a moment. The
 * player in the page shows its frames when the test says, and one out of it a moment after seeking. */
beforeEach(() => {
  strokes = []
  frameCallbacks = []
  heldFrames = null
  drawn = []
  const noop = () => {}
  const strokeRect = (...args: unknown[]) => void strokes.push(args)
  const drawImage = (image: CanvasImageSource) => void drawn.push(image)
  const context = spyOn(HTMLCanvasElement.prototype, "getContext").mockImplementation((() =>
    new Proxy({ measureText: () => ({ width: 10 }), strokeRect, drawImage }, { get: (target, key) => Reflect.get(target, key) ?? noop })) as unknown as HTMLCanvasElement["getContext"])
  const encode = spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((done: BlobCallback, type?: string) => done(new Blob([PNG], { type })))
  tickets = spyOn(globalThis, "fetch").mockImplementation((async (input: string | URL | Request, init?: RequestInit) => {
    const { path, v } = JSON.parse(String(init?.body)) as { path: string; v: string }
    const url = `${framePath(String(input).replace(/-ticket$/, ""))}?${new URLSearchParams({ path, v, ticket: TICKET })}`
    return Response.json({ url, expiresAt: new Date(Date.now() + TICKET_LIFETIME).toISOString() })
  }) as typeof globalThis.fetch) as unknown as Mock<typeof globalThis.fetch>
  restore = [() => context.mockRestore(), () => encode.mockRestore(), () => tickets.mockRestore(), () => localStorage.clear()]
  stub(globalThis, "createImageBitmap", { writable: true, value: async () => ({ ...FRAME, close: noop }) })
  stub(HTMLMediaElement.prototype, "readyState", { get: () => HAVE_ENOUGH_DATA })
  stub(HTMLMediaElement.prototype, "duration", { get: () => DURATION })
  stub(HTMLMediaElement.prototype, "currentTime", {
    get(this: HTMLMediaElement) {
      return times.get(this) ?? 0
    },
    set(this: HTMLMediaElement, time: number) {
      times.set(this, time)
      queueMicrotask(() => this.dispatchEvent(new Event(time === UNREADABLE_TIME ? "error" : "seeked")))
    }
  })
  stub(HTMLVideoElement.prototype, "videoWidth", { get: () => FRAME.width })
  stub(HTMLVideoElement.prototype, "videoHeight", { get: () => FRAME.height })
  stub(HTMLVideoElement.prototype, "requestVideoFrameCallback", {
    writable: true,
    value(this: HTMLVideoElement, callback: VideoFrameRequestCallback) {
      if (this.isConnected) return frameCallbacks.push(callback)
      const show = () => callback(0, { mediaTime: this.currentTime } as VideoFrameCallbackMetadata)
      if (heldFrames) heldFrames.push(show)
      else setTimeout(show)
      return 0
    }
  })
  stub(HTMLVideoElement.prototype, "cancelVideoFrameCallback", { writable: true, value: noop })
  localStorage.setItem(DEVICE_TOKEN, TOKEN)
})

afterEach(() => {
  unmountAll()
  toast.dismiss()
  for (const undo of restore.splice(0).reverse()) undo()
})

function sidecar(notes: Note[] = [MARKED, PLAIN], sha256 = HASHES[PROBED]!, extra: Partial<Sidecar> = {}): Sidecar {
  return { format: SIDECAR_FORMAT, version: SIDECAR_VERSION, source: { name: NAME, sha256, media: "video", duration: DURATION, ...FRAME }, notes, ...extra }
}

/** A worktree whose file a probe finds at `PROBED`, with `notes` beside it as the text of its notes
 * file, or none. */
function fakeClient(notes: string | null) {
  return {
    read: mock(async (_path: string) => {
      if (notes === null) throw new WorkbenchError(MISSING, "missing")
      return { status: 200, hash: NOTES_HASH, etag: "", binary: false, contentType: "application/json", contentRange: null, bytes: new TextEncoder().encode(notes).buffer }
    }),
    write: mock(async (_path: string, _contents: string, _hash: string, _ignored: boolean) => ({ hash: WRITTEN_HASH })),
    createFile: mock(async (_path: string, _contents: string) => ({ hash: WRITTEN_HASH })),
    probe: mock(async (_path: string, _ignored: boolean) => ({ contentType: "video/webm", bytes: 1, version: PROBED })),
    hash: mock(async (_path: string, version: string, _ignored: boolean) => ({ version, bytes: 1, sha256: HASHES[version]! }))
  }
}

/** Mounts the tab on `notes`, over a worktree `prepare` may change, and waits until its player
 * takes notes, unless they are `locked`. */
async function mount(
  notes: string | null,
  { item = VIDEO, stream, session = false, locked = false, prepare = () => {} }: { item?: FileMedia; stream?: { version: string }; session?: boolean; locked?: boolean; prepare?: (client: ReturnType<typeof fakeClient>) => void } = {}
) {
  const client = fakeClient(notes)
  prepare(client)
  const path = item.source.type === "file" ? item.source.path : ""
  const mounted = await mountInApp(
    <PlaybackNotes item={item as FileMedia & { kind: "audio" | "video" }} path={path} client={client as unknown as HostedWorkbench["client"]} workbench={WORKBENCH} stream={stream} source={targetFile(path)} />,
    (store) => { if (session) listTarget(store, SESSION) }
  )
  await until(() => played() !== null && (locked ? status() !== null : button(ADD_NOTE)?.disabled === false))
  return { client, ...mounted }
}

const settle = () => act(() => new Promise(resolve => setTimeout(resolve, 0)))
async function until(done: () => boolean) {
  for (let round = 0; round < SETTLE_ROUNDS && !done(); round++) await settle()
}
const player = () => document.querySelector<HTMLMediaElement>("audio, video")
/** The version of the file the player's ticket plays. */
const played = () => new URLSearchParams(player()?.getAttribute("src")?.split("?")[1]).get("v")
const button = (label: string) => [...document.querySelectorAll("button")].find(element => element.textContent === label || element.getAttribute("aria-label") === label)
const status = () => document.querySelector('[role="status"]')?.textContent ?? null
const field = (number: number) => document.querySelector<HTMLTextAreaElement>(`textarea[aria-label="${noteLabel(number)}"]`)
async function click(label: string) {
  await until(() => !!button(label) && !button(label)!.disabled)
  await act(async () => button(label)!.click())
  await settle()
}
/** Presses `key` on `target` while the player shows `time`. */
async function press(target: Element, key: string, time?: number) {
  if (time !== undefined) player()!.currentTime = time
  await act(async () => void target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true })))
}
const attached = async (store: Awaited<ReturnType<typeof mount>>["store"]) => {
  await until(() => !!store.getState().drafts[SESSION]?.attachments.length)
  return store.getState().drafts[SESSION]?.attachments ?? []
}
const written = (client: ReturnType<typeof fakeClient>) => parseSidecar(client.createFile.mock.calls[0]?.[1] ?? client.write.mock.calls[0]?.[1] ?? "")?.sidecar

test.each<[string, [string, number][], { start: number; end: number }]>([
  ["a start and an end", [["i", 1.5], ["o", 3], ["n", 9]], { start: 1.5, end: 3 }],
  ["an end set before the start", [["o", 3], ["i", 1.5], ["n", 9]], { start: 1.5, end: 3 }],
  ["a start alone", [["I", 2], ["n", 9]], { start: 2, end: 2 }],
  ["neither", [["n", 7.25]], { start: 7.25, end: 7.25 }]
])("N adds a note on the stretch the player's keys marked: %s", async (_case, keys, stretch) => {
  const { client } = await mount(null)
  for (const [key, time] of keys) await press(player()!, key, time)
  await until(() => client.createFile.mock.calls.length > 0)

  expect(client.createFile.mock.calls[0]?.[0]).toBe(sidecarPath(VIDEO_PATH))
  expect(written(client)).toEqual(sidecar([{ id: "n1", created: expect.any(String), target: { type: "video", ...stretch }, marks: [] }]))
  expect(document.body.textContent).not.toContain("New note at")
})

test("a note on audio records the audio's length and the hash of the version the tab streams", async () => {
  const { client } = await mount(null, { item: AUDIO, stream: { version: STREAMED } })
  await press(player()!, "i", 1)
  expect(document.body.textContent).toContain(markingPhrase({ start: 1 })!)
  await click(ADD_NOTE)
  await until(() => client.createFile.mock.calls.length > 0)

  expect(client.probe).not.toHaveBeenCalled()
  expect(played()).toBe(STREAMED)
  const source: SidecarSource = { name: "talk.wav", sha256: HASHES[STREAMED]!, media: "audio", duration: DURATION }
  expect(written(client)).toMatchObject({ source, notes: [{ id: "n1", target: { type: "audio", start: 1, end: 1 }, marks: [] }] })
})

test("a note the notes file refuses because it changed since it was read says so and keeps the marked stretch", async () => {
  const { client } = await mount(JSON.stringify(sidecar()), {
    prepare: ({ write }) =>
      write.mockImplementation(async () => {
        throw new WorkbenchError(CHANGED, "changed")
      })
  })
  const shown = toastsFromNow()
  await press(player()!, "i", 1)
  await press(player()!, "n", 9)
  await until(() => shown().length > 0)

  expect(shown()).toMatchObject([{ type: "error", title: NOTES_NOT_SAVED }])
  expect(client.probe).toHaveBeenCalledTimes(1)
  expect(document.body.textContent).toContain(markingPhrase({ start: 1 })!)
})

test("keys typed into a note's text, or pressed outside the tab, set nothing and add no note", async () => {
  const { client } = await mount(JSON.stringify(sidecar()))
  await until(() => field(1) !== null)
  for (const key of ["i", "o", "n"]) {
    await press(field(1)!, key, 3)
    await press(document.body, key)
  }
  await settle()

  expect(client.write).not.toHaveBeenCalled()
  expect(document.body.textContent).not.toContain("New note at")
})

test("Play goes to where a note starts, plays, and stops where it ends", async () => {
  await mount(JSON.stringify(sidecar()))
  await click(goNoteLabel(PLAY_NOTE, 1))
  const shown = player()!
  expect([shown.currentTime, shown.paused]).toEqual([STRETCH.start, false])

  await act(async () => frameCallbacks.at(-1)!(0, { mediaTime: STRETCH.end - FRAME_SECONDS } as VideoFrameCallbackMetadata))
  expect(shown.paused).toBe(false)
  await act(async () => frameCallbacks.at(-1)!(0, { mediaTime: STRETCH.end + FRAME_SECONDS } as VideoFrameCallbackMetadata))
  expect([shown.currentTime, shown.paused]).toEqual([STRETCH.end, true])
})

test("Mark frame pauses on the frame where the marked stretch starts, and saving adds a note on that stretch", async () => {
  const { client } = await mount(null)
  await act(async () => void player()!.play())
  await press(player()!, "i", 3)
  await press(player()!, "o", 5)
  player()!.currentTime = 8
  await click(MARK_FRAME)
  await act(async () => frameCallbacks.at(-1)!(0, { mediaTime: 3 } as VideoFrameCallbackMetadata))
  await until(() => !!button(SAVE_NOTES))

  expect([player()!.currentTime, player()!.paused]).toEqual([3, true])
  expect(document.querySelector('[role="dialog"]')?.textContent).toContain(frameTitle(NAME, { start: 3, end: 5 }))
  await click(SAVE_NOTES)
  await until(() => client.createFile.mock.calls.length > 0)
  expect(written(client)?.notes).toMatchObject([{ id: "n1", target: { type: "video", start: 3, end: 5 }, marks: [] }])
})

test("Mark frame on a file whose notes file holds the most notes it takes says so, and opens no editor", async () => {
  const full = Array.from({ length: MAX_MARKS }, (_, index): Note => ({ ...PLAIN, id: `n${index + 1}` }))
  await mount(JSON.stringify(sidecar(full)))
  const shown = toastsFromNow()
  await click(MARK_FRAME)

  expect(shown()).toMatchObject([{ type: "error", title: NOTES_FULL }])
  expect(editorOpen()).toBe(false)
})

test("Mark frame takes as many marks as the other notes leave the file, and says so at the next", async () => {
  const crowded: Note = { ...MARKED, marks: Array.from({ length: MAX_MARKS - 1 }, () => BOX) }
  const { client } = await mount(JSON.stringify(sidecar([crowded])))
  await click(MARK_FRAME)
  await until(editorOpen)
  await settle()
  const shown = toastsFromNow()
  dragOnEditor([10, 10], [30, 30])
  dragOnEditor([40, 40], [60, 60])
  expect(shown()).toMatchObject([{ type: "error", title: MARKS_FULL }])

  await click(SAVE_NOTES)
  await until(() => client.write.mock.calls.length > 0)
  expect(written(client)?.notes.map((note) => note.marks.length)).toEqual([MAX_MARKS - 1, 1])
})

test("a file that changed after its notes were made says so, and still lists them", async () => {
  await mount(JSON.stringify(sidecar(undefined, OTHER_HASH)))
  await until(() => status() !== null && field(1) !== null)

  expect(status()).toBe(playbackChanged("video"))
  expect(field(1)?.value).toBe(MARKED.text)
  expect(button(ADD_NOTE)?.disabled).toBe(false)
})

test.each([
  ["a newer Caudra wrote the notes", JSON.stringify(sidecar(undefined, undefined, { version: SIDECAR_VERSION + 1 })), NEWER_NOTES, true],
  ["the notes file is not one Caudra reads", "{\"format\": \"other\"}", unreadablePlaybackNotes("video"), false],
  ["the notes are on audio", JSON.stringify(sidecar([], undefined, { source: { name: NAME, sha256: HASHES[PROBED]!, media: "audio" } })), unreadablePlaybackNotes("video"), false]
])("when %s, the tab says so and adds no notes", async (_case, notes, message, listed) => {
  const { client } = await mount(notes, { locked: true })
  await press(player()!, "n", 1)
  await settle()

  expect(status()).toBe(message)
  expect([button(ADD_NOTE)?.disabled, button(MARK_FRAME)?.disabled]).toEqual([true, true])
  expect(field(1) !== null).toBe(listed)
  expect(client.write).not.toHaveBeenCalled()
  expect(client.createFile).not.toHaveBeenCalled()
})

test("attaching notes made on the version shown adds the first four marked frames that can be read, with their marks, and the notes in words", async () => {
  const marked = [2, UNREADABLE_TIME, 4, 5, 6].map((start, index): Note => ({ ...MARKED, id: `n${index + 1}`, target: { type: "video", start, end: start, box: { x: 10, y: 20, width: 30, height: 40 } } }))
  const notes = sidecar([...marked.slice(0, 2), PLAIN, ...marked.slice(2)].map((note, index) => ({ ...note, id: `n${index + 1}` })))
  const { store } = await mount(JSON.stringify(notes), { session: true })
  strokes = []
  await click(ADD_TO_TARGET)

  const attachments = await attached(store)
  expect(attachments.map(item => [item.kind, item.name])).toEqual([
    ["image", `${frameName(NAME, 1)}${WITH_MARKS}`],
    ["image", `${frameName(NAME, 4)}${WITH_MARKS}`],
    ["image", `${frameName(NAME, 5)}${WITH_MARKS}`],
    ["text", notesName(NAME)]
  ])
  expect(strokes).toEqual([BOX_STROKE, BOX_STROKE, BOX_STROKE])
  const words = attachments.at(-1)
  expect(words?.kind === "text" && words.text).toBe(describeSidecar(notes, "matches"))
})

test("an attached frame is drawn once its player shows it, which can come after the player finished seeking", async () => {
  const { store } = await mount(JSON.stringify(sidecar()), { session: true })
  const held: (() => void)[] = []
  heldFrames = held
  await click(ADD_TO_TARGET)
  await until(() => held.length > 0)
  const offPage = () => drawn.filter(image => image instanceof HTMLVideoElement && !image.isConnected).length

  expect(offPage()).toBe(0)
  await act(async () => held.forEach(show => show()))
  const attachments = await attached(store)
  expect(attachments.map(item => item.name)).toEqual([`${frameName(NAME, 1)}${WITH_MARKS}`, notesName(NAME)])
  expect(offPage()).toBe(1)
})

test("attaching notes made before the file changed adds them in words alone, with no frame", async () => {
  const notes = sidecar(undefined, OTHER_HASH)
  const { store } = await mount(JSON.stringify(notes), { session: true })
  await click(ADD_TO_TARGET)

  const attachments = await attached(store)
  expect(attachments.map(item => [item.kind, item.name])).toEqual([["text", notesName(NAME)]])
  expect(attachments[0]?.kind === "text" && attachments[0].text).toBe(describeSidecar(notes, "changed"))
})

test("a file that left the version a probe found is probed again and played at the new one", async () => {
  tickets.mockImplementationOnce((async () => Response.json({ error: "changed" }, { status: CHANGED })) as unknown as typeof globalThis.fetch)
  const { client } = await mount(JSON.stringify(sidecar()), {
    prepare: ({ probe }) => {
      probe.mockImplementationOnce(async () => ({ contentType: "video/webm", bytes: 1, version: PROBED }))
      probe.mockImplementation(async () => ({ contentType: "video/webm", bytes: 1, version: REWRITTEN }))
    }
  })
  await until(() => status() === playbackChanged("video"))

  expect(client.probe).toHaveBeenCalledTimes(2)
  expect(tickets).toHaveBeenCalledTimes(2)
  expect(played()).toBe(REWRITTEN)
})
