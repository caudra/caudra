import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { HubEnvPage } from "#web/env/hub-page"
import { NodeEnvPage } from "#web/env/node-env-page"
import { switchFrom, switches, usesSibling } from "#web/hub-provider-accounts/manage-nodes"
import { ENV_READ_OPERATION, ENV_REVEAL_OPERATION, ENV_WRITE_OPERATION, envPath, envRevealPath, HUB_ENV_PATH, HUB_ENV_REVEAL_PATH, hubEntryPath, hubUsesPath, type EnvReply, type HubEntry, type HubEnvReply, type LentKind } from "@/env/api"
import { heldConflict, hubEntryWords, MASKED, NO_ENTRY, STALE_ENV, STALE_HUB_ENV, VALUE_REQUIRED } from "@/env/text"
import { HUB_ASSIGNMENTS_PATH, type AssignmentsReply } from "@/hub-provider-accounts/api"
import { keptSibling, NEW_ENTRY_REFUSED, switchedFrom } from "@/hub-provider-accounts/text"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { NODES_PATH } from "@/nodes/api"
import { appRouter } from "#web/router"
import { capabilitiesPath } from "@/settings/api"
import { createAppStore, StoreContext } from "@/store"

const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const PROD_VALUE = "prod-readonly"
const STALE_STATUS = 412
const linked = (id: string, label: string) => ({
  id, label, kind: "remote", online: true, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
})
const entry = (id: string, label: string, extra: Partial<HubEntry> = {}): HubEntry => ({
  id, name: "AWS_PROFILE", label, kind: "variable", masked: true, config_backed: false, holders: [], used_on_hub: false, refusals: [], ...extra,
})
const PROD = entry("env_prod", "prod", { holders: [GPU], used_on_hub: true })
const STAGING = entry("env_staging", "staging")
const HUB: HubEnvReply = {
  revision: "4",
  names: [
    { name: "AWS_PROFILE", entries: [STAGING, PROD], skipped_on_hub: false },
    { name: "DEPLOY_TOKEN", entries: [entry("env_token", "ci", { name: "DEPLOY_TOKEN", kind: "secret" }), entry("env_ref", "vault", { name: "DEPLOY_TOKEN", masked: false, reference: "{file:~/token}" })], skipped_on_hub: false },
  ],
  pass: [],
}
const OWN: EnvReply = {
  revision: "7",
  set: [{ name: "EDITOR", value: { kind: "literal" } }, { name: "AWS_PROFILE", value: { kind: "literal" }, hub: { state: "replaced", entry: { name: "AWS_PROFILE", id: PROD.id, label: "prod", kind: "variable" } } }],
  pass: [],
  host: [],
  remembered: [],
  space_secrets: [],
  session_secrets: [],
  lent: [],
}
const ASSIGNMENTS: AssignmentsReply = {
  revision: "9",
  nodes: [
    { node: GPU, label: "gpu", managed: true, provider_accounts: [], endpoints: [], variables: [PROD.id] },
    { node: NAS, label: "nas", managed: true, provider_accounts: [], endpoints: [] },
  ],
}

