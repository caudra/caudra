import { afterEach, beforeEach, expect, jest, test } from "bun:test"
import { act, type ComponentProps } from "react"
import { createRoot, type Root } from "react-dom/client"

import { REDUCED_EFFECTS } from "#web/components/effects"
import { resetShownDrawings, shownDrawings } from "#web/test/excalidraw"
import { fakeIntersections, FakeObserver, restoreIntersections } from "#web/test/intersection"
import { deckOf, DrawingPresent, PLACE_WRITE_MS } from "./drawing-present"
import { NO_MATCHING_SLIDE, OVERVIEW, SLIDES, stepPosition, typedSlide } from "./drawing-words"
import { images } from "./image-store"
import type { Place } from "./present/navigation"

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
  jest.useRealTimers()
  document.documentElement.removeAttribute(REDUCED_EFFECTS)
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

const deckWith = (elements: object[]) => deckOf(JSON.stringify({ type: "excalidraw", version: 2, elements, appState: {}, files: {} }))!

type Shown = Partial<ComponentProps<typeof DrawingPresent>>

/** Presents a deck of `elements`, which counts how often it is closed. */
function show(elements: object[] = frames, props: Shown = {}) {
  const container = document.createElement("div")
  document.body.append(container)
  root = createRoot(container)
  const closed = { count: 0 }
  const render = (shown: object[], more: Shown = props) => act(() => root!.render(<DrawingPresent deck={deckWith(shown)} close={() => closed.count++} exports={{ busy: false, run: () => {} }} {...more} />))
  render(elements)
  return { closed, render }
}

function present() {
  show()
  const strip = [...document.querySelectorAll("button")].find((button) => button.textContent === SLIDES)!
  act(() => strip.click())
}

async function press(key: string, init: KeyboardEventInit = {}, target: Element = document.body) {
  await act(async () => {
    target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init }))
  })
}

const testId = (id: string) => document.querySelector(`[data-testid="${id}"]`)
const caption = () => testId("slide-caption")!.textContent
const stepShown = () => testId("slide-step")?.textContent ?? null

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

/** A box on the first slide at `step`. */
const stepped = (id: string, step: number) => ({ id, type: "rectangle", x: 10, y: 10 * step, width: 10, height: 5, frameId: "s0", customData: { slide: { step } } })
const STEPPED = [...frames.slice(0, 3), stepped("first", 1), stepped("second", 2)]

test("keys reveal a slide's steps before the next slide, back lands on the previous slide with every step, and a slide key skips the steps", async () => {
  show(STEPPED)
  expect([caption(), stepShown()]).toEqual(["1 / 3 1", stepPosition(0, 2)])
  const moves: [string, KeyboardEventInit, string, string | null][] = [
    ["ArrowRight", {}, "1 / 3 1", stepPosition(1, 2)],
    [" ", {}, "1 / 3 1", stepPosition(2, 2)],
    ["PageDown", {}, "2 / 3 2", null],
    ["ArrowLeft", {}, "1 / 3 1", stepPosition(2, 2)],
    [" ", { shiftKey: true }, "1 / 3 1", stepPosition(1, 2)],
    ["ArrowDown", {}, "2 / 3 2", null],
    ["ArrowUp", {}, "1 / 3 1", stepPosition(0, 2)],
    ["ArrowRight", { shiftKey: true }, "2 / 3 2", null],
    ["ArrowLeft", { ctrlKey: true }, "2 / 3 2", null],
  ]
  for (const [key, init, shownCaption, step] of moves) {
    await press(key, init)
    expect([key, caption(), stepShown()]).toEqual([key, shownCaption, step])
  }
})

test("Present takes the focus from the button that opened it, so Space moves the talk rather than pressing that button, and gives the focus back once it closes", async () => {
  const opener = document.body.appendChild(document.createElement("button"))
  opener.focus()
  show(STEPPED)
  await press(" ", {}, document.activeElement!)
  expect(stepShown()).toBe(stepPosition(1, 2))
  act(() => root!.unmount())
  root = null
  expect(document.activeElement).toBe(opener)
})

test("a typed number shows while it is typed, and Enter goes to that slide; Escape drops the number first, then closes", async () => {
  const { closed } = show()
  await press("1")
  await press("0")
  expect(caption()).toBe(`1 / 12 ${typedSlide("10")}`)
  await press("Enter")
  expect(caption()).toBe("10 / 12 10")
  await press("4")
  await press("Escape")
  expect([caption(), closed.count]).toEqual(["10 / 12 10", 0])
  await press("Escape")
  expect(closed.count).toBe(1)
})

test("the overview marks the slide shown, keys move its selection and Enter opens it, and Escape closes the overview alone", async () => {
  const { closed } = show()
  await press("End")
  await press("o")
  const selected = () => [...testId("slide-overview")!.querySelectorAll("button")].findIndex((button) => button.getAttribute("aria-current") === "true")
  expect(selected()).toBe(SLIDE_COUNT - 1)
  await press("Home")
  await press("ArrowRight")
  expect(selected()).toBe(1)
  await press("Enter")
  expect([testId("slide-overview"), caption()]).toEqual([null, "2 / 12 2"])
  await press("o")
  const third = [...testId("slide-overview")!.querySelectorAll("button")][2]!
  expect(third.textContent).toBe("3 3")
  act(() => third.click())
  expect([testId("slide-overview"), caption()]).toEqual([null, "3 / 12 3"])
  act(() => document.querySelector<HTMLButtonElement>(`button[aria-label="${OVERVIEW}"]`)!.click())
  await press("Escape")
  expect([testId("slide-overview"), closed.count]).toEqual([null, 0])
})

