import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { computerPath, computersPath, LAUNCH_PROTOCOL, type Computer, type Lifecycle, type RuntimeStatus, type Template, type TemplateSystem } from "@/computers/api"
import { ADMIN_UNSUPPORTED, versionAdminText } from "@/computers/admin"
import { OFFLINE_POLICY } from "@/computers/firewall"
import { CLONE_UNSUPPORTED, commandArgv, copyName, launchesOutdated, pendingCloneText, sourceKey, TASK_GONE, TASK_RUNNING } from "@/computers/launches"
import { computerNodePath, NODE_PROTOCOL } from "@/computers/node-api"
import { keepShortcut } from "@/computers/shortcuts"
import { SELF_NODE } from "@/lib/node"
import { createAppStore, StoreContext } from "@/store"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { ComputersPage } from "./computers-page"
import { sizeOf, typedSize } from "./template-dialogs"

const LIST = computersPath()
const RUNTIME = `${LIST}/runtime`
const TEMPLATES = `${LIST}/_templates`
const LAUNCHES = `${LIST}/_launches`
const INSTALLED: RuntimeStatus = { installed: true, install: { state: "idle" }, failed: [] }
const TEMPLATE_ID = "cmp_draft"
const DRAFT = "web-dev"
const DISPOSABLE = "disposable-1a2b3c4d"
const COPY = "kept"
const COMMAND = "pytest -x tests/ | tail -n 5"
const OUTPUT = "62 passed"
const SHORTCUT_NAME = "locked-down"
const HOUR_MS = 60 * 60_000
const PAGES = { computers: "/hub/computers", disposable: "/hub/computers?disposable=true", create: "/hub/computers?create=true" }

interface Sent {
  path: string
  body: Record<string, unknown> | null
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  localStorage.clear()
})

function lifecycle(kind: Lifecycle["kind"], overrides: Partial<Lifecycle> = {}): Lifecycle {
  return { kind, template: kind === "draft" ? TEMPLATE_ID : null, pinned: null, system: null, boot: 2, revision: 4, pending: null, deadline_ms: null, ...overrides }
}

function computer(name: string, life: Lifecycle, state: Computer["state"] = "running"): Computer {
  return {
    name, id: name === DRAFT ? TEMPLATE_ID : `cmp_${name}`, image: "ghcr.io/caudra/computer-dev-ubuntu@sha256:1", image_id: "dev-ubuntu", image_digest: "sha256:1", state, cpus: 4, memory_mib: 8192, disk_gib: 24,
    next_start: null, revision: 0, network: "none", project: null, created_by: "user", created_ms: 1, used_ms: 0, capabilities: { desktop: false, a11y: false, user: "ubuntu" }, home_gib: 12, lifecycle: life,
  }
}

function system(id: number, version: number): TemplateSystem {
  return { id, template: TEMPLATE_ID, version, state: "published", parent: null, size_bytes: 1 << 30, notes: "", sealed_ms: id, published_ms: id, references: [] }
}

const TEMPLATE: Template = { id: TEMPLATE_ID, name: DRAFT, current: 2, revision: 9, created_ms: 1, source: "local", mirrors: [], systems: [system(1, 1), system(2, 2)] }
const SUPPORTED = { protocol: 1, supported: true, launches: LAUNCH_PROTOCOL, templates: [TEMPLATE] }

const testId = (id: string, within: ParentNode = document) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })

function type(input: HTMLInputElement | HTMLTextAreaElement, value: string) {
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value")!.set!.call(input, value)
  input.dispatchEvent(new Event("input", { bubbles: true }))
}

