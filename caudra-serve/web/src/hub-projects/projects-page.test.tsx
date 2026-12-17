import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { HubProjectsPage, moreFor } from "#web/hub-projects/projects-page"
import { appRouter } from "#web/router"
import {
  HUB_PROJECTS_BIND_PATH,
  HUB_PROJECTS_MERGE_PATH,
  HUB_PROJECTS_PATH,
  HUB_PROJECTS_REVIEW_PATH,
  HUB_PROJECTS_UNBIND_PATH,
  hubProjectPath,
  REVISION_CONFLICT_KIND,
  type HubProject,
  type HubProjectsReply,
  type HubProjectsReview,
  type ProjectFolder,
} from "@/hub-projects/api"
import { bindTo, KIND_LABELS, machineFolders, mergeTitle, NOT_MANAGED, PROJECTS_DETAIL, STALE_PROJECT, THIS_HUB } from "@/hub-projects/text"
import { createAppStore, StoreContext } from "@/store"
import { testNodeId } from "@/test/ids"

const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const CAUDRA = "prj_01kc0000000000000000000abc"
const FORK = "prj_01kc0000000000000000000def"
const CONFLICT_STATUS = 409
const STALE_MESSAGE = "The project changed since it was read"

const folder = (node: string | null, path: string, extra: Partial<ProjectFolder> = {}): ProjectFolder => ({
  node, managed: true, local_id: `${node ?? "hub"}-${path}`, path, state: "bound", decided_by: "auto", candidates: [], ...extra,
})

const project = (id: string, name: string, folders: ProjectFolder[], revision: number): HubProject => ({
  id, name, description: "", kind: "git", issued_by: "self", revision, created_ms: 0, aliases: [],
  evidence: { remotes: [`github.com/acme/${name}`], roots: 1, names: [name], packages: [] }, folders,
})

const SUGGESTED = folder(GPU, "caudra-copy", { label: "gpu", state: "suggested", decided_by: undefined, candidates: [{ id: CAUDRA, name: "caudra" }] })
const UNMANAGED = folder(NAS, "fork", { label: "nas", managed: false, state: "pending", decided_by: undefined, candidates: [{ id: FORK, name: "fork" }] })
const HUB_FOLDER = folder(null, "/srv/caudra", { decided_by: "operator" })
const LIST: HubProjectsReply = {
  projects: [
    project(CAUDRA, "caudra", [HUB_FOLDER, folder(GPU, "caudra", { label: "gpu" })], 4),
    project(FORK, "fork", [], 2),
  ],
  unbound: [],
}
const REVIEW: HubProjectsReview = { folders: [SUGGESTED, UNMANAGED], merges: [{ from: { id: FORK, name: "fork" }, into: { id: CAUDRA, name: "caudra" } }] }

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

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const testId = (id: string, within: ParentNode = document) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const card = (id: string) => document.querySelector<HTMLElement>(`[data-testid="hub-project"][data-project="${id}"]`)!

async function click(element: HTMLElement | null) {
  await act(async () => element!.click())
  await settled()
}

async function openMore(label: string) {
  await act(async () => void document.querySelector(`[aria-label="${label}"]`)!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 })))
  await settled()
}

async function key(element: HTMLElement | null, pressed: string) {
  await act(async () => void element!.dispatchEvent(new KeyboardEvent("keydown", { key: pressed, bubbles: true })))
  await settled()
}

/** Mounts the Projects page on a hub that lists `LIST` and `REVIEW` and answers each change with `answer`. */
async function mount(answer: (sent: Sent) => Response = () => new Response(null, { status: 204 })) {
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      if (method !== "GET") {
        const request = { path, method, body: JSON.parse(String(init?.body)) as unknown }
        sent.push(request)
        return answer(request)
      }
      if (path === HUB_PROJECTS_PATH) return Response.json(LIST)
      if (path === HUB_PROJECTS_REVIEW_PATH) return Response.json(REVIEW)
      return new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/hub/projects"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider><HubProjectsPage /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return sent
}

test("each project shows its remote, its kind, and how many folders each machine binds to it, and opens to them by machine", async () => {
  await mount()
  expect(document.body.textContent).toContain(PROJECTS_DETAIL)
  const caudra = card(CAUDRA)
  expect(testId("hub-project-remote", caudra)?.textContent).toBe("github.com/acme/caudra")
  expect(testId("hub-project-counts", caudra)?.textContent).toBe(`${KIND_LABELS.git} · ${machineFolders(THIS_HUB, 1)} · ${machineFolders("gpu", 1)} · 1 first commit`)
  expect(testId("hub-project-folder", caudra)).toBeNull()
  await click(testId("hub-project-toggle", caudra))
  expect(testId("hub-project-toggle", caudra)?.getAttribute("aria-expanded")).toBe("true")
  const machines = [...caudra.querySelectorAll<HTMLElement>('[data-testid="hub-project-machine"]')]
  expect(machines.map((machine) => machine.dataset.node)).toEqual(["", GPU])
  expect(testId("hub-project-folder-state", machines[0])?.textContent).toBe("Confirmed")
})

