import { expect, test } from "bun:test"

import type { SessionStatus } from "@/events/stream"
import { SELF_NODE } from "@/lib/node"
import type { Project, Worktree } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import type { Attention } from "@/sessions/organization"
import type { Ref } from "./format"
import { branchSessions, commitSessions, NO_BRANCH_SESSIONS, pillsOn } from "./sessions"

const MAIN: Worktree = { id: "main", root: "/repo", branch: "main", main: true, sessions: [] }
const TOPIC: Worktree = { id: "topic", root: "/repo/.worktrees/topic", branch: "topic", main: false, sessions: [] }
const DETACHED: Worktree = { id: "detached", root: "/elsewhere/detached", branch: null, main: false, sessions: [] }
const PROJECT: Project = { id: "repo", root: "/repo", name: "repo", worktrees: [MAIN, TOPIC, DETACHED], sessions: [] }
const OTHER: Project = { id: "other", root: "/other", name: "other", worktrees: [{ ...MAIN, id: "other-main", root: "/other" }], sessions: [] }

const session = (id: string, cwd: string): ListedSession => ({ id, cwd, title: id, name: id })
const KNOWN = Object.fromEntries([
  session("in-main", "/repo/src"),
  session("in-topic", "/repo/.worktrees/topic"),
  session("asking-in-topic", "/repo/.worktrees/topic/web"),
  session("in-detached", "/elsewhere/detached"),
  session("in-other", "/other"),
].map(row => [row.id, row]))
const PILLS: Record<string, Attention> = { "in-main": "working", "in-topic": "working", "asking-in-topic": "approval", "in-detached": "unseen", "in-other": "working" }

const ids = (found: readonly { session: ListedSession }[] | undefined) => found?.map(({ session }) => session.id)

test("sessions go to the innermost checkout of the graph's repository, the most pressing first", () => {
  const found = branchSessions([OTHER, PROJECT], MAIN, KNOWN, PILLS)
  expect(Object.fromEntries([...found.branches].map(([branch, sessions]) => [branch, ids(sessions)]))).toEqual({
    main: ["in-main"],
    topic: ["asking-in-topic", "in-topic"],
  })
  expect(found.detached).toEqual([])
})

test.each([
  ["detached", ["in-detached"]],
  ["main", []],
] as const)("a detached checkout's sessions mark the graph of %s only", (graph, detached) => {
  const worktree = PROJECT.worktrees!.find(tree => tree.id === graph)!
  expect(ids(branchSessions([PROJECT], worktree, KNOWN, PILLS).detached)).toEqual([...detached])
})

test("a worktree no project lists has no sessions", () => {
  expect(branchSessions([OTHER], MAIN, KNOWN, PILLS)).toBe(NO_BRANCH_SESSIONS)
})

const ref = (kind: Ref["kind"], name: string) => ({ kind, name }) as Ref

test.each([
  ["the checked-out branch", [ref("head", "main")], ["in-main"]],
  ["another checkout's branch", [ref("branch", "topic")], ["asking-in-topic", "in-topic"]],
  ["a detached HEAD", [ref("head", "HEAD")], ["in-detached"]],
  ["a remote branch and a tag", [ref("remote", "origin/main"), ref("tag", "main")], []],
  ["a branch twice", [ref("head", "main"), ref("branch", "main")], ["in-main"]],
] as const)("a commit with %s", (_, refs, expected) => {
  const sessions = branchSessions([PROJECT], DETACHED, KNOWN, PILLS)
  expect(ids(commitSessions(refs, sessions))).toEqual([...expected])
})

const status = (id: string, state: SessionStatus["state"], offline = false): SessionStatus => ({ session: id, state, holder: "server", subagents: [], more: 0, ...offline ? { offline } : {} })

test("pills leave out sessions that want nothing, are unknown, or are on another node", () => {
  const state = {
    statuses: { "in-main": status("in-main", "working"), "in-topic": status("in-topic", "idle"), stranger: status("stranger", "working"), remote: status("remote", "working") },
    unseenSessions: { "in-detached": true },
    sessions: {},
    known: { ...KNOWN, remote: { ...session("remote", "/repo"), node: "laptop" } },
  } as unknown as Parameters<typeof pillsOn>[0]
  expect(pillsOn(state, SELF_NODE)).toEqual({ "in-main": "working", "in-detached": "unseen" })
})
