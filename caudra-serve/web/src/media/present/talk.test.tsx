import { afterEach, beforeEach, expect, jest, spyOn, test } from "bun:test"
import { act, type ComponentProps } from "react"
import { createRoot, type Root } from "react-dom/client"

import { resetShownDrawings } from "#web/test/excalidraw"
import { deckOf, DrawingPresent, type Talk } from "../drawing-present"
import { AUDIENCE_BLOCKED, EDIT_NOTES, END_OF_DECK, PRESENTER, SAVE_NOTES, stepMarker, stepPosition } from "../drawing-words"
import { images } from "../image-store"
import { NOTES_FONT_KEY } from "./notes"
import { channelName, type PresentState, type SyncMessage } from "./sync"
import { STOPPED } from "./timer"

const HASH = "deck"
const DECK = "talk"
const SIDE = 100
const NOTES = "Open with the goal.[step]First point[step]Second point"
const AUDIENCE_HREF = "/audience"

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
const deck = deckOf(JSON.stringify({ type: "excalidraw", version: 2, elements: ELEMENTS, appState: {}, files: {} }))!

function talkAs(role: Talk["role"], become: Talk["become"] = () => {}): Talk {
  return { role, become, audienceHref: () => AUDIENCE_HREF, deck: DECK }
}

/** Presents the deck, which counts how often it is closed. */
async function show(props: Partial<ComponentProps<typeof DrawingPresent>>) {
  const container = document.createElement("div")
  document.body.append(container)
  root = createRoot(container)
  const closed = { count: 0 }
  await act(async () => root!.render(<DrawingPresent hash={HASH} deck={deck} close={() => closed.count++} exports={{ busy: false, run: () => {} }} {...props} />))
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
  const port = new FakeChannel(channelName(DECK))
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
  await audience.send({ type: "command", command: "next-step" })
  await audience.send({ type: "command", command: "black" })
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
    { type: "command", command: "next-step" },
    { type: "command", command: "white" },
  ])
  expect([testId("slide-caption")!.textContent, closed.count]).toEqual(["2 / 2 2", 0])
  await press("Escape")
  expect(closed.count).toBe(1)
})

test("notes edit in place and save through saveNotes, and Escape leaves the edit without leaving Present", async () => {
  const saved: [string, string][] = []
  const closed = await show({ talk: talkAs("presenter"), saveNotes: async (frame, notes) => void saved.push([frame, notes]) })
  await act(async () => button(EDIT_NOTES)!.click())
  const text = document.querySelector("textarea")!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(text, "Say hello.")
    text.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => button(SAVE_NOTES)!.click())
  await settle()
  expect([saved, document.querySelector("textarea")]).toEqual([[["s0", "Say hello."]], null])

  await act(async () => button(EDIT_NOTES)!.click())
  await press("ArrowRight", document.querySelector("textarea")!)
  await press("Escape", document.querySelector("textarea")!)
  expect([document.querySelector("textarea"), segments()[0], closed.count]).toEqual([null, "current", 0])
})

test("notes do not edit where Present cannot save them", async () => {
  await show({ talk: talkAs("presenter") })
  expect(button(EDIT_NOTES)).toBeUndefined()
})
