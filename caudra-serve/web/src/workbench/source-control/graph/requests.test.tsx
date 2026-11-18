import { afterEach, expect, jest, test } from "bun:test"
import { act, useState } from "react"

import type { ChangeRequest, Integrations, Repo } from "@/integrations/schema"
import { CONNECTION, DESCRIPTOR, HOST, REPO, REQUEST } from "#web/integrations/testing"
import { mountInApp, unmountAll } from "../testing"
import { connectedRepos, MAX_REQUEST_PAGES, readGraphRequests, REQUESTS_INTERVAL_MS, useGraphRequests, type RequestRepo } from "./requests"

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

type Shown = { remote: { host: string; path: string }; moved: number }
const CONNECTED: Shown = { remote: { host: HOST, path: REPO }, moved: 0 }
const HEAD = "a1a1a1a1"

afterEach(() => {
  unmountAll()
  document.body.replaceChildren()
  jest.useRealTimers()
})

function OpenHeads({ shown }: { shown: Shown }) {
  const { open } = useGraphRequests({ remote: shown.remote }, shown.moved)
  return <output>{[...open.keys()].join()}</output>
}

test("every graph of a worktree shares one read, and moves read again at most once an interval", async () => {
  jest.useFakeTimers()
  const fake = client((_, { state }) => ({ items: state === "open" ? [request(1, HEAD)] : [], next_cursor: null }))
  let show: (shown: Shown) => void = () => {}
  function Graphs() {
    const [shown, setShown] = useState(CONNECTED)
    show = setShown
    return <><OpenHeads shown={shown} /><OpenHeads shown={shown} /></>
  }
  await mountInApp(<Graphs />, store => store.setState({ integrations: CATALOG, integrationsClient: { ...store.getState().integrationsClient, changeRequests: (repo: Repo, query?: object) => fake.changeRequests(repo, query as Query) }, refreshIntegrations: async () => {} }))
  const heads = () => [...document.querySelectorAll("output")].map(output => output.textContent)
  const reads = () => fake.calls.filter(call => call.includes("open")).length

  expect(heads()).toEqual([HEAD, HEAD])
  expect(reads()).toBe(1)
  await act(async () => show({ ...CONNECTED, moved: 1 }))
  await act(async () => show({ ...CONNECTED, moved: 2 }))
  expect(reads()).toBe(1)
  await act(async () => jest.advanceTimersByTime(REQUESTS_INTERVAL_MS))
  expect(reads()).toBe(2)

  await act(async () => show({ ...CONNECTED, remote: { host: "elsewhere.test", path: REPO } }))
  expect(heads()).toEqual(["", ""])
})
