import { expect, test } from "bun:test"

import { nodeIdSchema } from "@/lib/node"
import type { LinkedNode, NodeInstance } from "@/nodes/api"
import { AMBIGUOUS_INSTANCE, chooseInstance, instancePath, NEW_SESSIONS_OFF, NO_INSTANCE, OUTSIDE_ROOTS, OUTSIDE_START_ROOTS, SESSION_NOT_SERVED, withinRoot } from "@/nodes/routing"

const ROOT = "/work/project"
const FIRST: NodeInstance = {
  instance: "first", process_kind: "tui", pid: 1, app_version: "0.2.0", linked_at: 0,
  policy: { revision: 1, paused: false, allow_new_sessions: true, roots: [ROOT], max_permission_mode: "ask", services: ["workbench"] },
}
const SECOND: NodeInstance = { ...FIRST, instance: "second", pid: 2 }
const NODE: LinkedNode = {
  id: nodeIdSchema.parse("r".repeat(43)), label: "Machine", kind: "remote", online: true,
  instances: [FIRST, SECOND], sessions: { total: 2, offline: 0 }, scopes: [],
  created_at: null, last_seen: null, revoked_at: null,
}

test.each([
  [ROOT, ROOT, true],
  [`${ROOT}/child`, ROOT, true],
  [`${ROOT}-other`, ROOT, false],
  [`${ROOT}/../other`, ROOT, false],
  [`${ROOT}/./child/..`, ROOT, true],
  ["relative", ROOT, false],
  [ROOT, "/", true],
  [String.raw`C:\work\project\child`, String.raw`C:\work\project`, true],
  [String.raw`C:\work\project-other`, String.raw`C:\work\project`, false],
  [String.raw`C:\work\project\..\other`, String.raw`C:\work\project`, false],
])("remote path %s under %s: %p", (path, root, admitted) => {
  expect(withinRoot(path, root)).toBe(admitted)
})

test("an explicit instance is selected even when its host will refuse the request", () => {
  expect(chooseInstance(NODE, { instance: SECOND.instance, cwd: "/elsewhere", savedSession: true })).toBe(SECOND.instance)
  expect(chooseInstance(undefined, { instance: SECOND.instance })).toBe(SECOND.instance)
})

test("a request with zero or several admitting instances is never sent to an arbitrary host", () => {
  expect(() => chooseInstance(NODE, { cwd: ROOT, newSession: true })).toThrow(AMBIGUOUS_INSTANCE)
  expect(() => chooseInstance(undefined)).toThrow(NO_INSTANCE)
  expect(() => chooseInstance(NODE, { cwd: `${ROOT}-other`, newSession: true })).toThrow(`TUI (PID 1): ${ROOT}-other ${OUTSIDE_START_ROOTS}; TUI (PID 2): ${ROOT}-other ${OUTSIDE_START_ROOTS}`)
  expect(() => chooseInstance(NODE, { cwd: ROOT, savedSession: true })).toThrow(`TUI (PID 1): ${SESSION_NOT_SERVED}; TUI (PID 2): ${SESSION_NOT_SERVED}`)
})

test("one refused candidate says exactly why its node would refuse", () => {
  const node = { ...NODE, instances: [FIRST] }
  const cwd = `${ROOT}-other`
  expect(() => chooseInstance(node, { cwd, http: true })).toThrow(`${cwd} ${OUTSIDE_ROOTS}`)
  expect(() => chooseInstance(node, { cwd, newSession: true })).toThrow(`${cwd} ${OUTSIDE_START_ROOTS}`)
  expect(chooseInstance(node, { cwd: `${ROOT}/child`, newSession: true })).toBe(FIRST.instance)
  expect(() => chooseInstance({ ...node, instances: [{ ...FIRST, policy: { ...FIRST.policy, allow_new_sessions: false } }] }, { cwd: ROOT, newSession: true })).toThrow(NEW_SESSIONS_OFF)
})

test("several refused candidates each explain their own policy", () => {
  const node = { ...NODE, instances: [
    { ...FIRST, policy: { ...FIRST.policy, allow_new_sessions: false } },
    { ...SECOND, policy: { ...SECOND.policy, roots: [`${ROOT}-other`] } },
  ] }
  expect(() => chooseInstance(node, { cwd: ROOT, newSession: true })).toThrow(`TUI (PID 1): ${NEW_SESSIONS_OFF}; TUI (PID 2): ${ROOT} ${OUTSIDE_START_ROOTS}`)
})

test("saved sessions exclude TUIs while policy selects the unique admitting host", () => {
  const headless: NodeInstance = { ...SECOND, process_kind: "headless", policy: { ...SECOND.policy!, services: ["terminal"] } }
  const node = { ...NODE, instances: [FIRST, headless] }
  expect(chooseInstance(node, { cwd: ROOT, savedSession: true })).toBe(SECOND.instance)
  expect(chooseInstance(node, { service: "terminal" })).toBe(SECOND.instance)
  expect(chooseInstance({ ...node, instances: [FIRST, { ...headless, policy: { ...headless.policy!, allow_new_sessions: false } }] }, { cwd: ROOT, newSession: true })).toBe(FIRST.instance)
})

test.each([
  ["its headless node", [FIRST, { ...SECOND, process_kind: "headless" as const, linked_at: 5 }], SECOND.instance],
  ["the one linked longest", [{ ...FIRST, linked_at: 5 }, SECOND], SECOND.instance],
  ["no tie", [FIRST, SECOND], AMBIGUOUS_INSTANCE],
  ["no pair of headless nodes", [{ ...FIRST, process_kind: "headless" as const }, { ...SECOND, process_kind: "headless" as const, linked_at: 5 }], AMBIGUOUS_INSTANCE],
])("a request that reaches the machine picks %s", (_name, instances, expected) => {
  const node = { ...NODE, instances }
  const choose = () => chooseInstance(node, { cwd: ROOT, http: true })
  if (expected === AMBIGUOUS_INSTANCE) expect(choose).toThrow(AMBIGUOUS_INSTANCE)
  else expect(choose()).toBe(expected)
  expect(() => chooseInstance(node, { cwd: ROOT, http: true, newSession: true })).toThrow(AMBIGUOUS_INSTANCE)
})

test("instance selectors preserve and replace other query parameters", () => {
  expect(instancePath("/api/acp?node=remote&instance=old", SECOND.instance)).toBe("/api/acp?node=remote&instance=second")
  expect(instancePath("/api/n/remote/projects", FIRST.instance)).toBe("/api/n/remote/projects?instance=first")
})
