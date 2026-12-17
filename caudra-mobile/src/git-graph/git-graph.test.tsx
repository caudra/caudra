import { act, createRef } from "react"
import { expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react-native"
import { Uniwind } from "uniwind"

import { SELF_NODE } from "@/lib/node"
import type { Worktree } from "@/projects/api"
import type { GitGraph as Graph } from "@/workbench/schema"
import { GitGraph, type GitGraphHandle } from "~/git-graph/git-graph"
import { PAINT_VARIABLES } from "~/git-graph/lanes"
import { TEXT } from "~/git-graph/model"

const HASH = "0".repeat(64)
const HEAD = "c3c3c3c3c3"
const MIDDLE = "c2c2c2c2c2"
const ROOT = "c1c1c1c1c1"
const ROOT_SUMMARY = "Start the project"
const SEARCH_FAILED = "The server could not read the history."
const TREE: Worktree = { id: "wt", root: "/repo", branch: "main", main: true, sessions: [] }
const COMMIT = { body: null, author: "Ada", email: "ada@example.invalid", committed: 1_700_000_000, boundary: false, remote_only: false }
const LANE = { color: "current" } as const

for (const theme of ["light", "dark"] as const) Uniwind.updateCSSVariables(theme, Object.fromEntries(PAINT_VARIABLES.map(name => [name, "#888"])))

type Commit = Graph["commits"][number]
const commit = (id: string, summary: string, parents: string[], refs: Commit["refs"] = []): Commit => ({ ...COMMIT, id, summary, parents, refs })
const node = (id: string, kind: "node" | "head", input: string[], output: string[]) =>
  ({ id, kind, column: 0, color: LANE.color, input: input.map(lane => ({ id: lane, ...LANE })), output: output.map(lane => ({ id: lane, ...LANE })) })

const FIRST_PAGE: Graph = {
  commits: [commit(HEAD, "Add the graph", [MIDDLE], [{ kind: "head", name: "main" }, { kind: "remote", name: "origin/main" }]), commit(MIDDLE, "Fix the lanes", [ROOT])],
  origins: {}, next: 2, head: HEAD, shallow: false, upstream: null,
  layout: { rows: [node(HEAD, "head", [], [MIDDLE]), node(MIDDLE, "node", [MIDDLE], [ROOT])], max_lanes: 1 },
}
const LAST_PAGE: Graph = {
  ...FIRST_PAGE, commits: [{ ...commit(ROOT, ROOT_SUMMARY, []), author: "Grace" }], next: null,
  layout: { rows: [node(ROOT, "node", [ROOT], [])], max_lanes: 1 },
}
const { remote_only: _, ...DETAIL_COMMIT } = commit(HEAD, "Add the graph", [MIDDLE])
const DETAIL = {
  ...DETAIL_COMMIT, body: "Draw lanes on the phone.", web_url: null, origin: null,
  files: [{ path: "src/graph.ts", status: "M" as const, stats: { additions: 1, deletions: 1 } }], truncated: false, total: 1,
}
const DIFF = {
  path: "src/graph.ts", old: "keep\nold line\n", new: "keep\nnew line\n", binary: false,
  structure: {
    version: 1, engine: "test", stat: { added: 1, removed: 1 }, old_hash: HASH, new_hash: HASH, moves: [],
    hunks: [{ before_start: 1, after_start: 1, kind: "Edited", folds: [], rows: [["=", 1, 1], ["~", 2, 2, [], []]] }],
  },
}

function serve(failGraph = false) {
  const asked: URL[] = []
  const request = jest.fn(async (path: string) => {
    const url = new URL(path, "http://server")
    asked.push(url)
    const route = url.pathname.split("/worktrees/wt/")[1]
    if (route === "git/graph") {
      if (failGraph) return Response.json({ error: SEARCH_FAILED }, { status: 500 })
      return Response.json(url.searchParams.get("offset") === "0" ? FIRST_PAGE : LAST_PAGE)
    }
    if (route === "git/commit") return Response.json(DETAIL)
    if (route === "git/diff") return Response.json(DIFF, { headers: { etag: "\"diff\"" } })
    return Response.json({ error: "unexpected" }, { status: 404 })
  })
  return { request, asked }
}

async function show(failGraph = false) {
  const server = serve(failGraph)
  const handle = createRef<GitGraphHandle>()
  const onClose = jest.fn()
  await render(<GitGraph ref={handle} connection={{ request: server.request }} tree={TREE} node={SELF_NODE} onClose={onClose} />)
  return { ...server, handle, onClose }
}

const graphQueries = (asked: URL[]) => asked.filter(url => url.pathname.endsWith("git/graph")).map(url => Object.fromEntries(url.searchParams))

test("lists the history with each commit's refs, author and hash", async () => {
  await show()
  const row = await screen.findByTestId(`git-graph-row-${HEAD}`)
  expect(screen.getByTestId("git-graph")).toBeOnTheScreen()
  expect(within(row).getByText("main")).toBeOnTheScreen()
  expect(within(row).getByText("origin/main")).toBeOnTheScreen()
  expect(within(row).getByText(/^c3c3c3c · Ada/)).toBeOnTheScreen()
})

test("search reads older pages until a commit matches, and marks it", async () => {
  const { asked } = await show()
  await screen.findByTestId(`git-graph-row-${HEAD}`)
  await fireEvent.press(screen.getByTestId("git-graph-search-toggle"))
  await fireEvent.changeText(screen.getByTestId("git-graph-search"), "grace")
  expect(screen.getByTestId("git-graph-search-count")).toHaveTextContent(TEXT.noMatch)
  await fireEvent.press(screen.getByTestId("git-graph-next-match"))
  await waitFor(() => expect(screen.getByTestId(`git-graph-row-${ROOT}`)).toBeSelected())
  expect(screen.getByTestId("git-graph-search-count")).toHaveTextContent("1/1")
  expect(graphQueries(asked).map(query => query.offset)).toEqual(["0", "2"])
})

test("a commit opens its files, a file opens its diff, and Back steps out one screen at a time", async () => {
  const { handle, onClose } = await show()
  await fireEvent.press(await screen.findByTestId(`git-graph-row-${HEAD}`))
  expect(await screen.findByText("Draw lanes on the phone.")).toBeOnTheScreen()
  await fireEvent.press(screen.getByTestId("git-graph-file-src/graph.ts"))
  expect(await screen.findByText("- old line")).toBeOnTheScreen()
  expect(screen.getByText("+ new line")).toBeOnTheScreen()
  expect(screen.getByText("  keep")).toBeOnTheScreen()
  await act(async () => { expect(handle.current!.back()).toBe(true) })
  expect(screen.getByTestId("git-graph-commit")).toBeOnTheScreen()
  await act(async () => { expect(handle.current!.back()).toBe(true) })
  expect(screen.queryByTestId("git-graph-commit")).toBeNull()
  expect(handle.current!.back()).toBe(false)
  await fireEvent.press(screen.getByTestId("git-graph-close"))
  expect(onClose).toHaveBeenCalledTimes(1)
})

test("choosing All branches reads the graph of every branch", async () => {
  const { asked } = await show()
  await screen.findByTestId(`git-graph-row-${HEAD}`)
  await fireEvent.press(screen.getByTestId("git-graph-source-all"))
  await screen.findByTestId(`git-graph-row-${HEAD}`)
  expect(graphQueries(asked).map(query => query.source)).toEqual(["auto", "all"])
})

test("a history the server cannot read says why", async () => {
  await show(true)
  expect(await screen.findByText(SEARCH_FAILED)).toBeOnTheScreen()
})
