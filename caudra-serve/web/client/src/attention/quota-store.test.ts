import { expect, test } from "bun:test"

import { Refused } from "@/lib/api"
import { SELF_NODE } from "@/lib/node"
import type { ProviderAccounts } from "@/provider-accounts/api"
import { PROVIDER } from "@/provider-accounts/fixture"
import type { ProviderAccountsClient } from "@/provider-accounts/fleet"
import { createAppStore } from "@/store"
import { testNodeId } from "@/test/ids"
import { TEST_PAGE } from "@/test/page"

const ACCOUNT = { providers: [PROVIDER] }
const EMPTY = { providers: [] }
const NODE = testNodeId("r")
function app(list: ProviderAccountsClient["list"]) {
  const store = createAppStore({
    fetch: async () => { throw new Error("unexpected network request") },
    storage: { getItem: () => null, setItem: () => {}, removeItem: () => {} },
    route: { read: () => null, write: () => {} }, openSocket: () => new Promise(() => {}),
    schedule: queueMicrotask, newPromptId: () => crypto.randomUUID(), setTimeout: () => () => {}, page: TEST_PAGE,
  })
  store.setState({ providerAccountsClient: { list, refresh: async () => { throw new Error("unexpected refresh") } } })
  return store
}

test("sharing survives one cancellation, a later generation wins even if abort was ignored", async () => {
  const slow = Promise.withResolvers<ProviderAccounts>()
  let calls = 0
  const store = app(async () => ++calls === 1 ? slow.promise : EMPTY)
  const { quotaList } = store.getState()
  const cancel = new AbortController()
  const requests = Promise.allSettled([quotaList(NODE, cancel.signal), quotaList(NODE)])
  cancel.abort()
  expect(calls).toBe(1)
  await quotaList(NODE, undefined, true)
  slow.resolve(ACCOUNT)
  expect((await requests).map(result => result.status)).toEqual(["rejected", "rejected"])
  expect(store.getState().quotaNodes[NODE]?.value).toEqual(EMPTY)
})

test("failures retain the last listing, permission loss and unpair do not", async () => {
  let error: Error | undefined
  const store = app(async () => { if (error) throw error; return ACCOUNT })
  const { quotaList } = store.getState()
  await quotaList(NODE)
  error = new Error("offline")
  await expect(quotaList(NODE)).rejects.toThrow()
  expect(store.getState().quotaNodes[NODE]).toMatchObject({ value: ACCOUNT, failures: 1 })
  error = new Refused("denied", 403)
  await expect(quotaList(NODE)).rejects.toThrow()
  expect(store.getState().quotaNodes[NODE]?.value).toBeUndefined()
  error = undefined
  await quotaList(NODE)
  store.setState({ nodeListing: { kind: "listed", nodes: [] } })
  expect(store.getState().quotaNodes).toEqual({})
})

test("logout cancels queued reads and no late reply can refill the cache", async () => {
  const slow = Promise.withResolvers<ProviderAccounts>()
  let reads = 0
  const store = app(async node => { if (node === SELF_NODE) return ACCOUNT; reads++; return slow.promise })
  const { quotaList } = store.getState()
  await quotaList(SELF_NODE)
  const pending = Promise.allSettled(["a", "b", "c", "d", "e", "f"].map(id => quotaList(testNodeId(id))))
  expect(reads).toBe(4)
  store.setState({ connection: "signed-out" })
  slow.resolve(ACCOUNT)
  await pending
  expect(reads).toBe(4)
  expect(store.getState().quotaNodes).toEqual({})
})
