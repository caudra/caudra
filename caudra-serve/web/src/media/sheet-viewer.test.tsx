import { afterEach, beforeEach, expect, jest, spyOn, test } from "bun:test"
import { darkThemeVariables } from "@ironcalc/workbook"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { toastsFromNow } from "#web/test/toasts"

import { goNoteLabel, noteLabel, NO_NOTES } from "#web/annotate/notes-list"
import { UNTITLED_SESSION } from "#web/chat/chat-pane"
import { setTheme } from "#web/components/theme"
import { maxWidthQuery, PHONE_LAYOUT_PX } from "#web/lib/breakpoints"
import { appRouter } from "#web/router"
import { takeCrashes } from "#web/test/react-crashes"
import { shownEngine, STAND_IN_SHEETS, StandInModel } from "#web/test/ironcalc"
import type { HostedWorkbench } from "#web/workbench/editors"
import { notesName } from "#web/workbench/image-notes"
import { addToLabel, SELECTION } from "#web/sessions/send-to-session"
import { listTarget, TARGET_TITLE } from "#web/test/send-target"
import { MAX_MARKS } from "@/annotate/marks"
import { NOTES_FULL } from "@/annotate/playback"
import { SIDECAR_FORMAT, SIDECAR_VERSION, parseSidecar, serializeSidecar, sidecarPath, type Sidecar } from "@/annotate/sidecar"
import { emptySession, reduce } from "@/chat/reducer"
import type { ChatEvent } from "@/chat/types"
import { formatTime } from "@/devices/text"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { saveEditors } from "@/media/editors"
import type { FileSource, SheetMedia } from "@/media/model"
import type { SheetCell, SheetOutput } from "@/media/schema"
import { EXPECTED_HASH_FIELD, SHEET_DROPPED_HEADER, SHEET_HASH_HEADER, SHEET_READ_ONLY_HEADER, SHEET_SAVE_REFUSED_HEADER, type LiveSheet } from "@/media/sheet"
import { DATA_NOTE } from "@/sheet/ask"
import { BROWSER_FORMULA_DEPTH } from "@/sheet/depth"
import type { RevertBlock } from "@/sheet/revert"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { EVERY_SESSION, createSendGate, type Flush, type GateScope } from "@/store/send-gate"
import { WorkbenchError } from "@/workbench/client"
import { sharedEngine } from "./sheet-faults"
import type { NotesHost } from "./sheet-notes"
import { settingRefused } from "./sheet-gate"
import { ENGINE_NOTE_KEY, ENGINE_STOPS_KEY, NOTE_ANSWER_MS } from "./sheet-stops"
import * as stops from "./sheet-stops"
import { EDIT_POLL_MS, keptEdits, SAVE_DELAY_MS } from "./sheet-saver"
import SheetViewer, { RELOAD_DELAY_MS } from "./sheet-viewer"
import {
  ADD_NOTE,
  AGENT_EDITING,
  CHANGED_ON_DISK,
  CHANGES,
  DISCARD,
  DISCARD_TITLE,
  DISMISS,
  FORMULA_REFUSED,
  KEPT_CHANGED,
  KEPT_COPY_DESCRIPTION,
  KEPT_HINT,
  LOADING_WORKBOOK,
  NOT_ATTACHED,
  NOTES,
  NOT_OPENED,
  NOT_SAVED,
  NOTES_STALE,
  ON_A_PHONE,
  OPEN,
  OPEN_ANYWAY,
  READ_ONLY,
  READ_ONLY_COPY,
  RELOAD,
  RELOAD_TITLE,
  RETRY,
  REVERT,
  REVERT_BLOCKS,
  REVERT_CHANGES,
  REVERT_REFUSED,
  REVERT_TITLE,
  SAVE_AS_COPY,
  SAVE_COPY,
  SAVE_REFUSED,
  SAVED,
  SELECT,
  SHOWN_WITHOUT,
  STOP,
  STOPPED,
  STOPPED_LOST,
  STOPPED_PAGE,
  STOPPED_RELOAD,
  STORED_VERSION,
  UNNOTED,
  UNSAVED,
  WOULD_LOSE,
  cellsName,
  editsKept,
} from "./sheet-words"

const HASH = "a".repeat(64)
const DROPPED = "charts, pivot tables"
const SERVER_ERROR = "The workbook did not convert."
const STALE = "The file changed since it was read; reload it before saving"
const EXISTS = "A file is already there."
/** Why the server refuses to save the workbook while it holds a formula too long to save. */
const SAVE_REFUSAL = "the formula in Q1!A1 is 9359 characters as a save writes it, longer than 8192, Excel's limit for one formula"
const PAYLOAD_TOO_LARGE = 413
const DECIMAL_COMMA_LOCALE = "de"
const DEEP_FORMULA = `=${Array.from({ length: BROWSER_FORMULA_DEPTH + 1 }, (_, index) => `A${index + 1}`).join("+")}`
const READ_ONLY_NOTICE = "These formulas nest or recurse too deeply for the browser's spreadsheet engine: Q1!A1."
const SETTLE_ROUNDS = 50
const SESSION = "s"
const ADD_SELECTION = addToLabel({ title: TARGET_TITLE }, SELECTION)
const ADD_NOTES = addToLabel({ title: TARGET_TITLE }, NOTES)
const PROMPT = "p"
const CALL = "code"
const ROOT = "/project"
const BOOK = "budget.xlsx"
/** Why a prompt that waited for edits to the workbook is refused once another program changed it. */
const CHANGED_REASON = `${BOOK} changed on disk since it was opened`
const FIRST_COPY = "budget (copy).xlsx"
const SECOND_COPY = "budget (copy 2).xlsx"
const WORKTREE = "w1"
const LOADED = [1]
const OUTSIDE_EDIT = [5]
const MEDIA_ROUTE = "/media/"
const WRITE_ROUTE = "/write-bytes"
const ITEM: SheetMedia = {
  kind: "sheet",
  title: BOOK,
  source: { type: "media", sha256: HASH, bytes: 1 },
  path: `${ROOT}/${BOOK}`,
  preview: { sheet: "Q1", range: "A1:B1", rows: [["Item", "Cost"]] },
}
const FILE: FileSource = { type: "file", path: BOOK, worktreeId: WORKTREE }
const FILE_ITEM: SheetMedia = { kind: "sheet", title: BOOK, source: FILE }
const PICKED_VIEW = { sheet: 1, row: 4, column: 3, range: [4, 3, 6, 5] as [number, number, number, number], top_row: 2, left_column: 2 }
const PICKED_RANGE = "Q2!C4:E6"
/** The versions a turn's two writes went through: the one it started from, then the one each left. */
const [STARTED, HALFWAY, LEFT] = ["0", "1", "2"].map((digit) => digit.repeat(64))
const STARTED_BYTES = [9]
const TURN_END = 1_764_000_000_000
const NOTES_PATH = sidecarPath(BOOK)
const NOTE_TEXT = "Check the rent against the lease"
const NOTE_CREATED = "2026-11-24T10:00:00.000Z"
const MISSING = 404
const STORAGE_FULL = "full"
const QUOTA_EXCEEDED = "QuotaExceededError"
const RAISED_RENT = cellChange("B2", "content", "1300", 1300, { input: "1200", shown: "1,200" })
const FOOD = cellChange("A3", "content", "Food", "Food")
const TOTAL = cellChange("B4", "value", "=SUM(B2:B3)", 1600, { input: "=SUM(B2:B3)", shown: "1,500" })
const BOLD_HEADING = cellChange("A1", "format", "Item", "Item", { input: "Item", shown: "Item" })
const RUNNING_WRITE = { server: "sheet", tool: "write", called_as: "sheet.write", input: { book: BOOK }, status: "running", hosted: { tool: "sheet", effect: "mutating" } }

const started: ChatEvent = { type: "turn-started", promptId: PROMPT }
const ended: ChatEvent = { type: "turn-ended", promptId: PROMPT, stopReason: "end_turn", error: null }
const code: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call", toolCallId: CALL, title: "", status: "in_progress", _meta: { caudra: { toolName: "code" } } } }
const write = progress(0, RUNNING_WRITE)

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []
const spies: { mockRestore: () => void }[] = []
let store: AppStore
let router: ReturnType<typeof appRouter>

