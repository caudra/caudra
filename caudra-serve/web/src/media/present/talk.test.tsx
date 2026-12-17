import { afterEach, beforeEach, expect, jest, spyOn, test } from "bun:test"
import { act, type ComponentProps } from "react"
import { createRoot, type Root } from "react-dom/client"

import { resetShownDrawings } from "#web/test/excalidraw"
import { deckOf, DrawingPresent, type Talk } from "../drawing-present"
import { AUDIENCE_BLOCKED, EDIT_NOTES, END_OF_DECK, GO_TO_SLIDE, KEEP_INK, KEEPING_INK, LEAVE_PRESENTING, LEAVE_UNSAVED_NOTES, NOTES_MOVED, PRESENTER, SAVE_MY_NOTES, SAVE_NOTES, SLIDES, STEP_SCRUBBER, stepMarker, stepPosition, STYLUS_DRAWS } from "../drawing-words"
import { images } from "../image-store"
import type { DeckChange } from "./change"
import { NOTES_FONT_KEY } from "./notes"
import type { Stroke } from "./ink"
import { channelName, type PageInk, type PresentState, type SyncMessage } from "./sync"
import { STOPPED } from "./timer"

const DECK = "talk"
const SIDE = 100
const NOTES = "Open with the goal.[step]First point[step]Second point"
const AUDIENCE_HREF = "/audience"
const TALK = "t1"
const SETTLE_ROUNDS = 50

globalThis.IS_REACT_ACT_ENVIRONMENT = true

/** `BroadcastChannel`s of one process: each message reaches every other open channel of its name,
 * as a structured clone, at once. */
class FakeChannel extends EventTarget {
  static open: FakeChannel[] = []
  readonly name: string

  constructor(name: string) {
    super()
    this.name = name
    FakeChannel.open.push(this)
  }

  postMessage(data: unknown) {
    for (const other of FakeChannel.open) if (other !== this && other.name === this.name) other.dispatchEvent(new MessageEvent("message", { data: structuredClone(data) }))
  }

  close() {
    FakeChannel.open = FakeChannel.open.filter((channel) => channel !== this)
  }
}

const realChannel = globalThis.BroadcastChannel
let root: Root | null = null

beforeEach(() => {
  globalThis.BroadcastChannel = FakeChannel as unknown as typeof BroadcastChannel
})

afterEach(async () => {
  await settle()
  act(() => root?.unmount())
  root = null
  globalThis.BroadcastChannel = realChannel
  FakeChannel.open = []
  document.body.replaceChildren()
  localStorage.removeItem(NOTES_FONT_KEY)
  resetShownDrawings()
  images.clear()
  jest.restoreAllMocks()
})

const frame = (index: number, notes?: string) => ({ id: `s${index}`, type: "frame", name: `${index + 1}`, x: 2 * SIDE * index, y: 0, width: SIDE, height: SIDE, ...(notes && { customData: { slide: { notes } } }) })
const stepped = (id: string, step: number) => ({ id, type: "rectangle", x: 10, y: 10 * step, width: 10, height: 5, frameId: "s0", customData: { slide: { step } } })
const ELEMENTS = [frame(0, NOTES), frame(1), stepped("first", 1), stepped("second", 2)]
const FILE_TEXT = JSON.stringify({ type: "excalidraw", version: 2, elements: ELEMENTS, appState: {}, files: {} })
const deck = deckOf(FILE_TEXT)!

function talkAs(role: Talk["role"], become: Talk["become"] = () => {}): Talk {
  return { role, id: TALK, become, audienceHref: () => AUDIENCE_HREF, deck: DECK }
}

/** Presents the deck, which counts how often it is closed. */
async function show(props: Partial<ComponentProps<typeof DrawingPresent>>) {
  const container = document.createElement("div")
  document.body.append(container)
  root = createRoot(container)
  const closed = { count: 0 }
  await act(async () => root!.render(<DrawingPresent deck={deck} close={() => closed.count++} exports={{ busy: false, run: () => {} }} {...props} />))
  return closed
}

async function press(key: string, target: Element = document.body) {
  await act(async () => {
    target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }))
  })
}

async function settle() {
  await act(async () => {
    await new Promise((resolve) => setImmediate(resolve))
  })
}

const testId = (id: string) => document.querySelector(`[data-testid="${id}"]`)
const button = (name: string) => [...document.querySelectorAll("button")].find((each) => each.textContent === name)
const segments = () => [...document.querySelectorAll('[data-testid="notes-segment"]')].map((segment) => segment.getAttribute("data-state"))

