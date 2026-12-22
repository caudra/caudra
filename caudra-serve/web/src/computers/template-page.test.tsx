import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { ADMIN_RESTRICTED, ADMIN_RESTRICTED_PILL, adminText } from "@/computers/admin"
import { computerPath, computersPath, type Computer, type Lifecycle, type RuntimeStatus, type Template, type TemplateSystem } from "@/computers/api"
import { updatesPath } from "@/computers/updates"
import {
  blockedBy,
  CANDIDATE_CHANGED,
  deleteVersionDetail,
  DISCARD_PREVIEW,
  LATEST_SHOWN,
  NO_TEMPLATES,
  NOT_DELETED,
  PENDING_DELETION,
  publishReach,
  resetDetail,
  STOP_AND_RESET,
  STOP_AND_SEAL,
  templateOutdated,
} from "@/computers/templates"
import { SELF_NODE } from "@/lib/node"
import { createAppStore, StoreContext } from "@/store"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { ComputersPage } from "./computers-page"
import { TemplatePage } from "./template-page"

const LIST = computersPath()
const RUNTIME = `${LIST}/runtime`
const TEMPLATES = `${LIST}/_templates`
/** Where the Computers page reads which update runs as it opens: a POST that changes nothing. */
const UPDATES = updatesPath(SELF_NODE)
const INSTALLED: RuntimeStatus = { installed: true, install: { state: "idle" }, failed: [] }
const TEMPLATE_ID = "cmp_draft"
const DRAFT = "web-dev"
const LINKED = "app"
const PREVIEW = "preview-1a2b3c4d"
const NOTES = "Adds Go"
const PAGES = { computers: "/hub/computers?tab=templates", create: "/hub/computers?create=true", template: `/hub/computers/${SELF_NODE}/templates/${TEMPLATE_ID}` }
const LINKED_TO_IT = `computer cmp_${LINKED} is linked to it`
const CHANGED = "the template changed since it was read; read it again and retry"

