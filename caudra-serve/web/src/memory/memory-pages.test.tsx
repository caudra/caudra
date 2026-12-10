import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { CollectionView } from "#web/memory/collection-page"
import { HubMemoryPage, NodeMemoryPage } from "#web/memory/collections-page"
import { collectionTitle } from "#web/memory/move-dialog"
import { NoteView } from "#web/memory/note-page"
import { appRouter } from "#web/router"
import { HUB_PROJECTS_PATH, HUB_PROJECTS_REVIEW_PATH, type HubProject } from "@/hub-projects/api"
import { HUB_MEMORY_ASSIGNMENTS_PATH, HUB_MEMORY, bulkPath, collectionPath, collectionsPath, MEMORY_READ_OPERATION, notePath, type MemoryAssignments, type MemoryCatalog, type MemoryCollection, type MemoryCollectionDetail, type MemoryNode, type MemoryOwner } from "@/memory/api"
import { COLLISIONS, MEMORY_UNSUPPORTED, missingProject, NO_GRANT_DETAIL, REMOVE_TARGET, SHARE_DEFAULT_DETAIL, STALE_COLLECTION, STALE_NOTE, SYNCED_DETAIL } from "@/memory/text"
import { NODES_PATH } from "@/nodes/api"
import { capabilitiesPath } from "@/settings/api"
import { createAppStore, StoreContext } from "@/store"
import { testNodeId } from "@/test/ids"

const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const BOX = testNodeId("box")
const STALE_STATUS = 412
const INVALID_STATUS = 422
const TARGET_PROBLEM = "A target is {\"project\": \"prj_…\"} with an optional \"subpath\""
const member = (id: string, label: string, online: boolean, memory_allowed = true): MemoryNode => ({ id, label, online, memory_allowed })
const collection = (id: string, extra: Partial<MemoryCollection> = {}): MemoryCollection => ({
  id, kind: "shared", description: "", belongs: "", excludes: "", sensitive: false, everywhere: false, targets: [], created_by: "operator",
  origin_node: null, created_ms: 0, updated_ms: 0, revision: 1, note_count: 0, bytes: 0, members: [], ...extra,
})
const note = (name: string, revision: number) => ({ name, bytes: 10, revision, updated_ms: 1_700_000_000_000, origin: { kind: "learner" as const, run: 1 } })
const DEFAULT = collection("default", { everywhere: true, note_count: 2, members: [member(GPU, "gpu", true)] })
const WORK = collection("work", { description: "Work habits\nmore", sensitive: true, targets: [{ project: "prj_1", subpath: "api/" }], note_count: 1, members: [member(NAS, "nas", false)] })
const LOCAL = collection("local:Y2F1ZHJh", { kind: "local", project: "caudra-0123456789abcdef", note_count: 3 })
const CATALOG: MemoryCatalog = { revision: "cat-1", collections: [DEFAULT, WORK, LOCAL] }
const DEFAULT_DETAIL: MemoryCollectionDetail = { ...DEFAULT, notes: [note("deploy.md", 11), note("habits.md", 12)] }
const WORK_DETAIL: MemoryCollectionDetail = { ...WORK, notes: [note("deploy.md", 21)] }
const ASSIGNMENTS: MemoryAssignments = { revision: "cat-1", assignments: [{ collection: "work", nodes: [NAS] }], nodes: [member(GPU, "gpu", true), member(NAS, "nas", false), member(BOX, "box", true, false)] }
const BILLING = "prj_billing"
const BILLING_NAME = "billing"
const hubProject = (id: string, name: string): HubProject => ({
  id, name, description: "", kind: "git", issued_by: "self", revision: 1, created_ms: 0, aliases: [], evidence: { remotes: [], roots: 0, names: [], packages: [] }, folders: [],
})
const linked = (id: string, label: string) => ({
  id, label, kind: "remote", online: true, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
})

interface Sent {
  path: string
  method: string
  ifMatch: string | null
  ifNoneMatch: string | null
  body: unknown
}