/** A window on the talk's channel that is not Present, which records what Present sends. */
function onChannel() {
  const port = new FakeChannel(channelName(DECK, TALK))
  const heard: SyncMessage[] = []
  port.addEventListener("message", (event) => heard.push((event as MessageEvent<SyncMessage>).data))
  const states = () => heard.flatMap((message) => (message.type === "state" ? [message.state] : []))
  return { port, heard, states, send: (message: SyncMessage) => act(async () => port.postMessage(message)) }
}

test("Presenter, or P, turns the page into the presenter's view and opens the audience's window, and says when the browser blocks it", async () => {
  const roles: string[] = []
  const opened = spyOn(window, "open").mockReturnValue(null)
  await show({ talk: talkAs(null, (role) => roles.push(role)) })
  await act(async () => button(PRESENTER)!.click())
  await settle()
  await press("p")
  await settle()
  expect([roles, opened.mock.calls.map(([href]) => href)]).toEqual([["presenter", "presenter"], [AUDIENCE_HREF, AUDIENCE_HREF]])
  expect(testId("audience-status")?.textContent).toBe(AUDIENCE_BLOCKED)
})

test("without a talk, Present has no Presenter button and P does nothing", async () => {
  const opened = spyOn(window, "open")
  const closed = await show({})
  await press("p")
  expect([button(PRESENTER), opened.mock.calls.length, closed.count]).toEqual([undefined, 0, 0])
})

test("the presenter's view marks the notes for the step shown, jumps to a step from its chip, and shows what comes next", async () => {
  await show({ talk: talkAs("presenter") })
  expect([testId("presenter") !== null, segments()]).toEqual([true, ["current", "future", "future"]])
  await press("ArrowRight")
  expect(segments()).toEqual(["past", "current", "future"])
  await act(async () => button(stepMarker(2))!.click())
  expect(segments()).toEqual(["past", "past", "current"])
  expect(testId("talk-bar")!.textContent).toContain(stepPosition(2, 2))
  await press("End")
  expect(testId("end-of-deck")?.textContent).toBe(END_OF_DECK)
})

test("the presenter answers an audience's hello with where the talk is, publishes each move, and takes the keys the audience forwards", async () => {
  const audience = onChannel()
  await show({ talk: talkAs("presenter") })
  audience.heard.length = 0
  await audience.send({ type: "hello" })
  expect(audience.states().map(({ slide, step }) => [slide.id, step])).toEqual([["s0", 0]])
  const { presenter } = audience.states()[0]!
  await audience.send({ type: "command", command: "next-step", presenter })
  await audience.send({ type: "command", command: "black", presenter })
  await audience.send({ type: "command", command: "next-slide", presenter: "another" })
  const [, moved, blanked] = audience.states()
  expect([moved?.step, blanked?.blank, testId("present-blank")]).toEqual([1, "black", null])
  expect(new Set(audience.states().map(({ presenter }) => presenter)).size).toBe(1)
})

test("the audience follows the presenter, points its laser, and passes on only the keys that move the talk", async () => {
  const presenter = onChannel()
  const closed = await show({ talk: talkAs("audience") })
  expect(presenter.heard).toEqual([{ type: "hello" }])
  const state: PresentState = { presenter: "p", revision: 1, slide: { id: "s1", index: 1 }, step: 0, blank: "white", timer: STOPPED, cursor: { x: 0.5, y: 0.5 } }
  await presenter.send({ type: "state", state })
  expect([testId("slide-caption")!.textContent, testId("present-blank")?.getAttribute("data-blank"), testId("laser-dot") !== null]).toEqual(["2 / 2 2", "white", true])
  await presenter.send({ type: "state", state: { ...state, revision: 2, blank: null, cursor: null } })
  expect([testId("present-blank"), testId("laser-dot")]).toEqual([null, null])
  for (const key of ["ArrowRight", "o", "g", "?", "w"]) await press(key)
  expect(presenter.heard.slice(1)).toEqual([
    { type: "command", command: "next-step", presenter: "p" },
    { type: "command", command: "white", presenter: "p" },
  ])
  expect([testId("slide-caption")!.textContent, closed.count]).toEqual(["2 / 2 2", 0])
  await press("Escape")
  expect(closed.count, "Escape in the audience's window only leaves full screen").toBe(0)
})

