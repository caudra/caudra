import { expect, test } from "bun:test"

import { testNodeId } from "@/test/ids"
import type { LinkedNode, NodeInstance } from "@/nodes/api"
import { SELF_NODE } from "@/lib/node"
import { sessionTarget, startRoots, targetKey, withinRoot } from "@/nodes/routing"
import type { AppState } from "@/store"

const ROOT = "/work/project"
const FIRST: NodeInstance = {
  instance: "first", process_kind: "tui", pid: 1, app_version: "0.2.0", linked_at: 0,
  policy: { revision: 1, paused: false, allow_new_sessions: true, roots: [ROOT], max_permission_mode: "ask", services: ["workbench"] },
}
const SECOND: NodeInstance = { ...FIRST, instance: "second", pid: 2 }
const NODE: LinkedNode = {
  id: testNodeId("r"), label: "Machine", kind: "remote", online: true,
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

test("a linked node's session goes over its own socket, the server's own sessions over the server's", () => {
  const sessions = { linked: { node: NODE.id }, own: { node: SELF_NODE } } as unknown as Pick<AppState, "sessions">["sessions"]
  expect(sessionTarget({ sessions }, "linked")).toEqual({ node: NODE.id, session: "linked" })
  expect(sessionTarget({ sessions }, "own")).toEqual({ node: SELF_NODE })
  expect(sessionTarget({ sessions }, null)).toEqual({ node: SELF_NODE })
  expect(targetKey({ node: NODE.id, session: "linked" })).not.toBe(targetKey({ node: NODE.id }))
})

test("a node starts sessions in the roots of each process that starts them", () => {
  const paused = { ...SECOND, policy: { ...SECOND.policy, paused: true, roots: ["/paused"] } }
  const closed = { ...SECOND, policy: { ...SECOND.policy, allow_new_sessions: false, roots: ["/closed"] } }
  const other = { ...SECOND, policy: { ...SECOND.policy, roots: [ROOT, "/other"] } }
  expect(startRoots({ ...NODE, instances: [FIRST, other, paused, closed] })).toEqual([ROOT, "/other"])
  expect(startRoots(undefined)).toEqual([])
})
