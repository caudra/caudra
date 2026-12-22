import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { linkedNode, listing, LINKED } from "@/chat/machine/fixtures"
import { ADMIN_RESTRICTED_PILL, ADMIN_STOP_FIRST } from "@/computers/admin"
import { computerPath, computersPath, type Computer, type ComputerImage, type RuntimeStatus, type TransferProgress } from "@/computers/api"
import { FIREWALL_PROTOCOL, firewallsPath, type FirewallPreset } from "@/computers/firewall"
import { HUB_FIREWALL_PATH } from "@/computers/hub-firewall"
import { memoryWarning } from "@/computers/size"
import { UPDATES_ROUTE } from "@/computers/updates"
import { SELF_NODE } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { createAppStore, StoreContext } from "@/store"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { formatBytes } from "@/lib/bytes"
import { serverTextSpans } from "#web/lib/server-text"
import { appRouter } from "#web/router"
import { ComputersPage, NO_COMPUTERS, NO_SERVICE, OFFLINE_LISTED, OFFLINE_UNLISTED } from "./computers-page"
import { CANCEL_CREATE, DOWNLOAD_KERNEL, DOWNLOADING_KERNEL_TITLE, KERNEL_FAILED, REMOVE, RETRY_RESUMES, sentence, STOP_AND_REMOVE, TRY_AGAIN } from "./parts"
import { availabilityText, NOT_AVAILABLE, ON_THIS_MACHINE, unavailableHint } from "./create-dialog"

const LIST = computersPath()
const RUNTIME = `${LIST}/runtime`
const INSTALL = `${RUNTIME}/install`
const IMAGES = `${LIST}/images`
const KERNEL_URL = "https://example.test/libkrunfw.so"
const NAME = "dev"
const STOPPED_NAME = "old"
const NO_CONTENT = 204
const MISSING: RuntimeStatus = { installed: false, download: KERNEL_URL, install: { state: "idle" }, failed: [] }
const FAILURE = "pc_failed"
const DISMISS = `${computersPath()}/runtime/failed/${FAILURE}`
const INSTALLED: RuntimeStatus = { installed: true, install: { state: "idle" }, failed: [] }
const KERNEL_BYTES = 22 * 1024 * 1024
const IMAGE_BYTES = 1_071_830_139
const REFUSED_IMAGE = "ghcr.io/caudra/computer-desktop-ubuntu:latest"
const RECOMMENDED_MIB = 2048
const LOW_MEMORY_WARNING = memoryWarning(RECOMMENDED_MIB, RECOMMENDED_MIB / 2)
/** Shows as 1.465 GiB, which reads back as no whole MiB. */
const UNROUND_MIB = 1500
/** Where the page reads which update runs on each machine as it opens: a POST that changes nothing. */
const UPDATES = `/${UPDATES_ROUTE}`
const REFUSED = `the registry refused image \`${REFUSED_IMAGE}\`: it does not exist, or it is private`

function progress(phase: TransferProgress["phase"], done: number, total: number | null, overrides: Partial<TransferProgress> = {}): TransferProgress {
  return { phase, done_bytes: done, total_bytes: total, bytes_per_second: null, seconds_left: null, ...overrides }
}

function catalogImage(id: string, title: string, availability: ComputerImage["availability"]): ComputerImage {
  return { id, ref: `ghcr.io/caudra/computer-${id}:latest`, digest: null, title, description: null, desktop: true, arch: ["amd64"], size_bytes: IMAGE_BYTES, availability }
}
const DISK_FULL = "no space left on device"
const LINKED_LIST = computersPath(LINKED)
const LINKED_RUNTIME = `${LINKED_LIST}/runtime`
const LINKED_NAME = "remote-dev"
const LINKED_IMAGE = "docker.io/library/debian:stable"
const PRESET_HOST = "pypi.org"
const PRESET: FirewallPreset = { id: "python", version: 1, name: "Python", policy: { version: 1, mode: "restricted", rules: [{ destination: PRESET_HOST, protocol: "tcp", port: 443, subdomains: false }] } }

interface Sent {
  path: string
  method: string
  body: unknown
}

