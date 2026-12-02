import { afterEach, beforeEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { SIDE_LABELS } from "#web/binary/diff"
import type { BinarySource } from "#web/binary/source"
import { textSource } from "#web/binary/text-source"
import { notDrawn } from "#web/media/drawing-words"
import { resetShownDrawings, shownDrawings } from "#web/test/excalidraw"
import { compareTexts, notCompared } from "@/drawing/compare"
import { DRAWING_LIMITS } from "@/drawing/limits"
import { TOO_MANY_ELEMENTS, TOO_LARGE } from "@/drawing/scene"
import { diffFrame, drawingKind, sideNote, zoomFor, type DrawingSide } from "./drawing"
import { CHANGE_LABELS, CHANGES_LIST, DRAWING_CHANGES, DRAWING_MODE_LABELS, NO_ELEMENT_CHANGES, SHOW_ALL } from "./drawing-words"
import { DIFF_MODE_LABELS, setDiffMode } from "./kind"
import { VisualDiff } from "./visual-diff"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PATH = "scene.excalidraw"
const HEX = "the hex view"
const SOURCE = "the text diff"
const SUMMARY = "the changes told as text"
const SETTLE_TIMEOUT_MS = 5000
const HOSTILE = '<img src="x" onerror="alert(1)">'
const mounted: Root[] = []
const realCompare = drawingKind.compare

const shape = (id: string, extra: object = {}) => ({ id, type: "rectangle", x: 0, y: 0, width: 40, height: 20, strokeColor: "#1e1e1e", backgroundColor: "transparent", seed: 1, version: 1, versionNonce: 1, ...extra })
const file = (elements: object[]) => JSON.stringify({ type: "excalidraw", version: 2, elements, appState: { viewBackgroundColor: "#ffffff" }, files: {} })
const OLD = file([shape("kept"), shape("moved", { x: 100 }), shape("recolored", { x: 200 }), shape("gone", { x: 300 })])
const NEW = file([shape("kept"), shape("moved", { x: 140, y: 30, version: 2 }), shape("recolored", { x: 200, strokeColor: "#e03131", version: 2 }), shape("added", { x: 400 })])

beforeEach(() => {
  localStorage.clear()
  setDiffMode("drawing", "visual")
  resetShownDrawings()
  drawingKind.compare = async ({ old, new: next }) => compareTexts(old?.text ?? null, next?.text ?? null, SIDE_LABELS)
})

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  drawingKind.compare = realCompare
})

async function render(source: BinarySource, changes?: string) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<VisualDiff kind="drawing" source={source} changes={changes} text={SOURCE} hex={() => HEX} />))
}

async function settled(check: () => unknown) {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!check()) {
    if (Date.now() > deadline) throw new Error(`timed out: ${document.body.textContent}`)
    await act(async () => { await Bun.sleep(1) })
  }
}

const marks = (figure: string) => [...document.querySelectorAll<HTMLElement>(`figure[aria-label="${figure}"] [data-mark]`)]
const rows = () => [...document.querySelectorAll<HTMLButtonElement>(`ul[aria-label="${CHANGES_LIST}"] button`)]
const modes = () => [...document.querySelectorAll('[role="radiogroup"][aria-label="Drawing view"] [role="radio"]')].map(option => option.textContent)
const pictured = () => document.querySelectorAll(`figure[aria-label="${DRAWING_MODE_LABELS.changes}"] img`).length > 0

