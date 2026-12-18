import { expect, test } from "bun:test"
import { THE_AGENT, handBack, holdText } from "./hold"
import type { ClientMessage, TabHold } from "./schema"

const TITLE = "Order the parts"
const REASON = "log in to the shop"
const NOTE = "Logged in, the cart is ready"
const HELD: TabHold = { session: "ses_1", title: TITLE, reason: null, since: 0 }

test.each([
  ["a titled session", HELD, `You're driving. ${TITLE} is waiting for this tab.`],
  ["a session the server cannot name", { ...HELD, title: null }, `You're driving. ${THE_AGENT} is waiting for this tab.`],
  ["an agent that asked for the tab", { ...HELD, reason: REASON }, `${TITLE} asks: ${REASON}`],
  ["an unnamed agent that asked", { ...HELD, title: null, reason: REASON }, `${THE_AGENT} asks: ${REASON}`],
])("the banner names %s", (_name, hold, text) => {
  expect(holdText(hold)).toBe(text)
})

test.each<[string, string, ClientMessage]>([
  ["a note, trimmed", `  ${NOTE}  `, { type: "handBack", note: NOTE }],
  ["no note for a blank one", "   ", { type: "handBack" }],
])("a hand-back carries %s", (_name, note, message) => {
  expect(handBack(note)).toEqual(message)
})

test("the banner over a held desktop says the agent waits for the desktop", () => {
  expect(holdText(HELD, "desktop")).toBe(`You're driving. ${TITLE} is waiting for this desktop.`)
})
