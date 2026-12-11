import { afterEach, expect, test } from "bun:test"
import { act } from "react"

import { providerAccountsPath, providerAccountsRefreshPath } from "@/provider-accounts/api"
import { NODE_OFFLINE, NOT_MANAGED } from "@/provider-accounts/fleet"
import { PROVIDER } from "@/provider-accounts/fixture"
import { providerAccountName, providerAccountStates, LEND_ONLY, NO_PROVIDER_ACCOUNTS, NODE_NO_PROVIDER_ACCOUNTS } from "@/provider-accounts/usage"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { NODES_PATH } from "@/nodes/api"
import ProviderAccountsPanel from "#web/provider-accounts/panel"
import { cleanup, click, mount } from "#web/integrations/testing"

const ACCEPTED = 202
const OFFLINE = 503
const NOT_FOUND = 404
const NOT_FOUND_TEXT = "Not found"
const GPU = testNodeId("gpu")
const OLD = testNodeId("old")
const NAS = testNodeId("nas")
const WORK = testNodeId("work")
const MACHINES = ["This server", "gpu", "old", "nas", "work"]

afterEach(cleanup)

function linked(id: string, label: string, online: boolean, managed: boolean) {
  return {
    id, label, kind: "remote", online, managed, no_manage: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [],
    created_at: null, last_seen: null, revoked_at: null,
  }
}

/** Lets every read the panel started answer. */
const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

test("Provider accounts shows each reading and lists again after requesting fresh readings", async () => {
  const calls: string[] = []
  await mount(<ProviderAccountsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path, init) => {
    if (path === NODES_PATH) return Response.json([])
    calls.push(`${init?.method ?? "GET"} ${path}`)
    if (path === providerAccountsRefreshPath(SELF_NODE)) return new Response(null, { status: ACCEPTED })
    return Response.json({ providers: calls.length === 1 ? [PROVIDER] : [] })
  })
  await settled()
  const dialog = document.querySelector('[role="dialog"]')!
  for (const text of ["Anthropic", "Auto", "work", "Low", "max", "5h · 88% used", "Read 1 min ago"]) expect(dialog.textContent).toContain(text)
  const bar = dialog.querySelector('[role="progressbar"]')
  expect([bar?.getAttribute("aria-valuenow"), bar?.getAttribute("data-tier")]).toEqual(["88", "low"])
  expect(dialog.querySelector('[data-testid="machine-provider-accounts"]')).toBeNull()
  await click(dialog.querySelector<HTMLButtonElement>('button[aria-label="Refresh"]')!)
  await settled()
  const own = providerAccountsPath(SELF_NODE)
  expect(calls).toEqual([`GET ${own}`, `POST ${providerAccountsRefreshPath(SELF_NODE)}`, `GET ${own}`])
  expect(dialog.textContent).toContain(NO_PROVIDER_ACCOUNTS)
})

test("Provider accounts lists each machine on its own, and says why a node shows none", async () => {
  const asked: string[] = []
  await mount(<ProviderAccountsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path, init) => {
    if (path === NODES_PATH) {
      return Response.json([linked(GPU, "gpu", true, true), linked(OLD, "old", true, true), linked(NAS, "nas", false, true), linked(WORK, "work", true, false)])
    }
    asked.push(`${init?.method ?? "GET"} ${path}`)
    if (path === providerAccountsPath(SELF_NODE)) return Response.json({ providers: [PROVIDER] })
    if (path === providerAccountsPath(GPU)) return Response.json({ providers: [] })
    if (path === providerAccountsPath(OLD)) return new Response(NOT_FOUND_TEXT, { status: NOT_FOUND })
    return new Response("offline", { status: OFFLINE })
  })
  await settled()
  const machines = [...document.querySelectorAll('[data-testid="machine-provider-accounts"]')]
  expect(machines.map((machine) => machine.getAttribute("aria-label"))).toEqual(MACHINES)
  const [own, gpu, old, nas, work] = machines.map((machine) => machine.textContent)
  expect(own).toContain("5h · 88% used")
  expect(gpu).toContain(NODE_NO_PROVIDER_ACCOUNTS)
  expect(old).toContain(NOT_FOUND_TEXT)
  expect(nas).toContain(NODE_OFFLINE)
  expect(work).toContain(NOT_MANAGED)
  expect([...new Set(asked)].toSorted()).toEqual([`GET ${providerAccountsPath(GPU)}`, `GET ${providerAccountsPath(OLD)}`, `GET ${providerAccountsPath(SELF_NODE)}`])
})

