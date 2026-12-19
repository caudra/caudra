import { expect, test } from "bun:test"

import { computersPath } from "@/computers/api"
import { FIREWALL_PROTOCOL, firewallsPath, OFFLINE_POLICY, policyOf, type FirewallView } from "@/computers/firewall"
import { SELF_NODE } from "@/lib/node"
import { TEST_PAGE } from "@/test/page"
import { createAppStore, nodeFirewalls, type TokenStorage } from "@/store"

const PATH = firewallsPath(SELF_NODE)
const ID = "cmp_dev"
const CHANGED = { error: "the computer changed since it was reviewed", reason: "changed" }
const CONFLICT = 409
const storage: TokenStorage = { getItem: () => null, setItem: () => {}, removeItem: () => {} }

function view(revision: number, policy = policyOf("internet", [])): FirewallView {
  return { id: ID, name: "dev", boot: 1, revision, profile: null, policy, status: "live", error: null }
}

/** A store whose node lists `listed` in turn, the last one from then on, and answers each firewall change with
 * `changes` in turn, and the bodies of the changes it was sent. */
function store(listed: FirewallView[][], changes: Response[]) {
  const sent: unknown[] = []
  const app = createAppStore({
    page: TEST_PAGE,
    fetch: (input, init) => {
      const path = String(input)
      if (path === PATH && init?.method === "POST") {
        sent.push(JSON.parse(String(init.body)))
        return Promise.resolve(changes.shift()!)
      }
      if (path === PATH) return Promise.resolve(Response.json({ protocol: FIREWALL_PROTOCOL, computers: listed.length > 1 ? listed.shift() : listed[0], profiles: [] }))
      if (path === computersPath()) return Promise.resolve(Response.json([]))
      return new Promise<Response>(() => undefined)
    },
    storage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  return { app, sent }
}

test("blocking a computer that changed meanwhile reads it again and blocks its latest revision once", async () => {
  const blocked = view(3, OFFLINE_POLICY)
  const { app, sent } = store([[view(1)], [view(2)]], [Response.json(CHANGED, { status: CONFLICT }), Response.json({ computers: [blocked] })])
  await app.getState().refreshFirewalls(SELF_NODE)
  expect(await app.getState().blockFirewall(SELF_NODE, ID, null)).toEqual([blocked])
  expect(sent).toEqual([
    { protocol: FIREWALL_PROTOCOL, action: "block", target: { id: ID, boot: 1, revision: 1 } },
    { protocol: FIREWALL_PROTOCOL, action: "block", target: { id: ID, boot: 1, revision: 2 } },
  ])
  expect(nodeFirewalls(app.getState(), SELF_NODE).applying).toEqual([])
})

test("a block does not follow a computer into another boot", async () => {
  const { app, sent } = store([[view(1)], [{ ...view(2), boot: 2 }]], [Response.json(CHANGED, { status: CONFLICT })])
  await app.getState().refreshFirewalls(SELF_NODE)
  expect(await app.getState().blockFirewall(SELF_NODE, ID, null)).toEqual(CHANGED)
  expect(sent).toHaveLength(1)
})

test("a block refused for another reason is not sent again", async () => {
  const refusal = { error: "This runtime cannot change the firewall while a computer runs.", reason: "invalid" }
  const { app, sent } = store([[view(1)]], [Response.json(refusal, { status: 400 })])
  await app.getState().refreshFirewalls(SELF_NODE)
  expect(await app.getState().blockFirewall(SELF_NODE, ID, null)).toEqual(refusal)
  expect(sent).toHaveLength(1)
})
