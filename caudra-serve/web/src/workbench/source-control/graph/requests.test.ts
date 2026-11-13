import { expect, test } from "bun:test"

import type { ChangeRequest, Integrations, Repo } from "@/integrations/schema"
import { CONNECTION, DESCRIPTOR, HOST, REPO, REQUEST } from "@/integrations/testing"
import { connectedRepos, MAX_REQUEST_PAGES, readGraphRequests, type RequestRepo } from "./requests"

const CATALOG: Integrations = { integrations: [DESCRIPTOR], connections: [CONNECTION] }
const FORGE: RequestRepo = { host: HOST, repo: REPO, sigil: "#" }
const OTHER: RequestRepo = { host: HOST, repo: "team/other", sigil: "#" }
const READ_FAILED = "read failed"

type Query = { state: "open" | "closed"; cursor?: string }
type Page = { items: ChangeRequest[]; next_cursor: string | null }

function client(answer: (repo: Repo, query: Query) => Page) {
  const calls: string[] = []
  return {
    calls,
    changeRequests: async (repo: Repo, query: Query) => {
      calls.push(`${repo.repo} ${query.state} ${query.cursor ?? ""}`)
      return answer(repo, query)
    },
  }
}

const request = (number: number, head_sha: string, state: ChangeRequest["state"] = "open"): ChangeRequest => ({ ...REQUEST, number, head_sha, state })

test("only remotes on a connected host are read, each repository once", () => {
  const remotes = [{ host: HOST.toUpperCase(), path: REPO }, { host: HOST, path: REPO }, { host: "elsewhere.test", path: REPO }]
  expect(connectedRepos(remotes, CATALOG)).toEqual([{ host: HOST.toUpperCase(), repo: REPO, sigil: "#" }])
  expect(connectedRepos(remotes, null)).toEqual([])
})

test("open requests group by their head, and merged ones keep the newest per head", async () => {
  const fake = client((_, { state }) => ({
    items: state === "open" ? [request(1, "a"), request(2, "a"), request(3, "b")] : [request(4, "c", "closed"), request(5, "d", "merged"), request(6, "d", "merged")],
    next_cursor: null,
  }))
  const { open, merged } = await readGraphRequests(fake, [FORGE])
  expect([...open].map(([head, found]) => [head, found.map(({ request }) => request.number)])).toEqual([["a", [1, 2]], ["b", [3]]])
  expect([...merged].map(([head, found]) => [head, found.request.number])).toEqual([["d", 5]])
})

test("reading follows the cursor up to the page cap", async () => {
  const fake = client((_, { state, cursor }) => ({ items: [], next_cursor: state === "open" ? `${Number(cursor ?? 0) + 1}` : null }))
  await readGraphRequests(fake, [FORGE])
  expect(fake.calls.filter(call => call.includes("open"))).toHaveLength(MAX_REQUEST_PAGES)
  expect(fake.calls.filter(call => call.includes("closed"))).toEqual([`${REPO} closed `])
})

test("a repository whose read fails leaves out only its requests", async () => {
  const fake = client(repo => {
    if (repo.repo === OTHER.repo) throw new Error(READ_FAILED)
    return { items: [request(1, "a")], next_cursor: null }
  })
  const { open } = await readGraphRequests(fake, [FORGE, OTHER])
  expect(open.get("a")?.map(found => found.repo)).toEqual([FORGE])
})
