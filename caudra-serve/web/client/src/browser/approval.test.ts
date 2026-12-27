import { expect, test } from "bun:test"
import { approvalAsk, approvalOp, reject } from "./approval"
import { THE_AGENT } from "./hold"
import type { ClientMessage, TabApproval } from "./schema"

const TITLE = "Order the parts"
const REASON = "places the order for 3 parts"
const NOTE = "use the cheaper shipping"
const ASKED: TabApproval = {
  id: "apr_place-order-1",
  session: "ses_1",
  title: TITLE,
  reason: REASON,
  op: "click",
  label: "Place order",
  role: "button",
  value: null,
  clipped: false,
  rect: [640, 512, 180, 40],
  since: 0,
}

test.each([
  ["a titled session", ASKED, `${TITLE} asks you to approve: ${REASON}`],
  ["a session the server cannot name", { ...ASKED, title: null }, `${THE_AGENT} asks you to approve: ${REASON}`],
])("the banner names %s", (_name, approval, text) => {
  expect(approvalAsk(approval)).toBe(text)
})

test.each<[string, Partial<TabApproval>, string]>([
  ["a click on an element", {}, 'Click "Place order"'],
  ["what a field gets typed", { op: "type", label: "Email", value: "ada@example.com" }, 'Type "ada@example.com" into "Email"'],
  ["text cut short", { op: "type", label: "Message", value: "Dear Ada", clipped: true }, 'Type "Dear Ada…" into "Message"'],
  ["a sensitive field without its value", { op: "type", label: "Password", value: null }, 'Type into "Password"'],
  ["the option a select gets", { op: "select", label: "Country", value: "Norway" }, 'Choose "Norway" in "Country"'],
  ["Enter pressed on the page", { op: "press", label: null, value: null }, "Press Enter"],
  ["a key pressed in an element", { op: "press", label: "Search", value: "Escape" }, 'Press Escape in "Search"'],
  ["a scroll of the page", { op: "scroll_down", label: null }, "Scroll down"],
  ["a drag on an element", { op: "drag", label: "Room", value: null }, 'Drag across "Room"'],
  ["a drag on the page", { op: "drag", label: null, value: null }, "Drag across the page"],
  ["the request a reveal shows", { op: "reveal", label: "POST https://shop.example/login", role: null, rect: null }, "Show the agent the unmasked headers, cookies and body of POST https://shop.example/login"],
])("the op shows %s", (_name, fields, text) => {
  expect(approvalOp({ ...ASKED, ...fields })).toBe(text)
})

test.each<[string, string, ClientMessage]>([
  ["a note, trimmed", `  ${NOTE}  `, { type: "reject", approval: ASKED.id, note: NOTE }],
  ["no note for a blank one", "   ", { type: "reject", approval: ASKED.id }],
])("a rejection carries %s", (_name, note, message) => {
  expect(reject(ASKED, note)).toEqual(message)
})
