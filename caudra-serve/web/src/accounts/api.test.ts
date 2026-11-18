import { expect, test } from "bun:test"

import { ACCOUNTS_PATH, ACCOUNTS_REFRESH_PATH, fetchAccounts, refreshAccounts, type Accounts } from "@/accounts/api"
import { DEVICE_TOKEN, SignedOut, UNAUTHORIZED } from "@/store/shell"

const TOKEN = "device-token"
const ACCEPTED = 202
const STORAGE = { getItem: (key: string) => (key === DEVICE_TOKEN ? TOKEN : null), setItem: () => undefined, removeItem: () => undefined }
const LISTED: Accounts = {
  providers: [
    {
      provider: "anthropic",
      name: "Anthropic",
      auto: true,
      overridden: false,
      switch_below: 5,
      prefer_below: 20,
      accounts: [
        {
          name: "work",
          kind: "subscription",
          state: "low",
          pinned: false,
          fallback: false,
          plan: "max",
          left_percent: 12,
          windows: [{ label: "5h", used_percent: 88, resets_at: "2026-11-18T15:00:00Z" }],
          observed_at: "2026-11-18T12:00:00Z",
          reading_age_secs: 90,
          rate_limited_until: null,
        },
      ],
    },
  ],
}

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

test("the accounts list is read as the signed-in device", async () => {
  const { fetch, asked } = recording(() => Response.json(LISTED))

  expect(await fetchAccounts(fetch, STORAGE)).toEqual(LISTED)
  expect(asked).toEqual([{ path: ACCOUNTS_PATH, method: "GET", authorization: `Bearer ${TOKEN}` }])
})

test("a list of another shape is refused", async () => {
  const { fetch } = recording(() => Response.json({ providers: [{ provider: "anthropic" }] }))

  await expect(fetchAccounts(fetch, STORAGE)).rejects.toThrow()
})

test("a refresh posts and needs no answer", async () => {
  const { fetch, asked } = recording(() => new Response(null, { status: ACCEPTED }))

  await refreshAccounts(fetch, STORAGE)

  expect(asked).toEqual([{ path: ACCOUNTS_REFRESH_PATH, method: "POST", authorization: `Bearer ${TOKEN}` }])
})

test("a signed-out device hears it is signed out", async () => {
  const { fetch } = recording(() => new Response(null, { status: UNAUTHORIZED }))

  await expect(fetchAccounts(fetch, STORAGE)).rejects.toBeInstanceOf(SignedOut)
})
