import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { CollectionView } from "#web/memory/collection-page"
import { audienceBroadens } from "#web/memory/audience-preflight"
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
  origin_node: null, generation: "33", created_ms: 0, updated_ms: 0, revision: 1, note_count: 0, bytes: 0, members: [], ...extra,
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

const REVIEW_PATH = `${collectionPath(HUB_MEMORY, WORK.id)}/placement-review`
const edits = [{ field: "excludes", before: "Local paths", after: "Local paths and temporary status" }]
const placement = { projects: [{ id: BILLING, label: BILLING_NAME }], project: BILLING, reason: "edited", changes: edits, up_to_date: false, current_reason: "edited", current_changes: edits, review: null }

for (const fresh of [true, false]) test(`pinned job uses current note freshness after completion: ${fresh}`, async () => {
  const job = { id: 8, preview: false, status: "queued", total: 14, reviewed: 0, moved: 0, proposed: 0, skipped: 0, failed: 0 }
  await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => path === REVIEW_PATH ? Response.json(placement) : path.startsWith(`${REVIEW_PATH}?`) ? Response.json({ ...placement, up_to_date: fresh, reason: "new", current_reason: fresh ? "unchanged" : "manual", current_changes: [], review: { ...job, reviewed: job.total, moved: 3, proposed: 2, status: "completed" } }) : null,
    write: () => Response.json({ ...placement, review: job }),
  })
  await click(testId("memory-review-placement"))
  await click(testId("placement-start"))
  expect(testId("placement-progress")?.textContent?.includes("Up to date")).toBe(fresh)
  expect(testId("placement-progress")?.textContent).toContain("3 moved · 2 proposed")
  expect(testId("placement-start") === null).toBe(fresh)
})

test("a stale real review shows its counts and can start fresh with the policy shown to the operator", async () => {
  const legacy = { id: 7, preview: false, status: "stale", total: 14, reviewed: 5, moved: 1, proposed: 2, skipped: 0, failed: 0 }
  const { sent } = await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => path === REVIEW_PATH ? Response.json({ ...placement, review: legacy }) : null,
    write: () => Response.json({ ...placement, review: { id: 8, preview: false, status: "queued", total: 14, reviewed: 0, moved: 0, proposed: 0, skipped: 0, failed: 0 } }),
  })
  await click(testId("memory-review-placement"))
  const dialog = testId("memory-placement")!
  expect(dialog.textContent).toContain("moves notes automatically")
  expect(dialog.textContent).toContain("without per-note approval")
  expect(dialog.textContent).toContain("− Local paths")
  expect(dialog.textContent).toContain("+ Local paths and temporary status")
  expect(dialog.textContent).toContain("5 of 14 reviewed · 1 moved · 2 proposed")
  expect(sent).toHaveLength(0)
  await click(testId("placement-start"))
  expect(sent.map(({ path, ifMatch, body }) => [path, ifMatch, body])).toEqual([[REVIEW_PATH, '"1"', { project: BILLING, policy: "configured-audience-v1" }]])
  expect(testId("placement-progress")!.textContent).toContain("0 of 14 reviewed")
  expect(testId("placement-start")).toBeNull()
})

test("starting while a different preview is running shows that job without starting another", async () => {
  const blocker = { id: 21, preview: true, status: "running", total: 14, reviewed: 5, moved: 0, proposed: 1, skipped: 0, failed: 0 }
  const poll = `${REVIEW_PATH}?project=${encodeURIComponent(BILLING)}&job=${blocker.id}`
  const { sent, reads } = await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => path === REVIEW_PATH ? Response.json(placement) : path === poll ? Response.json({ ...placement, review: blocker }) : null,
    write: () => Response.json({ kind: "placement_busy", error: "Review in progress", review: blocker }, { status: 409 }),
  })
  await click(testId("memory-review-placement"))
  await click(testId("placement-start"))
  expect(reads).toContain(poll)
  expect(testId("placement-progress")?.textContent).toContain("This request has not started")
  expect(testId("placement-progress")?.textContent).toContain("Preview: 5 of 14 reviewed · 0 moved · 1 proposed")
  expect(testId("placement-start")).toBeNull()
  expect(sent).toHaveLength(1)
})

