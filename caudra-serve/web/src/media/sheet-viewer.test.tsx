import { afterEach, beforeEach, expect, jest, spyOn, test } from "bun:test"
import { darkThemeVariables } from "@ironcalc/workbook"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { setTheme } from "#web/components/theme"
import { maxWidthQuery, PHONE_LAYOUT_PX } from "#web/lib/breakpoints"
import { shownEngine, type StandInModel } from "#web/test/ironcalc"
import { emptySession, reduce } from "@/chat/reducer"
import type { ChatEvent } from "@/chat/types"
import type { FileSource, SheetMedia } from "@/media/model"
import { EXPECTED_HASH_FIELD, SHEET_DROPPED_HEADER, SHEET_HASH_HEADER, type LiveSheet } from "@/media/sheet"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { EVERY_SESSION, type Flush, type GateScope } from "@/store/send-gate"
import { EDIT_POLL_MS, SAVE_DELAY_MS } from "./sheet-saver"
import SheetViewer, { RELOAD_DELAY_MS } from "./sheet-viewer"
import {
  AGENT_EDITING,
  CHANGED_ON_DISK,
  LOADING_WORKBOOK,
  NOT_SAVED,
  ON_A_PHONE,
  RELOAD,
  RELOAD_TITLE,
  RETRY,
  SAVE_AS_COPY,
  SAVE_COPY,
  SAVED,
  SHOWN_WITHOUT,
  STOP,
  STORED_VERSION,
  UNSAVED,
  WOULD_LOSE,
} from "./sheet-words"

const HASH = "a".repeat(64)
const DROPPED = "charts, pivot tables"
const SERVER_ERROR = "The workbook did not convert."
const STALE = "The file changed since it was read; reload it before saving"
const EXISTS = "A file is already there."
const SETTLE_ROUNDS = 50
const SESSION = "s"
const PROMPT = "p"
const CALL = "code"
const ROOT = "/project"
const BOOK = "budget.xlsx"
const FIRST_COPY = "budget (copy).xlsx"
const SECOND_COPY = "budget (copy 2).xlsx"
const WORKTREE = "w1"
const LOADED = [1]
const OUTSIDE_EDIT = [5]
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

const started: ChatEvent = { type: "turn-started", promptId: PROMPT }
const ended: ChatEvent = { type: "turn-ended", promptId: PROMPT, stopReason: "end_turn", error: null }
const code: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call", toolCallId: CALL, title: "", status: "in_progress", _meta: { caudra: { toolName: "code" } } } }
const write: ChatEvent = {
  type: "structured",
  notification: {
    sessionId: SESSION,
    runId: 1,
    event: {
      type: "code_progress",
      id: CALL,
      index: 0,
      call: { server: "sheet", tool: "write", called_as: "sheet.write", input: { book: BOOK }, status: "running", hosted: { tool: "sheet", effect: "mutating" } },
    } as never,
  },
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []
const spies: { mockRestore: () => void }[] = []
let store: AppStore

beforeEach(() => {
  store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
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
  setTheme("system")
})

function workbook(dropped = ""): Response {
  return new Response(new Uint8Array(LOADED), { headers: { [SHEET_HASH_HEADER]: HASH, [SHEET_DROPPED_HEADER]: dropped } })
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
 * no longer holds is refused, and one without a version makes a new file. */
class Disk {
  readonly files = new Map<string, { bytes: number[]; hash: string }>([[BOOK, { bytes: LOADED, hash: "h1" }]])
  readonly reads: string[] = []
  readonly saves: Saved[] = []
  dropped = ""
  private versions = 1

  constructor() {
    const fetch = spyOn(globalThis, "fetch").mockImplementation(((input: string, init?: RequestInit) => this.serve(input, init)) as unknown as typeof globalThis.fetch)
    spies.push(fetch)
  }

  /** Writes the file `path` as another program would, answering its new hash. */
  write(path: string, bytes: number[]): string {
    const hash = `h${++this.versions}`
    this.files.set(path, { bytes, hash })
    return hash
  }

  hash(path = BOOK): string {
    return this.files.get(path)!.hash
  }

  private async serve(input: string, init: RequestInit = {}): Promise<Response> {
    const url = new URL(input, location.origin)
    const path = url.searchParams.get("path") ?? ""
    if (url.pathname.endsWith("/tree"))
      return Response.json({ entries: [...this.files.keys()].map((name) => ({ path: name, kind: "file", symlink: false, bytes: 1 })), truncated: false })
    if (!url.pathname.endsWith("/sheet")) return new Promise(() => undefined)
    const file = this.files.get(path)
    if (init.method !== "PUT") {
      this.reads.push(`${url.pathname}${url.search}`)
      return file
        ? new Response(new Uint8Array(file.bytes), { headers: { [SHEET_HASH_HEADER]: file.hash, [SHEET_DROPPED_HEADER]: this.dropped } })
        : new Response(SERVER_ERROR, { status: 404 })
    }
    const base = url.searchParams.get(EXPECTED_HASH_FIELD)
    const bytes = [...new Uint8Array(await new Response(init.body).arrayBuffer())]
    this.saves.push({ path, base, bytes })
    if (base === null) return file ? new Response(EXISTS, { status: 409 }) : Response.json({ hash: this.write(path, bytes) }, { status: 201 })
    if (file?.hash !== base) return new Response(STALE, { status: 412 })
    return Response.json({ hash: this.write(path, bytes) })
  }
}

function mount(item: SheetMedia = ITEM) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <SheetViewer item={item} />
      </StoreContext.Provider>
    )
  )
}

