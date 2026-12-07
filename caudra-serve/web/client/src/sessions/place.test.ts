import { expect, test } from "bun:test"

import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import type { Project, Worktree } from "@/projects/api"
import { defaultPlace, latestCheckout, placeOptions } from "@/sessions/place"
import type { AppState } from "@/store"

const NODE = testNodeId("node")
const OLD = 1
const NEW = 2
const MAIN: Worktree = { id: "main", root: "/work/app", branch: "main", main: true, sessions: [{ id: "a", title: "", cwd: "/work/app", updated_at: OLD }] }
const FEATURE: Worktree = { id: "feature", root: "/work/app-feature", branch: "feature", main: false, sessions: [{ id: "b", title: "", cwd: "/work/app-feature", updated_at: NEW }] }
const APP: Project = { id: "app", root: MAIN.root, name: "app", worktrees: [MAIN, FEATURE], sessions: [] }
const PLAIN: Project = { id: "plain", root: "/work/plain", name: "plain", worktrees: null, sessions: [] }
const GROUP = { root: "/srv/site", sessions: "/api/n/x/worktrees/site/sessions", node: NODE, instance: "i-1" }
const ACTIVE = "s-active"

function state(overrides: Partial<AppState>): AppState {
  return { group: null, activeSessionId: null, sessions: {}, projectTree: [PLAIN, APP], nodeProjects: {}, nodeListing: { kind: "listed", nodes: [] }, ...overrides } as unknown as AppState
}

test("a machine offers its instance's projects and the shared roots none of them covers, and nothing until an instance is chosen", () => {
  const policy = { revision: 1, paused: false, allow_new_sessions: true, roots: [APP.root, "/srv"], max_permission_mode: "ask", services: [] }
  const instance = { instance: "i-1", process_kind: "tui" as const, pid: 1, app_version: "0.2.0", linked_at: 0, policy }
  const machine: LinkedNode = { id: NODE, label: "Machine", kind: "remote", online: true, instances: [instance], sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null }
  const listed = [{ ...APP, instance: "i-1" }, { ...PLAIN, instance: "i-2" }]

  expect(placeOptions(machine, "i-1", listed)).toEqual({ needsInstance: false, projects: [listed[0]], roots: ["/srv"] })
  expect(placeOptions({ ...machine, instances: [instance, { ...instance, instance: "i-2" }] }, undefined, listed)).toEqual({ needsInstance: true, projects: [], roots: [] })
  expect(placeOptions(undefined, undefined, null)).toEqual({ needsInstance: false, projects: undefined, roots: [] })
})

test("the checkout whose sessions changed last is the latest", () => {
  expect(latestCheckout([PLAIN, APP])).toEqual({ node: SELF_NODE, cwd: FEATURE.root })
  expect(latestCheckout([])).toBeNull()
})

test.each<[string, Partial<AppState>, Parameters<typeof defaultPlace>[1], ReturnType<typeof defaultPlace>]>([
  ["the place given wins", { group: GROUP }, { cwd: "/given", node: NODE }, { node: NODE, cwd: "/given" }],
  ["the picked row comes next", { group: GROUP }, undefined, { node: NODE, instance: "i-1", cwd: GROUP.root }],
  ["then the focused chat's directory", { activeSessionId: ACTIVE, sessions: { [ACTIVE]: { cwd: "/chat" } } as unknown as AppState["sessions"] }, undefined, { node: SELF_NODE, cwd: "/chat" }],
  ["then the latest checkout", {}, undefined, { node: SELF_NODE, cwd: FEATURE.root }],
  ["else none", { projectTree: [] }, undefined, null],
])("a new session's place: %s", (_, overrides, place, expected) => {
  expect(defaultPlace(state(overrides), place)).toEqual(expected)
})
