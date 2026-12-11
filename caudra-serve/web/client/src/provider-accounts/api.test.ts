import { expect, test } from "bun:test"

import { providerAccountsPath, providerAccountsRefreshPath, providerAccountsWriter, fetchProviderAccounts, refreshProviderAccounts } from "@/provider-accounts/api"
import { PROVIDER } from "@/provider-accounts/fixture"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { DEVICE_TOKEN, SignedOut, UNAUTHORIZED } from "@/store/shell"

const TOKEN = "device-token"
const ACCEPTED = 202
const STORAGE = { getItem: (key: string) => (key === DEVICE_TOKEN ? TOKEN : null), setItem: () => undefined, removeItem: () => undefined }
const LISTED = { providers: [PROVIDER] }
const LINKED = testNodeId("linked")
const READ_REVISION = "7"
const RENAMED_REVISION = "8"
const PROVIDER_ID = "anthropic"
const SPACED_NAME = "a b"
const NEW_NAME = "team"
const APPLIED = { revision: RENAMED_REVISION, applies: "now" } as const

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

test("a rename posts the new name to the account's path against the revision read", async () => {
  const sent: { path: string; method?: string; ifMatch: string | null; body: unknown }[] = []
  const fetch = async (path: string, init: RequestInit = {}) => {
    sent.push({ path, method: init.method, ifMatch: new Headers(init.headers).get("If-Match"), body: JSON.parse(String(init.body)) })
    return Response.json(APPLIED)
  }

  const changed = await providerAccountsWriter(fetch, STORAGE).rename(LINKED, PROVIDER_ID, READ_REVISION, SPACED_NAME, NEW_NAME)

  expect(changed).toEqual(APPLIED)
  expect(sent).toEqual([
    { path: `/api/n/${LINKED}/manage/provider-accounts/anthropic/a%20b/rename`, method: "POST", ifMatch: `"${READ_REVISION}"`, body: { to: NEW_NAME } },
  ])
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