test("an expired review pin returns to the collection without starting another review", async () => {
  const { sent, reads } = await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => path === REVIEW_PATH || path === `${REVIEW_PATH}?project=${BILLING}` ? Response.json(placement) : path.includes("&job=") ? Response.json({ error: "Not found" }, { status: 404 }) : null,
    write: () => Response.json({ ...placement, review: { id: 21, preview: false, status: "queued", total: 14, reviewed: 0, moved: 0, proposed: 0, skipped: 0, failed: 0 } }),
  })
  await click(testId("memory-review-placement"))
  await click(testId("placement-start"))
  expect(reads).toContain(`${REVIEW_PATH}?project=${BILLING}`)
  expect(testId("memory-placement")?.textContent).toContain("The earlier review is no longer available")
  expect(testId("placement-progress")).toBeNull()
  expect(sent).toHaveLength(1)
})

test("saving collection text offers placement without spending a dream", async () => {
  const { sent } = await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => path === REVIEW_PATH ? Response.json(placement) : null,
    write: () => Response.json({ ...WORK, revision: 2 }),
  })
  await type(testId("memory-field-excludes"), "Local paths and temporary status")
  await click(testId("memory-settings-save"))
  const dialog = testId("memory-placement")!
  await click([...dialog.querySelectorAll("button")].find((button) => button.textContent === "Not now") ?? null)
  expect(testId("memory-placement")).toBeNull()
  expect(sent.map(({ method }) => method)).toEqual(["PATCH"])
})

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

test("retrying a refused empty delete reviews the newly nonempty collection at its current revision", async () => {
  let arrived = false
  const { sent } = await mount(<HubMemoryPage />, {
    read: (path) => path === collectionsPath(HUB_MEMORY) ? Response.json({ revision: arrived ? "second" : "first", collections: [{ ...WORK, note_count: arrived ? 1 : 0, revision: arrived ? 2 : 1 }] }) : null,
    write: () => { arrived = true; return Response.json({error: "not empty", kind:"not_empty"}, {status:409}) },
  })
  await click(testId("memory-delete-collection"))
  await click(testId("memory-delete-confirm"))
  expect((testId("memory-delete-confirm") as HTMLButtonElement).disabled).toBe(true)
  expect(testId("memory-delete-notes-too")).not.toBeNull()
  expect(sent).toHaveLength(1)
  await click(testId("memory-delete-notes-too"))
  await click(testId("memory-delete-confirm"))
  expect(sent.map(({ ifMatch }) => ifMatch)).toEqual(['"1"', '"2"'])
})

test("a partial move that shrinks the source resets consent but keeps the warning", async () => {
  const full = { ...WORK, note_count: 2, notes: [note("a.md", 3), note("b.md", 4)] }
  let partial = false
  const { sent } = await mount(<HubMemoryPage />, {
    read: (path) => {
      if (path === collectionsPath(HUB_MEMORY)) return Response.json({ ...CATALOG, collections: [partial ? WORK : full, LOCAL] })
      if (path.endsWith("/placement-review")) return Response.json(placement)
      if (path.startsWith("/api/memory/move-review?")) return Response.json({ source: full, target: { ...LOCAL, notes: [] }, token: "reviewed" })
      if (path === collectionPath(HUB_MEMORY, WORK.id)) return Response.json(full)
      if (path === collectionPath(HUB_MEMORY, LOCAL.id)) return Response.json({ ...LOCAL, notes: [] })
      return null
    },
    write: () => { partial = true; return Response.json({ results: [{ collection: WORK.id, name: "a.md", outcome: "moved" }, { collection: WORK.id, name: "b.md", outcome: "taken" }] }) },
  })
  await click(testId("memory-delete-collection"))
  await click(testId("memory-delete-move-open"))
  const select = testId("memory-delete-destination") as HTMLSelectElement
  await act(async () => { select.value = "0"; select.dispatchEvent(new Event("change", { bubbles: true })) })
  await click(testId("memory-delete-review"))
  await click(testId("memory-delete-confirm"))
  expect(document.querySelector('[role="alert"]')!.textContent).toContain("notes already moved stay there")
  expect(testId("memory-delete-preview")).toBeNull()
  expect((testId("memory-delete-confirm") as HTMLButtonElement).disabled).toBe(true)
  expect(sent.map(({ method }) => method)).toEqual(["POST"])
})