/** Shows the worktree's workbook as the Files tab does, telling `onEdit` of edits, and answers how
 * to tell the view the file changed to the version `hash`, or to hide it. */
function mountLive(hash: string, onEdit?: () => void) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  const show = (version: string, shown = true) => {
    const live: LiveSheet = { file: FILE, path: `${ROOT}/${BOOK}`, hash: version }
    act(() =>
      root.render(
        <StoreContext.Provider value={store}>
          <SheetViewer item={FILE_ITEM} live={live} shown={shown} onEdit={onEdit} />
        </StoreContext.Provider>
      )
    )
  }
  show(hash)
  return show
}

const status = () => document.querySelector('[data-testid="sheet-viewer"] [role="status"]')?.textContent
const engine = () => document.querySelector('[data-testid="engine"]')
const grid = () => document.querySelector('[data-testid="sheet-grid"]')
const conflict = () => document.querySelector('[data-testid="sheet-conflict"]')
const shownModel = () => shownEngine.draws.at(-1)?.model as unknown as StandInModel | undefined
const canEdit = () => shownEngine.draws.at(-1)?.canEdit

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
async function opened(disk: Disk, onEdit?: () => void) {
  jest.useFakeTimers()
  const show = mountLive(disk.hash(), onEdit)
  await settled(() => engine() !== null)
  return show
}

/** Makes edits in the engine, and lets the view see them. */
async function edit(...values: number[]) {
  for (const value of values) shownModel()!.edit(value)
  await elapse(EDIT_POLL_MS)
}

function runningTurn(...events: ChatEvent[]) {
  act(() => store.setState({ sessions: { [SESSION]: reduce(emptySession(SESSION, ROOT), [started, code, write, ...events]) } }))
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
}

async function confirm(action: string) {
  const dialog = document.querySelector('[role="dialog"]')!
  await act(async () => button(action, dialog).click())
  await settle()
}

test("Reload asks first, then drops the edits for the file on disk", async () => {
  const disk = new Disk()
  await conflicted(disk)

  await act(async () => button(RELOAD, conflict()!).click())
  expect(document.querySelector('[role="dialog"]')?.textContent).toContain(RELOAD_TITLE)
  await confirm(RELOAD)

  expect([...shownModel()!.bytes]).toEqual(OUTSIDE_EDIT)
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

test("while edits wait or save, a prompt to any session waits for their save, and is refused when the file refuses it", async () => {
  const held = new Map<string, { scope: GateScope; flush: Flush }>()
  store.setState({
    flushBeforeSend: (scope, key, flush) => {
      held.set(key, { scope, flush })
      return () => held.delete(key)
    },
  })
  const disk = new Disk()
  const show = await opened(disk)
  expect(held.size).toBe(0)

  await edit(7)
  const [first] = [...held.values()]
  expect(first.scope).toBe(EVERY_SESSION)
  await act(() => first.flush())
  expect(disk.saves).toEqual([{ path: BOOK, base: "h1", bytes: [...LOADED, 7] }])
  await settle()
  expect(held.size).toBe(0)

  await edit(8)
  show(disk.write(BOOK, OUTSIDE_EDIT))
  const [second] = [...held.values()]
  let refusal: unknown = null
  await act(() => second.flush().catch((error: unknown) => void (refusal = error)))
  expect(refusal).toEqual(new Error(`${BOOK} changed on disk since it was opened`))
})

test("an agent turn that writes the workbook makes the view read-only with Stop, reloads it at each change, and lets it go at its end", async () => {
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
  expect([...shownModel()!.bytes]).toEqual(OUTSIDE_EDIT)
  expect(canEdit()).toBe(false)

  runningTurn(ended)
  await elapse(RELOAD_DELAY_MS)
  expect([status(), canEdit()]).toEqual([SAVED, true])
  expect(disk.reads).toHaveLength(3)
})

test.each<[string, (disk: Disk) => void, string]>([
  ["a workbook with features a save would drop", (disk) => void (disk.dropped = DROPPED), `${SHOWN_WITHOUT} ${DROPPED}. ${WOULD_LOSE}`],
  [
    "a workbook on a phone",
    () => {
      const phone = maxWidthQuery(PHONE_LAYOUT_PX)
      const media = spyOn(window, "matchMedia").mockImplementation(
        (query) => ({ matches: query === phone, media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList
      )
      spies.push(media)
    },
    ON_A_PHONE,
  ],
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

test("leaving the page while edits wait asks first, and saves them", async () => {
  const disk = new Disk()
  await opened(disk)
  const leave = () => {
    const event = new Event("beforeunload", { cancelable: true })
    window.dispatchEvent(event)
    return event.defaultPrevented
  }
  expect(leave()).toBe(false)

  await edit(7)
  expect(leave()).toBe(true)
  await settle()
  expect(disk.saves).toEqual([{ path: BOOK, base: "h1", bytes: [...LOADED, 7] }])
  expect(leave()).toBe(false)
})

test("a view that goes saves the edits it holds", async () => {
  const disk = new Disk()
  await opened(disk)
  shownModel()!.edit(7)

  act(() => mounted.pop()!.unmount())
  await settle()
  expect(disk.saves).toEqual([{ path: BOOK, base: "h1", bytes: [...LOADED, 7] }])
})