test("the audience shows that the talk ended, closes its window once the presenter leaves, and follows a presenter that comes back", async () => {
  const presenter = onChannel()
  const closing = spyOn(window, "close").mockImplementation(() => {})
  Object.defineProperty(window, "opener", { value: {}, configurable: true })
  await show({ talk: talkAs("audience") })
  const state: PresentState = { presenter: "p", revision: 1, slide: { id: "s0", index: 0 }, step: 0, blank: null, timer: STOPPED, cursor: null }
  await presenter.send({ type: "state", state })
  await presenter.send({ type: "end", presenter: "p", left: false })
  expect([testId("talk-ended") !== null, closing.mock.calls.length]).toEqual([true, 0])
  await presenter.send({ type: "state", state: { ...state, presenter: "q", slide: { id: "s1", index: 1 } } })
  expect([testId("talk-ended"), testId("slide-caption")!.textContent]).toEqual([null, "2 / 2 2"])
  await presenter.send({ type: "end", presenter: "q", left: true })
  expect(closing.mock.calls.length).toBe(1)
  Object.defineProperty(window, "opener", { value: null, configurable: true })
})

test("the presenter tells the audience the talk ended when it leaves, and warns while another window presents the same talk", async () => {
  const audience = onChannel()
  const closed = await show({ talk: talkAs("presenter") })
  const { presenter } = audience.states()[0]!
  await audience.send({ type: "state", state: { ...audience.states()[0]!, presenter: "another" } })
  expect(testId("rival-presenter")).not.toBeNull()
  await audience.send({ type: "end", presenter: "another", left: true })
  expect(testId("rival-presenter")).toBeNull()
  await press("Escape")
  expect([closed.count, audience.heard.filter(({ type }) => type === "end")[0]]).toEqual([1, { type: "end", presenter, left: true }])
})

test("Open audience window brings the audience's window forward while it is open rather than opening it again", async () => {
  const focus = jest.fn()
  const opened = spyOn(window, "open").mockReturnValue({ closed: false, focus, moveTo: () => {}, resizeTo: () => {} } as unknown as Window)
  await show({ talk: talkAs("presenter") })
  await press("p")
  await press("p")
  expect([opened.mock.calls.length, focus.mock.calls.length]).toEqual([1, 1])
})

/** The notes of each frame of the file once `change` changed it. */
const notesAfter = (change: DeckChange, text = FILE_TEXT) => (JSON.parse(change(text)) as { elements: { id: string; customData?: { slide?: { notes?: string } } }[] }).elements.flatMap(({ id, customData }) => (customData?.slide?.notes ? [[id, customData.slide.notes]] : []))

test("notes edit in place and save through changeDeck, and Escape leaves the edit without leaving Present", async () => {
  const saved: string[][][] = []
  const closed = await show({ talk: talkAs("presenter"), changeDeck: async (change) => void saved.push(notesAfter(change)) })
  await act(async () => button(EDIT_NOTES)!.click())
  const text = document.querySelector("textarea")!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(text, "Say hello.")
    text.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => button(SAVE_NOTES)!.click())
  await settle()
  expect([saved, document.querySelector("textarea")]).toEqual([[[["s0", "Say hello."]]], null])

  await act(async () => button(EDIT_NOTES)!.click())
  await press("ArrowRight", document.querySelector("textarea")!)
  await press("Escape", document.querySelector("textarea")!)
  expect([document.querySelector("textarea"), segments()[0], closed.count]).toEqual([null, "current", 0])
})

async function typeNotes(text: string) {
  const area = document.querySelector("textarea")!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(area, text)
    area.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

test("a draft of notes stays with its slide while the audience's keys move the talk away and back", async () => {
  const audience = onChannel()
  await show({ talk: talkAs("presenter"), changeDeck: async () => {} })
  const { presenter } = audience.states()[0]!
  await act(async () => button(EDIT_NOTES)!.click())
  await typeNotes("Draft")
  await audience.send({ type: "command", command: "next-slide", presenter })
  expect(document.querySelector("textarea")).toBeNull()
  await audience.send({ type: "command", command: "previous-slide", presenter })
  expect(document.querySelector("textarea")?.value).toBe("Draft")
})

test("leaving Present asks first while a draft of notes is not saved, and staying keeps the draft", async () => {
  const closed = await show({ talk: talkAs("presenter"), changeDeck: async () => {} })
  const leave = () => act(async () => document.querySelector<HTMLButtonElement>(`button[aria-label="${LEAVE_PRESENTING}"]`)!.click())
  const asking = () => document.querySelector('[role="alertdialog"]')
  await act(async () => button(EDIT_NOTES)!.click())
  await typeNotes("Draft")
  await leave()
  expect([closed.count, asking()?.textContent?.includes(LEAVE_UNSAVED_NOTES)]).toEqual([0, true])
  await act(async () => asking()!.querySelector<HTMLButtonElement>("button:not([data-testid], [data-fold-toggle])")!.click())
  expect([closed.count, asking(), document.querySelector("textarea")?.value]).toEqual([0, null, "Draft"])
  await leave()
  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="leave-unsaved-notes"]')!.click())
  expect(closed.count).toBe(1)
})