interface Answers {
  write?: (sent: Sent) => Response | null
  read?: (path: string) => Response | Promise<Response> | null
  operations?: string[]
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const testId = (id: string, within: ParentNode = document) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const all = (id: string) => [...document.querySelectorAll<HTMLElement>(`[data-testid="${id}"]`)]

async function click(element: HTMLElement | null) {
  await act(async () => element!.click())
  await settled()
}

async function type(input: HTMLElement | null, value: string) {
  const prototype = input instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype
  await act(async () => {
    Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(input, value)
    input!.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

async function key(element: HTMLElement | null, pressed: string) {
  await act(async () => void element!.dispatchEvent(new KeyboardEvent("keydown", { key: pressed, bubbles: true })))
  await settled()
}

/** Mounts `page` on a store that answers as a hub would, recording every write. */
async function mount(page: ReactNode, { write = () => null, read = () => null, operations = [MEMORY_READ_OPERATION, "memory.write"] }: Answers = {}) {
  const sent: Sent[] = []
  const reads: string[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      if (method !== "GET") {
        const headers = new Headers(init?.headers)
        const request = { path, method, ifMatch: headers.get("If-Match"), ifNoneMatch: headers.get("If-None-Match"), body: init?.body ? JSON.parse(String(init.body)) as unknown : null }
        sent.push(request)
        const answered = write(request)
        if (answered !== null) return answered
      }
      reads.push(path)
      const reply = read(path)
      if (reply !== null) return reply
      if (path === NODES_PATH) return Response.json([linked(GPU, "gpu"), linked(NAS, "nas")])
      if (path === capabilitiesPath(GPU)) return Response.json({ version: 1, operations })
      if (path === collectionsPath(HUB_MEMORY) || path === collectionsPath(GPU)) return Response.json(CATALOG)
      if (path === collectionPath(HUB_MEMORY, "default")) return Response.json(DEFAULT_DETAIL)
      if (path === collectionPath(HUB_MEMORY, "work")) return Response.json(WORK_DETAIL)
      if (path === HUB_MEMORY_ASSIGNMENTS_PATH) return Response.json(ASSIGNMENTS)
      return new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/hub/memory"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider>{page}</TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return { sent, reads }
}

const mountCollection = (owner: MemoryOwner, id: string, answers?: Answers) => mount(<CollectionView owner={owner} id={id} />, answers)

test("the hub's memory lists shared collections, then each project's own under its name", async () => {
  await mount(<HubMemoryPage />)
  const shared = testId("memory-shared")!
  expect([...shared.querySelectorAll<HTMLElement>('[data-testid="memory-collection"]')].map((row) => row.dataset.collection)).toEqual(["default", "work"])
  const work = shared.querySelector<HTMLElement>('[data-collection="work"]')!
  expect(testId("memory-collection-description", work)!.textContent).toBe("Work habits")
  expect(testId("memory-collection-meta", work)!.textContent).toContain("prj_1/api/")
  expect(testId("memory-sensitive", work)).not.toBeNull()
  expect(testId("memory-member", work)!.dataset.online).toBe("false")
  expect((testId("memory-delete-collection", shared.querySelector('[data-collection="default"]')!) as HTMLButtonElement).disabled).toBe(true)
  const project = testId("memory-project")!
  expect([project.dataset.project, testId("memory-manage-nodes", project)]).toEqual(["caudra", null])
})

test("a new collection posts its draft with If-None-Match: *, and a refused field shows under it", async () => {
  const { sent } = await mount(<HubMemoryPage />, {
    write: () => Response.json({ error: TARGET_PROBLEM, kind: "invalid", field: "targets" }, { status: INVALID_STATUS }),
  })
  await click(testId("memory-new-collection-open"))
  const dialog = testId("memory-new-collection")!
  await type(testId("memory-new-name", dialog), "ops")
  await type(testId("memory-field-description", dialog), "Runbooks")
  await click(testId("memory-new-save", dialog))
  expect(sent).toEqual([{
    path: collectionsPath(HUB_MEMORY), method: "POST", ifMatch: null, ifNoneMatch: "*",
    body: { name: "ops", description: "Runbooks", belongs: "", excludes: "", sensitive: false, everywhere: true, targets: [] },
  }])
  expect(testId("memory-targets-problem", dialog)!.textContent).toBe(TARGET_PROBLEM)
})

test("deleting a collection with notes waits until its notes are confirmed to go too", async () => {
  const { sent } = await mount(<HubMemoryPage />, { write: () => new Response(null, { status: 204 }) })
  await click(testId("memory-delete-collection", document.querySelector('[data-collection="work"]')!))
  const confirm = testId("memory-delete-confirm") as HTMLButtonElement
  expect(confirm.disabled).toBe(true)
  await click(testId("memory-delete-notes-too"))
  await click(testId("memory-delete-confirm"))
  expect(sent.map(({ path, method, ifMatch }) => [method, path, ifMatch])).toEqual([["DELETE", `${collectionPath(HUB_MEMORY, "work")}?with_notes=true`, '"1"']])
})

test("a stale save of a collection offers a reload rather than overwrite, which reads it again", async () => {
  const { sent, reads } = await mountCollection(HUB_MEMORY, "work", {
    write: () => Response.json({ error: "changed", kind: "stale_revision", current: WORK }, { status: STALE_STATUS }),
  })
  await type(testId("memory-field-belongs"), "Deploy steps")
  await click(testId("memory-settings-save"))
  expect(sent.map(({ method, ifMatch, body }) => [method, ifMatch, body])).toEqual([["PATCH", '"1"', { belongs: "Deploy steps" }]])
  expect(testId("memory-settings-problem")!.textContent).toContain(STALE_COLLECTION)
  const before = reads.filter((path) => path === collectionPath(HUB_MEMORY, "work")).length
  await click(testId("memory-settings-reload"))
  expect(reads.filter((path) => path === collectionPath(HUB_MEMORY, "work")).length).toBe(before + 1)
})

test.each([HUB_MEMORY, GPU])("a target picks from the saving registry on %p, and a missing project can go", async (owner) => {
  const pathToProjects = owner === HUB_MEMORY ? HUB_PROJECTS_PATH : `/api/n/${GPU}/manage/memory/projects`
  const { sent, reads } = await mountCollection(owner, "work", {
    read: (path) => {
      if (path === pathToProjects) return Response.json({ projects: [hubProject(BILLING, BILLING_NAME)], unbound: [] })
      if (path === collectionPath(owner, "work")) return Response.json(WORK_DETAIL)
      if (path === HUB_PROJECTS_REVIEW_PATH) return Response.json({ folders: [], merges: [] })
      return null
    },
    write: () => Response.json(WORK),
  })
  expect(testId("memory-target-project")!.textContent).toBe(missingProject("prj_1"))
  expect((testId("memory-target-subpath") as HTMLInputElement).readOnly).toBe(true)
  expect(reads.includes(HUB_PROJECTS_PATH)).toBe(owner === HUB_MEMORY)
  await click(testId("memory-target-add"))
  await key(all("memory-target-project")[1]!, "Enter")
  expect(document.querySelector('[role="option"][data-known="false"]')?.getAttribute("aria-disabled")).toBe("true")
  await key([...document.querySelectorAll<HTMLElement>('[role="option"]')].find((option) => option.textContent === BILLING_NAME)!, "Enter")
  await click(all("memory-target")[0]!.querySelector<HTMLElement>(`[aria-label="${REMOVE_TARGET}"]`))
  expect(all("memory-target-project").map((trigger) => trigger.textContent)).toEqual([BILLING_NAME])
  await click(testId("memory-settings-save"))
  expect(sent.map(({ method, body }) => [method, body])).toEqual([["PATCH", { targets: [{ project: BILLING }] }]])
})

test("a bulk move reviews the names the target holds already, moves the rest at the catalog's revision, and says what it did", async () => {
  const { sent } = await mountCollection(HUB_MEMORY, "default", {
    write: () => Response.json({ results: [{ collection: "default", name: "habits.md", outcome: "moved" }] }),
  })
  await click(testId("memory-note-select-all"))
  expect(testId("memory-selection-bar")!.textContent).toContain("2 selected")
  await click(testId("memory-bulk-move"))
  await key(testId("memory-move-target"), "Enter")
  await key([...document.querySelectorAll<HTMLElement>('[role="option"]')].find((option) => option.textContent === "work")!, "Enter")
  await click(testId("memory-move-review-open"))
  const review = testId("memory-move-review")!
  expect(review.textContent).toContain(COLLISIONS)
  expect(all("memory-move-collision").map((row) => row.textContent)).toEqual(["deploy.md"])
  expect(testId("memory-move-gain", review)!.textContent).toContain("nas")
  expect(testId("memory-move-lose", review)!.textContent).toContain("gpu")
  await click(testId("memory-move-confirm"))
  expect(sent).toEqual([{
    path: bulkPath(HUB_MEMORY), method: "POST", ifMatch: '"cat-1"', ifNoneMatch: null,
    body: { action: "move", to: "work", items: [{ collection: "default", name: "habits.md", revision: 12 }] },
  }])
  expect(testId("memory-bulk-results")!.textContent).toContain("1 moved")
})

test("a move reviews and goes to the target picked last, never to one whose read answered after another was picked", async () => {
  const { promise: workRead, resolve: answerWork } = Promise.withResolvers<Response>()
  const { sent } = await mountCollection(HUB_MEMORY, "default", {
    read: (path) => {
      if (path === collectionPath(HUB_MEMORY, "work")) return workRead
      if (path === collectionPath(HUB_MEMORY, LOCAL.id)) return Response.json({ ...LOCAL, notes: [] })
      return null
    },
    write: () => Response.json({ results: [{ collection: "default", name: "deploy.md", outcome: "moved" }] }),
  })
  const pick = async (title: string) => {
    await key(testId("memory-move-target"), "Enter")
    await key([...document.querySelectorAll<HTMLElement>('[role="option"]')].find((option) => option.textContent === title)!, "Enter")
  }
  await click(testId("memory-note-select-all"))
  await click(testId("memory-bulk-move"))
  await pick("work")
  await click(testId("memory-move-review-open"))
  await pick(collectionTitle(LOCAL))
  await act(async () => answerWork(Response.json(WORK_DETAIL)))
  await settled()
  expect(testId("memory-move-review")).toBeNull()
  await click(testId("memory-move-review-open"))
  expect(testId("memory-move-collisions")).toBeNull()
  await click(testId("memory-move-confirm"))
  expect(sent.map((request) => (request.body as { to: string }).to)).toEqual([LOCAL.id])
})

test("Manage nodes marks a node without the memory grant ineligible, and saves only what changed", async () => {
  const { sent } = await mount(<HubMemoryPage />, {
    write: () => Response.json({ revision: "cat-2", results: [{ collection: "work", node: GPU, outcome: "added" }] }),
  })
  await click(testId("memory-manage-nodes", document.querySelector('[data-collection="work"]')!))
  const row = (node: string) => document.querySelector<HTMLElement>(`[data-testid="memory-members-row"][data-node="${node}"]`)!
  expect([row(BOX).dataset.eligible, testId("memory-members-detail", row(BOX))!.textContent, row(BOX).querySelector("button")!.disabled]).toEqual(["false", NO_GRANT_DETAIL, true])
  expect(row(NAS).querySelector("button")!.getAttribute("data-state")).toBe("checked")
  await click(document.querySelector<HTMLElement>(`[data-testid="memory-members-row"][data-node="${GPU}"] button`))
  await click(testId("memory-members-review-open"))
  expect(testId("memory-members-adds")!.textContent).toContain("gpu")
  await click(testId("memory-members-save"))
  expect(sent).toEqual([{ path: HUB_MEMORY_ASSIGNMENTS_PATH, method: "POST", ifMatch: '"cat-1"', ifNoneMatch: null, body: { changes: [{ collection: "work", add: [GPU], remove: [] }] } }])
  expect(testId("memory-members-result")!.dataset.outcome).toBe("added")
})

test("Manage nodes on default asks first, since each node added merges its own default notes", async () => {
  await mount(<HubMemoryPage />)
  await click(testId("memory-manage-nodes", document.querySelector('[data-collection="default"]')!))
  expect([document.body.textContent?.includes(SHARE_DEFAULT_DETAIL), testId("memory-members")]).toEqual([true, null])
  await click(testId("memory-share-default-confirm"))
  expect(testId("memory-members")).not.toBeNull()
})

test("a stale note save keeps the edit and offers a reload", async () => {
  const { sent } = await mount(<NoteView owner={HUB_MEMORY} collection="work" name="deploy.md" />, {
    read: (path) => (path === notePath(HUB_MEMORY, "work", "deploy.md") ? Response.json({ ...note("deploy.md", 21), body: "# Deploy" }) : null),
    write: () => Response.json({ error: "changed", kind: "stale_revision", current: 22 }, { status: STALE_STATUS }),
  })
  expect(testId("memory-note-text")!.querySelector("h1")!.textContent).toBe("Deploy")
  await click(testId("memory-note-edit"))
  await type(testId("memory-note-body"), "# Deploy\nnew")
  await click(testId("memory-note-save"))
  expect(sent.map(({ method, ifMatch, body }) => [method, ifMatch, body])).toEqual([["PUT", '"21"', { body: "# Deploy\nnew" }]])
  expect(testId("memory-note-problem")!.textContent).toContain(STALE_NOTE)
  expect(testId("memory-note-reload")).not.toBeNull()
  expect((testId("memory-note-body") as HTMLTextAreaElement).value).toBe("# Deploy\nnew")
})

test("a node's mirrored collection shows its settings read-only, and a node without memory says so", async () => {
  const mirrored = { ...WORK_DETAIL, members: [], mirrored_from: "hub" }
  await mountCollection(GPU, "work", { read: (path) => (path === collectionPath(GPU, "work") ? Response.json(mirrored) : null) })
  expect(testId("memory-mirrored-notice")!.textContent).toBe(SYNCED_DETAIL)
  expect(testId("memory-settings-save")).toBeNull()
  expect((testId("memory-field-description") as HTMLTextAreaElement).readOnly).toBe(true)
  expect(testId("memory-note-select-all")).not.toBeNull()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  await mount(<NodeMemoryPage node={GPU} />, { operations: [] })
  expect(testId("memory-unsupported")!.textContent).toBe(MEMORY_UNSUPPORTED)
})
