import { expect, test } from "bun:test"

import { providerAccountsPath, providerAccountsRefreshPath, fetchProviderAccounts, refreshProviderAccounts } from "@/provider-accounts/api"
import { PROVIDER } from "@/provider-accounts/fixture"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { DEVICE_TOKEN, SignedOut, UNAUTHORIZED } from "@/store/shell"

const TOKEN = "device-token"
const ACCEPTED = 202
const STORAGE = { getItem: (key: string) => (key === DEVICE_TOKEN ? TOKEN : null), setItem: () => undefined, removeItem: () => undefined }
const LISTED = { providers: [PROVIDER] }
const LINKED = testNodeId("linked")

interface Asked {
  path: string
  method: string
  authorization: string | null
}

function recording(answer: () => Response): { fetch: (path: string, init?: RequestInit) => Promise<Response>; asked: Asked[] } {
  const asked: Asked[] = []
  return {
    asked,
    fetch: async (path, init = {}) => {
      asked.push({ path, method: init.method ?? "GET", authorization: new Headers(init.headers).get("Authorization") })
      return answer()
    },
  }
}

test("a node's accounts are read under its prefix as the signed-in device", async () => {
  const { fetch, asked } = recording(() => Response.json(LISTED))

  expect(await fetchProviderAccounts(fetch, STORAGE, LINKED)).toEqual(LISTED)
  expect(asked).toEqual([{ path: `/api/n/${LINKED}/manage/provider-accounts`, method: "GET", authorization: `Bearer ${TOKEN}` }])
  expect(providerAccountsPath(SELF_NODE)).toBe("/api/n/self/manage/provider-accounts")
})

test("a list of another shape is refused", async () => {
  const { fetch } = recording(() => Response.json({ providers: [{ provider: "anthropic" }] }))

  await expect(fetchProviderAccounts(fetch, STORAGE, SELF_NODE)).rejects.toThrow()
})

test("a refresh posts and needs no answer", async () => {
  const { fetch, asked } = recording(() => new Response(null, { status: ACCEPTED }))

  await refreshProviderAccounts(fetch, STORAGE, SELF_NODE)

  expect(asked).toEqual([{ path: providerAccountsRefreshPath(SELF_NODE), method: "POST", authorization: `Bearer ${TOKEN}` }])
})

test("a signed-out device hears it is signed out", async () => {
  const { fetch } = recording(() => new Response(null, { status: UNAUTHORIZED }))

  await expect(fetchProviderAccounts(fetch, STORAGE, SELF_NODE)).rejects.toBeInstanceOf(SignedOut)
})

test("a read and a reading request carry the caller's signal, so leaving cancels them", async () => {
  const signals: (AbortSignal | null | undefined)[] = []
  const fetch = async (_path: string, init: RequestInit = {}) => {
    signals.push(init.signal)
    return init.method === "POST" ? new Response(null, { status: ACCEPTED }) : Response.json(LISTED)
  }
  const signal = new AbortController().signal

  await refreshProviderAccounts(fetch, STORAGE, LINKED, signal)
  await fetchProviderAccounts(fetch, STORAGE, LINKED, signal)

  expect(signals).toEqual([signal, signal])
})