test("a draft of notes left as it was leaves Present without asking", async () => {
  const closed = await show({ talk: talkAs("presenter"), changeDeck: async () => {} })
  await act(async () => button(EDIT_NOTES)!.click())
  await act(async () => document.querySelector<HTMLButtonElement>(`button[aria-label="${LEAVE_PRESENTING}"]`)!.click())
  expect(closed.count).toBe(1)
})

test("notes someone changed while the presenter edited them are not saved over until the presenter says so", async () => {
  const theirs = FILE_TEXT.replace("Open with the goal.", "Their notes.")
  const saved: string[][][] = []
  await show({ talk: talkAs("presenter"), changeDeck: async (change) => void saved.push(notesAfter(change, theirs)) })
  await act(async () => button(EDIT_NOTES)!.click())
  await typeNotes("Mine")
  await act(async () => button(SAVE_NOTES)!.click())
  await settle()
  expect([saved, testId("notes-moved")?.textContent?.includes(NOTES_MOVED)]).toEqual([[], true])
  await act(async () => button(SAVE_MY_NOTES)!.click())
  await settle()
  expect([saved, testId("notes-moved"), document.querySelector("textarea")]).toEqual([[[["s0", "Mine"]]], null, null])
})

test("notes do not edit where Present cannot save them", async () => {
  await show({ talk: talkAs("presenter") })
  expect(button(EDIT_NOTES)).toBeUndefined()
})

/** Where every element lies once laid out, as happy-dom lays out none: a square at the page's corner. */
const LAID_OUT = { left: 0, top: 0, right: SIDE, bottom: SIDE, width: SIDE, height: SIDE, x: 0, y: 0, toJSON: () => ({}) } as DOMRect
const STROKE: Stroke = { id: "drawn", tool: "pen", color: "blue", points: [0.1, 0.1, 0.5, 0.5] }

const strokes = () => document.querySelectorAll('[data-testid="ink-stroke"]').length
const drawing = () => testId("ink-layer")!.getAttribute("data-drawing")

function layOut() {
  spyOn(Element.prototype, "getBoundingClientRect").mockReturnValue(LAID_OUT)
  spyOn(Element.prototype, "setPointerCapture").mockImplementation(() => {})
}

async function pointer(type: string, [clientX, clientY]: [number, number], init: PointerEventInit = {}) {
  await act(async () => {
    testId("ink-layer")!.dispatchEvent(new PointerEvent(type, { pointerId: 1, button: 0, pointerType: "mouse", clientX, clientY, bubbles: true, cancelable: true, ...init }))
  })
}

async function drag(init: PointerEventInit, ...points: [number, number][]) {
  await pointer("pointerdown", points[0]!, init)
  for (const point of points.slice(1)) await pointer("pointermove", point, init)
  await pointer("pointerup", points.at(-1)!, init)
}

async function pressWith(key: string, init: KeyboardEventInit) {
  await act(async () => {
    document.body.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init }))
  })
}

test("D turns on ink mode and its tools, E erases and draws again, and Escape stops drawing before it leaves Present", async () => {
  const closed = await show({})
  expect([drawing(), testId("ink-bar")]).toEqual([null, null])
  await press("d")
  expect([drawing(), testId("ink-bar") !== null]).toEqual(["pen", true])
  await press("e")
  expect(drawing()).toBe("eraser")
  await press("e")
  expect(drawing()).toBe("pen")
  await press("Escape")
  expect([drawing(), testId("ink-bar"), closed.count]).toEqual([null, null, 0])
  await press("Escape")
  expect(closed.count).toBe(1)
})

