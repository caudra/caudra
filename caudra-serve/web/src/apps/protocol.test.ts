import { expect, test } from "bun:test"

import { APP_MESSAGE, APP_PROTOCOL, frameMessage, fromFrame, handshake, MAX_ERROR_CHARS, parentMessage, OPAQUE_ORIGIN } from "./protocol"

const ENVELOPE = { type: APP_MESSAGE, v: APP_PROTOCOL } as const
const frame = {} as Window
const other = {} as Window
const { port1: PORT } = new MessageChannel()

const from = frameMessage

test("reads what the app's frame says on its port", () => {
  expect(from({ ...ENVELOPE, kind: "mounted" })).toEqual({ ...ENVELOPE, kind: "mounted" })
  expect(from({ ...ENVELOPE, kind: "call", id: 3, tool: "list_issues", input: { open: true } })).toEqual({
    ...ENVELOPE,
    kind: "call",
    id: 3,
    tool: "list_issues",
    input: { open: true },
  })
  expect(from({ ...ENVELOPE, kind: "error", message: "x".repeat(MAX_ERROR_CHARS + 10) })).toMatchObject({ message: "x".repeat(MAX_ERROR_CHARS) })
})

test("tells the frame's window from any other", () => {
  expect(fromFrame({ source: frame }, frame)).toBe(true)
  expect(fromFrame({ source: other }, frame)).toBe(false)
  expect(fromFrame({ source: null }, null)).toBe(false)
})

test.each([
  ["a ready from this page's origin", { ...ENVELOPE, kind: "ready" }, location.origin, [PORT]],
  ["a ready without a port", { ...ENVELOPE, kind: "ready" }, OPAQUE_ORIGIN, []],
  ["a ready with two ports", { ...ENVELOPE, kind: "ready" }, OPAQUE_ORIGIN, [PORT, PORT]],
  ["another message with a port", { ...ENVELOPE, kind: "mounted" }, OPAQUE_ORIGIN, [PORT]],
])("takes no port from %s", (_, data, origin, ports) => {
  expect(handshake({ data, origin, ports })).toBeNull()
})

test("takes the port of a ready from an opaque origin", () => {
  expect(handshake({ data: { ...ENVELOPE, kind: "ready" }, origin: OPAQUE_ORIGIN, ports: [PORT] })).toBe(PORT)
})

test.each([
  null,
  [[]],
  "ready",
  { type: "caudra:page", v: APP_PROTOCOL, kind: "mounted" },
  { ...ENVELOPE, kind: "ready" },
  { ...ENVELOPE, v: 2, kind: "mounted" },
  { ...ENVELOPE, kind: "reply", id: 1, ok: true, value: 1 },
  { ...ENVELOPE, kind: "call", id: 0, tool: "a", input: {} },
  { ...ENVELOPE, kind: "call", id: 1.5, tool: "a", input: {} },
  { ...ENVELOPE, kind: "call", id: "1", tool: "a", input: {} },
  { ...ENVELOPE, kind: "call", id: 1, tool: "a b", input: {} },
  { ...ENVELOPE, kind: "call", id: 1, tool: "x".repeat(65), input: {} },
  { ...ENVELOPE, kind: "error", message: 1 },
])("refuses %p", (data) => {
  expect(from(data)).toBeNull()
})

test("reads what the page says to the frame", () => {
  expect(parentMessage({ ...ENVELOPE, kind: "reply", id: 1, ok: true, value: [1] })).toMatchObject({ ok: true, value: [1] })
  expect(parentMessage({ ...ENVELOPE, kind: "reply", id: 1, ok: false, error: { kind: "denied", message: "no" } })).toMatchObject({ error: { kind: "denied", message: "no" } })
  expect(parentMessage({ ...ENVELOPE, kind: "theme", theme: "dark" })).toMatchObject({ theme: "dark" })
  expect(parentMessage({ ...ENVELOPE, kind: "changed", clock: 4 })).toMatchObject({ clock: 4 })
})

test.each([
  { ...ENVELOPE, kind: "reply", id: 1, ok: false },
  { ...ENVELOPE, kind: "reply", id: -1, ok: true, value: 1 },
  { ...ENVELOPE, kind: "theme", theme: "blue" },
  { ...ENVELOPE, kind: "changed", clock: Number.NaN },
  { ...ENVELOPE, kind: "call", id: 1, tool: "a", input: {} },
])("the frame refuses %p", (data) => {
  expect(parentMessage(data)).toBeNull()
})
