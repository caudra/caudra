import { expect, test } from "bun:test"

import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import type { Project, Worktree } from "@/projects/api"
import { defaultPlace, latestCheckout } from "@/sessions/place"
import type { AppState } from "@/store"

const NODE = nodeIdSchema.parse("r".repeat(43))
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