interface Sent {
  path: string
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
const testId = (id: string, within: ParentNode = document) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const row = (id: string) => document.querySelector<HTMLElement>(`[data-testid="hub-env-entry"][data-entry="${id}"]`)!

async function click(element: HTMLElement | null) {
  await act(async () => element!.click())
  await settled()
}

/** Mounts the hub's page of variables, answering writes with `answer` and anything else it asks as the hub would. */
async function mount(answer: (sent: Sent) => Response | null = () => null, self = false, reads: string[] = [], hubRead: () => HubEnvReply | Promise<HubEnvReply> = () => HUB) {
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      if (method === "GET") reads.push(path)
      if (method !== "GET") {
        const request = { path, method, ifMatch: new Headers(init?.headers).get("If-Match"), body: init?.body ? JSON.parse(String(init.body)) as unknown : null }
        sent.push(request)
        const answered = answer(request)
        if (answered !== null) return answered
      }
      if (path === HUB_ENV_PATH) return Response.json(await hubRead())
      if (path === NODES_PATH) return Response.json([linked(GPU, "gpu"), linked(NAS, "nas")])
      if (path === capabilitiesPath(SELF_NODE)) return Response.json({ version: 1, operations: [ENV_READ_OPERATION, ENV_WRITE_OPERATION, ENV_REVEAL_OPERATION] })
      if (path === envPath(SELF_NODE)) return Response.json(OWN)
      if (path === HUB_ASSIGNMENTS_PATH) return Response.json(ASSIGNMENTS)
      if (path === HUB_ENV_REVEAL_PATH) return Response.json({ id: PROD.id, name: PROD.name, value: PROD_VALUE })
      if (path === hubUsesPath("AWS_PROFILE")) return Response.json({ revision: "5" })
      return new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: [self ? "/nodes/self/env" : "/hub/env"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider>{self ? <NodeEnvPage node={SELF_NODE} /> : <HubEnvPage />}</TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return { sent, router }
}

test("entries show under their name, a literal masked with Reveal, a secret without one, and a reference as its text", async () => {
  await mount()
  expect(testId("env-hub-use")).toBeNull()
  const groups = [...document.querySelectorAll<HTMLElement>('[data-testid="hub-env-group"]')]
  expect(groups.map((group) => group.dataset.name)).toEqual(["AWS_PROFILE", "DEPLOY_TOKEN"])
  expect([...groups[0]!.querySelectorAll('[data-testid="hub-env-entry-label"]')].map((label) => label.textContent)).toEqual(["prod", "staging"])
  expect(testId("hub-env-used", row(PROD.id))).not.toBeNull()
  expect(testId("hub-env-used", row(STAGING.id))).toBeNull()
  const header = testId("hub-env-entry-label", row(PROD.id))!.parentElement!
  expect(testId("manage-nodes", header)!.parentElement).toBe(testId("hub-env-edit", header)!.parentElement)

  expect(testId("hub-env-value-shown", row(PROD.id))?.textContent).toBe(MASKED)
  expect(testId("hub-env-value-shown-reveal", row("env_token"))).toBeNull()
  expect(row("env_ref").textContent).toContain("{file:~/token}")
  expect(testId("hub-env-value-shown", row("env_ref"))).toBeNull()

  await click(testId("hub-env-value-shown-reveal", row(PROD.id)))
  expect(testId("hub-env-value-shown", row(PROD.id))?.textContent).toBe(PROD_VALUE)
})

test.each<[LentKind, string, string | undefined]>([
  ["variable", "/hub/env", PROD.name],
  ["secret", "/hub/secrets", undefined],
])("the entry made from a %s of the hub itself is changed on %s", async (kind, path, focused) => {
  const own = entry("env_own", "hub", { kind, config_backed: true })
  const { router } = await mount(undefined, false, [], () => ({ ...HUB, names: [{ name: own.name, entries: [own], skipped_on_hub: false }] }))

  await click(testId("hub-env-edit", row(own.id)))

  expect([router.state.location.pathname, document.activeElement?.closest<HTMLElement>('[data-testid="env-variable"]')?.dataset.name]).toEqual([path, focused])
})

async function pick(trigger: HTMLElement, label: string) {
  const enter = (el: HTMLElement) => act(async () => { el.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })) })
  await enter(trigger)
  await enter([...document.querySelectorAll<HTMLElement>('[role="option"]')].find((option) => option.textContent === label)!)
  await settled()
}

test.each([[STAGING.label, STAGING.id, false], [NO_ENTRY, null, false], [STAGING.label, STAGING.id, true]] as const)("the hub's node page picks %s (%s, stale %p) and reloads both views", async (label, entry, stale) => {
  const reads: string[] = []
  const { sent } = await mount(() => stale ? Response.json({ error: "changed" }, { status: STALE_STATUS }) : null, true, reads)
  const section = testId("env-hub-use")!
  const selects = [...section.querySelectorAll<HTMLElement>('[role="combobox"]')]
  expect(selects.map((select) => select.getAttribute("aria-label"))).toEqual(HUB.names.map((group) => group.name))
  expect(selects[0]!.textContent).toBe(PROD.label)
  expect(section.querySelector("a")?.getAttribute("href")).toBe(`/hub/env#entry-${PROD.id}`)
  await pick(selects[0]!, label)
  expect(sent).toEqual([{ path: hubUsesPath(PROD.name), method: "PUT", ifMatch: `"${HUB.revision}"`, body: { entry } }])
  for (const path of [envPath(SELF_NODE), HUB_ENV_PATH]) expect(reads.filter((read) => read === path)).toHaveLength(2)
  if (stale) expect(section.querySelector('[role="alert"]')?.textContent).toBe(STALE_HUB_ENV)
})

