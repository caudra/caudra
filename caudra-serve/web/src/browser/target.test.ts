import { expect, test } from "bun:test"
import type { Project, ProjectSession } from "@/projects/api"
import { projectSessions, resolveTarget, UNTITLED, type TargetSession } from "./target"

const ROOT = "/work/app"
const OLD: ProjectSession = { id: "old", title: "Fix the login form", cwd: ROOT, updated_at: 10 }
const NEW: ProjectSession = { id: "new", title: "", cwd: `${ROOT}/web`, updated_at: 30 }
const TREE: ProjectSession = { id: "tree", title: "Try the redesign", cwd: "/work/app-redesign", updated_at: 20 }
const OPEN: TargetSession = { id: "open", title: "Just started" }

const project = (worktrees: Project["worktrees"]): Project => ({
  id: "app",
  root: ROOT,
  name: "app",
  sessions: [OLD, NEW],
  worktrees,
})
const WITH_TREE = project([{ id: "redesign", root: "/work/app-redesign", branch: "redesign", main: false, sessions: [TREE] }])
const SESSIONS = projectSessions(WITH_TREE, null)

test("a project's sessions and its worktrees' come most recent first", () => {
  expect(SESSIONS).toEqual([
    { id: "new", title: UNTITLED },
    { id: "tree", title: TREE.title },
    { id: "old", title: OLD.title },
  ])
  expect(projectSessions(project(null), null).map(({ id }) => id)).toEqual(["new", "old"])
  expect(projectSessions(undefined, null)).toEqual([])
})

test("the open session leads until the project lists it", () => {
  expect(projectSessions(WITH_TREE, OPEN)[0]).toEqual(OPEN)
  expect(projectSessions(WITH_TREE, { id: "old", title: "Renamed" })).toEqual(SESSIONS)
})

test.each([
  ["the chosen session", "old", "tree", "old"],
  ["the open chat when nothing is chosen", undefined, "tree", "tree"],
  ["the open chat when the chosen one is gone", "gone", "tree", "tree"],
  ["the most recent when the open chat works elsewhere", undefined, "elsewhere", "new"],
  ["the most recent without an open chat", undefined, null, "new"],
])("the target is %s", (_, chosen, routed, expected) => {
  expect(resolveTarget({ chosen, routed, sessions: SESSIONS })?.id).toBe(expected)
})

test("a project without sessions has no target", () => {
  expect(resolveTarget({ chosen: "old", routed: "old", sessions: [] })).toBeNull()
})
