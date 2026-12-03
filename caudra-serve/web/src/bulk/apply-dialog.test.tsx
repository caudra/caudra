import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, createRef } from "react"
import { createRoot, type Root } from "react-dom/client"

import { BulkApplyDialog, type SettingSeed } from "#web/bulk/apply-dialog"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { CHANGED_ON_NODE, DIFFERENT_KEPT, OFFLINE_NOT_ATTEMPTED } from "@/bulk/apply"
import { RECEIPT_KEY, type Receipt } from "@/bulk/outcomes"
import { nodeIdSchema, nodePrefix, SELF_NODE, type NodeId } from "@/lib/node"
import { NODES_PATH, type LinkedNode } from "@/nodes/api"
import type { Envelope, SettingField, Stored } from "@/settings/api"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext } from "@/store"

const GPU = nodeIdSchema.parse("g".repeat(43))
const LAB = nodeIdSchema.parse("l".repeat(43))
const NAS = nodeIdSchema.parse("n".repeat(43))
const KEY = "ui.theme"
const STALE_STATUS = 412
const FAILED_STATUS = 500
const linked = (id: NodeId, label: string, online: boolean): LinkedNode => ({
  id, label, kind: "remote", online, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 },
  scopes: [], created_at: null, last_seen: null, revoked_at: null,
})
const NODES = [linked(GPU, "gpu", true), linked(LAB, "lab", true), linked(NAS, "nas", false)]
const FIELD: SettingField = {
  key: KEY, name: "theme", label: "Theme", kind: "choice", default: "dark", default_text: "dark", min: null, max: null, choices: ["dark", "light", "solarized"],
  env: null, env_overrides: false, description: "", secret: false, scope: "both", applies: "now",
}
const envelope = (stored: Stored | null): Envelope => ({ stored, effective: stored, source: stored === null ? "default" : "global", locked_by: null, revision: "1", applies: "now", env_invalid: false })
const SEED: SettingSeed = { source: SELF_NODE, field: FIELD, envelope: envelope({ state: "value", value: "light" }), previous: null }

interface Sent {
  node: string
  ifMatch: string | null
  body: unknown
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  sessionStorage.clear()
})

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

/** The dialog over GPU (default), LAB (its own theme) and NAS (offline), each node's write answered by `write`. */
async function mount(write: (sent: Sent, count: number) => Response, stored: Record<string, Stored | null> = { [GPU]: null, [LAB]: { state: "value", value: "solarized" } }) {
  const sent: Sent[] = []
  const revisions = new Map<string, number>([[GPU, 1], [LAB, 1]])
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      if (path === NODES_PATH) return Response.json(NODES)
      const node = [GPU, LAB].find((id) => path.startsWith(nodePrefix(id)))
      if (node === undefined) return new Promise<Response>(() => undefined)
      if (path.endsWith("/manage/capabilities")) return Response.json({ version: 1, operations: ["settings.read", "settings.write"] })
      if ((init?.method ?? "GET") === "GET") return Response.json({ revision: String(revisions.get(node)), project: null, settings: { [KEY]: envelope(stored[node] ?? null) } })
      const request = { node, ifMatch: new Headers(init?.headers).get("If-Match"), body: JSON.parse(String(init?.body)) as unknown }
      sent.push(request)
      const answer = write(request, sent.length)
      if (answer.status === STALE_STATUS) revisions.set(node, revisions.get(node)! + 1)
      return answer
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  await store.getState().refreshNodes()
  const router = appRouter(createMemoryHistory({ initialEntries: ["/nodes"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider><BulkApplyDialog start={SEED} preset={[GPU, LAB, NAS]} open onOpenChange={() => {}} opener={createRef()} /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return sent
}

const testId = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const result = (node: string) => document.querySelector<HTMLElement>(`[data-testid="bulk-apply-result"][data-node="${node}"]`)
const saved = () => Response.json({ revision: "2", changed: [{ key: KEY, applies: "now" }] })

async function click(element: HTMLElement | null) {
  await act(async () => element!.click())
  await settled()
}

test("a node with its own value is skipped unless replaced, an offline node is not attempted, and only the rest is written", async () => {
  const sent = await mount(saved)
  await click(testId("bulk-apply-review"))

  expect(testId("bulk-apply-changes")!.textContent).toContain("gpu")
  expect(testId("bulk-apply-different")!.textContent).toContain("lab")
  expect(testId("bulk-apply-not-attempted")!.textContent).toContain(OFFLINE_NOT_ATTEMPTED)
  await click(testId("bulk-apply-apply"))

  expect(sent).toEqual([{ node: GPU, ifMatch: '"1"', body: { edits: [{ op: "set", key: KEY, value: "light" }] } }])
  expect(result(GPU)!.dataset.outcome).toBe("saved")
  expect(result(LAB)!.dataset.outcome).toBe("skipped")
  expect(result(LAB)!.textContent).toContain(DIFFERENT_KEPT)
  expect(result(NAS)!.dataset.outcome).toBe("not_attempted")
  expect(testId("bulk-apply-summary")!.textContent).toBe("1 saved, 1 skipped, 1 not attempted")
  const receipt = JSON.parse(sessionStorage.getItem(RECEIPT_KEY)!) as Receipt
  expect(receipt.nodes.map((node) => node.outcome)).toEqual(["skipped", "not_attempted", "saved"])
  expect(JSON.stringify(receipt)).not.toContain("light")
})

test("Replace different values writes to a node with its own value too", async () => {
  const sent = await mount(saved)
  await click(testId("bulk-apply-review"))
  await click(testId("bulk-apply-replace"))
  await click(testId("bulk-apply-apply"))

  expect(sent.map((request) => request.node).sort()).toEqual([GPU, LAB].sort())
})

test("a node that changed under the write is read again, shown as changed, and written only after a new review", async () => {
  const sent = await mount((_, count) => (count === 1 ? Response.json({ error: "stale", kind: "stale_revision" }, { status: STALE_STATUS }) : saved()))
  await click(testId("bulk-apply-review"))
  await click(testId("bulk-apply-apply"))

  expect(result(GPU)!.dataset.outcome).toBe("changed")
  expect(result(GPU)!.textContent).toContain(CHANGED_ON_NODE)
  expect(sent).toHaveLength(1)
  await click(testId("bulk-apply-review-changed"))
  expect(testId("bulk-apply-changes")!.textContent).toContain("gpu")
  await click(testId("bulk-apply-apply"))

  expect(sent.map((request) => request.ifMatch)).toEqual(['"1"', '"2"'])
  expect(result(GPU)!.dataset.outcome).toBe("saved")
})

test("Retry failed reads a failed node again and writes only to it", async () => {
  const sent = await mount((_, count) => (count === 1 ? Response.json({ error: "The node could not save the change", kind: "write_failed" }, { status: FAILED_STATUS }) : saved()))
  await click(testId("bulk-apply-review"))
  await click(testId("bulk-apply-apply"))
  expect(result(GPU)!.dataset.outcome).toBe("failed")

  await click(testId("bulk-apply-retry"))

  expect(sent.map((request) => request.node)).toEqual([GPU, GPU])
  expect(result(GPU)!.dataset.outcome).toBe("saved")
  expect(result(LAB)!.dataset.outcome).toBe("skipped")
})
