import { expect, test } from "bun:test"

import { dockBlock, type DockBlock, type DockFacts } from "@/chat/children/dock"

const OPEN: DockFacts = { state: "working", stopping: false, past: false, open: true, readiness: "ready", guides: true, writable: true }

test.each<[string, Partial<DockFacts>, DockBlock | null]>([
  ["a working child of a session this page drives", {}, null],
  ["a child the page knows no state of yet", { state: null }, "loading"],
  ["a finished child, even while reconnecting", { state: "completed", open: false }, "completed"],
  ["a stopped child", { state: "stopped" }, "stopped"],
  ["a failed child of an earlier run", { state: "failed", past: true }, "failed"],
  ["an earlier run still listed as working", { past: true }, "past"],
  ["a child asked to stop", { stopping: true }, "stopping"],
  ["a reconnecting page", { open: false }, "reconnecting"],
  ["a session still loading, before its features are known", { readiness: "loading", guides: false }, "reconnecting"],
  ["a server that cannot guide", { guides: false }, "needs-update"],
  ["a session another process holds", { readiness: "held" }, "held"],
  ["a closed session", { readiness: "closed" }, "read-only"],
  ["a session this page may not change", { writable: false }, "read-only"],
])("%s: %p", (_name, facts, block) => {
  expect(dockBlock({ ...OPEN, ...facts })).toBe(block)
})
