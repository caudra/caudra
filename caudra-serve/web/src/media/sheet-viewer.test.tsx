import { afterEach, expect, spyOn, test } from "bun:test"
import { darkThemeVariables } from "@ironcalc/workbook"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { setTheme } from "#web/components/theme"
import { shownEngine } from "#web/test/ironcalc"
import type { SheetMedia } from "@/media/model"
import { SHEET_DROPPED_HEADER, SHEET_HASH_HEADER } from "@/media/sheet"
import SheetViewer, { LOADING_WORKBOOK, READ_ONLY, RETRY, SHOWN_WITHOUT } from "./sheet-viewer"

const HASH = "a".repeat(64)
const DROPPED = "charts, pivot tables"
const SERVER_ERROR = "The workbook did not convert."
const SETTLE_TIMEOUT_MS = 2000
const ITEM: SheetMedia = {
  kind: "sheet",
  title: "budget.xlsx",
  source: { type: "media", sha256: HASH, bytes: 1 },
  path: "/project/budget.xlsx",
  preview: { sheet: "Q1", range: "A1:B1", rows: [["Item", "Cost"]] }
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []
const servers: { mockRestore: () => void }[] = []

afterEach(() => {
  for (const server of servers.splice(0)) server.mockRestore()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  shownEngine.draws.length = 0
  shownEngine.freed = 0
  setTheme("system")
})

function workbook(dropped = ""): Response {
  return new Response(new Uint8Array([1]), { headers: { [SHEET_HASH_HEADER]: HASH, [SHEET_DROPPED_HEADER]: dropped } })
}

/** Answers each request with the next of `replies`, the first once `release` runs. */
function serve(...replies: Response[]) {
  let release = () => {}
  const gate = new Promise<void>((resolve) => (release = resolve))
  const fetch = spyOn(globalThis, "fetch").mockImplementation((async () => {
    await gate
    return replies.shift()!
  }) as unknown as typeof globalThis.fetch)
  servers.push(fetch)
  return { fetch, release }
}

function mount() {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(<SheetViewer item={ITEM} />))
}

const status = () => document.querySelector('[data-testid="sheet-viewer"] [role="status"]')?.textContent
const engine = () => document.querySelector('[data-testid="engine"]')
const grid = () => document.querySelector('[data-testid="sheet-grid"]')

async function settled(check: () => boolean) {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out")
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
  }
}

test("the call's cells show until the engine has the stored version, then the workbook shows read-only", async () => {
  const { fetch, release } = serve(workbook())
  mount()

  expect(status()).toBe(LOADING_WORKBOOK)
  expect(grid()).not.toBeNull()
  release()
  await settled(() => engine() !== null)

  expect(status()).toBe(READ_ONLY)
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

  await act(async () => [...document.querySelectorAll("button")].find((button) => button.textContent === RETRY)!.click())
  await settled(() => engine() !== null)
  expect(status()).toBe(READ_ONLY)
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
