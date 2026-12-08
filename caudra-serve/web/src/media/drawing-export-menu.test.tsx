import { afterEach, beforeEach, expect, mock, spyOn, test } from "bun:test"
import { readFileSync } from "node:fs"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { Toaster } from "sonner"

import { toastsFromNow } from "#web/test/toasts"
import { Refused } from "@/lib/api"
import { testNodeId } from "@/test/ids"
import type { FileSource } from "@/media/model"
import { deckOptions, dispositionName, downloadDeck, DrawingExportMenu, EXPORT_UNAVAILABLE, exportRoute, slidePngName, useExports, type DeckExport } from "./drawing-export-menu"
import type { PrintOptions } from "./drawing-print"
import { EXPORT, EXPORT_HANDOUT, EXPORT_PDF, EXPORT_PDF_STEPS, EXPORT_PNGS, EXPORT_SLIDE_PNG, EXPORTING, NOT_EXPORTED } from "./drawing-words"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PNG_NAMES = JSON.parse(readFileSync(new URL("./fixtures/slide-png-names.json", import.meta.url), "utf8")) as { number: number; title: string; step: number | null; name: string }[]
const FILE: FileSource = { type: "file", path: "decks/talk.excalidraw", worktreeId: "tree 1" }
const FILE_STEM = "talk"
const LINKED = testNodeId("linked")
const TARGET = { tree: null, node: LINKED }
const EXPORT_URL = `/api/n/${LINKED}/worktrees/tree%201/drawing/export`
const SHOWN = { text: '{"elements":[]}', hash: "a".repeat(64) }
const PDF = deckOptions("pdf", "light")
const PNGS = deckOptions("pngs", "light")
const PDF_NAME = "talk.pdf"
const UNAVAILABLE = "No browser to print in"
const FAILED = "Slide 2 did not draw"
const TRIGGER = '[data-testid="drawing-export"]'
const SETTLE_ROUNDS = 20

const mounted: Root[] = []
let downloads: string[] = []

beforeEach(() => {
  downloads = []
  spyOn(URL, "createObjectURL").mockReturnValue("blob:export")
  spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) {
    downloads.push(this.download)
  })
})

afterEach(() => {
  mock.restore()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

test("a drawing exports from its worktree, naming its path in the body", () => {
  expect(exportRoute(FILE, TARGET)).toEqual({ url: EXPORT_URL, path: FILE.path })
})

test.each([
  [`attachment; filename="talk.pdf"; filename*=UTF-8''t%C3%A4lk.pdf`, "tälk.pdf"],
  [`attachment; filename="talk.pdf"`, "talk.pdf"],
  ["attachment; filename*=UTF-8''%E0%A4", null],
  ["attachment", null],
  [null, null],
])("the download of %p is named %p", (header, name) => {
  expect(dispositionName(header)).toBe(name)
})

test("a slide's PNG downloads by the name the server gives it", () => {
  expect(PNG_NAMES.map(({ number, title, step }) => slidePngName(number, title, step))).toEqual(PNG_NAMES.map(({ name }) => name))
})

test.each<[DeckExport, Record<string, unknown>]>([
  ["pdf", { options: PDF }],
  ["pngs", { options: PNGS, zip: true }],
])("a %s export posts the file's path, version and options, and downloads the answer by its name", async (kind, fields) => {
  const send = mock(async (_url: string, _init?: RequestInit) => new Response("%PDF", { headers: { "Content-Disposition": `attachment; filename="${PDF_NAME}"` } }))
  const print = mock(async () => {})

  expect(await downloadDeck(FILE, TARGET, SHOWN, deckOptions(kind, "light"), { send, print })).toBe("downloaded")

  const [url, init] = send.mock.calls[0]!
  expect(url).toBe(EXPORT_URL)
  expect(init?.method).toBe("POST")
  expect(JSON.parse(init?.body as string)).toEqual({ path: FILE.path, hash: SHOWN.hash, ...fields })
  expect(downloads).toEqual([PDF_NAME])
  expect(print).not.toHaveBeenCalled()
})

test("a server with no browser leaves a PDF to the page's print, named after the file", async () => {
  const send = mock(async () => {
    throw new Refused(UNAVAILABLE, 503, { error: UNAVAILABLE, reason: EXPORT_UNAVAILABLE })
  })
  const print = mock(async (_text: string, _options: PrintOptions, _name: string) => {})

  expect(await downloadDeck(FILE, TARGET, SHOWN, PDF, { send, print })).toBe("printed")
  expect(print.mock.calls).toEqual([[SHOWN.text, PDF, FILE_STEM]])
  expect(downloads).toEqual([])
})

test.each([
  ["PNGs from a server with no browser", PNGS, new Refused(UNAVAILABLE, 503, { error: UNAVAILABLE, reason: EXPORT_UNAVAILABLE })],
  ["a PDF the server failed", PDF, new Refused(FAILED, 422, { error: FAILED })],
  ["a PDF from a server that is down", PDF, new Refused(UNAVAILABLE, 503)],
])("%s fails the export", async (_, options, refusal) => {
  const print = mock(async () => {})
  const exported = downloadDeck(FILE, TARGET, SHOWN, options, {
    send: async () => {
      throw refusal
    },
    print,
  })

  await expect(exported).rejects.toBe(refusal)
  expect(print).not.toHaveBeenCalled()
})

type MenuProps = Omit<Parameters<typeof DrawingExportMenu>[0], "exports">

/** The menus of one open drawing, sharing its exports. */
function Menus({ menus }: { menus: MenuProps[] }) {
  const exports = useExports()
  return menus.map((props, index) => <DrawingExportMenu key={index} exports={exports} {...props} />)
}

function render(...menus: MenuProps[]) {
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  act(() =>
    root.render(
      <>
        <Toaster />
        <Menus menus={menus} />
      </>
    )
  )
}

const triggers = () => [...document.querySelectorAll<HTMLButtonElement>(TRIGGER)]
const trigger = () => triggers()[0]!
const items = () => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')]

async function open() {
  await act(async () => void trigger().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })))
}

