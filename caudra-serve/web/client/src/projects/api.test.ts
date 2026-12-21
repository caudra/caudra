import { expect, test } from "bun:test"

import type { CenterTab } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { checkoutAt, goneTabs, groupHolds, groupsHolding, projectGroup, projectsApi, worktreeGroup, type Project, type Worktree } from "@/projects/api"

const OTHER_NODE = testNodeId("other_node")
const IN_APP = "s-app"
const IN_NOTES = "s-notes"
const UNKNOWN = "s-unknown"
const IN_WORK = "s-work"

const tree = (id: string, root: string, main: boolean): Worktree => ({ id, root, branch: id, main, sessions: [] })
const APP: Project = {
  id: "app",
  root: "/work/app",
  name: "app",
  worktrees: [tree("app", "/work/app", true), tree("login", "/work/app.worktrees/login", false)],
  sessions: [],
}
const NOTES: Project = { id: "notes", root: "/work/notes", name: "notes", worktrees: null, sessions: [] }
const CWDS: Record<string, string> = { [IN_APP]: "/work/app.worktrees/login/src", [IN_NOTES]: "/work/notes" }
const cwdOf = (session: string) => CWDS[session]

const file = (worktree: string, node = SELF_NODE): CenterTab => ({ kind: "file", node, worktree, path: "a.ts" })
const chat = (session: string): CenterTab => ({ kind: "chat", session, node: SELF_NODE })
const browser = (project: string): CenterTab => ({ kind: "browser", node: SELF_NODE, project, page: "p1" })
const TERMINAL: CenterTab = { kind: "terminal", id: 1, node: SELF_NODE }

test("starting from a detached checkout asks the chosen machine for a new branch and refuses a reused checkout", async () => {
  const created = tree("new", "/work/new", false)
  const request = { project: APP.id, source: "login", expected_branch: null, branch: " " }
  let status = 201
  const api = projectsApi(async (path, init) => {
    expect(path).toBe(`/api/n/${OTHER_NODE}/projects/app/worktrees/fresh`)
    expect(init?.method).toBe("POST")
    expect(JSON.parse(String(init?.body))).toEqual({ source: "login", expected_branch: null })
    return Response.json(created, { status })
  }, { getItem: () => null, setItem: () => {}, removeItem: () => {} }, OTHER_NODE)
  expect(await api.freshWorktree(request)).toEqual({ ...created, node: OTHER_NODE })
  status = 200
  await expect(api.freshWorktree(request)).rejects.toThrow("Unexpected worktree response")
})

test("the chosen machine suggests the name of a fresh worktree", async () => {
  const branch = "caudra/strong-hip-ghoul"
  const api = projectsApi(async (path, init) => {
    expect(path).toBe(`/api/n/${OTHER_NODE}/projects/app/worktrees/fresh`)
    expect(init?.method).toBeUndefined()
    return Response.json({ branch })
  }, { getItem: () => null, setItem: () => {}, removeItem: () => {} }, OTHER_NODE)
  expect(await api.suggestWorktreeName(APP.id)).toBe(branch)
})

test.each<[string, boolean, CenterTab]>([
  ["a file in the gone project's linked worktree", true, file("login")],
  ["a graph of its main checkout", true, { kind: "graph", node: SELF_NODE, worktree: "app" }],
  ["its browser", true, browser("app")],
  ["the chat of a session in one of its worktrees", true, chat(IN_APP)],
  ["a file in a kept project", false, file("notes")],
  ["the chat of a session in a kept project", false, chat(IN_NOTES)],
  ["the chat of a session the page cannot place", false, chat(UNKNOWN)],
  ["a file on another node", false, file("login", OTHER_NODE)],
  ["another project's browser", false, browser("notes")],
  ["a terminal", false, TERMINAL],
])("whether removing a project closes %s: %p", (_, closes, tab) => {
  expect(goneTabs(SELF_NODE, [APP, NOTES], [NOTES], cwdOf)(tab)).toBe(closes)
})

test.each<[string, string, string | undefined, string | undefined]>([
  ["a linked worktree outside the main checkout", "/work/app.worktrees/login", "app", "login"],
  ["a folder in a linked worktree", "/work/app.worktrees/login/src", "app", "login"],
  ["the main checkout", "/work/app", "app", "app"],
  ["a project outside git", "/work/notes/drafts", "notes", undefined],
  ["a sibling that shares a prefix", "/work/application", undefined, undefined],
])("checkoutAt finds %s", (_, directory, project, worktree) => {
  const found = checkoutAt(directory, [APP, NOTES])
  expect([found?.project.id, found?.worktree?.id]).toEqual([project, worktree])
})

test.each<[string, string, boolean]>([
  ["the project's row", "project", true],
  ["the main checkout's row", "app", false],
  ["the linked worktree's row", "login", true],
])("whether %s lists a session in a linked worktree: %p", (_, row, listed) => {
  const group = row === "project" ? projectGroup(APP) : worktreeGroup(APP.worktrees!.find((tree) => tree.id === row)!)
  expect(groupHolds(group, CWDS[IN_APP]!, [APP, NOTES])).toBe(listed)
})

test("the rows that list a session in a linked worktree put the worktree's first, then its project's", () => {
  expect(groupsHolding(CWDS[IN_APP]!, [APP, NOTES])).toEqual([worktreeGroup(APP.worktrees![1]!), projectGroup(APP)])
})

test("a removed worktree closes its own tabs but not its sessions' chats, which move to the main checkout", () => {
  const kept: Project = { ...APP, worktrees: [APP.worktrees![0]!] }
  const gone = goneTabs(SELF_NODE, [APP], [kept], cwdOf)

  expect([file("login"), file("app"), chat(IN_APP), browser("app")].map(gone)).toEqual([true, false, false, false])
})

test("a removed folder that holds other projects closes only its own chats", () => {
  const work: Project = { id: "work", root: "/work", name: "work", worktrees: null, sessions: [] }
  const cwds: Record<string, string> = { ...CWDS, [IN_WORK]: "/work/scratch" }
  const gone = goneTabs(SELF_NODE, [work, APP, NOTES], [APP, NOTES], (session) => cwds[session])

  expect([chat(IN_WORK), chat(IN_APP), chat(IN_NOTES), browser("work")].map(gone)).toEqual([true, false, false, true])
})