test("a slow env edit reread cannot roll back a later picker selection or its revision", async () => {
  const slow = Promise.withResolvers<HubEnvReply>()
  const latest = { ...HUB, revision: "5", names: HUB.names.map((group) => ({ ...group, entries: group.entries.map((entry) => ({ ...entry, used_on_hub: entry.id === STAGING.id })) })) }
  let reads = 0
  const { sent } = await mount(() => Response.json({ revision: latest.revision }), true, [], () => {
    reads++
    return reads === 1 ? HUB : reads === 2 ? slow.promise : latest
  })
  const input = testId("env-pattern-input")!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "AWS_*")
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await click(testId("env-pattern-add"))
  expect(reads).toBe(2)
  const trigger = () => testId("env-hub-use")!.querySelector<HTMLElement>('[role="combobox"]')!
  await pick(trigger(), STAGING.label)
  expect(reads).toBe(3)
  await act(async () => slow.resolve(HUB))
  expect(trigger().textContent).toBe(STAGING.label)
  await pick(trigger(), NO_ENTRY)
  expect(sent.at(-1)).toEqual({ path: hubUsesPath(PROD.name), method: "PUT", ifMatch: `"${latest.revision}"`, body: { entry: null } })
})

test("This hub uses one entry per name: ticking another names the one it replaces and points the name at it", async () => {
  const { sent } = await mount()
  await click(testId("manage-nodes", row(STAGING.id)))
  const dialog = testId("manage-nodes-dialog")!
  const hubBox = testId("manage-nodes-hub", dialog)!.querySelector<HTMLElement>('[role="checkbox"]')!
  expect(hubBox.getAttribute("aria-checked")).toBe("false")
  await click(hubBox)
  expect(testId("manage-nodes-hub-replaces", dialog)?.textContent).toBe(hubEntryWords("staging", "prod").replaces!)
  await click(testId("manage-nodes-review", dialog))
  expect(testId("manage-nodes-hub-change", dialog)?.textContent).toBe(hubEntryWords("staging", "prod").review.on)
  await click(testId("manage-nodes-save", dialog))
  expect(sent).toContainEqual({ path: hubUsesPath("AWS_PROFILE"), method: "PUT", ifMatch: `"${HUB.revision}"`, body: { entry: STAGING.id } })
})

test("unticking the entry in use leaves the name unused on this hub", async () => {
  const { sent } = await mount()
  await click(testId("manage-nodes", row(PROD.id)))
  const dialog = testId("manage-nodes-dialog")!
  await click(testId("manage-nodes-hub", dialog)!.querySelector<HTMLElement>('[role="checkbox"]'))
  await click(testId("manage-nodes-review", dialog))
  await click(testId("manage-nodes-save", dialog))
  expect(sent).toContainEqual({ path: hubUsesPath("AWS_PROFILE"), method: "PUT", ifMatch: `"${HUB.revision}"`, body: { entry: null } })
})

test("a node holding a sibling switches in one save, listed apart in review, and a conflict keeps it off", async () => {
  const { sent } = await mount((request) => {
    if (request.path !== HUB_ASSIGNMENTS_PATH) return null
    return Response.json({
      ...ASSIGNMENTS,
      revision: "10",
      results: [
        { resource: { kind: "variable", id: STAGING.id }, node: GPU, outcome: "conflict", held: { id: "env_other", label: "other" } },
        { resource: { kind: "variable", id: STAGING.id }, node: NAS, outcome: "assigned" },
        { resource: { kind: "variable", id: PROD.id }, node: GPU, outcome: "not_assigned" },
      ],
    })
  })
  await click(testId("manage-nodes", row(STAGING.id)))
  const dialog = testId("manage-nodes-dialog")!
  const gpu = dialog.querySelector<HTMLElement>(`[data-testid="manage-nodes-row"][data-node="${GPU}"]`)!
  expect(gpu.textContent).toContain(usesSibling("prod"))
  await click(gpu.querySelector('[role="checkbox"]'))
  expect(gpu.textContent).toContain(switchFrom("prod", "staging"))
  await click(dialog.querySelector(`[data-testid="manage-nodes-row"][data-node="${NAS}"] [role="checkbox"]`))
  await click(testId("manage-nodes-review", dialog))
  expect(testId("manage-nodes-switches", dialog)?.textContent).toContain(switches(1))
  expect(testId("manage-nodes-switches", dialog)?.textContent).toContain("gpu")
  expect(testId("manage-nodes-adds", dialog)?.textContent).not.toContain("gpu")
  await click(testId("manage-nodes-save", dialog))

  expect(sent.find((request) => request.path === HUB_ASSIGNMENTS_PATH)).toEqual({
    path: HUB_ASSIGNMENTS_PATH,
    method: "POST",
    ifMatch: `"${ASSIGNMENTS.revision}"`,
    body: { changes: [
      { resource: { kind: "variable", id: STAGING.id }, add: [{ node: GPU }, { node: NAS }], remove: [] },
      { resource: { kind: "variable", id: PROD.id }, add: [], remove: [{ node: GPU }] },
    ] },
  })
  const results = [...dialog.querySelectorAll<HTMLElement>('[data-testid="manage-nodes-result"]')]
  expect(results.map((result) => [result.dataset.node, result.dataset.outcome])).toEqual([[GPU, "conflict"], [NAS, "assigned"]])
  expect(results[0]!.textContent).toContain(heldConflict("other"))
})

