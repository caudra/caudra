import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, createRef } from "react"
import { createRoot, type Root } from "react-dom/client"

import { BulkApplyDialog, type BulkApplyProps, type SettingSeed } from "#web/bulk/apply-dialog"
import { chosenCount } from "@/bulk/words"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { credentialsPath, type Strategy } from "@/credentials/api"
import { PROVIDER } from "@/credentials/fixture"
import { CHANGED_ON_NODE, DEFAULT_SWITCHING, DIFFERENT_KEPT, OFFLINE_NOT_ATTEMPTED, type BulkOperation } from "@/bulk/apply"
import { RECEIPT_KEY, type Receipt } from "@/bulk/outcomes"
import { PAGE_SIZE } from "@/lib/pages"
import { selectAll } from "@/nodes/fleet"
import { nodeIdSchema, nodePrefix, SELF_NODE, type NodeId } from "@/lib/node"
import { NODES_PATH, type LinkedNode } from "@/nodes/api"
import { capabilitiesPath, schemaPath, settingsPath, type Envelope, type SettingField, type SettingsSchema, type Stored } from "@/settings/api"
import { APPLIES_LABELS, SECRET_NOT_COPIED } from "@/settings/form"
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
const MANY = 500
const FONT = "ui.font"
const TOKEN = "ui.token"
const FONT_FIELD: SettingField = { ...FIELD, key: FONT, name: "font", label: "Font", kind: "text", default: null, default_text: null, choices: [] }
const TOKEN_FIELD: SettingField = { ...FONT_FIELD, key: TOKEN, name: "token", label: "Token", secret: true }
const AGENT_FIELD: SettingField = { ...FONT_FIELD, key: "agent.name", name: "name", label: "Name" }
const SCHEMA: SettingsSchema = {
  version: 1,
  sections: [
    { id: "ui", title: "Interface", tables: [{ path: ["ui"], docs: "", fields: [FIELD, FONT_FIELD, TOKEN_FIELD] }] },
    { id: "agent", title: "Agent", tables: [{ path: ["agent"], docs: "", fields: [AGENT_FIELD] }] },
  ],
}
const HUB_SETTINGS = { [KEY]: envelope({ state: "value", value: "light" }), [FONT]: envelope({ state: "value", value: "mono" }), [TOKEN]: envelope({ state: "hidden" }), [AGENT_FIELD.key]: envelope(null) }
/** `count` online nodes named in order, so the targets list them as made. */
const fleet = (count: number) => Array.from({ length: count }, (_, index) => linked(nodeIdSchema.parse(index.toString(36).padStart(43, "0")), `node ${String(index).padStart(3, "0")}`, true))

interface Sent {
  node: string
  /** The provider a credential write names. */
  provider?: string
  ifMatch: string | null
  body: unknown
}

const PROVIDER_KEYS = ["anthropic", "openai", "zai"]
/** Copies the ordered strategy of every provider in `PROVIDER_KEYS`, each node holding the default. */
const STRATEGY: BulkOperation = {
  kind: "strategy",
  source: SELF_NODE,
  items: PROVIDER_KEYS.map((key) => ({ key, label: key, fields: ["strategy"], values: { ...DEFAULT_SWITCHING, strategy: "ordered" }, previous: DEFAULT_SWITCHING })),
}
const OPERATIONS = ["settings.read", "settings.write", "credentials.read", "credentials.write"]

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  sessionStorage.clear()
})

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

/** The dialog over `nodes`, by default GPU (default), LAB (its own theme) and NAS (offline), all chosen, each online
 * node's write answered by `write`, and the dialog shown while `open` says so. */
