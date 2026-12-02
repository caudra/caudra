import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { nodeIdSchema } from "@/lib/node"
import { limitsPath, type LimitsReply, type LinkLimits } from "@/limits/api"
import { LIMITS_NOT_APPLIED, LIMITS_SAVED, MANAGED_ELSEWHERE_LIMITS, READ_ONLY_LIMITS, STALE_LIMITS } from "@/limits/form"
import { LIMITS_UNSUPPORTED, NodeLimits, OWN_LIMITS_HOLD } from "#web/nodes/limits-panel"
import type { Management } from "@/nodes/fleet"
import { capabilitiesPath } from "@/settings/api"
import { createAppStore, StoreContext } from "@/store"
import { Routed } from "#web/test/router"

const GPU = nodeIdSchema.parse("g".repeat(43))
const REVISION = "4"
const STALE_STATUS = 412
const OWN: LinkLimits = { roots: ["/srv/projects"], allow_new_sessions: null, max_permission_mode: null, services: ["workbench", "terminal"] }
const REPLY: LimitsReply = { revision: REVISION, source: "own", locked_by: null, effective: OWN, own: OWN, managed: null, managed_elsewhere: false }
const LIMIT_OPERATIONS = ["limits.read", "limits.write"]

interface Sent {
  method: string
  ifMatch: string | null
  body: unknown
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

/** Renders the limits of a node this hub manages as `managed` says, against a node that lists `operations` and
 * answers a write with `written`. */
async function mount(
  managed: Management | null,
  { operations = LIMIT_OPERATIONS, written = 200, read = REPLY, applied = true }: { operations?: string[]; written?: number; read?: LimitsReply; applied?: boolean } = {},
) {
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      if (requested === capabilitiesPath(GPU)) return Response.json({ version: 1, operations })
      if (requested !== limitsPath(GPU)) return new Promise<Response>(() => undefined)
      const method = init?.method ?? "GET"
      if (method === "GET") return Response.json(read)
      const body: unknown = JSON.parse(String(init?.body))
      sent.push({ method, ifMatch: new Headers(init?.headers).get("If-Match"), body })
      if (written !== 200) return Response.json({ error: "stale", kind: "stale_revision" }, { status: written })
      const { limits } = body as { limits: LinkLimits }
      return Response.json({ ...REPLY, revision: "5", source: "managed", effective: limits, managed: limits, applied })
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <StoreContext.Provider value={store}>
      <Routed><NodeLimits node={GPU} managed={managed} /></Routed>
    </StoreContext.Provider>,
  ))
  await settled()
  return sent
}

const testId = (id: string) => document.querySelector(`[data-testid="${id}"]`)

async function uncheck(service: string) {
  await act(async () => document.querySelector<HTMLInputElement>(`input[data-service="${service}"]`)!.click())
}

async function save() {
  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="save-limits"]')!.click())
  await settled()
}

test("a managed node's limits start from its own and save what this hub sets", async () => {
  const sent = await mount("managed")
  expect(document.querySelector<HTMLTextAreaElement>('[data-testid="limits-roots"]')?.value).toBe(OWN.roots?.[0])
  expect(testId("node-limits-own")?.textContent).toBe(OWN_LIMITS_HOLD)
  expect(document.querySelector<HTMLButtonElement>('[data-testid="save-limits"]')?.disabled).toBe(true)

  await uncheck("terminal")
  await save()

  expect(sent).toEqual([{ method: "PATCH", ifMatch: `"${REVISION}"`, body: { limits: { ...OWN, services: ["workbench"] } } }])
  expect(testId("node-limits-saved")?.textContent).toBe(LIMITS_SAVED)
  expect(testId("node-limits-own")).toBeNull()
})

test("a write against limits that changed meanwhile says to reload them", async () => {
  await mount("managed", { written: STALE_STATUS })

  await uncheck("terminal")
  await save()

  expect(testId("node-limits-failure")?.textContent).toBe(STALE_LIMITS)
})

test.each([["operational"], ["opted_out"]] as const)("a node this hub does not manage (%s) shows why its limits stay as they are", async (managed) => {
  const sent = await mount(managed)

  expect(testId("node-limits-read-only")?.textContent).toBe(READ_ONLY_LIMITS[managed])
  expect(testId("node-limits")).toBeNull()
  expect(sent).toEqual([])
})

test("limits that saved but did not apply on the node say so", async () => {
  await mount("managed", { applied: false })

  await uncheck("terminal")
  await save()

  expect(testId("node-limits-saved")?.textContent).toBe(LIMITS_NOT_APPLIED)
})

test("the hub's own machine, managed by another hub, shows its limits read-only", async () => {
  const sent = await mount(null, { read: { ...REPLY, managed_elsewhere: true } })

  expect(testId("node-limits-read-only")?.textContent).toBe(MANAGED_ELSEWHERE_LIMITS)
  expect(testId("node-limits")).toBeNull()
  expect(sent).toEqual([])
})

test("a node whose Caudra serves no link limits says to update it", async () => {
  await mount("managed", { operations: ["settings.read"] })

  expect(testId("node-limits-unsupported")?.textContent).toBe(LIMITS_UNSUPPORTED)
})