test("a drag in ink mode draws over the slide, which keeps it through its steps, the audience sees it as it grows and once drawn, and Z, Shift Z, Ctrl Z and C undo, redo and clear it", async () => {
  layOut()
  const audience = onChannel()
  await show({ talk: talkAs("presenter") })
  await press("d")
  await drag({}, [10, 10], [50, 50], [90, 20])
  const inks = () => audience.heard.flatMap((message) => (message.type === "ink" ? [message.ink] : []))
  const lastInk = () => inks().at(-1)!
  expect([strokes(), lastInk().strokes.length, lastInk().slide, audience.heard.some((message) => message.type === "live" && message.live.stroke !== null)]).toEqual([1, 1, "s0", true])
  expect(lastInk().strokes[0]!.points).toEqual([0.1, 0.1, 0.5, 0.5, 0.9, 0.2])
  await settle()
  const sent = audience.heard.map(({ type }) => type)
  expect(sent.lastIndexOf("live"), "no stroke is sent once it was added").toBeLessThan(sent.lastIndexOf("ink"))

  await press("ArrowRight")
  expect([strokes(), lastInk().strokes.length]).toEqual([1, 1])
  await press("ArrowDown")
  expect([strokes(), lastInk().slide, lastInk().strokes]).toEqual([0, "s1", []])
  await press("ArrowUp")
  expect([strokes(), lastInk().strokes.length]).toEqual([1, 1])

  await press("z")
  expect([strokes(), lastInk().strokes.length]).toEqual([0, 0])
  await pressWith("Z", { shiftKey: true })
  expect(strokes()).toBe(1)
  await press("c")
  expect(strokes()).toBe(0)
  await pressWith("z", { ctrlKey: true })
  expect(strokes()).toBe(1)
})

test("a stroke drawn at a step hides, from the audience too, while the talk steps back before it", async () => {
  layOut()
  const audience = onChannel()
  await show({ talk: talkAs("presenter") })
  const lastInk = () => audience.heard.flatMap((message) => (message.type === "ink" ? [message.ink] : [])).at(-1)!
  await press("d")
  await press("ArrowRight")
  await drag({}, [10, 10], [50, 50])
  expect([strokes(), lastInk().strokes.length]).toEqual([1, 1])
  await press("ArrowLeft")
  expect([strokes(), lastInk().strokes.length]).toEqual([0, 0])
  await press("ArrowRight")
  expect([strokes(), lastInk().strokes.length]).toEqual([1, 1])
})

test("the eraser takes away each stroke a drag touches, in one change undo takes back", async () => {
  layOut()
  await show({})
  await press("d")
  await drag({}, [10, 10], [90, 10])
  await drag({}, [10, 90], [90, 90])
  await press("e")
  await drag({}, [50, 0], [50, 100])
  expect(strokes()).toBe(0)
  await press("z")
  expect(strokes()).toBe(2)
})

test("a stylus draws while ink mode is off until Stylus draws is turned off, and a mouse moves the slides", async () => {
  layOut()
  await show({})
  await drag({ pointerType: "pen" }, [10, 10], [40, 40])
  expect([strokes(), testId("slide-caption")!.textContent]).toEqual([1, "1 / 2 1"])
  await press("d")
  await act(async () => button(STYLUS_DRAWS)!.click())
  await press("d")
  await drag({ pointerType: "pen" }, [95, 50], [95, 50])
  expect(strokes(), "only the stroke drawn before").toBe(1)
  await drag({}, [95, 50], [95, 50])
  expect(testId("slide-step")?.textContent).toBe(stepPosition(2, 2))
})

test("once a stylus touched the slide, a touch in ink mode draws nothing, as it is the hand that holds the stylus", async () => {
  layOut()
  await show({})
  await press("d")
  await drag({ pointerType: "pen" }, [10, 10], [40, 40])
  await drag({ pointerType: "touch", pointerId: 2 }, [10, 90], [90, 90])
  expect(strokes()).toBe(1)
})