function typeInto(input: HTMLInputElement, value: string) {
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

test("go to finds a slide by number or by title, and keys typed into it move no slide", async () => {
  const titled = frames.map((frame, index) => (index === 4 ? { ...frame, name: "5 Roadmap" } : frame))
  const { closed } = show(titled)
  await press("g")
  const input = testId("slide-go-to")!.querySelector("input")!
  expect(document.activeElement).toBe(input)
  typeInto(input, "rdmp")
  await press("ArrowRight", {}, input)
  expect(caption()).toBe("1 / 12 1")
  await press("Enter", {}, input)
  expect([testId("slide-go-to"), caption()]).toEqual([null, "5 / 12 5 Roadmap"])
  await press("g")
  typeInto(testId("slide-go-to")!.querySelector("input")!, "zzz")
  expect(testId("slide-go-to")!.textContent).toContain(NO_MATCHING_SLIDE)
  typeInto(testId("slide-go-to")!.querySelector("input")!, "11")
  await press("Enter", {}, testId("slide-go-to")!.querySelector("input")!)
  expect(caption()).toBe("11 / 12 11")
  await press("g")
  await press("Escape", {}, testId("slide-go-to")!.querySelector("input")!)
  expect([testId("slide-go-to"), closed.count]).toEqual([null, 0])
})

test("a blank screen covers the slide until any key or a click, which moves no slide", async () => {
  show()
  await press("b")
  expect(testId("present-blank")!.getAttribute("data-blank")).toBe("black")
  await press("Shift")
  await press("ArrowRight")
  expect([testId("present-blank"), caption()]).toEqual([null, "1 / 12 1"])
  await press("w")
  expect(testId("present-blank")!.getAttribute("data-blank")).toBe("white")
  act(() => (testId("present-blank") as HTMLElement).click())
  expect(testId("present-blank")).toBeNull()
})

test("the key help holds the keys back from the slides, and Escape closes it before Present", async () => {
  const { closed } = show()
  await press("?", { shiftKey: true })
  expect(testId("present-keys")).not.toBeNull()
  await press("ArrowRight")
  expect(caption()).toBe("1 / 12 1")
  await press("Escape")
  expect([testId("present-keys"), closed.count]).toEqual([null, 0])
  await press("Escape")
  expect(closed.count).toBe(1)
})

test("a move fades in the slide's picture over the one it leaves, and the Reduced effects setting moves at once", async () => {
  show()
  await settled(() => document.querySelectorAll('[data-testid="slide-stage"] [data-testid="slide-picture"]').length === 1)
  await press("ArrowRight")
  expect(testId("slide-stage")!.getAttribute("data-transition")).toBe("fade")
  expect(testId("slide-leaving")).not.toBeNull()
  document.documentElement.setAttribute(REDUCED_EFFECTS, "")
  await press("ArrowRight")
  expect(testId("slide-stage")!.getAttribute("data-transition")).toBe("none")
  expect(testId("slide-leaving")).toBeNull()
})

test("Present starts where it is told, and tells where it settles once keys stop", async () => {
  jest.useFakeTimers()
  const settledAt: Place[] = []
  show(STEPPED, { start: { id: "s0", slide: 0, step: 1 }, moved: (place) => settledAt.push(place) })
  expect(stepShown()).toBe(stepPosition(1, 2))
  await press("ArrowRight")
  await press("ArrowRight")
  act(() => jest.advanceTimersByTime(PLACE_WRITE_MS))
  expect(settledAt).toEqual([{ id: "s1", slide: 1, step: 0 }])
})

test("a changed deck keeps the slide shown by its frame, and goes to the nearest slide once its frame is gone", async () => {
  const { render } = show()
  await press("3")
  await press("Enter")
  render([frames[2]!, frames[0]!, frames[1]!].map((frame, index) => ({ ...frame, name: `${index + 1}` })))
  expect(caption()).toBe("1 / 3 1")
  await press("End")
  render(frames.slice(0, 2))
  expect(caption()).toBe("2 / 2 2")
})

test("a change to another slide or to a slide's notes keeps the pictures drawn, and a changed slide shows its last picture until the new one is drawn", async () => {
  const shown = [{ ...frames[0]!, customData: { slide: { notes: "Open." } } }, frames[1]!]
  const { render } = show(shown)
  await settled(() => drawnFrames().length === 2)
  render([{ ...shown[0], version: 2, customData: { slide: { notes: "Say hello." } } }, { ...shown[1], x: shown[1].x + SLIDE_SIDE }])
  await settled(() => drawnFrames().length === 3)
  expect([drawnFrames(), pictures("slide-stage").length]).toEqual([["s0", "s1", "s1"], 1])
  render([{ ...shown[0], width: SLIDE_SIDE / 2 }, shown[1]])
  expect(pictures("slide-stage").length, "the last picture while the new one draws").toBe(1)
  await settled(() => drawnFrames().length === 4)
})
