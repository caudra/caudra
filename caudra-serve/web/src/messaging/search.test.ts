import { expect, test } from "bun:test"

import { messagingSearch, nextSearch } from "#web/messaging/search"

const NODE = "node_laptop"
const SESSION = "ses_build"
const TOPIC = "ci.failures"
const SEQ = 42
const TOO_LONG = "x".repeat(513)

test.each([
  ["no keys", {}, {}],
  ["the default view and box", { view: "overview", box: "review" }, {}],
  ["every key a view can use", { view: "topics", node: NODE, session: SESSION, participant: "agt_qa", topic: TOPIC, seq: SEQ, box: "messages", status: "held", group: "jobs" }, { view: "topics", node: NODE, session: SESSION, participant: "agt_qa", topic: TOPIC, seq: SEQ, box: "messages", status: "held", group: "jobs" }],
  ["an unknown view and box", { view: "canvas", box: "spam" }, {}],
  ["a topic the router read as a number", { topic: 42 }, { topic: "42" }],
  ["a sequence written as text", { seq: "7" }, { seq: 7 }],
  ["a negative sequence and an empty id", { seq: -1, participant: "" }, {}],
  ["a fractional sequence", { seq: 1.5 }, {}],
  ["an id longer than any the hub hands out", { session: TOO_LONG }, {}],
  ["keys of other pages", { panel: "docs", doc: "messaging", text: "draft" }, {}],
] as const)("the page reads an address with %s", (_, search, expected) => {
  expect(messagingSearch(search)).toEqual(expected)
})

test("a change within a view keeps its scope, selection and filters, and an undefined key comes out", () => {
  const previous = { view: "activity", node: NODE, status: "held", seq: SEQ }

  expect(nextSearch(previous, { topic: TOPIC })).toEqual({ view: "activity", node: NODE, status: "held", seq: SEQ, topic: TOPIC })
  expect(nextSearch(previous, { seq: undefined })).toEqual({ view: "activity", node: NODE, status: "held" })
})

test.each([
  ["another view", { view: "participants" }, { view: "participants", node: NODE }],
  ["the overview", { view: undefined }, { node: NODE }],
  ["another view with its own filter", { view: "activity", status: "refused" }, { view: "activity", node: NODE, status: "refused" }],
] as const)("going to %s keeps only the machine scope of the last view", (_, change, expected) => {
  const previous = { view: "topics", node: NODE, topic: TOPIC, status: "archived", seq: SEQ }

  expect(nextSearch(previous, change)).toEqual(expected)
})

test("naming the shown view changes nothing", () => {
  const previous = { view: "topics", node: NODE, topic: TOPIC }

  expect(nextSearch(previous, { view: "topics" })).toEqual(previous)
})

test("keys of other pages, such as the Docs panel's, stay through every change", () => {
  const previous = { panel: "docs", doc: "messaging", view: "work", group: "jobs" }

  expect(nextSearch(previous, { view: "map" })).toEqual({ panel: "docs", doc: "messaging", view: "map" })
})