test.each([
  ["takes the sibling off", { outcome: "removed" }, switchedFrom("prod")],
  ["keeps the sibling when the node refused the new entry", { outcome: "refused", code: "switch_refused", reason: "node_refused" }, keptSibling("prod", NEW_ENTRY_REFUSED)],
] as const)("a switch's result says what it did with the sibling: it %s", async (_, removal, said) => {
  await mount((request) => request.path === HUB_ASSIGNMENTS_PATH
    ? Response.json({
        ...ASSIGNMENTS,
        revision: "10",
        results: [
          { resource: { kind: "variable", id: STAGING.id }, node: GPU, outcome: removal.outcome === "removed" ? "assigned" : "refused" },
          { resource: { kind: "variable", id: PROD.id }, node: GPU, ...removal },
        ],
      })
    : null)
  await click(testId("manage-nodes", row(STAGING.id)))
  const dialog = testId("manage-nodes-dialog")!
  await click(dialog.querySelector(`[data-testid="manage-nodes-row"][data-node="${GPU}"] [role="checkbox"]`))
  await click(testId("manage-nodes-review", dialog))
  await click(testId("manage-nodes-save", dialog))

  expect([...dialog.querySelectorAll('[data-testid="manage-nodes-switched"]')].map((note) => note.textContent)).toEqual([said])
})

/** Opens the entry dialog of `id`, ticks Change the value when `value` is given and types it, then saves. */
async function edit(id: string, value: string | null) {
  await click(testId("hub-env-edit", row(id)))
  const form = testId("hub-env-form")!
  expect(testId("hub-env-value", form)).toBeNull()
  if (value !== null) {
    await click(testId("hub-env-change-value", form))
    const input = testId("hub-env-value", form) as HTMLInputElement
    expect(input.value).toBe("")
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value)
      input.dispatchEvent(new Event("input", { bubbles: true }))
    })
  }
  await click(testId("hub-env-save", form))
}

test.each([
  ["sends no value unless the user chose to change it", null, {}],
  ["may set an empty value", "", { value: "" }],
  ["sends the new value", "dev", { value: "dev" }],
])("editing a literal variable %s", async (_, value, body) => {
  const { sent } = await mount((request) => (request.method === "PATCH" ? Response.json({ revision: "5", entry: PROD }) : null))

  await edit(PROD.id, value)

  expect(sent.filter((request) => request.method === "PATCH")).toEqual([{ path: hubEntryPath(PROD.id), method: "PATCH", ifMatch: `"${HUB.revision}"`, body }])
})

test("a secret's new value may not be empty", async () => {
  const { sent } = await mount()

  await edit("env_token", "")

  expect(testId("hub-env-form")?.textContent).toContain(VALUE_REQUIRED)
  expect(sent.filter((request) => request.method === "PATCH")).toEqual([])
})

test("a variable of the hub's own reveals its literal value, and a stale save says so and reads again", async () => {
  const { sent } = await mount((request) => {
    if (request.path === envRevealPath(SELF_NODE)) return Response.json({ name: "EDITOR", value: "vim" })
    if (request.path === envPath(SELF_NODE) && request.method === "PATCH") return Response.json({ error: "changed", kind: "stale_revision" }, { status: STALE_STATUS })
    return null
  })
  const editor = document.querySelector<HTMLElement>('[data-testid="env-variable"][data-name="EDITOR"]')!
  await click(testId("env-variable-value-shown-reveal", editor))
  expect(testId("env-variable-value-shown", editor)?.textContent).toBe("vim")
  expect(testId("env-lend-only", document.querySelector('[data-testid="env-variable"][data-name="AWS_PROFILE"]')!)).not.toBeNull()

  const reads = sent.length
  const input = testId("env-pattern-input")! as HTMLInputElement
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!
    setter.call(input, "AWS_*")
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await click(testId("env-pattern-add"))
  expect(sent.slice(reads)).toContainEqual({ path: envPath(SELF_NODE), method: "PATCH", ifMatch: `"${OWN.revision}"`, body: { ops: [{ op: "pass_add", pattern: "AWS_*" }] } })
  expect(testId("env-failed")?.textContent).toBe(STALE_ENV)
})