test.each(["success", "collision", "edited", "new before move", "bulk conflict", "bulk failure", "partial reply", "remaining", "final conflict"])("move then delete to a named local collection: %s", async (scenario) => {
  let sourceReads = 0
  const unavailable = `${collectionPath(HUB_MEMORY, DEFAULT.id)}/placement-review`
  const { sent } = await mount(<HubMemoryPage />, {
    read: (path) => {
      if (path === unavailable) return Response.json({ ...placement, projects: [{ id: "other", label: "Other" }] })
      if (path === `/api/memory/move-review?from=work&to=${encodeURIComponent(LOCAL.id)}&project=${BILLING}`) {
        sourceReads++
        return Response.json({ source: WORK_DETAIL, target: { ...LOCAL, notes: scenario === "collision" ? WORK_DETAIL.notes : [] }, token: "reviewed" })
      }
      if (path.endsWith("/placement-review")) return Response.json(placement)
      if (path === collectionPath(HUB_MEMORY, LOCAL.id)) return Response.json({ ...LOCAL, notes: scenario === "collision" ? WORK_DETAIL.notes : [] })
      if (path !== collectionPath(HUB_MEMORY, WORK.id)) return null
      sourceReads++
      if (sourceReads === 2 && scenario === "edited") return Response.json({ ...WORK, notes: [note("deploy.md", 22)] })
      if (sourceReads === 2 && scenario === "new before move") return Response.json({ ...WORK, note_count: 2, notes: [...WORK_DETAIL.notes, note("new.md", 22)] })
      if (sourceReads > 2 && scenario !== "remaining") return Response.json({ ...WORK, note_count: 0, notes: [] })
      return Response.json(WORK_DETAIL)
    },
    write: ({ method }) => {
      if (method === "DELETE") return scenario === "final conflict" ? Response.json({ error: "New note", kind: "not_empty" }, { status: 409 }) : new Response(null, { status: 204 })
      if (scenario === "bulk failure") return Response.json({ error: "offline" }, { status: 503 })
      return Response.json({ results: scenario === "partial reply" ? [] : [{ collection: WORK.id, name: "deploy.md", outcome: scenario === "bulk conflict" ? "taken" : "moved" }] })
    },
  })
  await click(testId("memory-delete-collection", document.querySelector('[data-collection="work"]')!))
  await click(testId("memory-delete-move-open"))
  const select = testId("memory-delete-destination") as HTMLSelectElement
  expect([...select.options].map((option) => option.textContent)).toEqual(["Choose a destination", `Local: ${LOCAL.project} — ${BILLING_NAME}`])
  expect((testId("memory-delete-review") as HTMLButtonElement).disabled).toBe(true)
  await act(async () => { select.value = "0"; select.dispatchEvent(new Event("change", { bubbles: true })) })
  await click(testId("memory-delete-review"))
  expect(sent).toHaveLength(0)
  expect(testId("memory-delete-preview")!.textContent).toContain("nas")
  if (scenario === "collision") {
    expect(testId("memory-delete-preview")!.textContent).toContain("deploy.md")
    expect((testId("memory-delete-confirm") as HTMLButtonElement).disabled).toBe(true)
    await click([...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find((button) => button.textContent === "Cancel") ?? null)
    expect(testId("memory-delete-preview")).toBeNull()
    expect(sent).toHaveLength(0)
    return
  }
  await click(testId("memory-delete-confirm"))
  const writes = sent.map(({ method, ifMatch, path, body }) => [method, ifMatch, path, body])
  if (scenario === "edited" || scenario === "new before move") expect(writes).toEqual([])
  else {
    expect(writes[0]).toEqual(["POST", '"cat-1"', bulkPath(HUB_MEMORY), { action: "move", to: LOCAL.id, review: { project: BILLING, token: "reviewed" }, items: [{ collection: WORK.id, name: "deploy.md", revision: 21 }] }])
    expect(writes.slice(1)).toEqual(scenario === "success" || scenario === "final conflict" ? [["DELETE", '"1"', collectionPath(HUB_MEMORY, WORK.id), null]] : [])
  }
  if (scenario !== "success") expect(document.querySelector('[role="alert"]')!.textContent).toContain("Check the source and destination")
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
  expect(sent).toHaveLength(0)
  expect(testId("memory-audience-impact")!.textContent).toContain(BILLING)
  await click(testId("memory-audience-apply"))
  expect(sent.map(({ method, body }) => [method, body])).toEqual([["PATCH", { targets: [{ project: BILLING }] }]])
})

test("clearing sensitive previews the draft without saving it, then requires explicit apply", async () => {
  const previous = { id: 8, preview: false, status: "completed", total: 14, reviewed: 14, moved: 0, proposed: 2, skipped: 0, failed: 0 }
  const draftJob = { ...previous, id: 9, preview: true, status: "running", reviewed: 1, proposed: 1 }
  const poll = `${REVIEW_PATH}?project=${encodeURIComponent(BILLING)}&job=${draftJob.id}`
  const { sent, reads } = await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => path === REVIEW_PATH ? Response.json({ ...placement, review: previous }) : path === poll ? Response.json({ ...placement, review: draftJob }) : null,
    write: ({ path }) => Response.json(path === REVIEW_PATH ? { ...placement, review: draftJob } : { ...WORK, sensitive: false, revision: 2 }),
  })
  await click(testId("memory-field-sensitive"))
  await click(testId("memory-settings-save"))
  expect(testId("memory-audience-impact")!.textContent).toContain("1 note")
  expect(sent).toHaveLength(0)
  await click(testId("memory-audience-review"))
  expect(testId("memory-placement")?.textContent).toContain("This preview only proposes moves")
  expect(testId("placement-progress")).toBeNull()
  await click(testId("placement-start"))
  expect(reads).toContain(poll)
  expect(testId("placement-progress")?.textContent).toContain("1 proposed")
  expect(sent.map(({ path, body }) => [path, body])).toEqual([[REVIEW_PATH, { project: BILLING, draft: { sensitive: false } }]])
  await click([...testId("memory-placement")!.querySelectorAll("button")].find((b) => b.textContent === "Not now") ?? null)
  expect(sent).toHaveLength(1)
  await click(testId("memory-audience-apply"))
  expect(sent[1]?.method).toBe("PATCH")
})