test("a press anywhere on a project's card outside its controls opens and closes its folders, its name being the keyboard stop", async () => {
  await mount()
  const caudra = card(CAUDRA)
  const toggle = testId("hub-project-toggle", caudra)!
  expect(toggle.tagName).toBe("BUTTON")
  act(() => toggle.focus())
  expect(document.activeElement).toBe(toggle)
  expect(testId("hub-project-details", caudra)).toBeNull()
  await click(testId("hub-project-counts", caudra))
  expect(testId("hub-project-details", caudra)).not.toBeNull()
  await click(testId("hub-project-remote", caudra))
  expect(testId("hub-project-details", caudra)).toBeNull()
  await openMore(moreFor("caudra"))
  await click(testId("hub-project-delete"))
  expect([testId("hub-project-details", caudra), document.querySelector('[role="alertdialog"]') !== null]).toEqual([null, true])
  await click(testId("hub-project-edit", caudra))
  expect([testId("hub-project-details", caudra), testId("hub-project-form", caudra) !== null]).toEqual([null, true])
})

test("a project with neither folders nor aliases offers nothing to open", async () => {
  await mount()
  const fork = card(FORK)
  expect(testId("hub-project-toggle", fork)).toBeNull()
  await click(testId("hub-project-counts", fork))
  expect(testId("hub-project-details", fork)).toBeNull()
})

test("a folder's More menu unbinds it, without opening or closing its card", async () => {
  const sent = await mount()
  const caudra = card(CAUDRA)
  await click(testId("hub-project-toggle", caudra))
  await openMore(moreFor(HUB_FOLDER.path))
  await click(testId("hub-project-folder-unbind"))
  expect(sent).toEqual([{ path: HUB_PROJECTS_UNBIND_PATH, method: "POST", body: { node: null, local_id: HUB_FOLDER.local_id } }])
  expect(testId("hub-project-details", caudra)).not.toBeNull()
})

test("merging from a project's More menu asks first, naming both projects", async () => {
  const sent = await mount()
  await openMore(moreFor("fork"))
  await key(testId("hub-project-merge"), "ArrowRight")
  await click(document.querySelector<HTMLElement>(`[data-testid="hub-project-merge-option"][data-project="${CAUDRA}"]`))
  expect(sent).toEqual([])
  expect(document.querySelector('[role="alertdialog"]')?.textContent).toContain(mergeTitle("fork", "caudra"))
  await click(testId("hub-project-merge-confirm"))
  expect(sent).toEqual([{ path: HUB_PROJECTS_MERGE_PATH, method: "POST", body: { from: FORK, into: CAUDRA } }])
})

test("a suggested folder binds to the project it looks like, on its node", async () => {
  const sent = await mount(() => Response.json({ project: CAUDRA }))
  const review = testId("hub-projects-review")!
  const suggestion = review.querySelector<HTMLElement>(`[data-testid="hub-project-review-folder"][data-folder="${GPU}/${SUGGESTED.local_id}"]`)!
  const bind = testId("hub-project-review-bind", suggestion)!
  expect(bind.textContent).toBe(bindTo("caudra"))
  await click(bind)
  expect(sent).toEqual([{ path: HUB_PROJECTS_BIND_PATH, method: "POST", body: { node: GPU, local_id: SUGGESTED.local_id, project: CAUDRA } }])
})

test("a folder on a node the hub does not manage offers no decision", async () => {
  await mount()
  const suggestion = document.querySelector<HTMLElement>(`[data-testid="hub-project-review-folder"][data-folder="${NAS}/${UNMANAGED.local_id}"]`)!
  expect(suggestion.textContent).toContain(NOT_MANAGED)
  expect(suggestion.querySelector("button")).toBeNull()
})

test("a suggested merge happens only once confirmed", async () => {
  const sent = await mount()
  await click(testId("hub-project-review-merge-start"))
  expect(sent).toEqual([])
  await click(testId("hub-project-review-merge-confirm"))
  expect(sent).toEqual([{ path: HUB_PROJECTS_MERGE_PATH, method: "POST", body: { from: FORK, into: CAUDRA } }])
})

test("deleting a project sends the revision the page read", async () => {
  const sent = await mount()
  await openMore(moreFor("fork"))
  await click(testId("hub-project-delete"))
  await click(testId("hub-project-delete-confirm"))
  expect(sent).toEqual([{ path: hubProjectPath(FORK), method: "DELETE", body: { revision: 2 } }])
})

test("a rename refused as stale says so and keeps the form open", async () => {
  const sent = await mount(() => Response.json({ error: STALE_MESSAGE, kind: REVISION_CONFLICT_KIND }, { status: CONFLICT_STATUS }))
  await click(testId("hub-project-edit", card(CAUDRA)))
  const input = testId("hub-project-name-input", card(CAUDRA)) as HTMLInputElement
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "caudra-main")
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => testId("hub-project-form", card(CAUDRA))!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true })))
  await settled()
  expect(sent).toEqual([{ path: hubProjectPath(CAUDRA), method: "PATCH", body: { name: "caudra-main", revision: 4 } }])
  expect(testId("hub-projects-failed")?.textContent).toBe(STALE_PROJECT)
  expect(testId("hub-project-form", card(CAUDRA))).not.toBeNull()
})
