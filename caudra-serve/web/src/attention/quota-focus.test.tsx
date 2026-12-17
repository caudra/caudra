import { afterEach, expect, setSystemTime, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { QuotaRisk } from "@/attention/quota"
import { accountGone, LAST_KNOWN_READING, providerGone, REFRESH_READING, requestQuotaFocus } from "#web/attention/quota-focus"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { HubProvidersPage } from "#web/hub-provider-accounts/providers-page"
import { LIMITING_WINDOW } from "#web/provider-accounts/quota-bar"
import { ProvidersPage } from "#web/providers/providers-page"
import { appRouter } from "#web/router"
import { FLEET_HUB_PROVIDER_ACCOUNTS_PATH, type FleetHubProviderAccount } from "@/hub-provider-accounts/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { NODES_PATH } from "@/nodes/api"
import { providerAccountsPath, providerAccountsRefreshPath } from "@/provider-accounts/api"
import { PROVIDER } from "@/provider-accounts/fixture"
import { createAppStore, StoreContext } from "@/store"
import { testNodeId } from "@/test/ids"

const ACCEPTED = 202
const WINDOW = "5h"
const ACCOUNT = PROVIDER.accounts[0]!.name
const EXPIRED_MS = 31_000
const FOCUSED = "[data-quota-focus]"
const HUB_ACCOUNT: FleetHubProviderAccount = {
  provider: PROVIDER.provider, provider_name: PROVIDER.name, provider_account: ACCOUNT, kind: "subscription", leasable: true, nodes: [], switch_below: 5, prefer_below: 20,
  readings: [{ node: testNodeId("gpu"), observed_at_ms: Date.now(), windows: [{ label: WINDOW, used_percent: 92 }, { label: "7d", used_percent: 30 }] }],
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  setSystemTime()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function risk(change: Partial<QuotaRisk> = {}): QuotaRisk {
  return {
    key: "risk", provider: PROVIDER.provider, providerName: PROVIDER.name, account: ACCOUNT, node: SELF_NODE, machines: [{ node: SELF_NODE, account: ACCOUNT }], machineLabel: "home",
    left: 8, spent: false, window: WINDOW, resetsAt: null, observedAt: null, stale: false, ...change,
  }
}

/** Shows `page` with the server's own accounts listing PROVIDER and the hub lending HUB_ACCOUNT, and notes every
 * request that changes something. */
async function mount(page: ReactNode) {
  const sent: string[] = []
  const store = createAppStore({
    fetch: async (url, init) => {
      const path = String(url)
      if (init?.method && init.method !== "GET") sent.push(`${init.method} ${path}`)
      if (path === NODES_PATH) return Response.json([])
      if (path === providerAccountsRefreshPath(SELF_NODE)) return new Response(null, { status: ACCEPTED })
      if (path === providerAccountsPath(SELF_NODE)) return Response.json({ providers: [PROVIDER], revision: "r1" })
      if (path === FLEET_HUB_PROVIDER_ACCOUNTS_PATH) return Response.json({ provider_accounts: [HUB_ACCOUNT], refreshing: false })
      return new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => null, setItem: () => {}, removeItem: () => {} }, openSocket: () => new Promise(() => {}), route: { read: () => null, write: () => {} }, schedule: queueMicrotask, newPromptId: () => crypto.randomUUID(), setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: [`/nodes/${SELF_NODE}/providers`] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(<RouterContextProvider router={router}><StoreContext.Provider value={store}><TooltipProvider>{page}</TooltipProvider></StoreContext.Provider></RouterContextProvider>))
  await settled()
  return sent
}

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const focused = () => document.activeElement as HTMLElement
const limiting = () => [...document.querySelectorAll('[data-limiting]')].map((row) => row.textContent)
const unmountAll = () => { for (const root of mounted.splice(0)) act(() => root.unmount()) }

test("a requested account is focused once, with its limiting window marked", async () => {
  requestQuotaFocus(risk())
  await mount(<ProvidersPage node={SELF_NODE} />)
  expect(focused().getAttribute("data-testid")).toBe("pool-provider-account")
  expect(focused().textContent).toContain(ACCOUNT)
  expect(limiting()).toEqual([expect.stringContaining(`${WINDOW} · `)])
  expect(limiting()[0]).toContain(LIMITING_WINDOW)
  expect(document.querySelector('[data-testid="quota-focus-stale"]')).toBeNull()

  unmountAll()
  await mount(<ProvidersPage node={SELF_NODE} />)
  expect(document.querySelector(FOCUSED)).toBeNull()
  expect(limiting()).toEqual([])
})

test("an account the page no longer lists focuses its provider and says why, never another account", async () => {
  requestQuotaFocus(risk({ account: "gone", machines: [{ node: SELF_NODE, account: "gone" }] }))
  await mount(<ProvidersPage node={SELF_NODE} />)
  expect(focused().getAttribute("data-testid")).toBe("provider-pool")
  expect(focused().textContent).toContain(accountGone("gone", PROVIDER.name))
  expect(document.querySelectorAll(FOCUSED)).toHaveLength(1)
  expect(limiting()).toEqual([])
})

test("a provider the page no longer lists leaves a notice with a refresh at the top of the page", async () => {
  requestQuotaFocus(risk({ provider: "openai", providerName: "OpenAI" }))
  const sent = await mount(<ProvidersPage node={SELF_NODE} />)
  expect(focused().textContent).toContain(providerGone(ACCOUNT, "OpenAI"))
  const refresh = [...focused().parentElement!.querySelectorAll("button")].find((button) => button.textContent === REFRESH_READING)!
  const before = sent.length
  await act(async () => refresh.click())
  await settled()
  expect(sent.slice(before)).toEqual([`POST ${providerAccountsRefreshPath(SELF_NODE)}`])
})

test("a stale reading says it is the last known one until the reader asks for a new one", async () => {
  requestQuotaFocus(risk({ stale: true }))
  const sent = await mount(<ProvidersPage node={SELF_NODE} />)
  const stale = document.querySelector('[data-testid="quota-focus-stale"]')!
  expect(focused().contains(stale)).toBe(true)
  expect(stale.textContent).toContain(LAST_KNOWN_READING)
  const before = sent.length
  await act(async () => [...focused().querySelectorAll("button")].find((button) => button.textContent === REFRESH_READING)!.click())
  await settled()
  expect(sent.slice(before)).toEqual([`POST ${providerAccountsRefreshPath(SELF_NODE)}`])
  expect(document.querySelector('[data-testid="quota-focus-stale"]')).toBeNull()
  expect(focused().getAttribute("data-testid")).toBe("pool-provider-account")
})

test("the hub's page focuses the account it stores by its own name, marking the window of the newest reading", async () => {
  requestQuotaFocus(risk({ node: null, machines: [{ node: SELF_NODE, account: `${ACCOUNT} (hub)` }] }))
  await mount(<HubProvidersPage />)
  expect(focused().getAttribute("data-testid")).toBe("hub-provider-account")
  expect(limiting()).toEqual([expect.stringContaining(`${WINDOW} · 92% used`)])
})

test("a request waits only for its own machine's page, and not past its expiry", async () => {
  const other: NodeId = testNodeId("gpu")
  requestQuotaFocus(risk({ node: other, machines: [{ node: other, account: ACCOUNT }] }))
  await mount(<ProvidersPage node={SELF_NODE} />)
  expect(document.querySelector(FOCUSED)).toBeNull()

  unmountAll()
  const now = Date.now()
  requestQuotaFocus(risk())
  setSystemTime(now + EXPIRED_MS)
  await mount(<ProvidersPage node={SELF_NODE} />)
  expect(document.querySelector(FOCUSED)).toBeNull()
})