test("audience checks compare folder components and only gate changes that expand access", () => {
  expect(audienceBroadens(WORK, { everywhere: true })).toBe(true)
  expect(audienceBroadens(WORK, { targets: [{ project: "prj_1" }] })).toBe(true)
  expect(audienceBroadens(WORK, { targets: [{ project: "prj_1", subpath: "api-next" }] })).toBe(true)
  expect(audienceBroadens(WORK, { targets: [{ project: "prj_1", subpath: "api/test" }] })).toBe(false)
  expect(audienceBroadens(WORK, { targets: [] })).toBe(false)
  expect(audienceBroadens(DEFAULT, { everywhere: false, targets: [{ project: BILLING }] })).toBe(false)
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
    read: (path) => path === REVIEW_PATH ? Response.json(placement) : null,
    write: ({ path }) => path === REVIEW_PATH ? Response.json(placement) : Response.json({ revision: "cat-2", results: [{ collection: "work", node: GPU, outcome: "added" }] }),
  })
  await click(testId("memory-manage-nodes", document.querySelector('[data-collection="work"]')!))
  const row = (node: string) => document.querySelector<HTMLElement>(`[data-testid="memory-members-row"][data-node="${node}"]`)!
  expect([row(BOX).dataset.eligible, testId("memory-members-detail", row(BOX))!.textContent, row(BOX).querySelector("button")!.disabled]).toEqual(["false", NO_GRANT_DETAIL, true])
  expect(row(NAS).querySelector("button")!.getAttribute("data-state")).toBe("checked")
  await click(row(NAS).querySelector("button"))
  await click(document.querySelector<HTMLElement>(`[data-testid="memory-members-row"][data-node="${GPU}"] button`))
  await click(testId("memory-members-review-open"))
  expect(testId("memory-members-adds")!.textContent).toContain("gpu")
  expect(testId("memory-audience-impact")!.textContent).toContain("1 note")
  expect(sent).toHaveLength(0)
  await click(testId("memory-members-placement"))
  await click(testId("placement-start"))
  expect(sent.map(({ path, body }) => [path, body])).toEqual([[REVIEW_PATH, { project: BILLING, add_nodes: [GPU], remove_nodes: [NAS] }]])
  await click([...testId("memory-placement")!.querySelectorAll("button")].find((b) => b.textContent === "Not now") ?? null)
  await click(testId("memory-members-save"))
  expect(sent.slice(1)).toEqual([{ path: HUB_MEMORY_ASSIGNMENTS_PATH, method: "POST", ifMatch: '"cat-1"', ifNoneMatch: null, body: { changes: [{ collection: "work", add: [GPU], remove: [NAS] }] } }])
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