test("Visual lays every change over the new side, each kind marked its own way, and lists them", async () => {
  await render(textSource(PATH, OLD, NEW))
  await settled(() => rows().length > 0 && pictured())

  expect(marks(DRAWING_MODE_LABELS.changes).map(mark => mark.dataset.change)).toEqual(["changed", "changed", "added", "removed"])
  const byKind = (kind: string) => marks(DRAWING_MODE_LABELS.changes).find(mark => mark.dataset.change === kind)!.className
  expect([byKind("added"), byKind("changed"), byKind("removed")].map(name => [name.includes("--git-added"), name.includes("--git-modified"), name.includes("outline-destructive")])).toEqual([[true, false, false], [false, true, false], [false, false, true]])
  expect(marks(DRAWING_MODE_LABELS.changes).find(mark => mark.dataset.change === "removed")!.querySelector("img")).not.toBeNull()
  expect(rows().map(row => row.textContent)).toEqual([
    `${CHANGE_LABELS.changed}rectanglemoved +40, +30`,
    `${CHANGE_LABELS.changed}rectanglestroke colour #1e1e1e → #e03131`,
    `${CHANGE_LABELS.added}rectangle`,
    `${CHANGE_LABELS.removed}rectangle`,
  ])
  expect(document.querySelector(`section[aria-label="${DRAWING_CHANGES}"] [role="status"]`)!.textContent).toBe("2 changed, 1 added, 1 removed")
  expect(modes()).toEqual(Object.values(DRAWING_MODE_LABELS))
})

test("both sides are drawn on one frame at one scale, so 2-up, Swipe, and Onion skin line up", async () => {
  await render(textSource(PATH, `${OLD}\n`, `${NEW}\n`))
  await settled(() => shownDrawings.pictures.length === 2)

  const [old, next] = shownDrawings.pictures.map(({ config: { x, y, width, height, scale } }) => ({ x, y, width, height, scale: scale(width, height) }))
  expect(old).toEqual(next)
})

test("picking a change zooms both pictures to it, and Show all zooms out", async () => {
  await render(textSource(PATH, OLD, NEW))
  await settled(() => rows().length > 0)
  const zoom = () => document.querySelector<HTMLElement>("[data-zoom]")!.dataset.zoom

  await act(async () => rows()[2].click())
  expect([rows()[2].getAttribute("aria-pressed"), Number(zoom()) > 1, marks(DRAWING_MODE_LABELS.changes)[2].className.includes("ring-")]).toEqual(["true", true, true])

  const twoUp = [...document.querySelectorAll<HTMLElement>('[role="radio"]')].find(option => option.textContent === DRAWING_MODE_LABELS["2-up"])!
  await act(async () => twoUp.click())
  expect([...document.querySelectorAll<HTMLElement>("[data-zoom]")].map(stage => Number(stage.dataset.zoom) > 1)).toEqual([true, true])
  expect([marks(SIDE_LABELS.old).map(mark => mark.dataset.change), marks(SIDE_LABELS.new).map(mark => mark.dataset.change)]).toEqual([["changed", "changed", "removed"], ["changed", "changed", "added"]])

  await act(async () => [...document.querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent === SHOW_ALL)!.click())
  expect([...document.querySelectorAll<HTMLElement>("[data-zoom]")].map(stage => stage.dataset.zoom)).toEqual(["1", "1"])
})

test("an added drawing marks each element added and offers no overlay of the sides", async () => {
  await render(textSource(PATH, null, NEW))
  await settled(() => rows().length > 0)
  expect([rows().map(row => row.textContent?.startsWith(CHANGE_LABELS.added)), modes()]).toEqual([[true, true, true, true], [DRAWING_MODE_LABELS.changes, DRAWING_MODE_LABELS["2-up"]]])
})

test("a side past the picture limits says why, and the change list and Source stay", async () => {
  const crowded = file(Array.from({ length: DRAWING_LIMITS.elements + 1 }, (_, index) => shape(`e${index}`)))
  await render(textSource(PATH, OLD, crowded))
  await settled(() => rows().length > 0 && document.body.textContent?.includes(sideNote("new", notDrawn(TOO_MANY_ELEMENTS))))
  expect(modes()).toEqual([DRAWING_MODE_LABELS.changes, DRAWING_MODE_LABELS["2-up"]])

  const source = [...document.querySelectorAll<HTMLElement>('[role="radio"]')].find(option => option.textContent === DIFF_MODE_LABELS.source)!
  await act(async () => source.click())
  expect(document.body.textContent).toContain(SOURCE)
})