async function mount(
  write: (sent: Sent, count: number) => Response | Promise<Response>,
  stored: Record<string, Stored | null> = { [GPU]: null, [LAB]: { state: "value", value: "solarized" } },
  nodes: LinkedNode[] = NODES,
  start: BulkApplyProps["start"] = SEED,
) {
  const sent: Sent[] = []
  const revisions = new Map<string, number>()
  const strategies = new Map<string, Strategy>()
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      if (path === NODES_PATH) return Response.json(nodes)
      if (path === capabilitiesPath(SELF_NODE)) return Response.json({ version: 1, operations: ["settings.read", "settings.write"] })
      if (path === schemaPath(SELF_NODE)) return Response.json(SCHEMA)
      if (path === settingsPath(SELF_NODE)) return Response.json({ revision: "1", project: null, settings: HUB_SETTINGS })
      const node = nodes.find((listed) => listed.online && path.startsWith(nodePrefix(listed.id)))?.id
      if (node === undefined) return new Promise<Response>(() => undefined)
      if (path.endsWith("/manage/capabilities")) return Response.json({ version: 1, operations: OPERATIONS })
      const revision = revisions.get(node) ?? 1
      if (path.startsWith(credentialsPath(node))) {
        if ((init?.method ?? "GET") === "GET") {
          return Response.json({ revision: String(revision), providers: PROVIDER_KEYS.map((provider) => ({ ...PROVIDER, provider, name: provider, strategy: strategies.get(`${node}/${provider}`) })) })
        }
        const provider = decodeURIComponent(path.slice(path.lastIndexOf("/") + 1))
        const request = { node, provider, ifMatch: new Headers(init?.headers).get("If-Match"), body: JSON.parse(String(init?.body)) as { strategy: Strategy } }
        sent.push(request)
        const answer = await write(request, sent.length)
        if (answer.ok) {
          strategies.set(`${node}/${provider}`, request.body.strategy)
          revisions.set(node, Number(((await answer.clone().json()) as { revision: string }).revision))
        }
        if (answer.status === STALE_STATUS) revisions.set(node, revision + 1)
        return answer
      }
      if ((init?.method ?? "GET") === "GET") return Response.json({ revision: String(revision), project: null, settings: { [KEY]: envelope(stored[node] ?? null), [FONT]: envelope(null) } })
      const request = { node, ifMatch: new Headers(init?.headers).get("If-Match"), body: JSON.parse(String(init?.body)) as unknown }
      sent.push(request)
      const answer = await write(request, sent.length)
      if (answer.status === STALE_STATUS) revisions.set(node, revision + 1)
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
  const opener = createRef<HTMLElement>()
  const preset = nodes.map((node) => node.id)
  const show = (open: boolean) => act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider><BulkApplyDialog start={start} preset={preset} open={open} onOpenChange={() => {}} opener={opener} /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await show(true)
  await settled()
  return { sent, show }
}

const testId = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const result = (node: string) => document.querySelector<HTMLElement>(`[data-testid="bulk-apply-result"][data-node="${node}"]`)
const saved = () => Response.json({ revision: "2", changed: [{ key: KEY, applies: "now" }] })
const box = (selector: string) => document.querySelector<HTMLButtonElement>(`${selector} button[role="checkbox"]`)!

async function click(element: HTMLElement | null) {
  await act(async () => element!.click())
  await settled()
}

test("a node with its own value is skipped unless replaced, an offline node is not attempted, and only the rest is written", async () => {
  const { sent } = await mount(saved)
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
  const { sent } = await mount(saved)
  await click(testId("bulk-apply-review"))
  await click(testId("bulk-apply-replace"))
  await click(testId("bulk-apply-apply"))

  expect(sent.map((request) => request.node).sort()).toEqual([GPU, LAB].sort())
})