async function settled(check: () => boolean) {
  for (let round = 0; !check(); round++) {
    if (round > SETTLE_ROUNDS) throw new Error("timed out")
    await act(async () => {
      await new Promise((resolve) => setImmediate(resolve))
    })
  }
}

test.each([
  ["a deck", true, false, [EXPORT_PDF, EXPORT_PDF_STEPS, EXPORT_HANDOUT, EXPORT_PNGS]],
  ["a slide in Present", false, true, [EXPORT_SLIDE_PNG]],
  ["a deck in Present", true, true, [EXPORT_PDF, EXPORT_PDF_STEPS, EXPORT_HANDOUT, EXPORT_PNGS, EXPORT_SLIDE_PNG]],
])("the menu of %s offers its exports", async (_, deck, slide, labels) => {
  render({ exportDeck: deck ? async () => {} : undefined, slidePng: slide ? async () => {} : undefined })
  await open()
  expect(items().map((item) => item.textContent)).toEqual(labels)
})

test("the menu stays open when the page moves focus out of it, as the editor does once it loads", async () => {
  const exportDeck = mock(async (_kind: DeckExport) => {})
  render({ exportDeck })
  const editor = document.body.appendChild(document.createElement("div"))
  editor.tabIndex = -1
  await open()

  await act(async () => editor.focus())
  await settled(() => document.activeElement === editor)

  expect(items().map((item) => item.textContent)).toEqual([EXPORT_PDF, EXPORT_PDF_STEPS, EXPORT_HANDOUT, EXPORT_PNGS])
  await act(async () => items()[0]!.click())
  expect(exportDeck.mock.calls).toEqual([["pdf"]])
})

test("the menu waits while an export runs, then offers exports again", async () => {
  let finish = () => {}
  const exportDeck = mock((_kind: DeckExport) => new Promise<void>((resolve) => (finish = resolve)))
  render({ exportDeck })
  await open()

  await act(async () => items()[1]!.click())

  expect(exportDeck.mock.calls).toEqual([["steps"]])
  expect(trigger().textContent).toBe(EXPORTING)
  expect(trigger().disabled).toBe(true)
  await act(async () => finish())
  await settled(() => trigger().textContent === EXPORT)
  expect(trigger().disabled).toBe(false)
})

test("the viewer's menu and Present's wait together while either exports", async () => {
  let finish = () => {}
  render({ exportDeck: () => new Promise<void>((resolve) => (finish = resolve)) }, { slidePng: async () => {} })
  await open()

  await act(async () => items()[0]!.click())

  expect(triggers().map(({ disabled, textContent }) => [disabled, textContent])).toEqual([
    [true, EXPORTING],
    [true, EXPORTING],
  ])
  await act(async () => finish())
  await settled(() => triggers().every(({ disabled }) => !disabled))
})

test("a failed export shows why in a toast", async () => {
  const toasts = toastsFromNow()
  render({
    exportDeck: async () => {
      throw new Error(FAILED)
    },
  })
  await open()

  await act(async () => items()[0]!.click())

  await settled(() => toasts().length > 0)
  expect(toasts().map((entry) => ("title" in entry ? entry.title : null))).toEqual([`${NOT_EXPORTED}: ${FAILED}`])
})
