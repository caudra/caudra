import { expect, test } from "bun:test"

import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { NodeInstance } from "@/nodes/api"
import type { Project } from "@/projects/api"
import type { TerminalInfo } from "@/terminal/api"
import { runningShell, shellDirectories } from "./pick"

const CWD = "/home/me/project"
const OTHER_NODE = testNodeId("other_node")
const SHELL: TerminalInfo = { id: 1, cwd: CWD, command: null, exited: false }
const WORKTREE = `${CWD}-feature`
const PROJECT: Project = { id: "project", root: CWD, name: "Project", sessions: [], worktrees: [
  { id: "main", root: CWD, main: true, branch: "main", sessions: [] },
  { id: "feature", root: WORKTREE, main: false, branch: "feature", sessions: [] },
] }
const INSTANCE: NodeInstance = { instance: "remote", process_kind: "headless", app_version: "1", pid: 1, linked_at: 0,
  policy: { paused: false, revision: 1, allow_new_sessions: false, max_permission_mode: "ask", roots: [CWD, "/other"], services: ["terminal"] },
}

test("local directories include each checkout once", () => {
  expect(shellDirectories([PROJECT])).toEqual([CWD, WORKTREE])
})

test("linked directories include shared roots but no checkout outside terminal service roots", () => {
  const paused = { ...INSTANCE, policy: { ...INSTANCE.policy, paused: true, roots: [WORKTREE] } }
  expect(shellDirectories([PROJECT], [INSTANCE, paused])).toEqual([CWD, "/other"])
})

test.each<[string, TerminalInfo[], TerminalInfo | null]>([
  ["the shell in the directory", [SHELL], SHELL],
  ["the latest of several", [SHELL, { ...SHELL, id: 2 }], { ...SHELL, id: 2 }],
  ["no shell that exited", [{ ...SHELL, exited: true }], null],
  ["no program but a shell", [{ ...SHELL, command: "caudra --resume s" }], null],
  ["no shell in another directory", [{ ...SHELL, cwd: "/tmp" }], null],
  ["no shell on another node", [{ ...SHELL, node: OTHER_NODE }], null],
  ["no shell inside a computer at the same path", [{ ...SHELL, computer: "dev" }], null],
])("the running shell is %s", (_, terminals, expected) => {
  expect(runningShell(terminals, SELF_NODE, CWD)).toEqual(expected)
})