type Answer = (path: string, method: string) => Response | Promise<Response> | undefined

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function computer(name: string, state: Computer["state"]): Computer {
  return {
    name, id: `cmp_${name}`, image: "ghcr.io/caudra/computer-dev-ubuntu:latest", image_id: "dev-ubuntu", image_digest: null, state, cpus: 2, memory_mib: 4096, disk_gib: 16, next_start: null, revision: 0,
    network: "public", project: null, created_by: "user", created_ms: 1, used_ms: Date.now(), capabilities: { desktop: false, a11y: false, user: "ubuntu" },
  }
}

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const testId = (id: string, within: ParentNode = document) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)

/** Opens row `row`'s menu and chooses Remove, which asks first. */
async function removeFrom(row: HTMLElement) {
  await act(async () => testId("computer-menu", row)!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  await act(async () => testId("computer-remove")!.click())
}

/** The Computers page on a server whose answers `answer` gives, linked to `nodes`, each catalog empty, never answering
 * what it leaves out. */
async function mount(answer: Answer, address = "/hub/computers", nodes: LinkedNode[] = []) {
  const sent: Sent[] = []
  const read: string[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      if (method === "GET" || path.endsWith(UPDATES)) read.push(path)
      else sent.push({ path, method, body: init?.body ? (JSON.parse(String(init.body)) as unknown) : null })
      return answer(path, method) ?? (path.endsWith("/computers/images") ? Response.json([]) : new Promise<Response>(() => undefined))
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  store.setState({ nodeListing: listing(...nodes) })
  const router = appRouter(createMemoryHistory({ initialEntries: [address] }))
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
  return { sent, read, store }
}

/** What the server holds, which an answer from `more` may change. */
interface Held {
  computers: Computer[]
  runtime: RuntimeStatus
}

const server = (held: Held, more: Answer = () => undefined): Answer => (path, method) => {
  if (path === LIST && method === "GET") return Response.json(held.computers)
  if (path === RUNTIME) return Response.json(held.runtime)
  return more(path, method)
}

test("while the kernel is missing, the page asks to download it, sends the consent, and shows the download", async () => {
  const held: Held = { computers: [], runtime: MISSING }
  const { sent } = await mount(server(held, (path) => {
    if (path !== INSTALL) return undefined
    held.runtime = { ...MISSING, install: { state: "downloading", progress: progress("downloading", KERNEL_BYTES / 2, KERNEL_BYTES) } }
    return Response.json(held.runtime, { status: 202 })
  }))
  const card = testId("computers-runtime")!
  expect(card.textContent).toContain(KERNEL_URL)
  expect(testId("computer-new")!.hasAttribute("disabled")).toBe(true)
  expect(testId("computers-empty")).toBeNull()

  const download = testId("computers-download-kernel")!
  expect(download.textContent).toBe(DOWNLOAD_KERNEL)
  await act(async () => download.click())
  await settled()

  expect(sent).toEqual([{ path: INSTALL, method: "POST", body: { consent: true } }])
  expect(testId("computers-download-kernel")).toBeNull()
  const bar = testId("computers-kernel-progress")!
  expect(testId("transfer-title", bar)!.textContent).toBe(DOWNLOADING_KERNEL_TITLE)
  expect(bar.querySelector('[role="progressbar"]')!.getAttribute("aria-valuenow")).toBe("50")
})

test.each([
  [Date.now(), true],
  [0, false],
])("a computer's row says when it was last used only once it was (used_ms: %p)", async (usedMs, shown) => {
  await mount(server({ computers: [{ ...computer(NAME, "stopped"), used_ms: usedMs }], runtime: INSTALLED }))
  expect(testId("computer-meta", testId("computer-row")!)!.textContent!.includes("Used")).toBe(shown)
})

test.each([
  ["dev-ubuntu", "Downloading Ubuntu for development"],
  [null, "Downloading ghcr.io/caudra/computer-dev-ubuntu:latest"],
])("a download names a catalog image by its title, and any other by its reference (catalog id: %p)", async (imageId, title) => {
  const creating: Computer = { ...computer(NAME, "creating"), image_id: imageId, progress: progress("downloading", 10, 40) }
  await mount(server({ computers: [creating], runtime: INSTALLED }, (path) => (path === IMAGES ? Response.json([catalogImage("dev-ubuntu", "Ubuntu for development", "download")]) : undefined)))
  expect(testId("transfer-title", testId("computer-row")!)!.textContent).toBe(title)
})

test("a computer being created shows how its create goes in its row, and Cancel forgets it", async () => {
  const creating: Computer = { ...computer(NAME, "creating"), progress: progress("unpacking", 10, 40, { layers: { done: 2, count: 4 } }) }
  const held: Held = { computers: [creating], runtime: INSTALLED }
  const { sent } = await mount(server(held, (path) => {
    if (path !== `${computerPath(NAME)}/cancel`) return undefined
    held.computers = []
    return new Response(null, { status: NO_CONTENT })
  }))
  const row = testId("computer-row")!
  expect(testId("computer-state", row)!.dataset.state).toBe("creating")
  expect(testId("transfer-title", row)!.textContent).toBe("Unpacking (layer 3 of 4)")
  expect([...row.querySelectorAll('[data-testid="transfer-steps"] li')].map((step) => (step as HTMLElement).dataset.state)).toEqual(["done", "current", "next"])
  expect(testId("computer-stop", row)).toBeNull()
  expect(testId("computer-menu", row)).toBeNull()

  await act(async () => within(row, CANCEL_CREATE).click())
  await settled()

  expect(sent).toEqual([{ path: `${computerPath(NAME)}/cancel`, method: "POST", body: null }])
  expect(testId("computer-row")).toBeNull()
})

test.each([true, false])("a create that failed says why, and offers Try again and Remove (downloaded: %p)", async (downloaded) => {
  const held: Held = { computers: [], runtime: { ...INSTALLED, failed: [{ id: FAILURE, name: NAME, image: "desktop-ubuntu", error: REFUSED, downloaded }] } }
  const { sent } = await mount(server(held, (path, method) => {
    if (path !== DISMISS || method !== "DELETE") return undefined
    held.runtime = INSTALLED
    return new Response(null, { status: NO_CONTENT })
  }))
  const row = testId("computer-row")!
  const failed = testId("computer-create-failed", row)!
  expect(failed.textContent).toBe(sentence(REFUSED).replaceAll("`", ""))
  expect(failed.querySelector("code")!.textContent).toBe(REFUSED_IMAGE)
  expect(within(row, TRY_AGAIN)).toBeDefined()
  expect(testId("computer-create-resumes", row)?.textContent ?? null).toBe(downloaded ? RETRY_RESUMES : null)
  expect(testId("computers-empty")).toBeNull()

  await act(async () => within(row, REMOVE).click())
  await settled()

  expect(sent).toEqual([{ path: DISMISS, method: "DELETE", body: null }])
  expect(testId("computer-row")).toBeNull()
})

test("a create that failed on an older node, which names no failure, offers no Remove", async () => {
  await mount(server({ computers: [], runtime: { ...INSTALLED, failed: [{ name: NAME, image: "desktop-ubuntu", error: REFUSED, downloaded: false }] } }))
  const row = testId("computer-row")!
  expect(within(row, TRY_AGAIN)).toBeDefined()
  expect(within(row, REMOVE)).toBeUndefined()
})

test("the new computer dialog picks the image on this machine, and keeps quiet about the ones not available", async () => {
  await mount(server({ computers: [], runtime: INSTALLED }, (path) => (path === IMAGES ? Response.json([catalogImage("dev-ubuntu", "Ubuntu for development", "unavailable"), catalogImage("desktop-ubuntu", "Ubuntu desktop", "local")]) : undefined)), "/hub/computers?create=true")
  expect(testId("computer-create-image")!.textContent).toContain(ON_THIS_MACHINE)
  expect(testId("computer-create-image")!.textContent).toContain("Ubuntu desktop")
  expect(testId("computer-create-unavailable")).toBeNull()
})

test.each([
  ["local", ON_THIS_MACHINE],
  ["download", `${formatBytes(IMAGE_BYTES)} download`],
  ["unavailable", NOT_AVAILABLE],
] as const)("an image %p reads %p in the picker", (availability, said) => {
  expect(availabilityText(catalogImage("desktop-ubuntu", "Ubuntu desktop", availability))).toBe(said)
})

test("an image unavailable on this machine suggests a matching archive and shows the load command as code", () => {
  const hint = unavailableHint(catalogImage("desktop-ubuntu", "Ubuntu desktop", "unavailable"))
  expect(hint).toContain("no download for this machine")
  const spans = serverTextSpans(hint)

  expect(spans.filter((span) => span.code).map((span) => span.text)).toEqual(["caudra computer image load <archive> --tag desktop-ubuntu"])
})

test("with no image available, the dialog reads an archive, creates from it, and closes once the server accepts", async () => {
  const archive = "/volume/images/desktop-ubuntu.tar"
  const { sent } = await mount(server({ computers: [], runtime: INSTALLED }, (path) => {
    if (path === IMAGES) return Response.json([catalogImage("desktop-ubuntu", "Ubuntu desktop", "unavailable")])
    if (path === `${LIST}/images/inspect`) return Response.json({ size_bytes: IMAGE_BYTES, references: ["docker.io/caudra/computer-desktop-ubuntu:local"], image_id: "desktop-ubuntu" })
    if (path === LIST) return Response.json({ ...computer(NAME, "creating"), progress: progress("reading", 0, IMAGE_BYTES, { archive: "desktop-ubuntu.tar" }) }, { status: 202 })
    return undefined
  }), "/hub/computers?create=true")
  const path = testId("computer-create-archive") as HTMLInputElement
  await act(async () => type(path, archive))
  await act(async () => path.dispatchEvent(new FocusEvent("focusout", { bubbles: true })))
  await settled()
  expect(testId("computer-create-dialog")!.textContent).toContain(`desktop-ubuntu.tar · ${formatBytes(IMAGE_BYTES)} · Ubuntu desktop`)

  await act(async () => type(testId("computer-create-name") as HTMLInputElement, NAME))
  await act(async () => testId("computer-create-submit")!.click())
  await settled()

  expect(sent.map(({ path, body }) => [path, body])).toEqual([
    [`${LIST}/images/inspect`, { archive }],
    [LIST, { name: NAME, image: "desktop-ubuntu", archive }],
  ])
  expect(testId("computer-create-dialog")).toBeNull()
})

test("a download that failed says why and offers to try again", async () => {
  await mount(server({ computers: [], runtime: { ...MISSING, install: { state: "failed", error: DISK_FULL } } }))
  expect(testId("computers-runtime")!.textContent).toContain(`${KERNEL_FAILED}: ${DISK_FULL}`)
})

test("the card leaves once the kernel is installed, and with no computers the page says how to get one", async () => {
  await mount(server({ computers: [], runtime: INSTALLED }))
  expect(testId("computers-runtime")).toBeNull()
  expect(testId("computers-empty")!.textContent).toContain(NO_COMPUTERS)
  expect(testId("computer-new")!.hasAttribute("disabled")).toBe(false)
  await act(async () => testId("computers-empty")!.click())
  await settled()
  expect(testId("computer-create-dialog")).not.toBeNull()
})

test.each([
  ["with its reason", Response.json({ error: "this server runs no computers", reason: "unavailable" }, { status: 404 })],
  ["as a bare 404, from a server without the routes", new Response("Not Found", { status: 404 })],
])("a server that runs no computers says so %s, and offers none", async (_, refusal) => {
  await mount((path) => (path === LIST ? refusal.clone() : undefined))
  expect(testId("computers-unavailable")!.textContent).toContain(NO_SERVICE)
  expect(testId("computer-new")).toBeNull()
})

test("each computer offers what its state allows, and removing a running one stops it first", async () => {
  const held: Held = { computers: [computer(NAME, "running"), computer(STOPPED_NAME, "stopped")], runtime: INSTALLED }
  const { sent } = await mount(server(held, (path, method) => {
    if (path !== `${computerPath(NAME)}?stop=true` || method !== "DELETE") return undefined
    held.computers = held.computers.filter((known) => known.name !== NAME)
    return new Response(null, { status: NO_CONTENT })
  }))
  const rows = [...document.querySelectorAll<HTMLElement>('[data-testid="computer-row"]')]
  expect(rows.map((row) => row.dataset.computer)).toEqual([NAME, STOPPED_NAME])
  const [running, stopped] = rows as [HTMLElement, HTMLElement]
  expect([testId("computer-stop", running), testId("computer-open-terminal", running), testId("computer-start", running)].map((button) => button !== null)).toEqual([true, true, false])
  expect([testId("computer-stop", stopped), testId("computer-open-terminal", stopped), testId("computer-start", stopped)].map((button) => button !== null)).toEqual([false, false, true])

  expect(testId("computer-remove", running)).toBeNull()
  await removeFrom(running)
  const confirm = testId("computer-remove-confirm")!
  expect(confirm.textContent).toBe(STOP_AND_REMOVE)
  await act(async () => confirm.click())
  await settled()

  expect(sent).toEqual([{ path: `${computerPath(NAME)}?stop=true`, method: "DELETE", body: null }])
  expect([...document.querySelectorAll<HTMLElement>('[data-testid="computer-row"]')].map((row) => row.dataset.computer)).toEqual([STOPPED_NAME])
})

test.each(["starting", "running", "paused"] as const)("a %s computer offers Stop, and removing it stops it first", async (state) => {
  await mount(server({ computers: [computer(NAME, state)], runtime: INSTALLED }))
  const row = testId("computer-row")!
  expect(testId("computer-stop", row)).not.toBeNull()
  expect(testId("computer-open-terminal", row) !== null).toBe(state === "running")

  await removeFrom(row)
  expect(testId("computer-remove-confirm")!.textContent).toBe(STOP_AND_REMOVE)
})

test.each([
  ["ready", true],
  ["starting", false],
  ["failed", false],
] as const)("a running computer whose desktop is %s offers to open it only once it is ready", async (state, offered) => {
  const desktop: Computer = {
    ...computer(NAME, "running"),
    capabilities: { desktop: true, a11y: true, user: "ubuntu" },
    desktop: state === "failed" ? { state, reason: DISK_FULL } : { state },
  }
  await mount(server({ computers: [desktop, computer(STOPPED_NAME, "running")], runtime: INSTALLED }))
  const [withDesktop, without] = [...document.querySelectorAll<HTMLElement>('[data-testid="computer-row"]')] as [HTMLElement, HTMLElement]
  expect(testId("computer-open-desktop", withDesktop) !== null).toBe(offered)
  expect(testId("computer-open-desktop", without)).toBeNull()
})

test("a kernel that does not read says why, and Try again reads it again", async () => {
  let broken = true
  await mount((path) => {
    if (path === LIST) return Response.json([])
    if (path === RUNTIME) return broken ? Response.json({ error: DISK_FULL, reason: "failed" }, { status: 500 }) : Response.json(INSTALLED)
    return undefined
  })
  const failed = testId("computers-runtime-failed")!
  expect(failed.textContent).toContain(DISK_FULL)

  broken = false
  await act(async () => within(failed.parentElement!, TRY_AGAIN).click())
  await settled()
  expect(testId("computers-runtime-failed")).toBeNull()
  expect(testId("computers-empty")).not.toBeNull()
})

test("a stop shows the computer stopped as soon as the server answers, its button busy until then", async () => {
  let answer: (response: Response) => void = () => undefined
  let listed = false
  await mount((path, method) => {
    if (path === RUNTIME) return Response.json(INSTALLED)
    if (path === LIST && method === "GET" && !listed) {
      listed = true
      return Response.json([computer(NAME, "running")])
    }
    if (path === `${computerPath(NAME)}/stop`) return new Promise<Response>((resolve) => { answer = resolve })
    return undefined
  })
  await act(async () => testId("computer-stop")!.click())
  expect(testId("computer-stop")!.getAttribute("aria-busy")).toBe("true")
  expect(testId("computer-start")).toBeNull()

  await act(async () => answer(Response.json(computer(NAME, "stopped"))))
  await settled()
  expect(testId("computer-state")!.dataset.state).toBe("stopped")
  expect(testId("computer-start")!.getAttribute("aria-busy")).toBe("false")
})

test("a catalog that does not read says why, offers to read it again, and leaves an image reference to type", async () => {
  let broken = true
  await mount(server({ computers: [], runtime: INSTALLED }, (path) => {
    if (path !== IMAGES) return undefined
    return broken ? Response.json({ error: DISK_FULL, reason: "failed" }, { status: 500 }) : Response.json([])
  }), "/hub/computers?create=true")
  const failed = testId("computer-images-failed")!
  expect(failed.textContent).toContain(DISK_FULL)
  expect(testId("computer-create-reference")).not.toBeNull()

  broken = false
  await act(async () => within(failed.parentElement!, TRY_AGAIN).click())
  await settled()
  expect(testId("computer-images-failed")).toBeNull()
})

/** A server whose own node runs `own` and whose linked machine runs `linked`, each with `runtime`. */
const machines = (own: Computer[], linked: Computer[], runtime: { own: RuntimeStatus; linked: RuntimeStatus }): Answer => (path, method) => {
  if (method !== "GET") return undefined
  if (path === LIST) return Response.json(own)
  if (path === RUNTIME) return Response.json(runtime.own)
  if (path === LINKED_LIST) return Response.json(linked)
  if (path === LINKED_RUNTIME) return Response.json(runtime.linked)
  return undefined
}

const rowsIn = (section: HTMLElement) => [...section.querySelectorAll<HTMLElement>('[data-testid="computer-row"]')].map((row) => row.dataset.computer)
const sections = () => [...document.querySelectorAll<HTMLElement>('[data-testid="computers-machine"]')]

test("with a linked machine, each machine's computers list under it", async () => {
  await mount(machines([computer(NAME, "running")], [computer(LINKED_NAME, "running")], { own: INSTALLED, linked: INSTALLED }), undefined, [linkedNode()])
  expect(sections().map((section) => [section.dataset.node, rowsIn(section)])).toEqual([["self", [NAME]], [LINKED, [LINKED_NAME]]])
  expect(testId("computer-open-terminal", sections()[1]!)).not.toBeNull()
})

test("a machine that went offline keeps its last listed computers and offers nothing on them", async () => {
  const { store } = await mount(machines([], [computer(LINKED_NAME, "running")], { own: INSTALLED, linked: INSTALLED }), undefined, [linkedNode()])
  await act(async () => store.setState({ nodeListing: listing(linkedNode(undefined, { online: false })) }))
  await settled()
  const offline = sections()[1]!
  expect(offline.dataset.offline).toBe("true")
  expect(testId("computers-offline", offline)!.textContent).toBe(OFFLINE_LISTED)
  expect(rowsIn(offline)).toEqual([LINKED_NAME])
  expect(["computer-stop", "computer-open-terminal", "computer-open-desktop", "computer-start", "computer-menu"].map((id) => testId(id, offline))).toEqual([null, null, null, null, null])
})

test("a machine offline since before the page listed it says so, and the page never asks it", async () => {
  const { read } = await mount(machines([], [], { own: INSTALLED, linked: INSTALLED }), undefined, [linkedNode(undefined, { online: false })])
  expect(testId("computers-offline", sections()[1]!)!.textContent).toBe(OFFLINE_UNLISTED)
  expect(read.filter((path) => path.startsWith(LINKED_LIST))).toEqual([])
})

/** Sets `input`'s value as typing does. */
function type(input: HTMLInputElement, value: string) {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value)
  input.dispatchEvent(new Event("input", { bubbles: true }))
}

test("a computer is created on the only machine with its kernel installed", async () => {
  const { sent } = await mount(machines([], [], { own: MISSING, linked: INSTALLED }), "/hub/computers?create=true", [linkedNode()])
  expect(testId("computer-create-machine")).toBeNull()
  await act(async () => type(testId("computer-create-reference") as HTMLInputElement, LINKED_IMAGE))
  await act(async () => type(testId("computer-create-name") as HTMLInputElement, LINKED_NAME))
  await act(async () => testId("computer-create-submit")!.click())
  await settled()
  expect(sent).toEqual([{ path: LINKED_LIST, method: "POST", body: { name: LINKED_NAME, image: LINKED_IMAGE } }])
})

test("an empty machine's card creates a computer on that machine", async () => {
  const { sent } = await mount(machines([], [], { own: INSTALLED, linked: INSTALLED }), undefined, [linkedNode()])
  await act(async () => testId("computers-empty", sections()[1]!)!.click())
  await settled()
  await act(async () => type(testId("computer-create-reference") as HTMLInputElement, LINKED_IMAGE))
  await act(async () => type(testId("computer-create-name") as HTMLInputElement, LINKED_NAME))
  await act(async () => testId("computer-create-submit")!.click())
  await settled()
  expect(sent).toEqual([{ path: LINKED_LIST, method: "POST", body: { name: LINKED_NAME, image: LINKED_IMAGE } }])
})

const HUB_PROFILE = { id: "hfp_python", name: "Python", policy: PRESET.policy, revision: 1, digest: "sha256:1", updated_ms: 1 }

test.each([
  ["a server on its own shows them with its profiles", [], [], "profile-sheet", false],
  ["a hub that links a machine shows them once, with its hub profiles", [linkedNode()], [], "hub-profile-sheet", true],
  ["a server on its own that keeps a hub profile shows them with those", [], [{ profile: HUB_PROFILE, holders: [] }], "hub-profile-sheet", true],
])("the built-in presets: %s, and duplicating one starts a profile there with its rules", async (_, nodes, profiles, sheet, inHub) => {
  const machine = machines([], [], { own: INSTALLED, linked: INSTALLED })
  await mount((path, method) => {
    if (path === HUB_FIREWALL_PATH) return Response.json({ revision: "1", profiles, presets: [PRESET] })
    if (path === firewallsPath(SELF_NODE) || path === firewallsPath(LINKED)) return Response.json({ protocol: FIREWALL_PROTOCOL, computers: [], profiles: [], presets: [PRESET] })
    return machine(path, method)
  }, "/hub/computers?tab=firewalls", nodes)
  const presets = document.querySelectorAll<HTMLElement>('[data-testid="built-in-presets"]')
  expect(presets).toHaveLength(1)
  expect(testId("hub-profiles")?.contains(presets[0]!) ?? false).toBe(inHub)
  await act(async () => testId("preset-duplicate", presets[0]!)!.click())
  await settled()
  expect(testId("firewall-rule", testId(sheet)!)!.textContent).toContain(PRESET_HOST)
})

test.each([
  ["restricted", true, { admin: "restricted" }],
  ["left allowed", false, {}],
])("a create on a node that restricts administrator access sends it only when %s", async (_, restrict, asked) => {
  const { sent } = await mount(server({ computers: [], runtime: INSTALLED }, (path, method) => {
    if (path === `${LIST}/_templates`) return Response.json({ protocol: 1, supported: true, admin: 1, templates: [] })
    if (path === LIST && method === "POST") return Response.json(computer(NAME, "creating"), { status: 202 })
    return undefined
  }), "/hub/computers?create=true")
  await act(async () => type(testId("computer-create-reference") as HTMLInputElement, LINKED_IMAGE))
  await act(async () => type(testId("computer-create-name") as HTMLInputElement, NAME))
  if (restrict) await act(async () => testId("computer-create-restrict-admin")!.click())
  await act(async () => testId("computer-create-submit")!.click())
  await settled()
  expect(sent).toEqual([{ path: LIST, method: "POST", body: { name: NAME, image: LINKED_IMAGE, ...asked } }])
})

test("a node that cannot restrict administrator access offers no such option", async () => {
  await mount(server({ computers: [], runtime: INSTALLED }, (path) => (path === `${LIST}/_templates` ? Response.json({ protocol: 1, supported: true, templates: [] }) : undefined)), "/hub/computers?create=true")
  expect(testId("computer-create-dialog")).not.toBeNull()
  expect(testId("computer-create-restrict-admin")).toBeNull()
})

test.each([
  ["running restricted computer", { admin: "restricted" }, "running", true, true],
  ["computer from a node that does not tell its administrator access", {}, "stopped", false, false],
] as const)("a %s shows it in its row, and its menu offers to change it accordingly", async (_, admin, state, pill, offered) => {
  await mount(server({ computers: [{ ...computer(NAME, state), ...admin }], runtime: INSTALLED }))
  const row = testId("computer-row")!
  expect(testId("computer-admin-restricted", row)?.textContent ?? null).toBe(pill ? ADMIN_RESTRICTED_PILL : null)
  await act(async () => testId("computer-menu", row)!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  expect(testId("computer-change-admin") !== null).toBe(offered)
  if (!offered) return
  await act(async () => testId("computer-change-admin")!.click())
  expect(testId("computer-admin-stop-first")!.textContent).toBe(ADMIN_STOP_FIRST)
  expect(testId("computer-admin-submit")!.hasAttribute("disabled")).toBe(true)
})

test.each([
  ["less than it recommends", "1", undefined, LOW_MEMORY_WARNING],
  ["what it recommends", "2", undefined, null],
  ["nothing, on a node that does not tell its default", "", undefined, null],
  ["nothing, which takes a default less than it recommends", "", RECOMMENDED_MIB / 2, LOW_MEMORY_WARNING],
  ["nothing, which takes a default as large as it recommends", "", RECOMMENDED_MIB, null],
])("the new computer dialog with memory %s warns only when it is too little, and still creates", async (_, memory, defaultMemory, warning) => {
  const desktop = { ...catalogImage("desktop-ubuntu", "Ubuntu desktop", "local"), recommended_memory_mib: RECOMMENDED_MIB }
  const runtime: RuntimeStatus = { ...INSTALLED, default_memory_mib: defaultMemory }
  await mount(server({ computers: [], runtime }, (path) => (path === IMAGES ? Response.json([desktop]) : undefined)), "/hub/computers?create=true")
  await act(async () => type(testId("computer-create-name") as HTMLInputElement, NAME))
  await act(async () => type(testId("computer-create-memory") as HTMLInputElement, memory))
  expect(testId("computer-memory-warning")?.textContent ?? null).toBe(warning)
  expect(testId("computer-create-submit")!.hasAttribute("disabled")).toBe(false)
})

/** Opens Change size for a stopped computer of `memoryMib` whose image recommends {@link RECOMMENDED_MIB}. */
async function changeSizeOf(memoryMib: number) {
  const sized: Computer = { ...computer(NAME, "stopped"), memory_mib: memoryMib, capabilities: { desktop: true, a11y: false, user: "ubuntu", recommended_memory_mib: RECOMMENDED_MIB } }
  await mount(server({ computers: [sized], runtime: INSTALLED }))
  await act(async () => testId("computer-menu")!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  await act(async () => testId("computer-change-size")!.click())
}

test.each([
  ["less than its image recommends", "1", LOW_MEMORY_WARNING],
  ["what its image recommends", "2", null],
  ["that is no number", "lots", null],
])("Change size with memory %s warns only when it is too little", async (_, memory, warning) => {
  await changeSizeOf(RECOMMENDED_MIB * 2)
  expect(testId("computer-memory-warning")).toBeNull()
  await act(async () => type(testId("computer-size-memory_mib") as HTMLInputElement, memory))
  expect(testId("computer-memory-warning")?.textContent ?? null).toBe(warning)
})

test("Change size warns of memory in MiB that its GiB field rounds, untouched or while only CPUs change", async () => {
  const warning = memoryWarning(RECOMMENDED_MIB, UNROUND_MIB)
  await changeSizeOf(UNROUND_MIB)
  expect(warning).not.toBeNull()
  expect(testId("computer-memory-warning")?.textContent).toBe(warning!)
  await act(async () => type(testId("computer-size-cpus") as HTMLInputElement, "3"))
  expect(testId("computer-memory-warning")?.textContent).toBe(warning!)
})

function within(parent: HTMLElement, text: string): HTMLElement {
  return [...parent.querySelectorAll<HTMLElement>("button")].find((button) => button.textContent === text)!
}