test("a side over the file size limit is read no further, and says so", async () => {
  const reads: string[] = []
  await render({
    path: PATH,
    side: side => ({ size: side === "new" ? DRAWING_LIMITS.bytes + 1 : OLD.length, kind: "application/json" }),
    url: async () => { throw new Error("read the sides through read") },
    read: async side => { reads.push(side); return new TextEncoder().encode(OLD) },
  })
  await settled(() => document.querySelector('[role="alert"]'))
  expect([document.querySelector('[role="alert"]')!.textContent, reads.includes("new")]).toEqual([sideNote("new", notCompared(TOO_LARGE)), false])
})

test("a side that is no drawing says why in place of the comparison", async () => {
  await render(textSource(PATH, "[]", NEW))
  await settled(() => document.querySelector('[role="alert"]'))
  expect(document.querySelector('[role="alert"]')!.textContent).toStartWith(`${SIDE_LABELS.old}: Not compared because`)
})

test("text from the file shows as text, never as markup", async () => {
  await render(textSource(PATH, file([]), file([shape("x", { type: "text", text: HOSTILE, originalText: HOSTILE })])))
  await settled(() => rows().length > 0)
  expect([rows()[0].textContent, document.querySelectorAll('img[src="x"]').length]).toEqual([`${CHANGE_LABELS.added}text ${JSON.stringify(HOSTILE)}`, 0])
})

test("sides that hold the same drawing list no changes", async () => {
  await render(textSource(PATH, OLD, OLD))
  await settled(() => document.querySelector(`section[aria-label="${DRAWING_CHANGES}"]`))
  expect([document.querySelector(`section[aria-label="${DRAWING_CHANGES}"] [role="status"]`)!.textContent, rows()]).toEqual([NO_ELEMENT_CHANGES, []])
})

test("diffFrame holds both sides' drawn areas and every listed change; zoomFor stays within 1 and 8", () => {
  const side = (area: { x: number; y: number; width: number; height: number }): DrawingSide => ({ text: "", key: "", refused: null, drawing: { scene: { elements: [shape("a")], area } } as never })
  const frame = diffFrame({ old: side({ x: 0, y: 0, width: 10, height: 10 }), new: side({ x: 50, y: 0, width: 10, height: 10 }) }, {
    changes: [{ id: "far", kind: "removed", type: "rectangle", label: null, details: [], old: { x: 0, y: 100, width: 10, height: 10 }, new: null }],
    counts: { changed: 0, added: 0, removed: 1, reordered: 0 },
    background: null,
  })
  expect(frame).toEqual({ x: -4, y: 0, width: 64, height: 114 })
  expect([zoomFor({ x: 0, y: 0, width: 1000, height: 1000 }, frame!), zoomFor({ x: 0, y: 0, width: 0, height: 0 }, frame!), zoomFor({ x: 0, y: 0, width: 0, height: 0 }, { x: 0, y: 0, width: 1000, height: 1000 })]).toEqual([1, 4, 8])
})

test("Summary shows the changes told as text where a diff has them, and only there", async () => {
  await render(textSource(PATH, OLD, NEW))
  const options = () => [...document.querySelectorAll<HTMLElement>('[role="radiogroup"][aria-label="Diff view"] [role="radio"]')]
  expect(options().map(option => option.textContent)).toEqual([DIFF_MODE_LABELS.visual, DIFF_MODE_LABELS.source, DIFF_MODE_LABELS.hex])
  act(() => mounted.pop()!.unmount())

  await render(textSource(PATH, OLD, NEW), SUMMARY)
  await act(async () => options().find(option => option.textContent === DIFF_MODE_LABELS.summary)!.click())

  expect(options().map(option => option.textContent)).toEqual([DIFF_MODE_LABELS.visual, DIFF_MODE_LABELS.summary, DIFF_MODE_LABELS.source, DIFF_MODE_LABELS.hex])
  expect(document.body.textContent).toContain(SUMMARY)
})

test("Hex stays a click away and the choice is remembered", async () => {
  await render(textSource(PATH, OLD, NEW))
  const hex = [...document.querySelectorAll<HTMLElement>('[role="radio"]')].find(option => option.textContent === DIFF_MODE_LABELS.hex)!
  await act(async () => hex.click())
  act(() => mounted.pop()!.unmount())
  await render(textSource(PATH, OLD, NEW))
  expect(document.body.textContent).toContain(HEX)
})
