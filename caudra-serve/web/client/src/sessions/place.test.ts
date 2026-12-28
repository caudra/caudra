import { expect, test } from "bun:test"

import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import type { Project, Worktree } from "@/projects/api"
import { defaultPlace, latestCheckout, placeOptions } from "@/sessions/place"
import type { AppState } from "@/store"
import { CAUDRA, CLIENT, RELEASE, TEST_SPACES } from "@/test/spaces"

const NODE = testNodeId("node")
const OLD = 1
const NEW = 2
const MAIN: Worktree = { id: "main", root: "/work/app", branch: "main", main: true, sessions: [{ id: "a", title: "", cwd: "/work/app", updated_at: OLD }] }
const FEATURE: Worktree = { id: "feature", root: "/work/app-feature", branch: "feature", main: false, sessions: [{ id: "b", title: "", cwd: "/work/app-feature", updated_at: NEW }] }
const APP: Project = { id: "app", root: MAIN.root, name: "app", worktrees: [MAIN, FEATURE], sessions: [] }
const PLAIN: Project = { id: "plain", root: "/work/plain", name: "plain", worktrees: null, sessions: [] }
const GROUP = { root: "/srv/site", sessions: "/api/n/x/worktrees/site/sessions", node: NODE }
const ACTIVE = "s-active"
/** The page while it shows a chat in `/chat`. */
const SHOWN: Partial<AppState> = { activeSessionId: ACTIVE, sessions: { [ACTIVE]: { cwd: "/chat" } } as unknown as AppState["sessions"] }
const OWN: Project = { ...PLAIN, id: "own", root: "/work/own", spaces: [CAUDRA] }
const INNER: Project = { ...APP, spaces: [RELEASE] }
const ELSEWHERE: Project = { ...APP, id: "elsewhere", spaces: [CLIENT] }
/** A chat in it opens in Client, unless Release itself is picked. */
const SHARED: Project = { ...APP, id: "shared", spaces: [CLIENT, RELEASE] }

function state(overrides: Partial<AppState>): AppState {
  return { group: null, space: null, spaces: TEST_SPACES, activeSessionId: null, sessions: {}, projectTree: [PLAIN, APP], nodeProjects: {}, nodeListing: { kind: "listed", nodes: [] }, ...overrides } as unknown as AppState
}

test("a machine offers its projects and the roots its processes start sessions in that none of them covers", () => {
  const policy = { revision: 1, paused: false, allow_new_sessions: true, roots: [APP.root, "/srv"], max_permission_mode: "ask", services: [] }
  const instance = { instance: "i-1", process_kind: "headless" as const, pid: 1, app_version: "0.2.0", linked_at: 0, policy }
  const paused = { ...instance, instance: "i-2", pid: 2, policy: { ...policy, paused: true, roots: ["/paused"] } }
  const machine: LinkedNode = { id: NODE, label: "Machine", kind: "remote", online: true, instances: [instance, paused], sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null }

  expect(placeOptions(machine, [APP, PLAIN])).toEqual({ projects: [APP, PLAIN], roots: ["/srv"] })
  expect(placeOptions(undefined, null)).toEqual({ projects: undefined, roots: [] })
})

test("the checkout whose sessions changed last is the latest", () => {
  expect(latestCheckout([PLAIN, APP])).toEqual({ node: SELF_NODE, cwd: FEATURE.root })
  expect(latestCheckout([])).toBeNull()
})

test.each<[string, Partial<AppState>, Parameters<typeof defaultPlace>[1], ReturnType<typeof defaultPlace>]>([
  ["the place given wins", { group: GROUP }, { cwd: "/given", node: NODE }, { node: NODE, cwd: "/given" }],
  ["an explicit machine never falls back to another", { group: GROUP }, { node: SELF_NODE }, { node: SELF_NODE, cwd: FEATURE.root }],
  ["wait for the machine in a prompt link", {}, { node: NODE }, null],
  ["the picked row comes next", { group: GROUP }, undefined, { node: NODE, cwd: GROUP.root }],
  ["then the focused chat's directory", SHOWN, undefined, { node: SELF_NODE, cwd: "/chat" }],
  ["then the latest checkout", {}, undefined, { node: SELF_NODE, cwd: FEATURE.root }],
  ["else none", { projectTree: [] }, undefined, null],
  ["a picked space offers its own checkout before a later one of a space in it", { ...SHOWN, space: CAUDRA, projectTree: [ELSEWHERE, INNER, OWN] }, undefined, { node: SELF_NODE, cwd: OWN.root }],
  ["or one shared with it", { ...SHOWN, space: RELEASE, projectTree: [ELSEWHERE, SHARED] }, undefined, { node: SELF_NODE, cwd: FEATURE.root }],
  ["then the latest one of a space in it", { ...SHOWN, space: CAUDRA, projectTree: [ELSEWHERE, INNER] }, undefined, { node: SELF_NODE, cwd: FEATURE.root }],
  ["but none that is only shared with a space in it", { ...SHOWN, space: CAUDRA, projectTree: [SHARED] }, undefined, null],
  ["and no folder of another space", { ...SHOWN, space: CAUDRA, projectTree: [ELSEWHERE, PLAIN] }, undefined, null],
  ["nor one on a machine it was asked for", { space: CAUDRA, projectTree: [OWN], nodeProjects: { [NODE]: [ELSEWHERE] } }, { node: NODE }, null],
])("a new session's place: %s", (_, overrides, place, expected) => {
  expect(defaultPlace(state(overrides), place)).toEqual(expected)
})
