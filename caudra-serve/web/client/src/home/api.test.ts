import { expect, test } from "bun:test"

import { EMPTY_OVERVIEW, fetchOverview, mergeOverviews, type OverviewCard, type OverviewCommit } from "./api"
import { signedIn } from "@/lib/api"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"

const NODE = testNodeId("node")
const INSTANCE = "i-node"
const STORAGE = { getItem: () => null, setItem: () => undefined, removeItem: () => undefined }
const COMMIT = { project: "app", worktree: "main", branch: "main", id: "c1", summary: "Fix the build", author: "Ada", time: 100, origin: null }
const CARD = { project: "app", worktree: "main", repository: "/work/app/.git", card: "card_1", title: "Ship it", lane: "lane_1", lane_name: "Doing", updated: 1_000, sessions: [] }

function commit(id: string, time: number): OverviewCommit {
  return { ...COMMIT, id, time, node: SELF_NODE }
}

function card(id: string, updated: number): OverviewCard {
  return { ...CARD, card: id, updated, node: SELF_NODE }
}

test("a node's overview names the node and instance it came from, asked through its instance", async () => {
  const asked: string[] = []
  const fetch = async (path: RequestInfo | URL) => {
    asked.push(String(path))
    return Response.json({ commits: [COMMIT], cards: [CARD] })
  }

  const overview = await fetchOverview(signedIn(fetch as typeof globalThis.fetch, STORAGE), { node: NODE, instance: INSTANCE }, { project: "app" }, 5)

  expect(asked).toHaveLength(1)
  expect(asked[0]).toContain(`/api/n/${NODE}/overview?`)
  expect(asked[0]).toContain("commits=5&cards=5&project=app")
  expect(overview.commits).toEqual([{ ...COMMIT, node: NODE, instance: INSTANCE }])
  expect(overview.cards).toEqual([{ ...CARD, node: NODE, instance: INSTANCE }])
})

test("a node too old to have an overview has an empty one", async () => {
  const fetch = async () => new Response("not found", { status: 404 })

  expect(await fetchOverview(signedIn(fetch as unknown as typeof globalThis.fetch, STORAGE), { node: NODE }, null, 5)).toEqual(EMPTY_OVERVIEW)
})

test("overviews merge newest first, at most the limit of each", () => {
  const merged = mergeOverviews(
    [
      { commits: [commit("a", 30), commit("b", 10)], cards: [card("x", 5)] },
      { commits: [commit("c", 20)], cards: [card("y", 9), card("z", 1)] },
    ],
    2
  )

  expect(merged.commits.map((each) => each.id)).toEqual(["a", "c"])
  expect(merged.cards.map((each) => each.card)).toEqual(["y", "x"])
})