async function openMenu(menu: HTMLElement) {
  await act(async () => menu.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
}

/** The Computers page of the server's own node, which holds `computers` and `images`, answers `templates`, and answers
 * each launch with `launched`. */
async function mount(page: keyof typeof PAGES, computers: Computer[], templates: unknown, launched: (body: Record<string, unknown>) => unknown = () => ({}), images: unknown[] = []) {
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : null
      if (method !== "GET") sent.push({ path, body })
      if (path === LIST && method === "GET") return Response.json(computers)
      if (path === RUNTIME) return Response.json(INSTALLED)
      if (path === TEMPLATES) return Response.json(templates)
      if (path.endsWith("/images")) return Response.json(images)
      if ((path === LAUNCHES || path === computerNodePath()) && body) {
        const answer = launched(body)
        return answer instanceof Response ? answer : Response.json(answer)
      }
      if (path.endsWith("/terminals")) return Response.json({ id: 7, cwd: "/home/ubuntu", command: null, exited: false, computer: DISPOSABLE })
      return new Promise<Response>(() => undefined)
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
        <TooltipProvider><ComputersPage /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  await settled()
  return { sent, store }
}

const launches = (sent: Sent[]) => sent.filter((request) => request.path === LAUNCHES).map((request) => request.body)
const disposable = (overrides: Partial<Lifecycle> = {}) => computer(DISPOSABLE, lifecycle("disposable", { system: 2, deadline_ms: Date.now() + HOUR_MS, ...overrides }))

test("template sizes preserve fractional GiB and accept only whole MiB of memory", () => {
  const draft = { cpus: "2", memory: "0.5", disk: "16", home: "8" }
  const size = sizeOf(draft)!
  expect(size.size.memory_mib).toBe(512)
  expect(typedSize(size)).toEqual(draft)
  expect(sizeOf({ ...draft, memory: "0.1" })).toBeNull()
  expect(sizeOf({ ...draft, cpus: "0.5" })).toBeNull()
  expect(sizeOf({ ...draft, home: "0.5" })).toBeNull()
})

test("Start disposable starts the current version with its draft's size, for an hour, and opens a terminal once ready", async () => {
  const { sent } = await mount("disposable", [computer(DRAFT, lifecycle("draft"), "stopped")], SUPPORTED, () => ({ computer: disposable() }))
  expect(testId("disposable-source")!.textContent).toContain(`${DRAFT} v2`)
  await act(async () => testId("disposable-start")!.click())
  await settled()
  expect(launches(sent)).toEqual([{
    protocol: LAUNCH_PROTOCOL,
    action: "start",
    source: { kind: "template", template: TEMPLATE_ID, version: 2 },
    size: { cpus: 4, memory_mib: 8192, disk_gib: 24 },
    home_gib: 12,
    minutes: 60,
  }])
  expect(sent.some((request) => request.path === `${computerPath(DISPOSABLE)}/terminals`)).toBe(true)
  expect(testId("disposable-sheet")).toBeNull()
})

test("a disposable with Caudra starts through the hub's own route, with the build it verified", async () => {
  const builds = { version: "1.0.0", revision: "a".repeat(40), archives: [[7, 8]], url: "https://example.test/caudra.tar.gz", download: { state: "idle" } }
  const { sent } = await mount("disposable", [computer(DRAFT, lifecycle("draft"), "stopped")], SUPPORTED, (body) =>
    body.action === "builds" ? { state: "builds", view: builds } : { state: "launched", enrollment: 1, computer: disposable() })
  await act(async () => testId("disposable-caudra")!.click())
  await settled()
  await act(async () => testId("disposable-start")!.click())
  await settled()
  expect(launches(sent)).toEqual([])
  expect(sent.filter((request) => request.path === computerNodePath() && request.body?.action === "launch").map((request) => request.body)).toEqual([{
    protocol: NODE_PROTOCOL,
    action: "launch",
    archive_sha256: [7, 8],
    request: { source: { kind: "template", template: TEMPLATE_ID, version: 2 }, size: { cpus: 4, memory_mib: 8192, disk_gib: 24 }, home_gib: 12, minutes: 60 },
  }])
  expect(testId("disposable-sheet")).toBeNull()
})

test("a node outside this page's launch protocol offers no disposable and says to update it", async () => {
  await mount("disposable", [computer(DRAFT, lifecycle("draft"), "stopped")], { ...SUPPORTED, launches: undefined })
  expect(testId("disposable-unavailable")!.textContent).toBe(launchesOutdated(SELF_NODE))
  expect(testId("disposable-start")!.hasAttribute("disabled")).toBe(true)
})

test("a command runs through the shell, its output shows until it exits, and Dismiss removes it", async () => {
  const task = disposable({ task: true })
  const { sent } = await mount("disposable", [computer(DRAFT, lifecycle("draft"), "stopped")], SUPPORTED, (body) =>
    body.action === "run" ? { computer: task } : { output: OUTPUT, offset: 0, data: "", truncated: false, finished: true, code: 0, error: null })
  await act(async () => testId("template-choice-task")!.click())
  await act(async () => type(testId("disposable-command") as HTMLTextAreaElement, COMMAND))
  await act(async () => testId("disposable-start")!.click())
  await settled()
  await settled()
  const [run, job] = launches(sent)
  expect(run).toMatchObject({ action: "run", command: commandArgv(COMMAND), request: { minutes: 60 } })
  expect(job).toEqual({ protocol: LAUNCH_PROTOCOL, action: "job", id: task.id })
  const row = testId("task-row")!
  expect(testId("task-output", row)!.textContent).toBe(OUTPUT)
  expect(testId("task-state", row)!.dataset.state).toBe("finished")
  await act(async () => testId("task-dismiss", row)!.click())
  expect(testId("task-row")).toBeNull()
})

test("a task whose computer is listed before the node holds it still runs", async () => {
  const unknown = () => Response.json({ error: "unknown task", reason: "invalid" }, { status: 404 })
  const { sent } = await mount("computers", [disposable({ task: true })], SUPPORTED, unknown)
  await settled()
  expect(launches(sent)).toHaveLength(1)
  const row = testId("task-row")!
  expect(testId("task-state", row)!.textContent).toBe(TASK_RUNNING)
  expect(testId("task-dismiss", row)).toBeNull()
})

test("a started task the node holds no longer, with its computer gone, says its output is gone", async () => {
  const { sent } = await mount("disposable", [computer(DRAFT, lifecycle("draft"), "stopped")], SUPPORTED, (body) =>
    body.action === "run" ? { computer: disposable({ task: true }) } : Response.json({ error: "unknown task", reason: "invalid" }, { status: 404 }))
  await act(async () => testId("template-choice-task")!.click())
  await act(async () => type(testId("disposable-command") as HTMLTextAreaElement, COMMAND))
  await act(async () => testId("disposable-start")!.click())
  while (testId("task-dismiss") === null) await settled()
  expect(launches(sent).filter((body) => body?.action === "job").length).toBeGreaterThan(0)
  expect(testId("task-row")!.textContent).toContain(TASK_GONE)
})

test("Keep a copy stops a running disposable and copies it from the boot and revision it was listed at", async () => {
  const { sent } = await mount("computers", [disposable()], SUPPORTED, () => ({ computer: computer(COPY, lifecycle("independent"), "stopped") }))
  await openMenu(testId("computer-menu")!)
  await act(async () => testId("computer-keep")!.click())
  expect((testId("copy-name") as HTMLInputElement).value).toBe(copyName(DISPOSABLE))
  await act(async () => type(testId("copy-name") as HTMLInputElement, COPY))
  await act(async () => testId("copy-confirm")!.click())
  await settled()
  expect(launches(sent)).toEqual([{ protocol: LAUNCH_PROTOCOL, action: "clone", source: `cmp_${DISPOSABLE}`, boot: 2, revision: 4, name: COPY, stop: true }])
})

test("Clone on a node that predates clones says to update it and sends nothing", async () => {
  const own = computer("own", lifecycle("independent"), "stopped")
  const { sent } = await mount("computers", [own], { ...SUPPORTED, launches: undefined })
  await openMenu(testId("computer-menu")!)
  await act(async () => testId("computer-clone")!.click())
  await settled()
  expect(testId("copy-unsupported")!.textContent).toBe(CLONE_UNSUPPORTED)
  expect(testId("copy-confirm")!.hasAttribute("disabled")).toBe(true)
  expect(launches(sent)).toEqual([])
})

test("a copy that did not finish says until when its disposable waits, and Try again retries it from its revision", async () => {
  const deadline = Date.now() + HOUR_MS / 2
  const { sent } = await mount("computers", [disposable({ deadline_ms: deadline, revision: 6, pending: "clone", pending_clone: { clone: "cmp_kept", name: COPY } })], SUPPORTED)
  expect(testId("copy-pending")!.textContent).toBe(pendingCloneText(COPY, DISPOSABLE, deadline, "30 min left"))
  await act(async () => testId("copy-retry")!.click())
  await settled()
  expect(launches(sent)).toEqual([{ protocol: LAUNCH_PROTOCOL, action: "retry_clone", source: `cmp_${DISPOSABLE}`, revision: 6 }])
})

/** Lists `computers` in place of what `listed` held, as another client's change would, and reads them again. */
async function relist(store: Awaited<ReturnType<typeof mount>>["store"], listed: Computer[], ...computers: Computer[]) {
  listed.splice(0, listed.length, ...computers)
  await act(() => store.getState().refreshComputers(SELF_NODE))
  await settled()
}

test.each([
  ["Remove", "replaced by name", { id: "cmp_replaced", lifecycle: lifecycle("independent", { boot: 1 }), state: "stopped" }, "computer-remove", "computer-remove-confirm", `${computerPath("own")}?stop=true&id=cmp_own&boot=2`],
  ["Stop and reset", "booted again", { lifecycle: lifecycle("linked", { boot: 3 }) }, "computer-stop", "computer-reset-confirm", `${computerPath("own")}/stop?id=cmp_own&boot=2`],
] as const)("%s confirmed after another client %s acts on the computer and boot it asked about", async (_, _change, changed, asker, confirmer, path) => {
  const own = computer("own", lifecycle(confirmer === "computer-reset-confirm" ? "linked" : "independent"))
  const listed = [own]
  const { sent, store } = await mount("computers", listed, SUPPORTED)
  if (asker === "computer-remove") await openMenu(testId("computer-menu")!)
  await act(async () => testId(asker)!.click())
  await relist(store, listed, { ...own, ...changed })
  await act(async () => testId(confirmer)!.click())
  await settled()
  expect(sent.filter((request) => request.path.startsWith(computerPath("own"))).map((request) => request.path)).toEqual([path])
})

test("Clone confirmed after the computer started again copies the boot and revision its dialog opened at", async () => {
  const own = computer("own", lifecycle("independent"), "stopped")
  const listed = [own]
  const { sent, store } = await mount("computers", listed, SUPPORTED, () => ({ computer: computer(COPY, lifecycle("independent"), "stopped") }))
  await openMenu(testId("computer-menu")!)
  await act(async () => testId("computer-clone")!.click())
  await relist(store, listed, { ...own, state: "running", lifecycle: lifecycle("independent", { boot: 3, revision: 5 }) })
  expect(testId("copy-stops")).toBeNull()
  await act(async () => testId("copy-confirm")!.click())
  await settled()
  expect(launches(sent)).toEqual([{ protocol: LAUNCH_PROTOCOL, action: "clone", source: "cmp_own", boot: 2, revision: 4, name: copyName("own"), stop: false }])
})

test("discarding a copy that did not finish settles it from the revision listed when asked", async () => {
  const pending = disposable({ revision: 6, pending: "clone", pending_clone: { clone: "cmp_kept", name: COPY } })
  const listed = [pending]
  const { sent, store } = await mount("computers", listed, SUPPORTED)
  await act(async () => testId("copy-discard")!.click())
  await relist(store, listed, { ...pending, lifecycle: { ...pending.lifecycle!, revision: 7 } })
  await act(async () => testId("copy-discard-confirm")!.click())
  await settled()
  expect(launches(sent)).toEqual([{ protocol: LAUNCH_PROTOCOL, action: "discard_clone", source: `cmp_${DISPOSABLE}`, revision: 6 }])
})

test("New computer from a template version can start independent of it, which keeps its whole disk", async () => {
  const { sent } = await mount("create", [computer(DRAFT, lifecycle("draft"), "stopped")], SUPPORTED, () => ({ computer: computer(COPY, lifecycle("independent")) }))
  await openMenu(testId("computer-create-source")!)
  await act(async () => testId("computer-create-template")!.click())
  await act(async () => testId("template-choice-independent")!.click())
  await act(async () => type(testId("computer-create-linked-name") as HTMLInputElement, COPY))
  await act(async () => testId("computer-create-linked-submit")!.click())
  await settled()
  expect(launches(sent)).toEqual([{ protocol: LAUNCH_PROTOCOL, action: "independent", name: COPY, template: TEMPLATE_ID, version: 2, size: { cpus: 4, memory_mib: 8192, disk_gib: 24 }, home_gib: 12 }])
})

const BASE_IMAGE = { id: "dev-ubuntu", ref: "ghcr.io/caudra/computer-dev-ubuntu:latest", digest: "sha256:2", title: "Ubuntu dev", description: null, desktop: false, arch: ["x86_64"], size_bytes: null, availability: "local", local_digest: "sha256:2" }
const ADMIN_TEMPLATE: Template = { ...TEMPLATE, systems: [{ ...system(1, 1), admin: "allowed" }, { ...system(2, 2), admin: "restricted" }] }

test.each([
  ["restricted", true, { admin: "restricted" }],
  ["left allowed", false, {}],
])("a disposable from an image asks for its administrator access only when %s", async (_, restrict, asked) => {
  const { sent } = await mount("disposable", [], { ...SUPPORTED, admin: 1, templates: [] }, () => ({ computer: disposable() }), [BASE_IMAGE])
  expect(testId("disposable-version-admin")).toBeNull()
  if (restrict) await act(async () => testId("disposable-restrict-admin")!.click())
  await act(async () => testId("disposable-start")!.click())
  await settled()
  expect(launches(sent)).toMatchObject([{ action: "start", source: { kind: "image", image: BASE_IMAGE.id, digest: BASE_IMAGE.local_digest, ...asked } }])
  expect((launches(sent)[0]!.source as Record<string, unknown>).admin).toBe(restrict ? "restricted" : undefined)
})

test("a disposable from a template version says what administrator access the version sets, and asks for none", async () => {
  const { sent } = await mount("disposable", [computer(DRAFT, lifecycle("draft"), "stopped")], { ...SUPPORTED, admin: 1, templates: [ADMIN_TEMPLATE] }, () => ({ computer: disposable() }), [BASE_IMAGE])
  expect(testId("disposable-version-admin")!.textContent).toBe(versionAdminText("restricted"))
  expect(testId("disposable-restrict-admin")).toBeNull()
  await act(async () => testId("disposable-start")!.click())
  await settled()
  expect(launches(sent)[0]!.source).toEqual({ kind: "template", template: TEMPLATE_ID, version: 2 })
})

test("a shortcut that restricts administrator access starts nothing on a node that cannot, until access is allowed", async () => {
  const source = sourceKey({ kind: "image", image: BASE_IMAGE.id, digest: BASE_IMAGE.local_digest })
  keepShortcut(localStorage, { name: SHORTCUT_NAME, node: SELF_NODE, source, view: "terminal", minutes: 60, size: { cpus: 2, memory_mib: 4096, disk_gib: 16 }, home_gib: 4, firewall: OFFLINE_POLICY, admin: "restricted" })
  const { sent } = await mount("disposable", [], { ...SUPPORTED, templates: [] }, () => ({ computer: disposable() }), [BASE_IMAGE])
  await openMenu(testId("disposable-shortcut")!)
  await act(async () => document.querySelector<HTMLElement>(`[role="option"]`)!.click())
  expect(testId("disposable-admin-unsupported")!.textContent).toBe(ADMIN_UNSUPPORTED)
  await act(async () => testId("disposable-start")!.click())
  await settled()
  expect(launches(sent)).toEqual([])

  await act(async () => testId("disposable-allow-admin")!.click())
  await act(async () => testId("disposable-start")!.click())
  await settled()

  expect(testId("disposable-admin-unsupported")).toBeNull()
  expect(launches(sent)).toMatchObject([{ action: "start", source: { kind: "image", image: BASE_IMAGE.id } }])
  expect((launches(sent)[0]!.source as Record<string, unknown>).admin).toBeUndefined()
})

test("a node that cannot restrict administrator access offers no such option for a disposable", async () => {
  await mount("disposable", [computer(DRAFT, lifecycle("draft"), "stopped")], { ...SUPPORTED, templates: [ADMIN_TEMPLATE] }, () => ({}), [BASE_IMAGE])
  expect(testId("disposable-source")).not.toBeNull()
  expect(testId("disposable-version-admin")).toBeNull()
  expect(testId("disposable-restrict-admin")).toBeNull()
})
