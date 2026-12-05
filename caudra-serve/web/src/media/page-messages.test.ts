import { expect, test } from "bun:test"

import { FRAME_MAX_HEIGHT, FRAME_MIN_HEIGHT } from "./frame-messages"
import { MAX_BLOCKED_HOSTS, pageMessage, restoreScroll, scrollTo } from "./page-messages"

const ENVELOPE = { type: "caudra:page", version: 1 } as const
const OPAQUE = "null"
const frame = {} as Window
const other = {} as Window

function from(data: unknown, source: Window | null = frame, origin = OPAQUE) {
  return pageMessage({ data, source, origin }, frame)
}

test("reads what the page in its frame says", () => {
  expect(from({ ...ENVELOPE, kind: "ready", path: "site/index.html" })).toEqual({ ...ENVELOPE, kind: "ready", path: "site/index.html" })
  expect(from({ ...ENVELOPE, kind: "open", path: "docs/guide.md", fragment: "intro" })).toMatchObject({ path: "docs/guide.md", fragment: "intro" })
})

test.each([
  ["another window", other, OPAQUE],
  ["no window", null, OPAQUE],
  ["this app's origin", frame, location.origin],
  ["a named origin", frame, "https://example.test"]
])("ignores a message from %s", (_, source, origin) => {
  expect(from({ ...ENVELOPE, kind: "ready", path: "index.html" }, source, origin)).toBeNull()
})

test("ignores every message while the frame has no window", () => {
  expect(pageMessage({ data: { ...ENVELOPE, kind: "ready", path: "index.html" }, source: frame, origin: OPAQUE }, null)).toBeNull()
})

test.each([
  null,
  "ready",
  { ...ENVELOPE, kind: "navigate", path: "index.html" },
  { ...ENVELOPE, kind: "ready" },
  { ...ENVELOPE, version: 2, kind: "ready", path: "index.html" },
  { type: "caudra:height", version: 1, kind: "height", height: 400 },
  { ...ENVELOPE, kind: "height", height: "400" },
  { ...ENVELOPE, kind: "height", height: Infinity },
  { ...ENVELOPE, kind: "scroll", fraction: NaN, x: 0, y: 0 },
  { ...ENVELOPE, kind: "open", path: "../secret.html", fragment: null },
  { ...ENVELOPE, kind: "open", path: ".env", fragment: null },
  { ...ENVELOPE, kind: "open", path: ".git/x", fragment: null },
  { ...ENVELOPE, kind: "open", path: "a/.b/c", fragment: null },
  { ...ENVELOPE, kind: "external", url: "javascript:void(0)" },
  { ...ENVELOPE, kind: "external", url: "/relative" },
  { ...ENVELOPE, kind: "open", path: "docs/../../secret.md", fragment: null },
  { ...ENVELOPE, kind: "open", path: "/etc/passwd", fragment: null },
  { ...ENVELOPE, kind: "open", path: "docs\\guide.md", fragment: null },
  { ...ENVELOPE, kind: "open", path: "", fragment: null }
])("drops %j", (data) => {
  expect(from(data)).toBeNull()
})

test.each([
  [{ kind: "height", height: 1 }, { height: FRAME_MIN_HEIGHT }],
  [{ kind: "height", height: 1e9 }, { height: FRAME_MAX_HEIGHT }],
  [{ kind: "height", height: 420.2 }, { height: 421 }],
  [{ kind: "scroll", fraction: 3, x: -5, y: 1e12 }, { fraction: 1, x: 0, y: 10_000_000 }],
  [{ kind: "scroll", fraction: -1, x: 10, y: 20 }, { fraction: 0, x: 10, y: 20 }],
  [{ kind: "blocked", remote: -3, hosts: [], fetch: 2.7 }, { remote: 0, fetch: 2 }]
])("clamps %j", (message, clamped) => {
  expect(from({ ...ENVELOPE, ...message })).toMatchObject(clamped)
})

test("keeps the blocked hosts unique and bounded", () => {
  const hosts = Array.from({ length: MAX_BLOCKED_HOSTS + 5 }, (_, index) => `host${index}.test`)
  const message = from({ ...ENVELOPE, kind: "blocked", remote: 30, hosts: [hosts[0], ...hosts], fetch: 0 })
  expect(message).toMatchObject({ hosts: hosts.slice(0, MAX_BLOCKED_HOSTS) })
})

test("messages to the page carry the envelope and clamp what they ask", () => {
  expect(scrollTo(2)).toEqual({ ...ENVELOPE, kind: "scroll-to", fraction: 1 })
  expect(restoreScroll(-1, 30)).toEqual({ ...ENVELOPE, kind: "restore", x: 0, y: 30 })
})