test("a node that changed under the write is read again, shown as changed, and written only after a new review", async () => {
  const { sent } = await mount((_, count) => (count === 1 ? Response.json({ error: "stale", kind: "stale_revision" }, { status: STALE_STATUS }) : saved()))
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

const failed = () => Response.json({ error: "The node could not save the change", kind: "write_failed" }, { status: FAILED_STATUS })
const stale = () => Response.json({ error: "stale", kind: "stale_revision" }, { status: STALE_STATUS })

test("Retry failed writes only to a failed node, against the revision the review read", async () => {
  const { sent } = await mount((_, count) => (count === 1 ? failed() : saved()))
  await click(testId("bulk-apply-review"))
  await click(testId("bulk-apply-apply"))
  expect(result(GPU)!.dataset.outcome).toBe("failed")

  await click(testId("bulk-apply-retry"))

  expect(sent.map((request) => [request.node, request.ifMatch])).toEqual([[GPU, '"1"'], [GPU, '"1"']])
  expect(result(GPU)!.dataset.outcome).toBe("saved")
  expect(result(LAB)!.dataset.outcome).toBe("skipped")
})

test("a failed node changed on the node before the retry saves nothing and goes to a new review", async () => {
  const edited = '"1"'
  const { sent } = await mount((request, count) => (count === 1 ? failed() : request.ifMatch === edited ? stale() : saved()))
  await click(testId("bulk-apply-review"))
  await click(testId("bulk-apply-apply"))
  await click(testId("bulk-apply-retry"))

  expect(result(GPU)!.dataset.outcome).toBe("changed")
  await click(testId("bulk-apply-review-changed"))
  await click(testId("bulk-apply-apply"))

  expect(sent.map((request) => request.ifMatch)).toEqual([edited, edited, '"2"'])
  expect(result(GPU)!.dataset.outcome).toBe("saved")
})

test("closing mid-run sends nothing more, and the receipt tells a write never sent from one sent without an answer", async () => {
  const nodes = fleet(6)
  const answers: ((response: Response) => void)[] = []
  const { sent, show } = await mount(() => new Promise<Response>((resolve) => answers.push(resolve)), {}, nodes)
  await click(testId("bulk-apply-review"))
  await click(testId("bulk-apply-apply"))
  expect(sent).toHaveLength(4)

  await show(false)
  await settled()
  const outcomes = () => (JSON.parse(sessionStorage.getItem(RECEIPT_KEY)!) as Receipt).nodes.map((node) => node.outcome).sort()
  expect(outcomes()).toEqual(["not_sent", "not_sent", "sending", "sending", "sending", "sending"])

  await act(async () => answers.shift()!(saved()))
  await settled()
  expect(outcomes()).toEqual(["not_sent", "not_sent", "saved", "sending", "sending", "sending"])
  expect(sent).toHaveLength(4)
})

test("many nodes show a page at a time, and Select all chooses every node on every page", async () => {
  await mount(saved, {}, fleet(MANY))
  const rows = () => document.querySelectorAll('[data-testid="bulk-apply-row"]')
  const all = document.querySelector<HTMLButtonElement>('[data-testid="bulk-apply-all"]')!

  expect(rows()).toHaveLength(PAGE_SIZE)
  expect(all.getAttribute("aria-checked")).toBe("true")
  expect(document.querySelector(`label[for="${all.id}"]`)!.textContent).toBe(selectAll(MANY, false))
  await click(all)
  expect(all.getAttribute("aria-checked")).toBe("false")
  await click(all)
  await click(testId("pager-next"))

  expect(rows()[0]!.textContent).toContain("node 050")
  expect([...document.querySelectorAll<HTMLButtonElement>('[data-testid="bulk-apply-row"] button[role="checkbox"]')].every((box) => box.getAttribute("aria-checked") === "true")).toBe(true)
})

test("a group's box chooses every setting it can copy, and each node takes them all in one write", async () => {
  const { sent } = await mount(saved, { [GPU]: null, [LAB]: null }, NODES, "setting")
  const interfaceGroup = '[data-testid="bulk-apply-group"][data-group="ui"]'
  const token = document.querySelector(`[data-testid="bulk-apply-choice"][data-key="${TOKEN}"]`)!

  expect(token.textContent).toContain(SECRET_NOT_COPIED)
  expect(token.querySelector("button")!.disabled).toBe(true)
  expect(testId("bulk-apply-next")!.hasAttribute("disabled")).toBe(true)
  await click(box(`[data-testid="bulk-apply-choice"][data-key="${KEY}"]`))
  expect(document.querySelector(`${interfaceGroup} [data-testid="bulk-apply-group-toggle"]`)!.getAttribute("aria-checked")).toBe("mixed")
  await click(document.querySelector<HTMLElement>(`${interfaceGroup} [data-testid="bulk-apply-group-toggle"]`))

  expect(testId("bulk-apply-selected")!.textContent).toBe(chosenCount("setting", 2))
  await click(testId("bulk-apply-next"))
  await click(testId("bulk-apply-review"))
  await click(testId("bulk-apply-apply"))

  const edits = { edits: [{ op: "set", key: KEY, value: "light" }, { op: "set", key: FONT, value: "mono" }] }
  expect(sent.map((request) => [request.node, request.body]).sort()).toEqual([[GPU, edits], [LAB, edits]].sort())
  expect([...document.querySelectorAll<HTMLElement>(`[data-testid="bulk-apply-result"][data-node="${GPU}"] [data-testid="bulk-apply-result-item"]`)].map((item) => item.dataset.key)).toEqual([KEY, FONT])
  const receipt = JSON.parse(sessionStorage.getItem(RECEIPT_KEY)!) as Receipt
  expect(receipt.title).toBe(`${KEY}, ${FONT}`)
  expect(receipt.names).toEqual([KEY, FONT])
  expect(JSON.stringify(receipt)).not.toContain("mono")
})

const GPU_ONLY = [linked(GPU, "gpu", true)]
/** A credential write saved at the revision after the one it names. */
const savedAfter = (request: Sent) => Response.json({ revision: String(Number(JSON.parse(request.ifMatch!)) + 1), applies: "now" })
const itemOutcomes = (node: string) =>
  [...document.querySelectorAll<HTMLElement>(`[data-testid="bulk-apply-result"][data-node="${node}"] [data-testid="bulk-apply-result-item"]`)].map((item) => [item.dataset.key, item.dataset.outcome])

test("Retry failed sends only the providers a node did not save, against the revision its last saved write answered", async () => {
  const { sent } = await mount((request, count) => (count === 2 ? failed() : savedAfter(request)), {}, GPU_ONLY, STRATEGY)
  await click(testId("bulk-apply-review"))
  await click(testId("bulk-apply-apply"))
  expect(result(GPU)!.dataset.outcome).toBe("failed")

  await click(testId("bulk-apply-retry"))

  expect(sent.map((request) => [request.provider, request.ifMatch])).toEqual([["anthropic", '"1"'], ["openai", '"2"'], ["openai", '"2"'], ["zai", '"3"']])
  expect(result(GPU)!.dataset.outcome).toBe("saved")
  expect(itemOutcomes(GPU)).toEqual(PROVIDER_KEYS.map((key) => [key, "saved"]))
})

test("a provider that met a change goes to a new review with the rest, and the one saved before keeps its result", async () => {
  const { sent } = await mount((request, count) => (count === 2 ? stale() : savedAfter(request)), {}, GPU_ONLY, STRATEGY)
  await click(testId("bulk-apply-review"))
  await click(testId("bulk-apply-apply"))
  expect(itemOutcomes(GPU)).toEqual([["anthropic", "saved"], ["openai", "changed"], ["zai", "not_sent"]])

  await click(testId("bulk-apply-review-changed"))
  expect([...document.querySelectorAll<HTMLElement>('[data-testid="bulk-apply-planned"] [data-testid="bulk-apply-item"]')].map((item) => item.dataset.key)).toEqual(["openai", "zai"])
  await click(testId("bulk-apply-apply"))

  expect(sent.map((request) => [request.provider, request.ifMatch])).toEqual([["anthropic", '"1"'], ["openai", '"2"'], ["openai", '"3"'], ["zai", '"4"']])
  expect(itemOutcomes(GPU)).toEqual(PROVIDER_KEYS.map((key) => [key, "saved"]))
})

test("closing while a provider's write is on its way sends nothing more to that node", async () => {
  const answers: ((response: Response) => void)[] = []
  const { sent, show } = await mount(() => new Promise<Response>((resolve) => answers.push(resolve)), {}, GPU_ONLY, STRATEGY)
  await click(testId("bulk-apply-review"))
  await click(testId("bulk-apply-apply"))

  await show(false)
  await act(async () => answers.shift()!(Response.json({ revision: "2", applies: "now" })))
  await settled()

  expect(sent.map((request) => request.provider)).toEqual(["anthropic"])
})

test("settings that apply at different times each say when in the results", async () => {
  await mount(() => Response.json({ revision: "2", changed: [{ key: KEY, applies: "now" }, { key: FONT, applies: "new_session" }] }), { [GPU]: null, [LAB]: null }, NODES, "setting")
  await click(document.querySelector<HTMLElement>('[data-testid="bulk-apply-group"][data-group="ui"] [data-testid="bulk-apply-group-toggle"]'))
  await click(testId("bulk-apply-next"))
  await click(testId("bulk-apply-review"))
  await click(testId("bulk-apply-apply"))

  const row = result(GPU)!
  const badges = (selector: string) => [...row.querySelectorAll(`${selector} [data-testid="bulk-apply-applies"]`)].map((badge) => badge.textContent)
  expect(badges(`[data-key="${KEY}"]`)).toEqual([])
  expect(badges(`[data-key="${FONT}"]`)).toEqual([APPLIES_LABELS.new_session])
  expect(row.querySelectorAll('[data-testid="bulk-apply-applies"]')).toHaveLength(1)
})