interface Sent {
  path: string
  method: string
  body: unknown
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function lifecycle(kind: Lifecycle["kind"], overrides: Partial<Lifecycle> = {}): Lifecycle {
  return { kind, template: kind === "disposable" ? null : TEMPLATE_ID, pinned: null, system: null, boot: 2, revision: 4, pending: null, deadline_ms: null, ...overrides }
}

function computer(name: string, life: Lifecycle, state: Computer["state"] = "running"): Computer {
  return {
    name, id: name === DRAFT ? TEMPLATE_ID : `cmp_${name}`, image: "ghcr.io/caudra/computer-desktop-ubuntu@sha256:1", image_id: "desktop-ubuntu", image_digest: "sha256:1", state, cpus: 2, memory_mib: 4096, disk_gib: 16,
    next_start: null, revision: 0, network: "none", project: null, created_by: "user", created_ms: 1, used_ms: 0, capabilities: { desktop: false, a11y: false, user: "ubuntu" }, home_gib: 8, lifecycle: life,
  }
}

function system(id: number, state: TemplateSystem["state"], version: number | null, references: string[] = []): TemplateSystem {
  return { id, template: TEMPLATE_ID, version, state, parent: null, size_bytes: 1 << 30, notes: version === null ? "" : `Version ${version}`, sealed_ms: id, published_ms: version === null ? null : id, references }
}

function template(systems: TemplateSystem[], current: number | null = 1): Template {
  return { id: TEMPLATE_ID, name: DRAFT, current, revision: 9, created_ms: 1, source: "local", mirrors: [], systems }
}

const ready = (shown: Template) => ({ protocol: 1, supported: true, templates: [shown] })
const version = (number: number) => document.querySelector<HTMLElement>(`[data-testid="template-version"][data-version="${number}"]`)!
const testId = (id: string, within: ParentNode = document) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

function type(input: HTMLInputElement | HTMLTextAreaElement, value: string) {
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value")!.set!.call(input, value)
  input.dispatchEvent(new Event("input", { bubbles: true }))
}

async function openMenu(menu: HTMLElement) {
  await act(async () => menu.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
}

/** A page of the server's own node, which holds `computers` and answers `templates` for its templates. */
async function mount(page: "computers" | "create" | "template", computers: Computer[], shown: unknown, more: (path: string, method: string) => Response | undefined = () => undefined) {
  const read = () => (typeof shown === "function" ? (shown as () => unknown)() : shown)
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      if (method !== "GET" && path !== UPDATES) sent.push({ path, method, body: init?.body ? (JSON.parse(String(init.body)) as unknown) : null })
      if (path === LIST && method === "GET") return Response.json(computers)
      if (path === RUNTIME) return Response.json(INSTALLED)
      if (path === TEMPLATES && method === "GET") {
        const templates = read()
        return templates instanceof Response ? templates.clone() : Response.json(templates)
      }
      if (path.endsWith("/images")) return Response.json([])
      return more(path, method) ?? new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: [PAGES[page]] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider>{page === "template" ? <TemplatePage node={SELF_NODE} id={TEMPLATE_ID} /> : <ComputersPage />}</TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return { sent, store }
}

test("the Templates tab says a node too old for templates offers none, and a current one lists its templates", async () => {
  await mount("computers", [], new Response(null, { status: 404 }))
  expect(testId("templates-outdated")!.textContent).toBe(templateOutdated(SELF_NODE))
  expect(testId("template-new")!.hasAttribute("disabled")).toBe(true)
  act(() => mounted.pop()!.unmount())

  await mount("computers", [], { protocol: 1, supported: true, templates: [] })
  expect(testId("templates-empty")!.textContent).toContain(NO_TEMPLATES)
  expect(testId("template-new")!.hasAttribute("disabled")).toBe(false)
  await act(async () => testId("templates-empty")!.click())
  await settled()
  expect(testId("template-new-dialog")).not.toBeNull()
})

test("sealing a running draft asks first, then stops it by its boot and seals the template revision it showed", async () => {
  const { sent } = await mount("template", [computer(DRAFT, lifecycle("draft"))], { protocol: 1, supported: true, templates: [template([], null)] }, (path) => {
    if (path.includes("/stop")) return Response.json(computer(DRAFT, lifecycle("draft"), "stopped"))
    if (path === TEMPLATES) return Response.json({ system: 1 })
    return undefined
  })
  await act(async () => testId("template-seal")!.click())
  const confirm = testId("template-seal-confirm")!
  expect(confirm.textContent).toBe(STOP_AND_SEAL)
  await act(async () => confirm.click())
  await settled()
  expect(sent).toEqual([
    { path: `${computerPath(DRAFT)}/stop?id=${TEMPLATE_ID}&boot=2`, method: "POST", body: null },
    { path: TEMPLATES, method: "POST", body: { protocol: 1, action: "seal", template: TEMPLATE_ID, revision: 9 } },
  ])
})

test("a candidate is tried before it publishes, and Publish sends its notes after naming who updates", async () => {
  const linked = computer(LINKED, lifecycle("linked", { system: 1 }), "stopped")
  const shown = template([system(1, "published", 1, [LINKED]), system(2, "candidate", null), system(3, "tested", null)])
  const { sent } = await mount("template", [computer(DRAFT, lifecycle("draft"), "stopped"), linked], { protocol: 1, supported: true, templates: [shown] }, (path) => (path === TEMPLATES ? Response.json({ version: 2 }) : undefined))
  const candidates = [...document.querySelectorAll<HTMLElement>('[data-testid="template-candidate"]')]
  expect(candidates.map((row) => [row.dataset.system, !!testId("template-preview", row), !!testId("template-publish", row)])).toEqual([["3", true, true], ["2", true, false]])

  await act(async () => testId("template-publish", candidates[0])!.click())
  const dialog = testId("template-publish-dialog")!
  expect([...testId("template-publish-reach", dialog)!.querySelectorAll("li")].map((line) => line.textContent)).toEqual(publishReach([linked], 2))
  await act(async () => type(testId("template-publish-notes", dialog) as HTMLTextAreaElement, NOTES))
  await act(async () => testId("template-publish-submit", dialog)!.click())
  await settled()
  expect(sent).toEqual([{ path: TEMPLATES, method: "POST", body: { protocol: 1, action: "publish", template: TEMPLATE_ID, revision: 9, system: 3, notes: NOTES } }])
  expect(testId("template-publish-dialog")).toBeNull()
})

test("a version that something still needs says what, and cannot be deleted", async () => {
  await mount("template", [computer(DRAFT, lifecycle("draft"), "stopped")], ready(template([system(1, "published", 1, [LINKED_TO_IT]), system(2, "published", 2)], 2)))
  const old = version(1)
  expect(testId("template-blocked", old)!.textContent).toBe(blockedBy([LINKED_TO_IT]))
  await openMenu(testId("template-version-menu", old)!)
  expect(testId("template-delete-version")!.getAttribute("aria-disabled")).toBe("true")
})

test.each([
  ["the only version", [system(1, "published", 1)], 0],
  ["the current of two", [system(1, "published", 1), system(2, "published", 2)], 1],
] as const)("deleting %s warns what the template is left with, then deletes it", async (_case, systems, others) => {
  const shown = template([...systems], 1)
  const { sent } = await mount("template", [computer(DRAFT, lifecycle("draft"), "stopped")], ready(shown), (path) => (path === TEMPLATES ? Response.json({ revision: 10 }) : undefined))
  await openMenu(testId("template-version-menu", version(1))!)
  await act(async () => testId("template-delete-version")!.click())
  const confirm = testId("template-delete-version-confirm")!
  expect(confirm.closest('[role="alertdialog"]')!.textContent).toContain(deleteVersionDetail(shown, 1, others))
  await act(async () => confirm.click())
  await settled()
  expect(sent).toEqual([{ path: TEMPLATES, method: "POST", body: { protocol: 1, action: "retire", template: TEMPLATE_ID, revision: 9, system: 1 } }])
})

test("a system whose deletion did not finish shows as not deleted yet, offers only Finish deleting, and that deletes it again", async () => {
  const { sent } = await mount("template", [computer(DRAFT, lifecycle("draft"), "stopped")], ready(template([system(1, "published", 1), system(4, "retired", null)])), (path) => (path === TEMPLATES ? Response.json({ revision: 10 }) : undefined))
  const row = testId("template-pending-deletion")!
  expect(row.dataset.system).toBe("4")
  expect(testId("template-system-state", row)!.textContent).toBe(PENDING_DELETION)
  expect(row.textContent).toContain(NOT_DELETED)
  expect([testId("template-preview", row), testId("template-publish", row)]).toEqual([null, null])
  expect(document.querySelector('[data-testid="template-candidate"][data-system="4"]')).toBeNull()
  await act(async () => testId("template-finish-deleting", row)!.click())
  await settled()
  expect(sent).toEqual([{ path: TEMPLATES, method: "POST", body: { protocol: 1, action: "retire", template: TEMPLATE_ID, revision: 9, system: 4 } }])
})

test("a publish refused because the template changed stays open on why, and publishing again sends the revision the page then shows", async () => {
  let revision = 9
  const { sent } = await mount("template", [computer(DRAFT, lifecycle("draft"), "stopped")], () => ready({ ...template([system(3, "tested", null)], null), revision }), (path) => {
    if (path !== TEMPLATES) return undefined
    if (revision === 9) {
      revision = 10
      return Response.json({ error: CHANGED, reason: "changed" }, { status: 409 })
    }
    return Response.json({ version: 1 })
  })
  await act(async () => testId("template-publish")!.click())
  await act(async () => testId("template-publish-submit")!.click())
  await settled()
  const failed = testId("template-publish-failed")!
  expect(failed.dataset.reason).toBe("changed")
  expect(failed.textContent).toContain(LATEST_SHOWN)
  await act(async () => testId("template-publish-submit")!.click())
  await settled()
  expect(sent.map(({ body }) => (body as { revision: number }).revision)).toEqual([9, 10])
  expect(testId("template-publish-dialog")).toBeNull()
})

test("a candidate deleted while its publish dialog is open can no longer be published", async () => {
  let systems = [system(3, "tested", null)]
  const { store } = await mount("template", [computer(DRAFT, lifecycle("draft"), "stopped")], () => ready(template(systems, null)))
  await act(async () => testId("template-publish")!.click())
  systems = [system(3, "retired", null)]
  await act(async () => store.getState().refreshComputers(SELF_NODE))
  await settled()
  expect(testId("template-publish-gone")!.textContent).toBe(CANDIDATE_CHANGED)
  expect(testId("template-publish-submit")!.hasAttribute("disabled")).toBe(true)
})

test("stopping a linked computer warns that its system resets, and a preview offers no stop, only Discard", async () => {
  const linked = computer(LINKED, lifecycle("linked", { system: 1 }))
  const preview = computer(PREVIEW, lifecycle("disposable", { system: 2, deadline_ms: Date.now() + 30 * 60_000 }))
  const { sent } = await mount("template", [computer(DRAFT, lifecycle("draft"), "stopped"), linked, preview], { protocol: 1, supported: true, templates: [template([system(1, "published", 1, [LINKED]), system(2, "tested", null, [PREVIEW])])] }, (path) => (path.includes("/stop") ? Response.json({ ...linked, state: "stopped" }) : undefined))
  const linkedRow = document.querySelector<HTMLElement>(`[data-computer="${LINKED}"]`)!
  await act(async () => testId("computer-stop", linkedRow)!.click())
  const confirm = testId("computer-reset-confirm")!
  expect(confirm.textContent).toBe(STOP_AND_RESET)
  expect(confirm.closest('[role="alertdialog"]')!.textContent).toContain(resetDetail(1))
  await act(async () => confirm.click())
  await settled()
  expect(sent).toEqual([{ path: `${computerPath(LINKED)}/stop?id=cmp_${LINKED}&boot=2`, method: "POST", body: null }])

  const previewRow = document.querySelector<HTMLElement>(`[data-computer="${PREVIEW}"]`)!
  expect(testId("computer-stop", previewRow)).toBeNull()
  expect(testId("computer-left", previewRow)!.textContent).toBe("30 min left")
  await openMenu(testId("computer-menu", previewRow)!)
  expect(testId("computer-remove")!.textContent).toBe(DISCARD_PREVIEW)
})

test("New computer starts from an image while no template has a version", async () => {
  await mount("create", [computer(DRAFT, lifecycle("draft"), "stopped")], ready(template([system(1, "candidate", null)], null)))
  expect(testId("computer-create-dialog")).not.toBeNull()
  expect(testId("computer-create-source")).toBeNull()
  expect(testId("computer-create-image")).not.toBeNull()
})

test("New computer offers the templates of the chosen machine, and one chosen links the computer to its current version", async () => {
  const { sent } = await mount("create", [computer(DRAFT, lifecycle("draft"), "stopped")], ready(template([system(1, "published", 1)])), (path) => (path === TEMPLATES ? Response.json({ computer: computer(LINKED, lifecycle("linked", { system: 1 })) }) : undefined))
  await openMenu(testId("computer-create-source")!)
  await act(async () => testId("computer-create-template")!.click())
  expect(testId("computer-create-image")).toBeNull()
  await act(async () => type(testId("computer-create-linked-name") as HTMLInputElement, LINKED))
  await act(async () => testId("computer-create-linked-submit")!.click())
  await settled()
  expect(sent).toMatchObject([{ path: TEMPLATES, method: "POST", body: { protocol: 1, action: "link", name: LINKED, template: TEMPLATE_ID, version: 1, follow: true } }])
  expect(testId("computer-create-dialog")).toBeNull()
})

test("a draft sets the administrator access of the versions sealed next, which a node without the admin protocol never offers", async () => {
  const draft = { ...computer(DRAFT, lifecycle("draft")), admin: "allowed" as const }
  const { sent } = await mount("template", [draft], { ...ready(template([], null)), admin: 1 }, (path) => (path === TEMPLATES ? Response.json({ computer: { ...draft, admin: "restricted" } }) : undefined))
  const card = testId("template-admin-card")!
  expect(card.textContent).toContain(adminText(draft)!)
  await act(async () => testId("template-admin", card)!.click())
  const dialog = testId("computer-admin-dialog")!
  expect(testId("computer-admin-stop-first", dialog)).toBeNull()
  await act(async () => testId("template-choice-restricted", dialog)!.click())
  await act(async () => testId("computer-admin-submit", dialog)!.click())
  await settled()
  expect(sent).toEqual([{ path: TEMPLATES, method: "POST", body: { protocol: 1, action: "admin", id: TEMPLATE_ID, admin: "restricted" } }])
  expect(testId("computer-admin-dialog")).toBeNull()
  act(() => mounted.pop()!.unmount())

  await mount("template", [draft], ready(template([], null)))
  expect(testId("template-draft")).not.toBeNull()
  expect(testId("template-admin-card")).toBeNull()
})

test("a refused administrator access change stays open on why", async () => {
  const draft = { ...computer(DRAFT, lifecycle("draft")), admin: "allowed" as const }
  const refusal = "restricting administrator access needs an image that runs its programs as a user other than root"
  await mount("template", [draft], { ...ready(template([], null)), admin: 1 }, (path) => (path === TEMPLATES ? Response.json({ error: refusal, reason: "invalid" }, { status: 400 }) : undefined))
  await act(async () => testId("template-admin")!.click())
  await act(async () => testId("template-choice-restricted")!.click())
  await act(async () => testId("computer-admin-submit")!.click())
  await settled()
  expect(testId("computer-admin-failed")!.textContent).toContain("Restricting administrator access needs an image")
  expect(testId("computer-admin-dialog")).not.toBeNull()
})

test("versions and candidates that restrict administrator access say so, and Publish names it", async () => {
  const shown = template([{ ...system(1, "published", 1), admin: "restricted" }, { ...system(2, "published", 2), admin: "allowed" }, { ...system(3, "tested", null), admin: "restricted" }], 2)
  await mount("template", [computer(DRAFT, lifecycle("draft"), "stopped")], { ...ready(shown), admin: 1 })
  expect([1, 2].map((number) => testId("template-system-admin", version(number))?.textContent ?? null)).toEqual([ADMIN_RESTRICTED_PILL, null])
  const candidate = testId("template-candidate")!
  expect(testId("template-system-admin", candidate)!.textContent).toBe(ADMIN_RESTRICTED_PILL)
  await act(async () => testId("template-publish", candidate)!.click())
  expect(testId("template-publish-admin")!.textContent).toBe(ADMIN_RESTRICTED)
})
