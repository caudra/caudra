import { afterEach, beforeEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { resetShownDrawings, shownDrawings } from "#web/test/excalidraw"
import { fakeIntersections, FakeObserver, restoreIntersections } from "#web/test/intersection"
import { deckOf, DrawingPresent } from "./drawing-present"
import { SLIDES } from "./drawing-words"
import { images } from "./image-store"

const HASH = "deck"
/** More slides than drawings wait to be drawn at once. */
const SLIDE_COUNT = 12
const SLIDE_SIDE = 100
/** How many strip pictures the test brings near the strip's view at first. */
const NEAR_AT_FIRST = 3
const SETTLE_ROUNDS = 50

globalThis.IS_REACT_ACT_ENVIRONMENT = true

let root: Root | null = null

beforeEach(fakeIntersections)

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.replaceChildren()
  restoreIntersections()
  resetShownDrawings()
  images.clear()
})

const frames = Array.from({ length: SLIDE_COUNT }, (_, index) => ({ id: `s${index}`, type: "frame", name: `${index + 1}`, x: 2 * SLIDE_SIDE * index, y: 0, width: SLIDE_SIDE, height: SLIDE_SIDE }))

/** The frame each picture drawn so far shows, in the order they were drawn. */
const drawnFrames = () => shownDrawings.pictures.map(({ config }) => (config.exportingFrame as { id: string }).id)

async function settled(check: () => boolean) {
  for (let round = 0; !check(); round++) {
    if (round > SETTLE_ROUNDS) throw new Error(`timed out with ${JSON.stringify(drawnFrames())} drawn`)
    await act(async () => {
      await new Promise((resolve) => setImmediate(resolve))
    })
  }
}

/** Tells the strip that its button for slide `index` came near its view. */
function bringNear(index: number) {
  const button = document.querySelectorAll('[data-testid="slide-strip"] button')[index]!
  for (const observer of [...FakeObserver.live]) {
    if (!observer.targets.includes(button)) continue
    expect(observer.options.root, "nearness is measured against the strip, which scrolls").toBe(button.parentElement)
    observer.report(true)
  }
}

function present() {
  const container = document.createElement("div")
  document.body.append(container)
  root = createRoot(container)
  const deck = deckOf(JSON.stringify({ type: "excalidraw", version: 2, elements: frames, appState: {}, files: {} }))!
  act(() => root!.render(<DrawingPresent hash={HASH} deck={deck} close={() => {}} exports={{ busy: false, run: () => {} }} />))
  const strip = [...document.querySelectorAll("button")].find((button) => button.textContent === SLIDES)!
  act(() => strip.click())
}

const pictures = (within: string) => document.querySelectorAll(`[data-testid="${within}"] [data-testid="slide-picture"]`)

test("the strip draws only the slides near its view, after the slide shown and the next, and the rest as they come near", async () => {
  present()
  for (let index = 0; index < NEAR_AT_FIRST; index++) bringNear(index)
  await settled(() => drawnFrames().length === 2 + NEAR_AT_FIRST)
  expect(drawnFrames()).toEqual(["s0", "s1", "s0", "s1", "s2"])

  bringNear(SLIDE_COUNT - 1)
  await settled(() => drawnFrames().length === 3 + NEAR_AT_FIRST)
  expect(drawnFrames()).toEqual(["s0", "s1", "s0", "s1", "s2", `s${SLIDE_COUNT - 1}`])
})

test("with every strip picture near at once, the strip asks for one at a time, so the slide moved to still draws, and so does every strip picture", async () => {
  present()
  for (let index = 0; index < SLIDE_COUNT; index++) bringNear(index)
  act(() => {
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "End" }))
  })
  await settled(() => pictures("slide-stage").length === 1 && pictures("slide-strip").length === SLIDE_COUNT)
  expect(pictures("slide-stage")[0]!.getAttribute("alt")).toBe(`${SLIDE_COUNT}`)
})
