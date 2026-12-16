import { expect, test } from "bun:test"
import { THE_AGENT } from "./hold"
import type { ClientMessage, TabHold } from "./schema"
import { ownerControl, reachingForPage } from "./take-over"

const TITLE = "Order the parts"
const HELD: TabHold = { session: "ses_1", title: TITLE, reason: null, since: 0 }
const TARGET = { doc: "d", generation: 1, node: 2 }
const CONTROL = 2
const SHIFT = 8

const key = (name: string, modifiers = 0, event: "keyDown" | "keyUp" = "keyDown"): ClientMessage => ({ type: "key", event, key: name, modifiers })
const mouse = (event: "mousePressed" | "mouseReleased" | "mouseMoved"): ClientMessage => ({ type: "mouse", event, x: 1, y: 1 })
const touch = (event: "touchStart" | "touchMove" | "touchEnd"): ClientMessage => ({ type: "touch", event, points: [] })

test.each<[string, ClientMessage, boolean]>([
  ["a click", mouse("mousePressed"), true],
  ["a release without a press", mouse("mouseReleased"), false],
  ["a hover", mouse("mouseMoved"), false],
  ["a wheel", { type: "wheel", x: 1, y: 1, dx: 0, dy: 100 }, false],
  ["a typed letter", key("a"), true],
  ["a capital", key("A", SHIFT), true],
  ["Enter", key("Enter"), true],
  ["Backspace", key("Backspace"), true],
  ["a released key", key("a", 0, "keyUp"), false],
  ["a shortcut", key("t", CONTROL), false],
  ["an arrow", key("ArrowDown"), false],
  ["Page Down", key("PageDown"), false],
  ["Space", key(" "), false],
  ["a modifier alone", key("Shift", SHIFT), false],
  ["a function key", key("F5"), false],
  ["a paste", { type: "paste", text: "x" }, true],
  ["a DOM click", { type: "domInput", seq: 1, input: { kind: "mouse", target: TARGET, event: "mousePressed" } }, true],
  ["a DOM scroll", { type: "domInput", seq: 1, input: { kind: "scroll", target: TARGET, left: 0, top: 10 } }, false],
  ["a DOM value", { type: "domInput", seq: 1, input: { kind: "value", target: TARGET, value: "x" } }, true],
  ["a resize", { type: "resize", width: 800, height: 600, dpr: 1 }, false],
])("%s reaching for the page is %p", (_name, message, reaching) => {
  expect(reachingForPage()(message)).toBe(reaching)
})

test.each<[string, ClientMessage[], boolean]>([
  ["a tap", [touch("touchStart"), touch("touchEnd")], true],
  ["a swipe", [touch("touchStart"), touch("touchMove"), touch("touchEnd")], false],
  ["a tap after a swipe", [touch("touchStart"), touch("touchMove"), touch("touchEnd"), touch("touchStart"), touch("touchEnd")], true],
])("%s reaches for the page: %p", (_name, messages, reaching) => {
  const reaches = reachingForPage()
  expect(messages.map(reaches).at(-1)).toBe(reaching)
})

test.each([
  ["the agent's tab takes it", { owner: "agent" as const, hold: null }, "Agent", "takeControl"],
  ["a free tab takes it", { owner: "unclaimed" as const, hold: null }, "Free", "takeControl"],
  ["the user's tab hands it back", { owner: "user" as const, hold: null }, "You", "handBack"],
])("the owner chip of %s", (_name, tab, chip, claim) => {
  expect(ownerControl(tab)).toMatchObject({ chip, claim })
})

test.each([
  ["a titled session", HELD, TITLE],
  ["a session the server cannot name", { ...HELD, title: null }, THE_AGENT],
])("a held tab's chip names %s", (_name, hold, waiter) => {
  expect(ownerControl({ owner: "user", hold }).title).toBe(`You control this tab. Click to hand it back to ${waiter}.`)
})

test("a held desktop's chip names the desktop", () => {
  expect(ownerControl({ owner: "user", hold: HELD }, "desktop").title).toBe(`You control this desktop. Click to hand it back to ${TITLE}.`)
})