beforeEach(async () => {
  store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  listTarget(store, SESSION)
  router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}`] }))
  await router.load()
  for (const entry of keptEdits.all()) keptEdits.drop(entry)
})

afterEach(async () => {
  jest.useRealTimers()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  await new Promise((resolve) => setImmediate(resolve))
  for (const spy of spies.splice(0)) spy.mockRestore()
  document.body.replaceChildren()
  shownEngine.draws.length = 0
  shownEngine.models.length = 0
  shownEngine.freed = 0
  shownEngine.escapes = 0
  localStorage.removeItem(ENGINE_STOPS_KEY)
  for (const [key] of engineNotes()) localStorage.removeItem(key)
  setTheme("system")
})

/** `node` in the page's router and store, as the app shows it. */
function inApp(node: ReactNode) {
  return (
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>{node}</StoreContext.Provider>
    </RouterContextProvider>
  )
}

function workbook(dropped = "", saveRefused = ""): Response {
  return new Response(new Uint8Array(LOADED), {
    headers: { [SHEET_HASH_HEADER]: HASH, [SHEET_DROPPED_HEADER]: dropped, [SHEET_SAVE_REFUSED_HEADER]: encodeURIComponent(saveRefused) },
  })
}

/** Answers each request with the next of `replies`, the first once `release` runs. */
function serve(...replies: Response[]) {
  let release = () => {}
  const gate = new Promise<void>((resolve) => (release = resolve))
  const fetch = spyOn(globalThis, "fetch").mockImplementation((async () => {
    await gate
    return replies.shift()!
  }) as unknown as typeof globalThis.fetch)
  spies.push(fetch)
  return { fetch, release }
}

type Saved = { path: string; base: string | null; bytes: number[] }

/** The worktree's files, served as the workbook routes serve them: a save over a version the file
 * no longer holds is refused, and one without a version makes a new file. While `saveRefused`
 * says why, a read carries it and a save is refused for it. A write of bytes as they are goes over
 * the version it names, and the media store serves the stored versions a test puts in it. A file
 * whose bytes a test hashed takes that hash. */
class Disk {
  readonly files = new Map<string, { bytes: number[]; hash: string }>([[BOOK, { bytes: LOADED, hash: "h1" }]])
  readonly reads: string[] = []
  readonly saves: Saved[] = []
  readonly writes: Saved[] = []
  readonly stored = new Map<string, number[]>()
  readonly fetched: string[] = []
  readonly hashes = new Map<string, string>()
  dropped = ""
  saveRefused = ""
  readOnly = ""
  private versions = 1
  private held: Promise<void> | null = null
  private readsHeld: Promise<void> | null = null

  constructor() {
    const fetch = spyOn(globalThis, "fetch").mockImplementation(((input: string, init?: RequestInit) => this.serve(input, init)) as unknown as typeof globalThis.fetch)
    spies.push(fetch)
  }

  /** Writes the file `path` as another program would, answering its new hash. */
  write(path: string, bytes: number[]): string {
    const hash = this.hashes.get(String(bytes)) ?? `h${++this.versions}`
    this.files.set(path, { bytes, hash })
    return hash
  }

  /** Holds each save from here on until the function this answers runs, then takes or refuses it
   * for what the file holds by then. */
  holdSaves(): () => void {
    let answer = () => {}
    this.held = new Promise((resolve) => (answer = resolve))
    return answer
  }

  /** Holds each read from here on until the function this answers runs, then serves what the file
   * holds by then. */
  holdReads(): () => void {
    let answer = () => {}
    this.readsHeld = new Promise((resolve) => (answer = resolve))
    return answer
  }

  hash(path = BOOK): string {
    return this.files.get(path)!.hash
  }

  private async serve(input: string, init: RequestInit = {}): Promise<Response> {
    const url = new URL(input, location.origin)
    const path = url.searchParams.get("path") ?? ""
    const base = url.searchParams.get(EXPECTED_HASH_FIELD)
    if (url.pathname.endsWith("/tree"))
      return Response.json({ entries: [...this.files.keys()].map((name) => ({ path: name, kind: "file", symlink: false, bytes: 1, ignored: false })), truncated: false })
    if (url.pathname.includes(MEDIA_ROUTE)) {
      this.fetched.push(`${url.pathname}${url.search}`)
      const stored = this.stored.get(url.pathname.slice(url.pathname.lastIndexOf("/") + 1))
      return stored ? new Response(new Uint8Array(stored)) : new Response(SERVER_ERROR, { status: 404 })
    }
    if (url.pathname.endsWith(WRITE_ROUTE)) {
      const bytes = [...new Uint8Array(await new Response(init.body).arrayBuffer())]
      this.writes.push({ path, base, bytes })
      return this.files.get(path)?.hash === base ? Response.json({ hash: this.write(path, bytes) }) : new Response(STALE, { status: 412 })
    }
    if (!url.pathname.endsWith("/sheet")) return new Promise(() => undefined)
    if (init.method !== "PUT") {
      this.reads.push(`${url.pathname}${url.search}`)
      if (this.readsHeld) await this.readsHeld
      const file = this.files.get(path)
      return file
        ? new Response(new Uint8Array(file.bytes), {
            headers: {
              [SHEET_HASH_HEADER]: file.hash,
              [SHEET_DROPPED_HEADER]: this.dropped,
              [SHEET_SAVE_REFUSED_HEADER]: encodeURIComponent(this.saveRefused),
              [SHEET_READ_ONLY_HEADER]: encodeURIComponent(this.readOnly),
            },
          })
        : new Response(SERVER_ERROR, { status: 404 })
    }
    const bytes = [...new Uint8Array(await new Response(init.body).arrayBuffer())]
    this.saves.push({ path, base, bytes })
    if (this.held) await this.held
    const saved = this.files.get(path)
    if (base === null) return saved ? new Response(EXISTS, { status: 409 }) : Response.json({ hash: this.write(path, bytes) }, { status: 201 })
    if (saved?.hash !== base) return new Response(STALE, { status: 412 })
    if (this.saveRefused) return new Response(this.saveRefused, { status: PAYLOAD_TOO_LARGE })
    return Response.json({ hash: this.write(path, bytes) })
  }
}

function mount(item: SheetMedia = ITEM) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(inApp(<SheetViewer item={item} />)))
}

/** Shows the worktree's workbook as the Files tab does, telling `onEdit` of edits, with the notes
 * `notes` keeps, and answers how to tell the view the file changed to the version `hash`, to hide
 * it, or to show it from the source `file`. */
function mountLive(hash: string, onEdit?: () => void, notes?: NotesHost) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  const show = (version: string, shown = true, file = FILE) => {
    const live: LiveSheet = { file, path: `${ROOT}/${BOOK}`, hash: version }
    act(() => root.render(inApp(<SheetViewer item={FILE_ITEM} live={live} shown={shown} onEdit={onEdit} notes={notes} />)))
  }
  show(hash)
  return show
}

const status = () => document.querySelector('[data-testid="sheet-viewer"] [role="status"]')?.textContent
const engine = () => document.querySelector('[data-testid="engine"]')
const grid = () => document.querySelector('[data-testid="sheet-grid"]')
const conflict = () => document.querySelector('[data-testid="sheet-conflict"]')
const kept = () => document.querySelector('[data-testid="sheet-kept"]')
const refusedSave = () => document.querySelector('[data-testid="sheet-save-refused"]')?.textContent
const formulaRefused = () => document.querySelector('[data-testid="sheet-formula-refused"] p')?.textContent
const readOnlyNotice = () => document.querySelector('[data-testid="sheet-read-only"]')?.textContent
const statuses = () => [...document.querySelectorAll('[data-testid="sheet-viewer"] [role="status"]')].map((shown) => shown.textContent)
const stoppedPanel = () => document.querySelector<HTMLElement>('[data-testid="sheet-stopped"]')
const heldNotice = () => document.querySelector('[data-testid="sheet-held"]')
const unnoted = () => document.querySelector('[data-testid="sheet-unnoted"]')?.textContent
const stoppedText = () => stoppedPanel()?.querySelector("p")?.textContent
const shownModel = () => shownEngine.draws.at(-1)?.model as unknown as StandInModel | undefined
const canEdit = () => shownEngine.draws.at(-1)?.canEdit
/** The notes of views holding a workbook in their engines that page storage keeps, by key. */
const engineNotes = () => Object.entries(localStorage).filter(([key]) => key.startsWith(ENGINE_NOTE_KEY))

function button(text: string, within: ParentNode = document): HTMLButtonElement {
  const found = [...within.querySelectorAll("button")].find((candidate) => candidate.textContent === text)
  if (!found) throw new Error(`no ${text} button`)
  return found
}

async function settled(check: () => boolean) {
  for (let round = 0; !check(); round++) {
    if (round > SETTLE_ROUNDS) throw new Error("timed out")
    await act(async () => {
      await new Promise((resolve) => setImmediate(resolve))
    })
  }
}

/** Lets every reply already on its way arrive. */
async function settle() {
  let rounds = 0
  await settled(() => rounds++ === SETTLE_ROUNDS / 2)
}

async function elapse(ms: number) {
  await act(async () => jest.advanceTimersByTime(ms))
  await settle()
}

/** Opens the worktree's workbook, and waits until the engine shows it. */
async function opened(disk: Disk, onEdit?: () => void, notes?: NotesHost) {
  jest.useFakeTimers()
  const show = mountLive(disk.hash(), onEdit, notes)
  await settled(() => engine() !== null)
  return show
}

/** Has IronCalc in the page's view `index` recalculate a model set to trap, as after an edit. */
async function trapIn(index = 0) {
  const section = document.querySelectorAll('[data-testid="sheet-viewer"]')[index]
  const model = shownEngine.draws.findLast(({ rootContainer }) => section.contains(rootContainer ?? null))!.model as unknown as StandInModel
  model.trapping = true
  await act(async () => expect(() => model.evaluate()).toThrow(WebAssembly.RuntimeError))
}

/** Makes edits in the engine, and lets the view see them. */
async function edit(...values: number[]) {
  for (const value of values) shownModel()!.edit(value)
  await elapse(EDIT_POLL_MS)
}

function runningTurn(...events: ChatEvent[]) {
  act(() => store.setState({ sessions: { [SESSION]: reduce(emptySession(SESSION, ROOT), [started, code, write, ...events]) } }))
}

/** What the turn's `code` call reported of its call `index`. */
function progress(index: number, call: object): ChatEvent {
  return { type: "structured", notification: { sessionId: SESSION, runId: 1, event: { type: "code_progress", id: CALL, index, call } as never } }
}

function cellChange(cell: string, kind: SheetCell["kind"], input: string, value: SheetCell["value"], before?: SheetCell["before"]): SheetCell {
  return { sheet: STAND_IN_SHEETS[0], cell, kind, input, value, ...(before ? { before } : {}) }
}

/** The call `index` of the turn, which took the workbook from the version `from` to `to`. */
function sheetWrite(index: number, from: string, to: string, changed: SheetCell[]): ChatEvent {
  const made: SheetOutput = { action: "set", path: `${ROOT}/${BOOK}`, media: { sha256: to, bytes: 1 }, before_media: { sha256: from, bytes: STARTED_BYTES.length }, sheets: STAND_IN_SHEETS, changed, text: "" }
  return progress(index, { server: "sheet", tool: made.action, input: {}, status: "success", hosted: { tool: "sheet", effect: "mutating", output: { Sheet: made } } })
}

/** Has the session's turn raise the rent in one write and add food in a second, then `next`, which
 * by default ends it at `TURN_END`. */
function turnWroteBook(next = ended) {
  const events = [started, code, sheetWrite(0, STARTED, HALFWAY, [RAISED_RENT, BOLD_HEADING]), sheetWrite(1, HALFWAY, LEFT, [FOOD, TOTAL]), next]
  act(() => store.setState({ sessions: { [SESSION]: reduce(emptySession(SESSION, ROOT), events, TURN_END) } }))
}

/** The worktree with the workbook as the turn left it, and the version the turn started from in the
 * media store. */
function leftByTurn(): Disk {
  const disk = new Disk()
  disk.files.set(BOOK, { bytes: LOADED, hash: LEFT })
  disk.stored.set(STARTED, STARTED_BYTES)
  disk.hashes.set(String(STARTED_BYTES), STARTED)
  return disk
}

/** Has the page lay out as on a phone. */
function onAPhone() {
  const phone = maxWidthQuery(PHONE_LAYOUT_PX)
  const media = spyOn(window, "matchMedia").mockImplementation(
    (query) => ({ matches: query === phone, media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList
  )
  spies.push(media)
}

/** The notes file beside the workbook, holding `text`, or absent until a view writes it, and the
 * notes it holds. */
function notesFile(text: string | null = null) {
  const kept = { text, writes: 0 }
  const keep = async (_path: string, text: string) => {
    kept.text = text
    return { hash: `notes-${++kept.writes}` }
  }
  const client = {
    read: async (path: string) => {
      if (path !== NOTES_PATH || kept.text === null) throw new WorkbenchError(MISSING, "missing")
      const bytes = new TextEncoder().encode(kept.text).buffer
      return { status: 200, hash: `notes-${kept.writes}`, etag: "", binary: false, contentType: "application/json", contentRange: null, bytes }
    },
    write: keep,
    createFile: keep,
  }
  const workbench = { batch: { sequence: 0, moved: 0, paths: new Set<string>(), git: false, all: false } }
  const host = { client: client as unknown as HostedWorkbench["client"], workbench } as NotesHost
  return { host, sidecar: (): Sidecar | null => (kept.text === null ? null : (parseSidecar(kept.text)?.sidecar ?? null)) }
}

const changes = () => document.querySelector('[data-testid="sheet-changes"]')
const sheetNotes = () => document.querySelector('[data-testid="sheet-notes"]')
const dialog = () => document.querySelector('[role="dialog"]')
const attached = () => store.getState().drafts[SESSION]?.attachments ?? []
const noteField = (number: number) => document.querySelector<HTMLTextAreaElement>(`textarea[aria-label="${noteLabel(number)}"]`)

/** Why the view offers no revert, as the list says it, or null while it offers one. */
function revertReason(): string | null {
  const revert = button(REVERT_CHANGES)
  return revert.disabled ? (document.getElementById(revert.getAttribute("aria-describedby") ?? "")?.textContent ?? null) : null
}

/** Types `text` into the note `number`, and leaves its field, which saves it. */
async function writeNote(number: number, text: string) {
  const field = noteField(number)!
  await act(async () => {
    field.focus()
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field, text)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => field.blur())
  await settle()
}

test("the call's cells show until the engine has the stored version, then the workbook shows read-only", async () => {
  const { fetch, release } = serve(workbook())
  mount()

  expect(status()).toBe(LOADING_WORKBOOK)
  expect(grid()).not.toBeNull()
  release()
  await settled(() => engine() !== null)

  expect(status()).toBe(STORED_VERSION)
  expect(grid()).toBeNull()
  expect(shownEngine.draws.at(-1)).toMatchObject({ canEdit: false, themeVariables: undefined })
  expect(shownEngine.draws.at(-1)?.rootContainer).toBeInstanceOf(HTMLElement)
  expect(String(fetch.mock.calls[0]?.[0])).toBe(`/api/n/self/media/${HASH}/sheet`)
})

test("the features the engine left out are named", async () => {
  serve(workbook(DROPPED)).release()
  mount()
  await settled(() => engine() !== null)

  expect(status()).toBe(`${SHOWN_WITHOUT} ${DROPPED}`)
})

test.each<[string, SheetMedia, string]>([
  ["a stored version", ITEM, STORED_VERSION],
  ["a worktree file opened read-only", FILE_ITEM, READ_ONLY],
])("%s says why the server would refuse to save it, and stays read-only", async (_name, item, reason) => {
  serve(workbook("", SAVE_REFUSAL)).release()
  mount(item)
  await settled(() => engine() !== null)

  expect([refusedSave(), status(), canEdit()]).toEqual([`${SAVE_REFUSED} ${SAVE_REFUSAL}.`, reason, false])
})

test("a workbook that did not load says why, and Retry loads it again", async () => {
  serve(new Response(SERVER_ERROR, { status: 500 }), workbook()).release()
  mount()
  await settled(() => status() === SERVER_ERROR)
  expect(grid()).not.toBeNull()

  await act(async () => button(RETRY).click())
  await settled(() => engine() !== null)
  expect(status()).toBe(STORED_VERSION)
})

test("the engine's model is freed once the viewer goes", async () => {
  serve(workbook()).release()
  mount()
  await settled(() => engine() !== null)
  expect(shownEngine.freed).toBe(0)

  act(() => mounted.pop()!.unmount())
  expect(shownEngine.freed).toBe(1)
})

test("the dark theme gives the engine its dark palette", async () => {
  setTheme("dark")
  serve(workbook()).release()
  mount()
  await settled(() => engine() !== null)

  expect(shownEngine.draws.at(-1)?.themeVariables).toBe(darkThemeVariables)
})

test("a worktree file opens as it is on disk, and an edit saves to it a second after, over the version the view loaded", async () => {
  const disk = new Disk()
  await opened(disk)
  expect(disk.reads).toEqual([`/api/n/self/worktrees/${WORKTREE}/sheet?path=${BOOK}`])
  expect([status(), canEdit()]).toEqual([SAVED, true])

  await edit(7)
  expect(status()).toBe(UNSAVED)
  await elapse(SAVE_DELAY_MS - 1)
  expect(disk.saves).toEqual([])

  await elapse(1)
  expect(disk.saves).toEqual([{ path: BOOK, base: "h1", bytes: [...LOADED, 7] }])
  expect(status()).toBe(SAVED)
  await edit(8)
  await elapse(SAVE_DELAY_MS)
  expect(disk.saves.at(-1)).toEqual({ path: BOOK, base: "h2", bytes: [...LOADED, 7, 8] })
})

test("a save and a redraw of the view's host leave the engine as drawn, so the cell being typed in stays open", async () => {
  const disk = new Disk()
  const show = await opened(disk)
  const draws = shownEngine.draws.length

  await edit(7)
  await elapse(SAVE_DELAY_MS)
  show(disk.hash())
  await elapse(RELOAD_DELAY_MS)
  expect(disk.saves).toHaveLength(1)
  expect(shownEngine.draws).toHaveLength(draws)
})

test("a change in the room the grid has makes IronCalc fit the grid to it as at a window resize, which keeps the cell being typed in open", async () => {
  const original = globalThis.ResizeObserver
  let resized = () => {}
  globalThis.ResizeObserver = class {
    constructor(callback: ResizeObserverCallback) {
      resized = () => callback([], this)
    }
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  const resizes: Event[] = []
  const hear = (event: Event) => void resizes.push(event)
  window.addEventListener("resize", hear)
  spies.push({
    mockRestore: () => {
      globalThis.ResizeObserver = original
      window.removeEventListener("resize", hear)
    },
  })
  await opened(new Disk())

  act(() => resized())
  expect(resizes).toHaveLength(1)
  expect(shownEngine.escapes).toBe(0)
})

test("the change the view's own save made leaves the view as it is, and another change reloads it on the cell it had", async () => {
  const disk = new Disk()
  const show = await opened(disk)
  await edit(7)
  await elapse(SAVE_DELAY_MS)
  const edited = shownModel()
  show(disk.hash())
  await elapse(RELOAD_DELAY_MS)
  expect(disk.reads).toHaveLength(1)
  expect(shownModel()).toBe(edited)

  edited!.view = PICKED_VIEW
  show(disk.write(BOOK, OUTSIDE_EDIT))
  await elapse(RELOAD_DELAY_MS)
  expect(disk.reads).toHaveLength(2)
  expect([...shownModel()!.bytes]).toEqual(OUTSIDE_EDIT)
  expect(shownModel()!.view).toEqual(PICKED_VIEW)
  expect(shownEngine.freed).toBe(1)
})

test.each<[string, number[], number[], string | undefined]>([
  ["reloads it", [], LOADED, undefined],
  ["leaves the edits that wait, whose save then stops at a conflict", [8], [...LOADED, 7, 8], CHANGED_ON_DISK],
])("a file back at a version the view saved over %s", async (_name, waiting, shown, refusal) => {
  const disk = new Disk()
  disk.hashes.set(String(LOADED), disk.hash())
  const show = await opened(disk)
  await edit(7)
  await elapse(SAVE_DELAY_MS)
  show(disk.hash())
  await edit(...waiting)
  show(disk.write(BOOK, LOADED))
  await elapse(SAVE_DELAY_MS)

  expect([...shownModel()!.toBytes()]).toEqual(shown)
  expect(conflict()?.querySelector("p")?.textContent).toBe(refusal)
})

test("a change on disk leaves the edits that wait for their save, which then stops at a conflict that holds every later edit", async () => {
  const disk = new Disk()
  const show = await opened(disk)
  await edit(7)
  show(disk.write(BOOK, OUTSIDE_EDIT))
  await elapse(RELOAD_DELAY_MS)
  expect(disk.reads).toHaveLength(1)

  await elapse(SAVE_DELAY_MS)
  expect(disk.saves).toEqual([{ path: BOOK, base: "h1", bytes: [...LOADED, 7] }])
  expect(conflict()?.querySelector("p")?.textContent).toBe(CHANGED_ON_DISK)
  expect(status()).toBe(NOT_SAVED)

  await edit(8)
  await elapse(SAVE_DELAY_MS)
  expect(disk.saves).toHaveLength(1)
  expect(canEdit()).toBe(true)
})

/** Opens the workbook, edits it, and has another program change it before the edit saves. */
async function conflicted(disk: Disk) {
  const show = await opened(disk)
  await edit(7)
  show(disk.write(BOOK, OUTSIDE_EDIT))
  await elapse(SAVE_DELAY_MS)
  await settled(() => conflict() !== null)
  return show
}

async function confirm(action: string) {
  const dialog = document.querySelector('[role="dialog"]')!
  await act(async () => button(action, dialog).click())
  await settle()
}

/** Makes the edit `value` in the shown engine once the view notes the version `hash`, a task
 * before it hands that version to a new engine, and runs the saver's own poll then when `polled`. */
function editAsNoted(hash: string, value: number, polled: boolean) {
  const note = stops.hold
  const noted = spyOn(stops, "hold").mockImplementation((view, file, version, ...rest) => {
    const written = note(view, file, version, ...rest)
    if (version === hash) {
      noted.mockRestore()
      shownModel()!.edit(value)
      if (polled) jest.advanceTimersByTime(EDIT_POLL_MS)
    }
    return written
  })
  spies.push(noted)
}

const POLLS: [string, boolean][] = [
  ["", false],
  [", which the saver's own poll takes,", true],
]

test.each<[string, string, (disk: Disk) => Promise<unknown>, number[]]>(
  POLLS.flatMap(([taken, polled]) => [
    [
      "a reload at a change on disk",
      taken,
      async (disk) => {
        const show = await opened(disk)
        editAsNoted(disk.write(BOOK, OUTSIDE_EDIT), 8, polled)
        show(disk.hash())
        await elapse(RELOAD_DELAY_MS)
      },
      [...LOADED, 8],
    ],
    [
      "Reload",
      taken,
      async (disk) => {
        await conflicted(disk)
        editAsNoted(disk.hash(), 8, polled)
        await act(async () => button(RELOAD, conflict()!).click())
        await confirm(RELOAD)
      },
      [...LOADED, 7, 8],
    ],
  ]),
)("an edit made as %s notes the version it opens%s keeps the engine that holds it, which never says Saved", async (_name, _taken, reload, held) => {
  const disk = new Disk()
  await reload(disk)

  expect([...shownModel()!.toBytes()]).toEqual(held)
  expect(shownEngine.freed).toBe(0)
  await elapse(SAVE_DELAY_MS)
  expect(conflict()?.querySelector("p")?.textContent).toBe(CHANGED_ON_DISK)
  expect(status()).toBe(NOT_SAVED)
})

test("an edit made while Reload reads the file on disk keeps the engine that holds it, which never says Saved", async () => {
  const disk = new Disk()
  await conflicted(disk)
  const answer = disk.holdReads()
  await act(async () => button(RELOAD, conflict()!).click())
  await confirm(RELOAD)
  shownModel()!.edit(8)
  answer()
  await settle()

  expect([...shownModel()!.toBytes()]).toEqual([...LOADED, 7, 8])
  expect(shownEngine.freed).toBe(0)
  await elapse(SAVE_DELAY_MS)
  expect(status()).toBe(NOT_SAVED)
})

test("Reload asks first, then drops the edits for the file on disk", async () => {
  const disk = new Disk()
  await conflicted(disk)
  shownModel()!.edit(8)

  await act(async () => button(RELOAD, conflict()!).click())
  expect(document.querySelector('[role="dialog"]')?.textContent).toContain(RELOAD_TITLE)
  await confirm(RELOAD)

  expect([...shownModel()!.toBytes()]).toEqual(OUTSIDE_EDIT)
  expect(conflict()).toBeNull()
  expect(status()).toBe(SAVED)
  await edit(9)
  await elapse(SAVE_DELAY_MS)
  expect(disk.saves.at(-1)).toEqual({ path: BOOK, base: "h2", bytes: [...OUTSIDE_EDIT, 9] })
})

test("Save as copy offers a name its folder lacks, writes the edits there as a new file, and shows the file on disk", async () => {
  const disk = new Disk()
  disk.write(FIRST_COPY, LOADED)
  await conflicted(disk)

  await act(async () => button(SAVE_AS_COPY, conflict()!).click())
  await settled(() => document.querySelector('[role="dialog"] input') !== null)
  expect(document.querySelector<HTMLInputElement>('[role="dialog"] input')?.value).toBe(SECOND_COPY)
  await confirm(SAVE_COPY)

  expect(disk.saves.at(-1)).toEqual({ path: SECOND_COPY, base: null, bytes: [...LOADED, 7] })
  expect(disk.files.get(SECOND_COPY)?.bytes).toEqual([...LOADED, 7])
  expect([...shownModel()!.bytes]).toEqual(OUTSIDE_EDIT)
  expect(conflict()).toBeNull()
})

test("while the view takes edits, a prompt to any session first saves them, even one the view has not seen yet, and is refused when the file refuses them", async () => {
  const held = new Map<string, { scope: GateScope; flush: Flush }>()
  store.setState({
    flushBeforeSend: (scope, key, flush) => {
      held.set(key, { scope, flush })
      return () => held.delete(key)
    },
  })
  const flush = () => [...held.values()][0].flush()
  const disk = new Disk()
  const show = await opened(disk)
  expect([...held.values()].map(({ scope }) => scope)).toEqual([EVERY_SESSION])
  await act(flush)
  expect(disk.saves).toEqual([])

  shownModel()!.edit(7)
  await act(flush)
  expect(disk.saves).toEqual([{ path: BOOK, base: "h1", bytes: [...LOADED, 7] }])

  await edit(8)
  show(disk.write(BOOK, OUTSIDE_EDIT))
  let refusal: unknown = null
  await act(() => flush().catch((error: unknown) => void (refusal = error)))
  expect(refusal).toEqual(new Error(CHANGED_REASON))
})

test("a read-only view holds no prompt", async () => {
  const held: string[] = []
  store.setState({
    flushBeforeSend: (_scope, key) => {
      held.push(key)
      return () => {}
    },
  })
  serve(workbook()).release()
  mount()
  await settled(() => engine() !== null)

  expect(held).toEqual([])
})

test("an agent's sheet call that writes the workbook makes the view read-only with Stop until the call ends, and the view loads the version it left and takes edits while the turn goes on", async () => {
  const stopped: string[] = []
  store.setState({ stop: (sessionId) => void stopped.push(sessionId) })
  const disk = new Disk()
  const show = await opened(disk)

  runningTurn()
  await settle()
  expect([status(), canEdit()]).toEqual([AGENT_EDITING, false])
  await act(async () => button(STOP).click())
  expect(stopped).toEqual([SESSION])

  show(disk.write(BOOK, OUTSIDE_EDIT))
  await elapse(RELOAD_DELAY_MS)
  expect([[...shownModel()!.bytes], canEdit()]).toEqual([OUTSIDE_EDIT, false])

  runningTurn(progress(0, { ...RUNNING_WRITE, status: "success", hosted: { ...RUNNING_WRITE.hosted, output: { Sheet: { action: "write", path: `${ROOT}/${BOOK}`, media: { sha256: disk.hash(), bytes: 1 }, sheets: STAND_IN_SHEETS, text: "" } } } }))
  await elapse(RELOAD_DELAY_MS)
  expect([status(), canEdit()]).toEqual([SAVED, true])
  expect(disk.reads).toHaveLength(3)
})

test("an edit made just before an agent's call makes the view read-only is saved at once", async () => {
  const disk = new Disk()
  await opened(disk)

  shownModel()!.edit(7)
  runningTurn()
  await settle()
  expect(canEdit()).toBe(false)
  expect(disk.saves).toEqual([{ path: BOOK, base: "h1", bytes: [...LOADED, 7] }])
})

test("an agent call about to work on the workbook has the view save its edits at once", async () => {
  const disk = new Disk()
  await opened(disk)

  await edit(7)
  await act(() => saveEditors(SELF_NODE, [`${ROOT}/${BOOK}`]))
  expect(disk.saves).toEqual([{ path: BOOK, base: "h1", bytes: [...LOADED, 7] }])
})

test("an agent call about to work on the workbook waits until the file holds the edits made while the view's save was on its way", async () => {
  const disk = new Disk()
  await opened(disk)
  const answer = disk.holdSaves()

  await edit(7)
  let saved = false
  const asked = saveEditors(SELF_NODE, [`${ROOT}/${BOOK}`]).then(() => (saved = true))
  await settle()
  await edit(8)
  answer()
  await act(() => asked)
  expect(saved).toBe(true)
  expect(disk.files.get(BOOK)?.bytes).toEqual([...LOADED, 7, 8])
})

test("a workbook the server would refuse to save says why and stays editable, a save that still holds the formula is not saved, and the notice goes once one is", async () => {
  const disk = new Disk()
  disk.saveRefused = SAVE_REFUSAL
  await opened(disk)
  expect([refusedSave(), status(), canEdit()]).toEqual([`${SAVE_REFUSED} ${SAVE_REFUSAL}.`, SAVED, true])

  await edit(7)
  await elapse(SAVE_DELAY_MS)
  expect(status()).toBe(`${NOT_SAVED}: ${SAVE_REFUSAL}`)
  expect(disk.files.get(BOOK)?.bytes).toEqual(LOADED)

  disk.saveRefused = ""
  await act(async () => button(RETRY).click())
  await settle()
  expect([refusedSave(), status()]).toEqual([undefined, SAVED])
  expect(disk.files.get(BOOK)?.bytes).toEqual([...LOADED, 7])
})

test("a read-only copy of a workbook past the browser's engine says why in place of why a save is refused, and never saves", async () => {
  const disk = new Disk()
  disk.readOnly = READ_ONLY_NOTICE
  disk.saveRefused = SAVE_REFUSAL
  await opened(disk)
  await edit(7)
  await elapse(SAVE_DELAY_MS)

  expect([status(), readOnlyNotice(), refusedSave(), canEdit()]).toEqual([READ_ONLY_COPY, READ_ONLY_NOTICE, undefined, false])
  expect(disk.saves).toEqual([])
})

test("a formula past what the browser's engine takes never reaches it, and the view says why until dismissed", async () => {
  const disk = new Disk()
  await opened(disk)
  act(() => expect(() => shownModel()!.setUserInput(0, 1, 1, DEEP_FORMULA)).toThrow())

  expect(formulaRefused()).toStartWith(FORMULA_REFUSED)
  expect(shownModel()!.getCellContent(0, 1, 1)).toBe("")
  await act(async () => button(DISMISS).click())
  expect(formulaRefused()).toBeUndefined()
})

test("a switch to a locale the viewer can't check formulas under never reaches the engine, and the view says why without a formula to copy", async () => {
  await opened(new Disk())
  act(() => expect(() => shownModel()!.setLocale(DECIMAL_COMMA_LOCALE)).toThrow())

  expect(formulaRefused()).toBe(`${settingRefused(DECIMAL_COMMA_LOCALE)}.`)
  expect([...document.querySelectorAll('[data-testid="sheet-formula-refused"] button')].map((shown) => shown.textContent)).toEqual([DISMISS])
})

test("a view whose engine traps says so in place of the grid, never says Saved for edits the engine kept, and Reload opens the file on a new engine", async () => {
  const disk = new Disk()
  await opened(disk)
  const starts = shownEngine.started
  const [trapped] = shownEngine.models
  await edit(7)
  trapped.edit(8)

  await trapIn(0)
  await elapse(SAVE_DELAY_MS)

  expect([status(), engine(), stoppedText()?.includes(STOPPED_LOST)]).toEqual([STOPPED, null, true])
  expect(() => button(ADD_SELECTION)).toThrow()
  expect(disk.saves).toEqual([])
  expect([trapped.forgotten, shownEngine.freed]).toEqual([true, 0])
  await act(async () => button(RELOAD, stoppedPanel()!).click())
  await settled(() => engine() !== null)
  expect([status(), stoppedPanel(), shownEngine.started, shownEngine.models.length]).toEqual([SAVED, null, starts + 1, 2])
})

test("a trap in one view's engine stops that view alone, while another view of the file goes on editing and saving", async () => {
  const disk = new Disk()
  await opened(disk)
  mountLive(disk.hash())
  await settled(() => shownEngine.models.length === 2)
  const [, other] = shownEngine.models

  await trapIn(0)
  other.edit(7)
  await elapse(EDIT_POLL_MS + SAVE_DELAY_MS)
  await elapse(RELOAD_DELAY_MS)

  expect(statuses()).toEqual([STOPPED, SAVED])
  expect(disk.saves).toEqual([{ path: BOOK, base: "h1", bytes: [...LOADED, 7] }])
  expect([disk.reads.length, shownEngine.models.length]).toEqual([2, 2])
})

test("an engine that traps while IronCalc draws stops its view, and the page goes on", async () => {
  await opened(new Disk())
  shownEngine.models[0].trapping = true

  await act(async () => setTheme("dark"))

  expect([status(), stoppedText()?.endsWith(STOPPED_RELOAD)]).toEqual([STOPPED, true])
  expect(takeCrashes()).toHaveLength(1)
})

/** Opens the worktree's workbook, has its engine trap, and closes the view, as a page reload does. */
async function trappedAndClosed(disk: Disk) {
  await opened(disk)
  await trapIn(0)
  await settle()
  act(() => mounted.pop()!.unmount())
}

test("a version of the workbook that stopped its engine opens next time to a notice, and Open anyway opens it", async () => {
  const disk = new Disk()
  await trappedAndClosed(disk)
  const [starts, models] = [shownEngine.started, shownEngine.models.length]

  mountLive(disk.hash())
  await settled(() => heldNotice() !== null)
  expect([status(), engine(), shownEngine.started, shownEngine.models.length]).toEqual([NOT_OPENED, null, starts, models])

  await act(async () => button(OPEN_ANYWAY).click())
  await settled(() => engine() !== null)
  expect([status(), heldNotice(), shownEngine.started]).toEqual([SAVED, null, starts + 1])
})

/** Has the page's storage refuse every write, as a full one does, until the function this answers
 * runs or the test ends. */
function fillStorage(): () => void {
  const own = Object.getOwnPropertyDescriptor(window, "localStorage")!
  const full = new Proxy(localStorage, {
    get: (target, property) => {
      if (property === "setItem")
        return () => {
          throw new DOMException(STORAGE_FULL, QUOTA_EXCEEDED)
        }
      const value: unknown = Reflect.get(target, property)
      return typeof value === "function" ? value.bind(target) : value
    },
  })
  Object.defineProperty(window, "localStorage", { configurable: true, get: () => full })
  const restore = () => Object.defineProperty(window, "localStorage", own)
  spies.push({ mockRestore: restore })
  return restore
}

test("on a page whose storage takes no writes, Open anyway opens the version that stopped its engine, and the view says it goes without its note until storage takes one", async () => {
  const disk = new Disk()
  await trappedAndClosed(disk)
  const restore = fillStorage()

  const show = mountLive(disk.hash())
  await settled(() => heldNotice() !== null)
  await act(async () => button(OPEN_ANYWAY).click())
  await settled(() => engine() !== null)
  expect([status(), heldNotice(), unnoted()]).toEqual([SAVED, null, UNNOTED])

  await edit(7)
  await elapse(SAVE_DELAY_MS)
  expect([disk.saves.length, status()]).toEqual([1, SAVED])

  restore()
  show(disk.write(BOOK, OUTSIDE_EDIT))
  await elapse(RELOAD_DELAY_MS)
  await settled(() => shownModel()?.bytes.join() === OUTSIDE_EDIT.join())
  expect([status(), unnoted()]).toEqual([SAVED, undefined])
})

test.each<[string, () => void]>([
  ["the back-forward cache", () => window.dispatchEvent(Object.assign(new Event("pageshow"), { persisted: true }))],
  ["being frozen", () => document.dispatchEvent(new Event("resume"))],
])("a view whose note storage refuses as the page comes back from %s says it goes without its note until storage takes one", async (_away, comeBack) => {
  const disk = new Disk()
  await opened(disk)
  expect(unnoted()).toBeUndefined()
  window.dispatchEvent(Object.assign(new Event("pagehide"), { persisted: true }))
  const restore = fillStorage()

  await act(async () => comeBack())
  expect(unnoted()).toBe(UNNOTED)
  restore()
  await act(async () => comeBack())
  expect(unnoted()).toBeUndefined()
})

test("a workbook that stopped its engine opens as usual once the file changes", async () => {
  const disk = new Disk()
  await trappedAndClosed(disk)
  disk.write(BOOK, OUTSIDE_EDIT)

  mountLive(disk.hash())
  await settled(() => engine() !== null)
  expect([status(), heldNotice(), shownModel()?.bytes]).toEqual([SAVED, null, new Uint8Array(OUTSIDE_EDIT)])
})

test("a held version opens as usual once the file moves on while the view shows it", async () => {
  const disk = new Disk()
  await trappedAndClosed(disk)
  const show = mountLive(disk.hash())
  await settled(() => heldNotice() !== null)

  show(disk.write(BOOK, OUTSIDE_EDIT))
  await elapse(RELOAD_DELAY_MS)
  await settled(() => engine() !== null)
  expect([status(), heldNotice(), shownModel()?.bytes]).toEqual([SAVED, null, new Uint8Array(OUTSIDE_EDIT)])
})

test("an engine that stops after a save holds back the version the save wrote", async () => {
  const disk = new Disk()
  await opened(disk)
  await edit(7)
  await elapse(SAVE_DELAY_MS)
  await trapIn(0)
  await settle()
  act(() => mounted.pop()!.unmount())

  mountLive(disk.hash())
  await settled(() => heldNotice() !== null)
  expect(status()).toBe(NOT_OPENED)
})

test("an engine that stops as it opens a version the file changed to holds back that version, and the view's note names no other", async () => {
  const disk = new Disk()
  const show = await opened(disk)
  const noted = spyOn(stops, "hold")
  const push = shownEngine.models.push.bind(shownEngine.models)
  spies.push(
    noted,
    spyOn(shownEngine.models, "push").mockImplementation((...models) => {
      if (String(models[0]!.bytes) === String(OUTSIDE_EDIT)) throw new WebAssembly.RuntimeError()
      return push(...models)
    })
  )

  show(disk.write(BOOK, OUTSIDE_EDIT))
  await elapse(RELOAD_DELAY_MS)
  await settled(() => stoppedPanel() !== null)
  expect(JSON.parse(localStorage.getItem(ENGINE_STOPS_KEY)!).map(({ hash }: { hash: string }) => hash)).toEqual([disk.hash()])
  expect(noted.mock.calls.map(([, , hash]) => hash)).toEqual([disk.hash()])
})

test("a view notes a version before its engine opens it, keeps the note on the version it last saved, and takes it away as it goes", async () => {
  const disk = new Disk()
  const notedAtOpen: number[] = []
  const push = shownEngine.models.push.bind(shownEngine.models)
  spies.push(
    spyOn(shownEngine.models, "push").mockImplementation((...models) => {
      notedAtOpen.push(engineNotes().length)
      return push(...models)
    })
  )
  await opened(disk)
  const notedHash = () => JSON.parse(engineNotes()[0]![1]).hash

  expect([notedAtOpen, notedHash()]).toEqual([[1], disk.hash()])
  await edit(7)
  await elapse(SAVE_DELAY_MS)
  expect([disk.saves.length, notedHash()]).toEqual([1, disk.hash()])
  act(() => mounted.pop()!.unmount())
  expect(engineNotes()).toEqual([])
})

test("the version a page that ended left a note of opens to a notice, and Open anyway opens it", async () => {
  const disk = new Disk()
  await opened(disk)
  const [[, note]] = engineNotes()
  act(() => mounted.pop()!.unmount())
  localStorage.setItem(`${ENGINE_NOTE_KEY}ended-page:view`, note!)
  const starts = shownEngine.started

  mountLive(disk.hash())
  await settled(() => {
    jest.advanceTimersByTime(NOTE_ANSWER_MS)
    return heldNotice() !== null
  })
  expect([status(), engine(), shownEngine.started, engineNotes()]).toEqual([NOT_OPENED, null, starts, []])

  await act(async () => button(OPEN_ANYWAY).click())
  await settled(() => engine() !== null)
  expect(status()).toBe(SAVED)
})

test("once the engine every view shares stops, every view says so and only a page reload helps", async () => {
  let stopped = false
  const listeners: (() => void)[] = []
  spies.push(
    spyOn(sharedEngine, "stopped").mockImplementation(() => stopped),
    spyOn(sharedEngine, "subscribe").mockImplementation((listener) => {
      listeners.push(listener)
      return () => {}
    })
  )
  const disk = new Disk()
  await opened(disk)
  mountLive(disk.hash())
  await settled(() => shownEngine.models.length === 2)

  stopped = true
  act(() => listeners.forEach((listener) => listener()))

  expect(statuses()).toEqual([STOPPED, STOPPED])
  expect([...document.querySelectorAll('[data-testid="sheet-stopped"]')].map((panel) => [panel.querySelector("p")?.textContent?.endsWith(STOPPED_PAGE), panel.querySelector("button")])).toEqual([
    [true, null],
    [true, null],
  ])
  await settle()
  expect(JSON.parse(localStorage.getItem(ENGINE_STOPS_KEY)!).map(({ hash }: { hash: string }) => hash)).toEqual([disk.hash()])
})

test.each<[string, (disk: Disk) => void, string]>([
  ["a workbook with features a save would drop", (disk) => void (disk.dropped = DROPPED), `${SHOWN_WITHOUT} ${DROPPED}. ${WOULD_LOSE}`],
  ["a workbook on a phone", onAPhone, ON_A_PHONE],
])("%s stays read-only and says why", async (_name, arrange, reason) => {
  const disk = new Disk()
  arrange(disk)
  await opened(disk)
  await edit(7)
  await elapse(SAVE_DELAY_MS)

  expect([status(), canEdit()]).toEqual([reason, false])
  expect(disk.saves).toEqual([])
})

test("the first edit tells the view's host, and a hidden view keeps the edits it holds without drawing the grid", async () => {
  const disk = new Disk()
  let told = 0
  const show = await opened(disk, () => void told++)
  await edit(7)
  await edit(8)
  expect(told).toBe(1)
  const edited = shownModel()

  show(disk.hash(), false)
  expect(engine()).toBeNull()
  await elapse(SAVE_DELAY_MS)
  expect(disk.saves).toEqual([{ path: BOOK, base: "h1", bytes: [...LOADED, 7, 8] }])

  show(disk.hash())
  expect(engine()).not.toBeNull()
  expect(shownModel()).toBe(edited)
})

test("a save in one view of a file reloads the page's other views of it", async () => {
  const disk = new Disk()
  await opened(disk)
  mountLive(disk.hash())
  await settled(() => shownEngine.models.length === 2)
  const [saving] = shownEngine.models

  saving.edit(7)
  await elapse(EDIT_POLL_MS + SAVE_DELAY_MS)
  await elapse(RELOAD_DELAY_MS)

  expect(disk.reads).toHaveLength(3)
  expect(shownEngine.models.map((model) => [...model.toBytes()])).toEqual([[...LOADED, 7], LOADED, [...LOADED, 7]])
})

/** Whether the page asks before it is left. */
function leave(): boolean {
  const event = new Event("beforeunload", { cancelable: true })
  window.dispatchEvent(event)
  return event.defaultPrevented
}

test("leaving the page while edits wait asks first, even for one the view has not seen yet, and saves them", async () => {
  const disk = new Disk()
  await opened(disk)
  expect(leave()).toBe(false)

  shownModel()!.edit(7)
  expect(leave()).toBe(true)
  await settle()
  expect(disk.saves).toEqual([{ path: BOOK, base: "h1", bytes: [...LOADED, 7] }])
  expect(leave()).toBe(false)
})

/** Opens the workbook with the page's real send gate, and edits it without letting the view see
 * the edit. */
async function editedWithGate(disk: Disk) {
  const gate = createSendGate(() => () => undefined)
  store.setState({ flushBeforeSend: gate.register })
  await opened(disk)
  shownModel()!.edit(7)
  return gate
}

test("a view that goes saves the edits it holds, and until the file has them, a prompt to any session waits and leaving the page asks first", async () => {
  const disk = new Disk()
  const answer = disk.holdSaves()
  const gate = await editedWithGate(disk)

  act(() => mounted.pop()!.unmount())
  let passed = false
  void gate.pass(SESSION).then(() => (passed = true))
  await settle()
  expect(disk.saves).toEqual([{ path: BOOK, base: "h1", bytes: [...LOADED, 7] }])
  expect([passed, leave()]).toEqual([false, true])

  answer()
  await settle()
  expect([passed, gate.holds(SESSION), leave()]).toEqual([true, false, false])
})

test("a prompt sent while a going view's save is on its way is refused when the file refuses the save", async () => {
  const disk = new Disk()
  const gate = await editedWithGate(disk)
  disk.write(BOOK, OUTSIDE_EDIT)

  act(() => mounted.pop()!.unmount())
  await expect(gate.pass(SESSION)).rejects.toEqual(new Error(CHANGED_REASON))
  expect([gate.holds(SESSION), leave()]).toEqual([false, false])
})

/** Edits the workbook, edits it again while the save of the first edit is held, and shows the file
 * from another source, such as another node, until the engine shows what it loaded. Answers
 * how to let the held saves answer, and how to tell the view the file changed to a version. */
async function reopenedDuringSave(disk: Disk) {
  const show = await opened(disk)
  const answer = disk.holdSaves()
  await edit(7)
  await elapse(SAVE_DELAY_MS)
  await edit(8)
  const edited = shownModel()
  const elsewhere = { ...FILE, node: testNodeId("other") }
  show(disk.hash(), true, elsewhere)
  await settled(() => shownModel() !== edited)
  return { answer, changed: (version: string) => show(version, true, elsewhere) }
}

test("a view shown from another source while its save is on its way saves the edits made since over the version that save wrote", async () => {
  const disk = new Disk()
  const { answer } = await reopenedDuringSave(disk)

  answer()
  await settle()
  expect(disk.saves).toEqual([
    { path: BOOK, base: "h1", bytes: [...LOADED, 7] },
    { path: BOOK, base: "h2", bytes: [...LOADED, 7, 8] },
  ])
})

test("a view shown from another source while its save is on its way loads the version its last save wrote once the file has it", async () => {
  const disk = new Disk()
  const { answer, changed } = await reopenedDuringSave(disk)

  answer()
  await settle()
  changed(disk.hash())
  await elapse(RELOAD_DELAY_MS)
  expect([...shownModel()!.bytes]).toEqual([...LOADED, 7, 8])
})

test("a view shown from another source while its save is on its way keeps every edit in the page when the file refuses that save", async () => {
  const disk = new Disk()
  const { answer } = await reopenedDuringSave(disk)
  disk.write(BOOK, OUTSIDE_EDIT)
  const shown = toastsFromNow()

  answer()
  await settle()
  expect(disk.saves).toHaveLength(1)
  expect(keptEdits.all().map(({ bytes }) => [...bytes])).toEqual([[...LOADED, 7, 8]])
  expect(shown()).toMatchObject([{ type: "error", title: editsKept(BOOK) }])
})

/** Closes the view of the workbook, checks the page says its edits are not saved, and opens the
 * workbook again. */
async function reopened(disk: Disk) {
  const shown = toastsFromNow()
  act(() => mounted.pop()!.unmount())
  await settle()
  expect(shown()).toMatchObject([{ type: "error", title: editsKept(BOOK), description: KEPT_HINT, action: { label: OPEN } }])
  mountLive(disk.hash())
  await settled(() => kept() !== null)
}

test.each<[string, (disk: Disk) => Promise<unknown>]>([
  ["the file refused before the view went", conflicted],
  [
    "the file refuses as the view goes",
    async (disk) => {
      await opened(disk)
      shownModel()!.edit(7)
      disk.write(BOOK, OUTSIDE_EDIT)
    },
  ],
])("edits %s stay in the page, and the file's next view saves them as a copy and leaves the file as it is", async (_name, arrange) => {
  const disk = new Disk()
  await arrange(disk)
  await reopened(disk)
  expect(kept()?.querySelector("p")?.textContent).toBe(KEPT_CHANGED)

  await act(async () => button(SAVE_AS_COPY, kept()!).click())
  await settled(() => dialog()?.querySelector("input") != null)
  expect(dialog()?.textContent).toContain(KEPT_COPY_DESCRIPTION)
  await confirm(SAVE_COPY)

  expect(disk.saves).toEqual([
    { path: BOOK, base: "h1", bytes: [...LOADED, 7] },
    { path: FIRST_COPY, base: null, bytes: [...LOADED, 7] },
  ])
  expect(disk.files.get(BOOK)?.bytes).toEqual(OUTSIDE_EDIT)
  expect(kept()).toBeNull()
})

test("Discard asks first, then drops the edits a closed view kept and writes nothing", async () => {
  const disk = new Disk()
  await conflicted(disk)
  await reopened(disk)

  await act(async () => button(DISCARD, kept()!).click())
  expect(dialog()?.textContent).toContain(DISCARD_TITLE)
  await confirm(DISCARD)

  expect(kept()).toBeNull()
  expect(disk.saves).toHaveLength(1)
  expect(disk.files.get(BOOK)?.bytes).toEqual(OUTSIDE_EDIT)
})

test("the latest turn that wrote the workbook lists its changes beside the grid, under its session and when it ran, and a row selects its cell without drawing the grid anew", async () => {
  const disk = leftByTurn()
  turnWroteBook()
  await opened(disk)
  const list = changes()!
  expect(list.querySelector("h3")?.textContent).toBe(`${CHANGES} (4)`)
  expect(list.textContent).toContain(`${UNTITLED_SESSION} · ${formatTime(TURN_END)}`)

  const model = shownModel()!
  model.view = PICKED_VIEW
  const [draws, escapes] = [shownEngine.draws.length, shownEngine.escapes]
  await act(async () => list.querySelector<HTMLButtonElement>("li button")!.click())

  expect(model.view).toMatchObject({ sheet: 0, row: 2, column: 2, range: [2, 2, 2, 2] })
  expect(shownEngine.escapes).toBe(escapes + 1)
  expect(shownEngine.draws).toHaveLength(draws)
})

test("a row clicked as the view reloads selects its cell in the workbook the view goes on to show", async () => {
  const disk = leftByTurn()
  turnWroteBook()
  const show = await opened(disk)
  shownModel()!.view = PICKED_VIEW
  const row = changes()!.querySelector<HTMLButtonElement>("li button")!
  const { setTopLeftVisibleCell } = StandInModel.prototype
  let clicked = false
  const kept = spyOn(StandInModel.prototype, "setTopLeftVisibleCell").mockImplementation(function (this: StandInModel, ...cell) {
    setTopLeftVisibleCell.apply(this, cell)
    if (clicked) return
    clicked = true
    queueMicrotask(() => row.click())
  })
  spies.push(kept)

  show(disk.write(BOOK, OUTSIDE_EDIT))
  await elapse(RELOAD_DELAY_MS)

  expect(clicked).toBe(true)
  expect([...shownModel()!.bytes]).toEqual(OUTSIDE_EDIT)
  expect(shownModel()!.view).toMatchObject({ sheet: 0, row: 2, column: 2, range: [2, 2, 2, 2] })
})

test("a stored version lists the changes of its turn's calls up to the one that left it, with no revert", async () => {
  serve(workbook()).release()
  turnWroteBook()
  mount({ ...ITEM, source: { type: "media", sha256: HALFWAY, bytes: 1 } })
  await settled(() => engine() !== null)

  expect(changes()?.querySelector("h3")?.textContent).toBe(`${CHANGES} (2)`)
  expect(changes()?.textContent).not.toContain(REVERT_CHANGES)
})

test("Revert these changes asks first, then writes the version the turn started from over the one it left, and the view loads it", async () => {
  const disk = leftByTurn()
  turnWroteBook()
  await opened(disk)
  expect(revertReason()).toBeNull()

  await act(async () => button(REVERT_CHANGES).click())
  expect(dialog()?.textContent).toContain(REVERT_TITLE)
  await confirm(REVERT)

  expect(disk.fetched).toEqual([`/api/n/self/media/${STARTED}?in_session=${SESSION}`])
  expect(disk.writes).toEqual([{ path: BOOK, base: LEFT, bytes: STARTED_BYTES }])
  expect(dialog()).toBeNull()
  await elapse(RELOAD_DELAY_MS)
  expect([...shownModel()!.bytes]).toEqual(STARTED_BYTES)
  expect(revertReason()).toBe(REVERT_BLOCKS.reverted)
})

test("a revert the file refuses, as it changed meanwhile, writes nothing and says so", async () => {
  const disk = leftByTurn()
  turnWroteBook()
  await opened(disk)
  disk.write(BOOK, OUTSIDE_EDIT)

  await act(async () => button(REVERT_CHANGES).click())
  await confirm(REVERT)

  expect(dialog()?.querySelector('[role="alert"]')?.textContent).toBe(REVERT_REFUSED)
  expect(disk.files.get(BOOK)?.bytes).toEqual(OUTSIDE_EDIT)
})

test.each<[string, (disk: Disk, show: (version: string) => void) => Promise<void>, RevertBlock]>([
  [
    "the file changed after the turn",
    async (disk, show) => {
      show(disk.write(BOOK, OUTSIDE_EDIT))
      await elapse(RELOAD_DELAY_MS)
    },
    "changed",
  ],
  ["edits wait for their save", () => edit(7), "unsaved"],
  ["the turn writes the workbook still", async () => turnWroteBook(progress(2, RUNNING_WRITE)), "agent"],
])("while %s, the view offers no revert and says why", async (_name, arrange, blocked) => {
  const disk = leftByTurn()
  turnWroteBook()
  const show = await opened(disk)
  await arrange(disk, show)

  expect(revertReason()).toBe(REVERT_BLOCKS[blocked])
})

test("on a phone, a turn's changes show with no revert, and notes still take new ones", async () => {
  onAPhone()
  const disk = leftByTurn()
  turnWroteBook()
  await opened(disk, undefined, notesFile().host)
  await settle()

  expect(changes()).not.toBeNull()
  expect(revertReason()).toBe(REVERT_BLOCKS.phone)
  expect(button(ADD_NOTE).disabled).toBe(false)
})

test("Add selection adds the selected cells to the session, each with what is typed in it and what it shows", async () => {
  await opened(new Disk())
  const model = shownModel()!
  model.fill(1, 4, 3, "Rent")
  model.fill(1, 5, 4, "=C5*12", "14,400")
  model.fill(1, 9, 9, "Outside")
  model.view = PICKED_VIEW
  await act(async () => button(ADD_SELECTION).click())
  await settle()

  const block = [`Cells ${PICKED_RANGE} of "${ROOT}/${BOOK}". ${DATA_NOTE}:`, '- C4: "Rent"', "- D5: =C5*12 → 14,400"].join("\n")
  expect(attached()).toMatchObject([{ kind: "text", name: cellsName(BOOK, PICKED_RANGE), text: block }])
})

test("Add selection saves the view's edits before it adds the cells", async () => {
  const disk = new Disk()
  const savesWhenAttached: number[] = []
  const { addAttachments } = store.getState()
  store.setState({ addAttachments: (session, list) => (savesWhenAttached.push(disk.saves.length), addAttachments(session, list)) })
  await opened(disk)
  await edit(7)
  await act(async () => button(ADD_SELECTION).click())
  await settle()

  expect(disk.saves).toEqual([{ path: BOOK, base: "h1", bytes: [...LOADED, 7] }])
  expect(savesWhenAttached).toEqual([1])
  expect(attached()).toHaveLength(1)
})

test("Add selection adds nothing while the file refuses the view's edits, and says why", async () => {
  const disk = new Disk()
  await conflicted(disk)
  const shown = toastsFromNow()
  await act(async () => button(ADD_SELECTION).click())
  await settle()

  expect(attached()).toEqual([])
  expect(shown()).toMatchObject([{ type: "error", title: `${NOT_ATTACHED}: ${BOOK} changed on disk since it was opened` }])
})

test("Add note keeps a note on the selected cells beside the workbook, which a later view reads back and selects", async () => {
  const notes = notesFile()
  const disk = new Disk()
  disk.files.set(BOOK, { bytes: LOADED, hash: HASH })
  await opened(disk, undefined, notes.host)
  await settled(() => sheetNotes()?.textContent?.includes(NO_NOTES) === true)
  shownModel()!.view = PICKED_VIEW
  await act(async () => button(ADD_NOTE).click())
  await settle()
  await writeNote(1, NOTE_TEXT)

  expect(notes.sidecar()).toMatchObject({
    source: { name: BOOK, sha256: HASH, media: "sheet" },
    notes: [{ id: "n1", text: NOTE_TEXT, target: { type: "sheet", range: PICKED_RANGE }, marks: [] }],
  })

  act(() => mounted.pop()!.unmount())
  await opened(disk, undefined, notes.host)
  await settled(() => noteField(1)?.value === NOTE_TEXT)
  await act(async () => document.querySelector<HTMLButtonElement>(`button[aria-label="${goNoteLabel(SELECT, 1)}"]`)!.click())
  expect(shownModel()!.view).toMatchObject({ sheet: 1, row: 4, column: 3, range: [4, 3, 6, 5] })
})

test("Add note on a workbook whose notes file holds the most notes it takes says so, and writes nothing", async () => {
  const full: Sidecar = {
    format: SIDECAR_FORMAT,
    version: SIDECAR_VERSION,
    source: { name: BOOK, sha256: HASH, media: "sheet" },
    notes: Array.from({ length: MAX_MARKS }, (_, index) => ({ id: `n${index + 1}`, created: NOTE_CREATED, target: { type: "sheet", range: PICKED_RANGE }, marks: [] })),
  }
  const notes = notesFile(serializeSidecar(full))
  const disk = new Disk()
  disk.files.set(BOOK, { bytes: LOADED, hash: HASH })
  await opened(disk, undefined, notes.host)
  await settled(() => noteField(MAX_MARKS) !== null)
  const shown = toastsFromNow()
  await act(async () => button(ADD_NOTE).click())
  await settle()

  expect(shown()).toMatchObject([{ type: "error", title: NOTES_FULL }])
  expect(notes.sidecar()).toEqual(full)
})

test("once the workbook changes after its notes, they say so in a quiet line, and adding them tells the model", async () => {
  const notes = notesFile()
  const disk = new Disk()
  disk.files.set(BOOK, { bytes: LOADED, hash: HASH })
  const show = await opened(disk, undefined, notes.host)
  await settled(() => sheetNotes()?.textContent?.includes(NO_NOTES) === true)
  await act(async () => button(ADD_NOTE).click())
  await settle()
  expect(sheetNotes()?.textContent).not.toContain(NOTES_STALE)

  show(disk.write(BOOK, OUTSIDE_EDIT))
  await elapse(RELOAD_DELAY_MS)
  expect(sheetNotes()?.textContent).toContain(NOTES_STALE)
  await act(async () => button(ADD_NOTES).click())
  await settle()

  const [words] = attached()
  expect(words?.name).toBe(notesName(BOOK))
  expect(words?.kind === "text" && words.text).toContain("changed after these notes were made")
})