test("a refresh lists the nodes again first, so a node handed to this server since is read", async () => {
  let managed = false
  const asked: string[] = []
  await mount(<ProviderAccountsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path, init) => {
    if (path === NODES_PATH) return Response.json([linked(WORK, "work", true, managed)])
    asked.push(`${init?.method ?? "GET"} ${path}`)
    return init?.method === "POST" ? new Response(null, { status: ACCEPTED }) : Response.json({ providers: [PROVIDER] })
  })
  await settled()
  expect(document.querySelectorAll('[data-testid="machine-provider-accounts"]')[1]?.textContent).toContain(NOT_MANAGED)

  managed = true
  await click(document.querySelector<HTMLButtonElement>('button[aria-label="Refresh"]')!)
  await settled()

  expect(asked).toContain(`GET ${providerAccountsPath(WORK)}`)
  expect(document.querySelectorAll('[data-testid="machine-provider-accounts"]')[1]?.textContent).not.toContain(NOT_MANAGED)
})

test("a node that answers before this server is named as one of several machines", async () => {
  await mount(<ProviderAccountsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path) => {
    if (path === NODES_PATH) return Response.json([linked(GPU, "gpu", true, true)])
    if (path === providerAccountsPath(GPU)) return Response.json({ providers: [PROVIDER] })
    return new Promise<Response>(() => undefined)
  })
  await settled()

  const machines = [...document.querySelectorAll('[data-testid="machine-provider-accounts"]')]
  expect(machines.map((machine) => machine.getAttribute("aria-label"))).toEqual(["gpu"])
})

test("closing Provider accounts cancels the reads in flight", async () => {
  const signals: AbortSignal[] = []
  await mount(<ProviderAccountsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path, init) => {
    if (path === NODES_PATH) return Response.json([])
    signals.push(init!.signal!)
    return new Promise<Response>(() => undefined)
  })
  await settled()
  expect(signals.map((signal) => signal.aborted)).toEqual([false])

  cleanup()

  expect(signals.map((signal) => signal.aborted)).toEqual([true])
})

test("a hub account shows under the hub's name, and says when its hub cannot be reached", async () => {
  const lent = { ...PROVIDER.accounts[0]!, name: "work-hub", hub_provider_account: "work", state: "hub_unreachable" as const, windows: [] }
  await mount(<ProviderAccountsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path) => {
    if (path === NODES_PATH) return Response.json([])
    return Response.json({ providers: [{ ...PROVIDER, accounts: [lent] }] })
  })
  await settled()

  const dialog = document.querySelector('[role="dialog"]')!
  expect(dialog.textContent).toContain(providerAccountName(lent))
  expect(dialog.textContent).toContain(providerAccountStates.hub_unreachable)
  expect(dialog.textContent).not.toContain(lent.name)
})

test("an account this server only lends says so", async () => {
  const lendOnly = { ...PROVIDER.accounts[0]!, name: "spare", lend_only: true }
  await mount(<ProviderAccountsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path) => {
    if (path === NODES_PATH) return Response.json([])
    return Response.json({ providers: [{ ...PROVIDER, accounts: [lendOnly, PROVIDER.accounts[0]!] }] })
  })
  await settled()

  const pills = [...document.querySelectorAll('[role="dialog"] [title]')].map((pill) => pill.textContent)
  expect(pills.filter((text) => text === LEND_ONLY)).toHaveLength(1)
})
