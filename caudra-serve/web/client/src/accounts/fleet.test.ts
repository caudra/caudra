import { expect, test } from "bun:test"
import { ZodError } from "zod"

import type { Accounts } from "@/accounts/api"
import { PROVIDER } from "@/accounts/fixture"
import {
  accountsSources,
  eachAtMost,
  MANAGEMENT_OFF,
  NODE_INCOMPATIBLE,
  NODE_OFFLINE,
  NODES_AT_ONCE,
  NOT_MANAGED,
  readAccounts,
  settledRow,
  UNREADABLE,
  type AccountsClient,
  type AccountsSource,
} from "@/accounts/fleet"
import { featureNotice } from "@/connection/compatibility"
import { Refused } from "@/lib/api"
import { nodeIdSchema, SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"

const HUB = "home"
const NOW = 1_000
const LATER = 2_000
const LISTED: Accounts = { providers: [PROVIDER] }
const OFFLINE = 503
const NOT_FOUND = 404
const FORBIDDEN = 403
const MACHINES = 10

const id = (letter: string) => nodeIdSchema.parse(letter.repeat(43))
const GPU = id("g")
const OLD = id("o")

function node(letter: string, label: string, changes: Partial<LinkedNode> = {}): LinkedNode {
  return {
    id: id(letter), label, kind: "remote", online: true, instances: [], sessions: { total: 0, offline: 0 }, scopes: [],
    managed: true, no_manage: false, created_at: null, last_seen: null, revoked_at: null, ...changes,
  }
}

const source = (node: NodeId, label: string): AccountsSource => ({ node, label, skipped: null })

/** A client that answers each node as `answers` says, noting what it was asked. */
function client(answers: Record<string, () => Promise<Accounts>>) {
  const asked: string[] = []
  const accounts: AccountsClient = {
    list: async (node) => {
      asked.push(`GET ${node}`)
      return answers[node]!()
    },
    refresh: async (node) => {
      asked.push(`POST ${node}`)
    },
  }
  return { accounts, asked }
}

test("the server's own machine lists first, then each paired node it does not ask says why", () => {
  const nodes = [
    node("g", "gpu"),
    node("n", "nas", { online: false }),
    node("w", "work", { managed: false }),
    node("l", "laptop", { managed: false, no_manage: true }),
    node("u", "stale", { online: false, managed: false, incompatible: true }),
    node("r", "gone", { revoked_at: NOW }),
    node("s", "tui", { kind: "local" }),
  ]

  expect(accountsSources(HUB, nodes)).toEqual([
    { node: SELF_NODE, label: HUB, skipped: null },
    { node: id("g"), label: "gpu", skipped: null },
    { node: id("n"), label: "nas", skipped: NODE_OFFLINE },
    { node: id("w"), label: "work", skipped: NOT_MANAGED },
    { node: id("l"), label: "laptop", skipped: MANAGEMENT_OFF },
    { node: id("u"), label: "stale", skipped: NODE_INCOMPATIBLE },
  ])
})

test("each machine answers on its own: one that fails or is missing the route leaves the others listed", async () => {
  const { accounts } = client({
    [SELF_NODE]: async () => LISTED,
    [GPU]: async () => { throw new Refused("offline", OFFLINE) },
    [OLD]: async () => { throw new Refused("Not found", NOT_FOUND) },
  })

  const read = await readAccounts(accounts, [source(SELF_NODE, HUB), source(GPU, "gpu"), source(OLD, "old")], [], false, { now: () => NOW })

  expect(read).toEqual([
    { node: SELF_NODE, label: HUB, accounts: LISTED, readAt: NOW, problem: null },
    { node: GPU, label: "gpu", accounts: null, readAt: null, problem: { text: NODE_OFFLINE, failed: false } },
    { node: OLD, label: "old", accounts: null, readAt: null, problem: { text: "Could not load account usage: Not found", failed: true } },
  ])
})

test("a server too old for account usage says so for its own machine", async () => {
  const { accounts } = client({ [SELF_NODE]: async () => { throw new Refused("Not found", NOT_FOUND) } })

  const [own] = await readAccounts(accounts, [source(SELF_NODE, HUB)], [], false)

  expect(own!.problem).toEqual({ text: featureNotice("account usage"), failed: false })
})

test.each([
  ["a refusal of management", new Refused("not managing", FORBIDDEN, { error: "x", kind: "not_managing" }), { text: NOT_MANAGED, failed: false }],
  ["unreadable data", new ZodError([]), { text: UNREADABLE, failed: true }],
  ["a network error", new Error("reset"), { text: "Could not load account usage: reset", failed: true }],
])("%s keeps what the machine listed before", async (_, cause, problem) => {
  const { accounts } = client({ [GPU]: async () => { throw cause } })
  const before = [{ node: GPU, label: "gpu", accounts: LISTED, readAt: NOW, problem: null }]

  const [row] = await readAccounts(accounts, [source(GPU, "gpu")], before, false, { now: () => LATER })

  expect(row).toEqual({ node: GPU, label: "gpu", accounts: LISTED, readAt: NOW, problem })
})

test("a refresh asks each machine it reaches for readings before listing it, and none it skips", async () => {
  const { accounts, asked } = client({ [SELF_NODE]: async () => LISTED, [GPU]: async () => LISTED })
  const sources = [source(SELF_NODE, HUB), source(GPU, "gpu"), { node: OLD, label: "old", skipped: NOT_MANAGED }]

  await readAccounts(accounts, sources, [], true)

  expect(asked.toSorted()).toEqual([`GET ${GPU}`, `GET ${SELF_NODE}`, `POST ${GPU}`, `POST ${SELF_NODE}`])
})

test("no more than a few machines are asked at once, and answers keep the machines' order", async () => {
  let running = 0
  let most = 0
  const items = Array.from({ length: MACHINES }, (_, index) => index)

  const answered = await eachAtMost(items, NODES_AT_ONCE, async (item) => {
    running += 1
    most = Math.max(most, running)
    await Promise.resolve()
    running -= 1
    return item * 2
  })

  expect(most).toBe(NODES_AT_ONCE)
  expect(answered).toEqual(items.map((item) => item * 2))
})

test("each machine's row is heard as soon as it answers, before a slower machine does", async () => {
  let answerSlow = () => {}
  const slow = new Promise<Accounts>((resolve) => { answerSlow = () => resolve(LISTED) })
  const { accounts } = client({ [SELF_NODE]: () => slow, [GPU]: async () => LISTED })
  const heard: NodeId[] = []
  const { promise: first, resolve: firstHeard } = Promise.withResolvers<void>()

  const reading = readAccounts(accounts, [source(SELF_NODE, HUB), source(GPU, "gpu")], [], false, {
    onRow: (row) => {
      heard.push(row.node)
      firstHeard()
    },
  })
  await first
  const before = [...heard]
  answerSlow()
  await reading

  expect(before).toEqual([GPU])
  expect(heard).toEqual([GPU, SELF_NODE])
})

test("cancelling a read stops the machines still waiting their turn, sends them nothing, and tells no row", async () => {
  const cancel = new AbortController()
  const sources = Array.from({ length: MACHINES }, (_, index) => source(id(String.fromCharCode(97 + index)), `m${index}`))
  const asked: string[] = []
  const heard: NodeId[] = []
  const accounts: AccountsClient = {
    refresh: async (node, signal) => {
      asked.push(`POST ${node}`)
      cancel.abort()
      signal?.throwIfAborted()
    },
    list: async (node) => {
      asked.push(`GET ${node}`)
      return LISTED
    },
  }

  const reading = readAccounts(accounts, sources, [], true, { signal: cancel.signal, onRow: (row) => heard.push(row.node) })

  await expect(reading).rejects.toThrow()
  expect(asked).toEqual([`POST ${sources[0]!.node}`])
  expect(heard).toEqual([])
})

test("a settled row takes its machine's place in the sources' order, and machines yet to answer stay out", () => {
  const sources = [source(SELF_NODE, HUB), source(GPU, "gpu"), source(OLD, "old")]
  const own = { node: SELF_NODE, label: HUB, accounts: LISTED, readAt: NOW, problem: null }
  const gpu = { ...own, node: GPU, label: "gpu" }
  const stale = { ...gpu, readAt: null, accounts: null }

  expect(settledRow([], gpu, sources)).toEqual([gpu])
  expect(settledRow([stale], own, sources)).toEqual([own, stale])
  expect(settledRow([own, stale], gpu, sources)).toEqual([own, gpu])
})