test("the audience shows the presenter's ink over the slide it was drawn on, and the stroke being drawn until it is added, which undo does not bring back", async () => {
  const presenter = onChannel()
  await show({ talk: talkAs("audience") })
  const ink: PageInk = { presenter: "p", revision: 1, slide: "s0", strokes: [] }
  await presenter.send({ type: "live", live: { presenter: "p", revision: 2, slide: "s0", stroke: STROKE } })
  expect([strokes(), testId("ink-live") !== null]).toEqual([0, true])
  await presenter.send({ type: "ink", ink: { ...ink, revision: 3, strokes: [STROKE] } })
  expect([strokes(), testId("ink-live")]).toEqual([1, null])
  await presenter.send({ type: "ink", ink: { ...ink, revision: 4 } })
  expect([strokes(), testId("ink-live")], "undone").toEqual([0, null])
  await presenter.send({ type: "ink", ink: { ...ink, revision: 5, slide: "s1", strokes: [STROKE] } })
  expect(strokes(), "ink drawn on another slide").toBe(0)
  expect(testId("ink-layer")!.className).toContain("pointer-events-none")
  await press("d")
  expect([drawing(), testId("ink-bar")]).toEqual([null, null])
})

test("Keep on slide puts the slide's ink into its frame through changeDeck and takes it off the layer once the slide's picture shows it, and is not offered where Present cannot save", async () => {
  layOut()
  const changed: string[] = []
  const props = { changeDeck: async (change: DeckChange) => void changed.push(change(FILE_TEXT)!) }
  await show(props)
  await press("d")
  await drag({}, [10, 10], [50, 50])
  await act(async () => button(KEEP_INK)!.click())
  await settle()
  const added = (JSON.parse(changed[0]!) as { elements: { type: unknown; frameId: unknown }[] }).elements.slice(ELEMENTS.length)
  expect(added.map(({ type, frameId }) => [type, frameId])).toEqual([["freedraw", "s0"]])
  expect([strokes(), button(KEEPING_INK)?.disabled], "the ink stays until the drawing changes").toEqual([1, true])
  await act(async () => root!.render(<DrawingPresent deck={deckOf(changed[0]!)!} close={() => {}} exports={{ busy: false, run: () => {} }} {...props} />))
  for (let round = 0; round < SETTLE_ROUNDS && strokes() > 0; round++) await settle()
  expect(strokes()).toBe(0)

  act(() => root?.unmount())
  await show({})
  await press("d")
  expect(button(KEEP_INK)).toBeUndefined()
})

async function pressOn(target: Element, key: string, init: KeyboardEventInit = {}) {
  await act(async () => {
    target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init }))
  })
}

test("a clicker's Page Down moves the talk while the step slider or the minutes field has focus, and digits still type the minutes", async () => {
  await show({ talk: talkAs("presenter") })
  const slider = document.querySelector(`input[aria-label="${STEP_SCRUBBER}"]`)!
  await pressOn(slider, "PageDown")
  expect(segments()).toEqual(["past", "current", "future"])
  const minutes = document.querySelector('input[type="number"]')!
  await pressOn(minutes, "PageDown")
  expect(segments()).toEqual(["past", "past", "current"])
  const typed = new KeyboardEvent("keydown", { key: "5", bubbles: true, cancelable: true })
  await act(async () => void minutes.dispatchEvent(typed))
  expect([typed.defaultPrevented, testId("slide-caption")!.textContent]).toEqual([false, "1 / 2 1"])
})

test("Space presses a button that has focus, and a button a pointer clicked lets the focus go", async () => {
  await show({})
  const strip = button(SLIDES)!
  strip.focus()
  const space = new KeyboardEvent("keydown", { key: " ", bubbles: true, cancelable: true })
  await act(async () => void strip.dispatchEvent(space))
  expect([space.defaultPrevented, testId("slide-step")!.textContent]).toEqual([false, stepPosition(0, 2)])
  await act(async () => void strip.dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 1 })))
  expect(document.activeElement).not.toBe(strip)
})

test("the key help and the overview take the focus while open and give it back once closed", async () => {
  await show({})
  const strip = button(SLIDES)!
  strip.focus()
  await press("?")
  expect(document.activeElement).toBe(testId("present-keys"))
  await press("Escape")
  expect(document.activeElement).toBe(strip)
  await press("o")
  expect(document.activeElement).toBe(testId("slide-overview"))
  await press("Escape")
  expect(document.activeElement).toBe(strip)
})

test("Enter that ends a composition in the go-to box goes nowhere, and Escape that ends one leaves the box open", async () => {
  await show({})
  await press("g")
  const box = document.querySelector(`input[aria-label="${GO_TO_SLIDE}"]`)!
  await pressOn(box, "Enter", { isComposing: true })
  await pressOn(box, "Escape", { isComposing: true })
  expect(testId("slide-go-to")).not.toBeNull()
  await pressOn(box, "Enter")
  expect(testId("slide-go-to")).toBeNull()
})
