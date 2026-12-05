import { afterEach, expect, test } from "bun:test"
import { act } from "react"

import { credentialsPath, credentialsRefreshPath } from "@/credentials/api"
import { NODE_OFFLINE, NOT_MANAGED } from "@/credentials/fleet"
import { PROVIDER } from "@/credentials/fixture"
import { credentialName, credentialStates, LEND_ONLY, NO_CREDENTIALS, NODE_NO_CREDENTIALS } from "@/credentials/usage"
import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import { NODES_PATH } from "@/nodes/api"
import CredentialsPanel from "#web/credentials/panel"
import { cleanup, click, mount } from "#web/integrations/testing"

const ACCEPTED = 202
const OFFLINE = 503
const NOT_FOUND = 404
const NOT_FOUND_TEXT = "Not found"
const GPU = nodeIdSchema.parse("g".repeat(43))
const OLD = nodeIdSchema.parse("o".repeat(43))
const NAS = nodeIdSchema.parse("n".repeat(43))
const WORK = nodeIdSchema.parse("w".repeat(43))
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

test("Credentials shows each reading and lists again after requesting fresh readings", async () => {
  const calls: string[] = []
  await mount(<CredentialsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path, init) => {
    if (path === NODES_PATH) return Response.json([])
    calls.push(`${init?.method ?? "GET"} ${path}`)
    if (path === credentialsRefreshPath(SELF_NODE)) return new Response(null, { status: ACCEPTED })
    return Response.json({ providers: calls.length === 1 ? [PROVIDER] : [] })
  })
  await settled()
  const dialog = document.querySelector('[role="dialog"]')!
  for (const text of ["Anthropic", "Auto", "work", "Low", "max", "5h · 88% used", "Read 1 min ago"]) expect(dialog.textContent).toContain(text)
  const bar = dialog.querySelector('[role="progressbar"]')
  expect([bar?.getAttribute("aria-valuenow"), bar?.getAttribute("data-tier")]).toEqual(["88", "low"])
  expect(dialog.querySelector('[data-testid="machine-credentials"]')).toBeNull()
  await click(dialog.querySelector<HTMLButtonElement>('button[aria-label="Refresh"]')!)
  await settled()
  const own = credentialsPath(SELF_NODE)
  expect(calls).toEqual([`GET ${own}`, `POST ${credentialsRefreshPath(SELF_NODE)}`, `GET ${own}`])
  expect(dialog.textContent).toContain(NO_CREDENTIALS)
})

test("Credentials lists each machine on its own, and says why a node shows none", async () => {
  const asked: string[] = []
  await mount(<CredentialsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path, init) => {
    if (path === NODES_PATH) {
      return Response.json([linked(GPU, "gpu", true, true), linked(OLD, "old", true, true), linked(NAS, "nas", false, true), linked(WORK, "work", true, false)])
    }
    asked.push(`${init?.method ?? "GET"} ${path}`)
    if (path === credentialsPath(SELF_NODE)) return Response.json({ providers: [PROVIDER] })
    if (path === credentialsPath(GPU)) return Response.json({ providers: [] })
    if (path === credentialsPath(OLD)) return new Response(NOT_FOUND_TEXT, { status: NOT_FOUND })
    return new Response("offline", { status: OFFLINE })
  })
  await settled()
  const machines = [...document.querySelectorAll('[data-testid="machine-credentials"]')]
  expect(machines.map((machine) => machine.getAttribute("aria-label"))).toEqual(MACHINES)
  const [own, gpu, old, nas, work] = machines.map((machine) => machine.textContent)
  expect(own).toContain("5h · 88% used")
  expect(gpu).toContain(NODE_NO_CREDENTIALS)
  expect(old).toContain(NOT_FOUND_TEXT)
  expect(nas).toContain(NODE_OFFLINE)
  expect(work).toContain(NOT_MANAGED)
  expect([...new Set(asked)].toSorted()).toEqual([`GET ${credentialsPath(GPU)}`, `GET ${credentialsPath(OLD)}`, `GET ${credentialsPath(SELF_NODE)}`])
})

test("a refresh lists the nodes again first, so a node handed to this server since is read", async () => {
  let managed = false
  const asked: string[] = []
  await mount(<CredentialsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path, init) => {
    if (path === NODES_PATH) return Response.json([linked(WORK, "work", true, managed)])
    asked.push(`${init?.method ?? "GET"} ${path}`)
    return init?.method === "POST" ? new Response(null, { status: ACCEPTED }) : Response.json({ providers: [PROVIDER] })
  })
  await settled()
  expect(document.querySelectorAll('[data-testid="machine-credentials"]')[1]?.textContent).toContain(NOT_MANAGED)

  managed = true
  await click(document.querySelector<HTMLButtonElement>('button[aria-label="Refresh"]')!)
  await settled()

  expect(asked).toContain(`GET ${credentialsPath(WORK)}`)
  expect(document.querySelectorAll('[data-testid="machine-credentials"]')[1]?.textContent).not.toContain(NOT_MANAGED)
})

test("a node that answers before this server is named as one of several machines", async () => {
  await mount(<CredentialsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path) => {
    if (path === NODES_PATH) return Response.json([linked(GPU, "gpu", true, true)])
    if (path === credentialsPath(GPU)) return Response.json({ providers: [PROVIDER] })
    return new Promise<Response>(() => undefined)
  })
  await settled()

  const machines = [...document.querySelectorAll('[data-testid="machine-credentials"]')]
  expect(machines.map((machine) => machine.getAttribute("aria-label"))).toEqual(["gpu"])
})

test("closing Credentials cancels the reads in flight", async () => {
  const signals: AbortSignal[] = []
  await mount(<CredentialsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path, init) => {
    if (path === NODES_PATH) return Response.json([])
    signals.push(init!.signal!)
    return new Promise<Response>(() => undefined)
  })
  await settled()
  expect(signals.map((signal) => signal.aborted)).toEqual([false])

  cleanup()

  expect(signals.map((signal) => signal.aborted)).toEqual([true])
})

test("a hub credential shows under the hub's name, and says when its hub cannot be reached", async () => {
  const lent = { ...PROVIDER.credentials[0]!, name: "work-hub", hub_credential: "work", state: "hub_unreachable" as const, windows: [] }
  await mount(<CredentialsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path) => {
    if (path === NODES_PATH) return Response.json([])
    return Response.json({ providers: [{ ...PROVIDER, credentials: [lent] }] })
  })
  await settled()

  const dialog = document.querySelector('[role="dialog"]')!
  expect(dialog.textContent).toContain(credentialName(lent))
  expect(dialog.textContent).toContain(credentialStates.hub_unreachable)
  expect(dialog.textContent).not.toContain(lent.name)
})

test("a credential this server only lends says so", async () => {
  const lendOnly = { ...PROVIDER.credentials[0]!, name: "spare", lend_only: true }
  await mount(<CredentialsPanel close={() => {}} onCloseAutoFocus={() => {}} />, async (path) => {
    if (path === NODES_PATH) return Response.json([])
    return Response.json({ providers: [{ ...PROVIDER, credentials: [lendOnly, PROVIDER.credentials[0]!] }] })
  })
  await settled()

  const pills = [...document.querySelectorAll('[role="dialog"] [title]')].map((pill) => pill.textContent)
  expect(pills.filter((text) => text === LEND_ONLY)).toHaveLength(1)
})
