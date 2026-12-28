import { afterEach, expect, jest, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider, useRouterState } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { NodePicker } from "#web/fleet/node-picker"
import { CollectionView } from "#web/memory/collection-page"
import { HubMemoryPage, NodeMemoryPage } from "#web/memory/collections-page"
import { ACTIVITY_VIEW } from "#web/memory/links"
import { NoteView } from "#web/memory/note-page"
import { appRouter } from "#web/router"
import { EMPTY_PAGES } from "@/headless/use-memory-activity"
import { PLACEMENT_POLL_MS } from "@/headless/use-memory-placement"
import { SEARCH_DEBOUNCE_MS } from "@/headless/use-memory-search"
import { HUB_PROJECTS_PATH, HUB_PROJECTS_REVIEW_PATH, type HubProject } from "@/hub-projects/api"
import {
  activityPath,
  HUB_MEMORY_ASSIGNMENTS_PATH,
  HUB_MEMORY,
  bulkPath,
  collectionPath,
  collectionsPath,
  MEMORY_READ_OPERATION,
  notePath,
  searchPath,
  UNATTENDED_POLICY,
  type ActivityQuery,
  type MemoryActivityEntry,
  type MemoryAssignments,
  type MemoryCatalog,
  type MemoryCollection,
  type MemoryCollectionDetail,
  type MemoryNode,
  type MemoryOwner,
  type MemorySearchReply,
  type NoteHit,
  type PlacementStatus,
} from "@/memory/api"
import {
  ACTIVITY_UNSUPPORTED,
  actionsFor,
  approxTokens,
  BULK_OUTCOMES,
  CHOOSE_CHECKOUT,
  collectionTitle,
  COLLISIONS,
  createdReviewing,
  createdUnreviewed,
  deleted,
  deletedCollection,
  destinationText,
  FILTER_NOTES_HINT,
  GENERAL_ELSEWHERE,
  HIDDEN_HERE,
  hubVisibility,
  LOCAL_SECTION,
  memberReason,
  MEMBER_OUTCOMES,
  MEMORY_UNSUPPORTED,
  membersSaved,
  NO_CHECKOUT,
  NO_GRANT_DETAIL,
  noMatches,
  NONE_READ_YET,
  NOTE_COLUMNS,
  outsideConfirmed,
  PLACEMENT_BUSY,
  PLACEMENT_STALE,
  PLACEMENT_STATES,
  PLACEMENT_UP_TO_DATE,
  placementWaiting,
  PROJECT_NAME_UNAVAILABLE,
  REMOVE_TARGET,
  resultCount,
  RESULTS_LIMITED,
  SEARCHING_TEXT,
  SHARE_DEFAULT_DETAIL,
  SHARED_SECTION,
  STALE_COLLECTION,
  STALE_NOTE,
  SYNCED_DETAIL,
  syncsExisting,
  TEXT_MATCHES_LIMITED,
  UNKNOWN_PROJECT,
} from "@/memory/text"
import { NODES_PATH } from "@/nodes/api"
import { SELF_NODE } from "@/lib/node"
import { capabilitiesPath } from "@/settings/api"
import { GENERAL } from "@/spaces/api"
import { createAppStore, StoreContext } from "@/store"
import { testNodeId } from "@/test/ids"
import { ONLY_GENERAL, TEST_SPACES, withSpace } from "@/test/spaces"

const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const BOX = testNodeId("box")
const STALE_STATUS = 412
const INVALID_STATUS = 422
const NOT_FOUND = 404
const TARGET_PROBLEM = "A target is {\"project\": \"prj_…\"} with an optional \"subpath\""
const member = (id: string, label: string, online: boolean, memory_allowed = true): MemoryNode => ({ id, label, online, memory_allowed })
const collection = (id: string, extra: Partial<MemoryCollection> = {}): MemoryCollection => ({
  id, kind: "shared", description: "", belongs: "", excludes: "", sensitive: false, everywhere: false, targets: [], created_by: "operator",
  origin_node: null, generation: "33", created_ms: 0, updated_ms: 0, revision: 1, note_count: 0, tokens: 0, members: [], ...extra,
})
const note = (name: string, revision: number, updated_ms = 1_700_000_000_000) => ({ name, tokens: 1_234, revision, updated_ms, origin: { kind: "learner" as const, run: 1 } })
const DEFAULT = collection("default", { everywhere: true, note_count: 2, members: [member(GPU, "gpu", true)] })
const WORK = collection("work", { description: "Work habits\nmore", sensitive: true, targets: [{ project: "prj_1", subpath: "api/" }], note_count: 1, tokens: 1_234, members: [member(NAS, "nas", false)] })
const LOCAL = collection("local:Y2F1ZHJh", { kind: "local", project: "caudra-0123456789abcdef", note_count: 3 })
const CATALOG: MemoryCatalog = { revision: "cat-1", collections: [DEFAULT, WORK, LOCAL] }
const DEFAULT_DETAIL: MemoryCollectionDetail = { ...DEFAULT, notes: [note("deploy.md", 11, 1), note("habits.md", 12, 2)] }
const WORK_DETAIL: MemoryCollectionDetail = { ...WORK, notes: [note("deploy.md", 21)] }
const ASSIGNMENTS: MemoryAssignments = { revision: "cat-1", assignments: [{ collection: "work", nodes: [NAS] }], nodes: [member(GPU, "gpu", true), member(NAS, "nas", false), member(BOX, "box", true, false)] }
const BILLING = "prj_billing"
const BILLING_NAME = "billing"
const hubProject = (id: string, name: string): HubProject => ({
  id, name, description: "", kind: "git", issued_by: "self", revision: 1, created_ms: 0, aliases: [], evidence: { remotes: [], roots: 0, names: [], packages: [] }, folders: [],
})
const PROJECT_ONE = "caudra"
const PROJECTS = { projects: [hubProject("prj_1", PROJECT_ONE), hubProject(BILLING, BILLING_NAME)], unbound: [] }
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
  write?: (sent: Sent) => Response | Promise<Response> | null
  read?: (path: string) => Response | Promise<Response> | null
  operations?: string[]
  /** The address the router starts at. */
  at?: string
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
const labelled = (label: string) => document.querySelector<HTMLElement>(`[aria-label="${label}"]`)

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

/** Opens the shared Select `trigger` and picks the option reading `label`. */
async function pick(trigger: HTMLElement | null, label: string) {
  await key(trigger, "Enter")
  await key([...document.querySelectorAll<HTMLElement>('[role="option"]')].find((option) => option.textContent === label)!, "Enter")
}

/** Opens the row menu named `label`, which opens on a press. */
async function openMenu(label: string) {
  await act(async () => void labelled(label)!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 })))
  await settled()
}

/** Opens the row menu named `label` and chooses its item `item`. */
async function menu(label: string, item: string) {
  await openMenu(label)
  await click(testId(item))
}

/** Mounts `page` on a store that answers as a hub would, recording every write. */
async function mount(page: ReactNode, { write = () => null, read = () => null, operations = [MEMORY_READ_OPERATION, "memory.write"], at = "/hub/memory" }: Answers = {}) {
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
      if (path === HUB_PROJECTS_PATH || path === `/api/n/${GPU}/manage/memory/projects`) return Response.json(PROJECTS)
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
  const router = appRouter(createMemoryHistory({ initialEntries: [at] }))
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
  return { sent, reads, router, store }
}

const mountCollection = (owner: MemoryOwner, id: string, answers?: Answers) => mount(<CollectionView owner={owner} id={id} />, answers)

const REVIEW_PATH = `${collectionPath(HUB_MEMORY, WORK.id)}/placement-review`
const placement: PlacementStatus = { projects: [{ id: BILLING, label: BILLING_NAME }], project: BILLING, up_to_date: false, review: null }
type Review = NonNullable<PlacementStatus["review"]>
const review = (id: number, status: Review["status"], counts: Partial<Review> = {}): Review => ({ id, status, total: 14, reviewed: 0, moved: 0, proposed: 0, skipped: 0, failed: 0, ...counts })
const started = () => ({ path: REVIEW_PATH, method: "POST", ifMatch: '"1"', ifNoneMatch: null, body: { project: BILLING, policy: UNATTENDED_POLICY } })
const strip = () => testId("placement-progress")?.textContent ?? ""

for (const fresh of [true, false]) test(`a finished review reads up to date only while no rule changed since: ${fresh}`, async () => {
  await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => path === REVIEW_PATH ? Response.json(placement) : path.startsWith(`${REVIEW_PATH}?`) ? Response.json({ ...placement, up_to_date: fresh, review: review(8, "completed", { reviewed: 14, moved: 3, proposed: 2 }) }) : null,
    write: () => Response.json({ ...placement, review: review(8, "queued") }),
  })
  await click(testId("memory-review-placement"))
  expect(strip().includes(PLACEMENT_UP_TO_DATE)).toBe(fresh)
  expect(strip()).toContain("14 of 14 reviewed · 3 moved · 2 proposed")
})

test("the strip shows an older review, and Review note placement starts one unattended in the default checkout", async () => {
  const { sent } = await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => path === REVIEW_PATH ? Response.json({ ...placement, review: review(7, "stale", { reviewed: 5, moved: 1, proposed: 2 }) }) : null,
    write: () => Response.json({ ...placement, review: review(8, "queued") }),
  })
  expect(strip()).toContain("5 of 14 reviewed · 1 moved · 2 proposed")
  expect(sent).toHaveLength(0)
  await click(testId("memory-review-placement"))
  expect(sent).toEqual([started()])
  expect(strip()).toContain("0 of 14 reviewed · 0 moved")
  expect(strip()).not.toContain("proposed")
  expect(strip()).toContain(placementWaiting(BILLING_NAME))
  expect((testId("memory-review-placement") as HTMLButtonElement).disabled).toBe(true)
})

test("starting while another review runs follows that one without starting a second", async () => {
  const blocker = review(21, "running", { reviewed: 5, proposed: 1 })
  const poll = `${REVIEW_PATH}?project=${BILLING}&job=${blocker.id}`
  const { sent, reads } = await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => path === REVIEW_PATH ? Response.json(placement) : path === poll ? Response.json({ ...placement, review: blocker }) : null,
    write: () => Response.json({ kind: "placement_busy", error: "Review in progress", review: blocker }, { status: 409 }),
  })
  await click(testId("memory-review-placement"))
  expect(reads).toContain(poll)
  expect(strip()).toContain(PLACEMENT_BUSY)
  expect(strip()).toContain("5 of 14 reviewed · 0 moved · 1 proposed")
  expect(sent).toHaveLength(1)
})

test("a review that expired falls back to the checkout's current state without starting another", async () => {
  const { sent, reads } = await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => path === REVIEW_PATH || path === `${REVIEW_PATH}?project=${BILLING}` ? Response.json(placement) : path.includes("&job=") ? Response.json({ error: "Not found" }, { status: NOT_FOUND }) : null,
    write: () => Response.json({ ...placement, review: review(21, "queued") }),
  })
  await click(testId("memory-review-placement"))
  await settled()
  expect(reads).toContain(`${REVIEW_PATH}?project=${BILLING}`)
  expect(testId("placement-progress")).toBeNull()
  expect(sent).toHaveLength(1)
})

/** Answers `work` at the revision its last save left it, as the hub does. */
function savedWork(review: PlacementStatus, extra: Partial<MemoryCollection> = {}) {
  let revision = 1
  return {
    read: (path: string) => path === collectionPath(HUB_MEMORY, WORK.id) ? Response.json({ ...WORK_DETAIL, ...extra, revision }) : path.startsWith(REVIEW_PATH) ? Response.json(review) : null,
    write: ({ path }: Sent) => {
      if (path === REVIEW_PATH) return Response.json({ ...review, review: { ...review.review!, status: "queued" as const } })
      revision += 1
      return Response.json({ ...WORK, ...extra, revision })
    },
  }
}

test("saving rules applies them at once, then starts a placement review at the saved revision", async () => {
  const { sent } = await mountCollection(HUB_MEMORY, WORK.id, savedWork({ ...placement, review: review(9, "queued") }))
  expect(testId("memory-field-excludes")).toBeNull()
  await click(testId("memory-rules-edit"))
  await type(testId("memory-field-excludes"), "Local paths and temporary status")
  await click(testId("memory-settings-save"))
  await settled()
  expect(sent.map(({ method, path, ifMatch, body }) => [method, path, ifMatch, body])).toEqual([
    ["PATCH", collectionPath(HUB_MEMORY, WORK.id), '"1"', { excludes: "Local paths and temporary status" }],
    ["POST", REVIEW_PATH, '"2"', { project: BILLING, policy: UNATTENDED_POLICY }],
  ])
  expect(testId("memory-field-excludes")).toBeNull()
  expect(strip()).toContain(placementWaiting(BILLING_NAME))
})

test("with several checkouts and no default, a save asks which one to review and starts there", async () => {
  const web = "prj_web"
  const two = { ...placement, projects: [{ id: BILLING, label: BILLING_NAME }, { id: web, label: "web" }], project: null, review: review(3, "queued") }
  const answers = savedWork(two)
  const { sent } = await mountCollection(HUB_MEMORY, WORK.id, { ...answers, read: (path) => path === REVIEW_PATH || path === `${REVIEW_PATH}?project=${web}` ? Response.json({ ...two, review: null }) : answers.read(path) })
  await click(testId("memory-rules-edit"))
  await type(testId("memory-field-belongs"), "Deploy steps")
  await click(testId("memory-settings-save"))
  await settled()
  expect(sent.map(({ method }) => method)).toEqual(["PATCH"])
  expect(strip()).toContain(CHOOSE_CHECKOUT)
  await pick(testId("placement-checkout"), "web")
  await click(testId("placement-start"))
  expect(sent.slice(1).map(({ path, ifMatch, body }) => [path, ifMatch, body])).toEqual([[REVIEW_PATH, '"2"', { project: web, policy: UNATTENDED_POLICY }]])
})

test("a save while another review runs follows the review that replaced it", async () => {
  let revision = 1
  const replaced = `${REVIEW_PATH}?project=${BILLING}&job=9`
  const { sent, reads } = await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => {
      if (path === collectionPath(HUB_MEMORY, WORK.id)) return Response.json({ ...WORK_DETAIL, revision })
      if (path === REVIEW_PATH) return Response.json({ ...placement, review: review(8, "running", { reviewed: 5 }) })
      return path === replaced ? Response.json({ ...placement, review: review(9, "running", { reviewed: 2 }) }) : null
    },
    write: ({ path }) => (path === REVIEW_PATH ? Response.json({ ...placement, review: review(9, "queued") }) : Response.json({ ...WORK, revision: ++revision })),
  })
  expect(strip()).toContain("5 of 14 reviewed")
  await click(testId("memory-rules-edit"))
  await type(testId("memory-field-belongs"), "Deploy steps")
  await click(testId("memory-settings-save"))
  await settled()
  expect(sent.map(({ method, ifMatch }) => [method, ifMatch])).toEqual([["PATCH", '"1"'], ["POST", '"2"']])
  expect(reads).toContain(replaced)
  expect(strip()).toContain("2 of 14 reviewed")
  expect(strip()).not.toContain(PLACEMENT_BUSY)
})

test("a save while the previous start is on its way starts the newest revision once that start settles", async () => {
  let revision = 1
  let starts = 0
  let release: (response: Response) => void = () => undefined
  const { sent } = await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => path === collectionPath(HUB_MEMORY, WORK.id) ? Response.json({ ...WORK_DETAIL, revision }) : path.startsWith(REVIEW_PATH) ? Response.json({ ...placement, review: review(9, "queued") }) : null,
    write: ({ path }) => {
      if (path !== REVIEW_PATH) return Response.json({ ...WORK, revision: ++revision })
      if (++starts > 1) return Response.json({ ...placement, review: review(10, "queued") })
      return new Promise<Response>((resolve) => { release = resolve })
    },
  })
  for (const rule of ["Deploy steps", "Release steps"]) {
    await click(testId("memory-rules-edit"))
    await type(testId("memory-field-belongs"), rule)
    await click(testId("memory-settings-save"))
    await settled()
  }
  expect(sent.map(({ method, ifMatch }) => [method, ifMatch])).toEqual([["PATCH", '"1"'], ["POST", '"2"'], ["PATCH", '"2"']])
  await act(async () => release(Response.json({ ...placement, review: review(9, "queued") })))
  await settled()
  expect(sent.map(({ method, ifMatch }) => [method, ifMatch])).toEqual([["PATCH", '"1"'], ["POST", '"2"'], ["PATCH", '"2"'], ["POST", '"3"']])
})

test("a start refused for its checkout drops it and offers the checkouts that still see the collection", async () => {
  const left = { ...placement, project: null, projects: [{ id: "prj_web", label: "web" }, { id: "prj_api", label: "api" }] }
  let refused = false
  const { reads } = await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => (path === REVIEW_PATH ? Response.json(refused ? left : placement) : null),
    write: () => {
      refused = true
      return Response.json({ error: "No checkout prj_billing sees work", kind: "invalid", field: "project" }, { status: INVALID_STATUS })
    },
  })
  await click(testId("memory-review-placement"))
  await settled()
  expect(reads.filter((path) => path === REVIEW_PATH)).toHaveLength(3)
  expect(testId("placement-failed")).toBeNull()
  expect(strip()).toContain(CHOOSE_CHECKOUT)
  await key(testId("placement-checkout"), "Enter")
  expect([...document.querySelectorAll('[role="option"]')].map((option) => option.textContent)).toEqual(["web", "api"])
})

for (const refusals of [1, 2]) test(`a start at a stale revision reloads the collection and tries once more at the fresh one: ${refusals} refused`, async () => {
  let revision = 1
  let refused = 0
  const { sent, reads } = await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => (path === collectionPath(HUB_MEMORY, WORK.id) ? Response.json({ ...WORK_DETAIL, revision }) : path === REVIEW_PATH ? Response.json(placement) : null),
    write: () => {
      if (refused++ === refusals) return Response.json({ ...placement, review: review(5, "queued") })
      revision += 1
      return Response.json({ error: "changed", kind: "stale_revision" }, { status: STALE_STATUS })
    },
  })
  const collectionReads = () => reads.filter((path) => path === collectionPath(HUB_MEMORY, WORK.id)).length
  const before = collectionReads()
  await click(testId("memory-review-placement"))
  await settled()
  expect(sent.map(({ ifMatch }) => ifMatch)).toEqual(['"1"', '"2"'])
  expect(collectionReads()).toBeGreaterThanOrEqual(before + 2)
  expect(testId("placement-failed")?.textContent ?? null).toBe(refusals === 1 ? null : PLACEMENT_STALE)
  expect(strip().includes(PLACEMENT_STATES.queued)).toBe(refusals === 1)
})

test("with no checkout that sees the collection, a start says so and posts nothing", async () => {
  const { sent } = await mountCollection(HUB_MEMORY, WORK.id, { read: (path) => (path === REVIEW_PATH ? Response.json({ ...placement, project: null, projects: [] }) : null) })
  await click(testId("memory-review-placement"))
  expect(strip()).toContain(NO_CHECKOUT)
  expect(sent).toHaveLength(0)
})

test("when a followed review finishes, the notes and the activity read again", async () => {
  let polls = 0
  const { reads } = await mountCollection(HUB_MEMORY, WORK.id, {
    read: (path) => {
      if (path.startsWith(`${REVIEW_PATH}?`)) return Response.json({ ...placement, review: review(6, polls++ === 0 ? "running" : "completed", { reviewed: 14 }) })
      return path === REVIEW_PATH ? Response.json(placement) : null
    },
    write: () => Response.json({ ...placement, review: review(6, "queued") }),
  })
  const counts = () => [reads.filter((path) => path === collectionPath(HUB_MEMORY, WORK.id)).length, reads.filter(isActivity).length]
  const flush = async () => { for (let round = 0; round < 5; round++) await act(async () => undefined) }
  jest.useFakeTimers()
  try {
    await act(async () => testId("memory-review-placement")!.click())
    await flush()
    expect(strip()).toContain(PLACEMENT_STATES.running)
    const before = counts()
    await act(async () => void jest.advanceTimersByTime(PLACEMENT_POLL_MS))
    await flush()
    expect(strip()).toContain(PLACEMENT_STATES.completed)
    expect(counts()).toEqual(before.map((count) => count + 1))
  } finally {
    jest.useRealTimers()
  }
})

test("a new collection that no checkout sees says its review did not start", async () => {
  const review = `${collectionPath(HUB_MEMORY, "ops")}/placement-review`
  const { sent } = await mount(<HubMemoryPage />, {
    read: (path) => (path === review ? Response.json({ ...placement, project: null, projects: [] }) : null),
    write: () => Response.json(collection("ops", { revision: 4 })),
  })
  await click(testId("memory-new-collection-open"))
  await type(testId("memory-new-name"), "ops")
  await click(testId("memory-new-save"))
  await settled()
  expect(sent.map(({ path }) => path)).toEqual([collectionsPath(HUB_MEMORY)])
  expect(testId("memory-notice")!.textContent).toBe(createdUnreviewed("ops", NO_CHECKOUT))
})

test("the hub opens the collections and separates project notes from sync controls", async () => {
  const { router } = await mount(<HubMemoryPage />, { at: "/hub/memory?tab=unknown" })
  expect(testId("memory-tab-shared")!.textContent).toBe(`${SHARED_SECTION} · 2`)
  expect(testId("memory-tab-local")!.textContent).toBe(`${LOCAL_SECTION} · 1`)
  const shared = testId("memory-shared")!
  expect([...shared.querySelectorAll<HTMLElement>('[data-testid="memory-collection"]')].map((row) => row.dataset.collection)).toEqual(["default", "work"])
  const work = shared.querySelector<HTMLElement>('[data-collection="work"]')!
  expect(testId("memory-collection-description", work)!.textContent).toBe("Work habits")
  expect(testId("memory-collection-meta", work)!.textContent).toContain(`${PROJECT_ONE} · api/`)
  expect(testId("memory-collection-meta", work)!.textContent).toContain("~1.2k tokens")
  expect(testId("memory-sensitive", work)).not.toBeNull()
  expect(testId("memory-member", work)!.dataset.online).toBe("false")
  await openMenu(actionsFor("default"))
  expect([testId("memory-manage-nodes") !== null, testId("memory-delete-collection")]).toEqual([true, null])
  expect(testId("memory-activity-open")!.getAttribute("href")).toBe(`/hub/memory?view=${ACTIVITY_VIEW}`)
  await key(document.querySelector('[role="menu"]'), "Escape")
  await key(testId("memory-tab-local"), "Enter")
  expect(router.state.location.search.tab).toBe("local")
  expect(testId("memory-new-collection-open")).toBeNull()
  const local = testId("memory-local")!.querySelector<HTMLElement>('[data-kind="local"]')!
  expect([local.dataset.project, testId("memory-collection-link", local)!.textContent, local.querySelector("button")]).toEqual(["caudra", "caudra", null])
})

function MachineLists() {
  const path = useRouterState({ select: (state) => state.location.pathname })
  return path === "/hub/memory" ? <HubMemoryPage /> : <><NodePicker current={GPU} section="memory" /><NodeMemoryPage node={GPU} /></>
}

test("local processes and revoked nodes do not turn the hub label into a picker", async () => {
  const nodes = [{ ...linked(GPU, "terminal"), kind: "local" }, { ...linked(NAS, "nas"), revoked_at: 1 }]
  const { reads } = await mount(<HubMemoryPage />, { read: (path) => path === NODES_PATH ? Response.json(nodes) : null })
  expect(reads.filter((path) => path === NODES_PATH)).toHaveLength(1)
  expect(testId("node-picker")).toBeNull()
  expect(document.querySelector("header")!.textContent).toContain("This hub")
})

test("switching back before a node answers keeps the hub's project notes", async () => {
  const pending = Promise.withResolvers<Response>()
  const { router, reads } = await mount(<MachineLists />, {
    at: "/hub/memory?tab=local",
    read: (path) => path === collectionsPath(GPU) ? pending.promise : null,
  })
  expect(reads).not.toContain(collectionsPath(GPU))
  await pick(testId("node-picker"), "gpu")
  expect(router.state.location.href).toBe(`/nodes/${GPU}/memory?tab=local`)
  expect(reads).toContain(collectionsPath(GPU))
  expect(all("memory-collection")).toHaveLength(0)
  await pick(testId("node-picker"), "This hub")
  await act(async () => pending.resolve(Response.json({ ...CATALOG, collections: [] })))
  await settled()
  expect(router.state.location.href).toBe("/hub/memory?tab=local")
  expect(testId("memory-collection-link")!.textContent).toBe("caudra")
})

test("a late delete cannot take the reader back to the previous machine", async () => {
  const pending = Promise.withResolvers<Response>()
  const name = "deploy.md"
  const { router, sent } = await mount(<NoteView owner={HUB_MEMORY} collection={LOCAL.id} name={name} />, {
    at: `/hub/memory/${encodeURIComponent(LOCAL.id)}/notes/${name}`,
    read: (path) => path === notePath(HUB_MEMORY, LOCAL.id, name) ? Response.json({ ...note(name, 1), body: "Deploy" }) : null,
    write: () => pending.promise,
  })
  await click(testId("memory-note-delete"))
  expect(document.querySelector('[role="alertdialog"]')!.textContent).toContain("This hub")
  await click(testId("memory-note-delete-confirm"))
  expect(sent.map((request) => request.method)).toEqual(["DELETE"])
  await pick(testId("node-picker"), "gpu")
  await act(async () => pending.resolve(new Response(null, { status: 204 })))
  await settled()
  expect(router.state.location.href).toBe(`/nodes/${GPU}/memory?tab=local`)
})

test("a read-only node opens the project notes, counts collections with the same project name and keeps the shared ones on return", async () => {
  const other = { ...LOCAL, id: "local:b3RoZXI", project: "caudra-fedcba9876543210" }
  const { router } = await mount(<MachineLists />, {
    at: `/nodes/${GPU}/memory`, operations: [MEMORY_READ_OPERATION],
    read: (path) => path === collectionsPath(GPU) ? Response.json({ ...CATALOG, collections: [WORK, LOCAL, other] }) : null,
  })
  expect(testId("memory-read-only")).not.toBeNull()
  expect(testId("memory-tab-local")!.textContent).toBe(`${LOCAL_SECTION} · 2`)
  expect(new Set(all("memory-collection-link").map((row) => row.textContent)).size).toBe(2)
  await key(testId("memory-tab-shared"), "Enter")
  expect(testId("memory-collection-link")!.textContent).toBe(WORK.id)
  expect(testId("memory-manage-nodes")).toBeNull()
  await pick(testId("node-picker"), "This hub")
  expect(router.state.location.href).toBe("/hub/memory?tab=shared")
})

test("a press anywhere on a collection's card outside its controls opens it, and its link stays the keyboard stop", async () => {
  const { router } = await mount(<HubMemoryPage />)
  const work = () => testId("memory-shared")!.querySelector<HTMLElement>('[data-collection="work"]')!
  const link = testId("memory-collection-link", work())!
  expect(link.getAttribute("href")).toBe("/hub/memory/work")
  act(() => link.focus())
  expect(document.activeElement).toBe(link)
  await openMenu(actionsFor("work"))
  await click(testId("memory-manage-nodes"))
  expect(router.state.location.pathname).toBe("/hub/memory")
  await click(testId("memory-collection-meta", work()))
  expect(router.state.location.pathname).toBe("/hub/memory/work")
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

test("a new collection starts its placement review without a dialog and says so", async () => {
  const review = `${collectionPath(HUB_MEMORY, "ops")}/placement-review`
  const { sent } = await mount(<HubMemoryPage />, {
    read: (path) => path === review ? Response.json(placement) : null,
    write: ({ path }) => Response.json(path === review ? { ...placement, review: { id: 1, status: "queued", total: 0, reviewed: 0, moved: 0, proposed: 0, skipped: 0, failed: 0 } } : collection("ops", { revision: 4 })),
  })
  await click(testId("memory-new-collection-open"))
  await type(testId("memory-new-name"), "ops")
  await click(testId("memory-new-save"))
  await settled()
  expect(sent.map(({ path, ifMatch, body }) => [path, ifMatch, path === review ? body : null])).toEqual([
    [collectionsPath(HUB_MEMORY), null, null],
    [review, '"4"', { project: BILLING, policy: UNATTENDED_POLICY }],
  ])
  expect(testId("memory-new-collection")).toBeNull()
  expect(testId("memory-notice")!.textContent).toBe(createdReviewing("ops"))
})

const openDelete = (id: string) => menu(actionsFor(id), "memory-delete-collection")

test("deleting a collection with notes waits until its notes are chosen to go too", async () => {
  const { sent } = await mount(<HubMemoryPage />, { write: () => new Response(null, { status: 204 }) })
  await openDelete("work")
  expect((testId("memory-delete-confirm") as HTMLButtonElement).disabled).toBe(true)
  await click(testId("memory-delete-notes-too"))
  await click(testId("memory-delete-confirm"))
  expect(sent.map(({ path, method, ifMatch }) => [method, path, ifMatch])).toEqual([["DELETE", `${collectionPath(HUB_MEMORY, "work")}?with_notes=true`, '"1"']])
})

test("retrying a refused empty delete asks about the newly arrived notes at the current revision", async () => {
  let arrived = false
  const { sent } = await mount(<HubMemoryPage />, {
    read: (path) => path === collectionsPath(HUB_MEMORY) ? Response.json({ revision: arrived ? "second" : "first", collections: [{ ...WORK, note_count: arrived ? 1 : 0, revision: arrived ? 2 : 1 }] }) : null,
    write: () => { arrived = true; return Response.json({ error: "not empty", kind: "not_empty" }, { status: 409 }) },
  })
  await openDelete("work")
  await click(testId("memory-delete-confirm"))
  expect((testId("memory-delete-confirm") as HTMLButtonElement).disabled).toBe(true)
  expect(testId("memory-delete-notes-too")).not.toBeNull()
  expect(sent).toHaveLength(1)
  await click(testId("memory-delete-notes-too"))
  await click(testId("memory-delete-confirm"))
  expect(sent.map(({ ifMatch }) => ifMatch)).toEqual(['"1"', '"2"'])
})

const LOCAL_DESTINATION = destinationText(collectionTitle(LOCAL), BILLING_NAME)

test("a partial move that shrinks the source drops the choice but keeps the warning", async () => {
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
  await openDelete("work")
  await pick(testId("memory-delete-destination"), LOCAL_DESTINATION)
  await click(testId("memory-delete-confirm"))
  expect(document.querySelector('[role="alert"]')!.textContent).toContain("Notes already moved stay there")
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
  await openDelete("work")
  expect((testId("memory-delete-confirm") as HTMLButtonElement).disabled).toBe(true)
  await key(testId("memory-delete-destination"), "Enter")
  expect([...document.querySelectorAll<HTMLElement>('[role="option"]')].map((option) => option.textContent)).toEqual([LOCAL_DESTINATION])
  await key(document.querySelector<HTMLElement>('[role="option"]'), "Enter")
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
  await click(testId("memory-rules-edit"))
  await type(testId("memory-field-belongs"), "Deploy steps")
  await click(testId("memory-settings-save"))
  expect(sent.map(({ method, ifMatch, body }) => [method, ifMatch, body])).toEqual([["PATCH", '"1"', { belongs: "Deploy steps" }]])
  expect(testId("memory-settings-problem")!.textContent).toContain(STALE_COLLECTION)
  const before = reads.filter((path) => path === collectionPath(HUB_MEMORY, "work")).length
  await click(testId("memory-settings-reload"))
  expect(reads.filter((path) => path === collectionPath(HUB_MEMORY, "work")).length).toBe(before + 1)
})

test.each([HUB_MEMORY, GPU])("a target picks from the saving registry on %p, a missing project can go, and the save says who newly sees the notes", async (owner) => {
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
  await click(testId("memory-rules-edit"))
  expect(testId("memory-target-project")!.textContent).toBe(UNKNOWN_PROJECT)
  expect((testId("memory-target-subpath") as HTMLInputElement).readOnly).toBe(true)
  expect(reads.includes(HUB_PROJECTS_PATH)).toBe(owner === HUB_MEMORY)
  await click(testId("memory-target-add"))
  await key(all("memory-target-project")[1]!, "Enter")
  expect(document.querySelector('[role="option"][data-known="false"]')?.getAttribute("aria-disabled")).toBe("true")
  await key([...document.querySelectorAll<HTMLElement>('[role="option"]')].find((option) => option.textContent === BILLING_NAME)!, "Enter")
  await click(all("memory-target")[0]!.querySelector<HTMLElement>(`[aria-label="${REMOVE_TARGET}"]`))
  expect(all("memory-target-project").map((trigger) => trigger.textContent)).toEqual([BILLING_NAME])
  expect(testId("memory-save-impact")!.textContent).toContain(BILLING_NAME)
  expect(testId("memory-save-impact")!.textContent).not.toContain(BILLING)
  await click(testId("memory-settings-save"))
  expect(sent.map(({ method, body }) => [method, body])).toEqual([["PATCH", { targets: [{ project: BILLING }] }]])
})

test("clearing sensitive says the notes show outside bound folders, and Save applies it without a preview", async () => {
  const { sent } = await mountCollection(HUB_MEMORY, WORK.id, savedWork({ ...placement, review: review(9, "queued") }))
  await click(testId("memory-rules-edit"))
  await click(testId("memory-field-sensitive"))
  expect(testId("memory-save-impact")!.textContent).toContain(outsideConfirmed(1, WORK.id))
  await click(testId("memory-settings-save"))
  expect(sent[0]).toMatchObject({ method: "PATCH", body: { sensitive: false } })
})

test("a mirrored or read-only collection shows its rules without Edit", async () => {
  const mirrored = { ...WORK_DETAIL, members: [], mirrored_from: "hub" }
  await mountCollection(GPU, "work", { read: (path) => (path === collectionPath(GPU, "work") ? Response.json(mirrored) : null) })
  expect(testId("memory-mirrored-notice")!.textContent).toBe(SYNCED_DETAIL)
  expect([testId("memory-rules-edit"), testId("memory-settings-save")]).toEqual([null, null])
  expect(testId("memory-rule-description")!.textContent).toBe(WORK.description)
  expect(testId("memory-note-select-all")).not.toBeNull()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  await mount(<NodeMemoryPage node={GPU} />, { operations: [] })
  expect(testId("memory-unsupported")!.textContent).toBe(MEMORY_UNSUPPORTED)
})

test("notes list newest first by default, and by name on request", async () => {
  await mountCollection(HUB_MEMORY, "default")
  const names = () => all("memory-note").map((row) => row.dataset.name)
  expect(names()).toEqual(["habits.md", "deploy.md"])
  await pick(testId("memory-note-sort"), "Name")
  expect(names()).toEqual(["deploy.md", "habits.md"])
})

test("a bulk move shows the names the target holds already as soon as it is picked, moves the rest at the catalog's revision, and says what it did", async () => {
  const { sent } = await mountCollection(HUB_MEMORY, "default", {
    write: () => Response.json({ results: [{ collection: "default", name: "habits.md", outcome: "moved" }] }),
  })
  await click(testId("memory-note-select-all"))
  expect(testId("memory-selection-bar")!.textContent).toContain("2 selected")
  await click(testId("memory-bulk-move"))
  expect((testId("memory-move-confirm") as HTMLButtonElement).disabled).toBe(true)
  await pick(testId("memory-move-target"), "work")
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

test("a move goes to the target picked last, never to one whose read answered after another was picked", async () => {
  const { promise: workRead, resolve: answerWork } = Promise.withResolvers<Response>()
  const { sent } = await mountCollection(HUB_MEMORY, "default", {
    read: (path) => {
      if (path === collectionPath(HUB_MEMORY, "work")) return workRead
      if (path === collectionPath(HUB_MEMORY, LOCAL.id)) return Response.json({ ...LOCAL, notes: [] })
      return null
    },
    write: () => Response.json({ results: [{ collection: "default", name: "deploy.md", outcome: "moved" }] }),
  })
  await click(testId("memory-note-select-all"))
  await click(testId("memory-bulk-move"))
  await pick(testId("memory-move-target"), "work")
  await pick(testId("memory-move-target"), collectionTitle(LOCAL))
  await act(async () => answerWork(Response.json(WORK_DETAIL)))
  await settled()
  expect(testId("memory-move-collisions")).toBeNull()
  await click(testId("memory-move-confirm"))
  expect(sent.map((request) => (request.body as { to: string }).to)).toEqual([LOCAL.id])
})

test("a row's menu moves that note alone", async () => {
  const { sent } = await mountCollection(HUB_MEMORY, "default", {
    read: (path) => (path === collectionPath(HUB_MEMORY, LOCAL.id) ? Response.json({ ...LOCAL, notes: [] }) : null),
    write: () => Response.json({ results: [{ collection: "default", name: "deploy.md", outcome: "moved" }] }),
  })
  await menu(actionsFor("deploy.md"), "memory-note-row-move")
  await pick(testId("memory-move-target"), collectionTitle(LOCAL))
  await click(testId("memory-move-confirm"))
  expect(sent.map(({ body }) => body)).toEqual([{ action: "move", to: LOCAL.id, items: [{ collection: "default", name: "deploy.md", revision: 11 }] }])
})

test("Move to… on a note's page moves it and opens it in its new collection", async () => {
  const { sent, router } = await mount(<NoteView owner={HUB_MEMORY} collection="default" name="deploy.md" />, {
    read: (path) => {
      if (path === notePath(HUB_MEMORY, "default", "deploy.md")) return Response.json({ ...note("deploy.md", 11), body: "# Deploy" })
      if (path === collectionPath(HUB_MEMORY, LOCAL.id)) return Response.json({ ...LOCAL, notes: [] })
      return null
    },
    write: () => Response.json({ results: [{ collection: "default", name: "deploy.md", outcome: "moved" }] }),
  })
  await click(testId("memory-note-move"))
  await pick(testId("memory-move-target"), collectionTitle(LOCAL))
  await click(testId("memory-move-confirm"))
  expect(sent.map(({ path, ifMatch }) => [path, ifMatch])).toEqual([[bulkPath(HUB_MEMORY), '"cat-1"']])
  expect(router.state.location.pathname).toBe(`/hub/memory/${encodeURIComponent(LOCAL.id)}/notes/deploy.md`)
})

test("a move that finds the note changed reads it again, and the next move sends the fresh revision", async () => {
  let noteReads = 0
  let fresh: (response: Response) => void = () => undefined
  const { sent } = await mount(<NoteView owner={HUB_MEMORY} collection="default" name="deploy.md" />, {
    read: (path) => {
      if (path === notePath(HUB_MEMORY, "default", "deploy.md")) return ++noteReads === 1 ? Response.json({ ...note("deploy.md", 11), body: "# Deploy" }) : new Promise<Response>((resolve) => { fresh = resolve })
      if (path === collectionPath(HUB_MEMORY, LOCAL.id)) return Response.json({ ...LOCAL, notes: [] })
      return null
    },
    write: () => Response.json({ results: [{ collection: "default", name: "deploy.md", outcome: "stale" }] }),
  })
  const moveButton = () => testId("memory-note-move") as HTMLButtonElement
  const moveToLocal = async () => {
    await click(moveButton())
    await pick(testId("memory-move-target"), collectionTitle(LOCAL))
    await click(testId("memory-move-confirm"))
  }
  await moveToLocal()
  expect(testId("memory-note-move-failed")!.textContent).toBe(BULK_OUTCOMES.stale)
  expect(moveButton().disabled).toBe(true)
  await act(async () => fresh(Response.json({ ...note("deploy.md", 12), body: "# Deploy" })))
  await settled()
  expect(moveButton().disabled).toBe(false)
  await moveToLocal()
  expect(sent.map(({ body }) => (body as { items: { revision: number }[] }).items.map(({ revision }) => revision))).toEqual([[11], [12]])
})

test("Manage nodes saves in one step, says what the save adds and syncs, and closes once the hub took it all", async () => {
  const { sent } = await mount(<HubMemoryPage />, {
    write: () => Response.json({ revision: "cat-2", results: [{ collection: "work", node: GPU, outcome: "added" }, { collection: "work", node: NAS, outcome: "removed" }] }),
  })
  await menu(actionsFor("work"), "memory-manage-nodes")
  const row = (node: string) => document.querySelector<HTMLElement>(`[data-testid="memory-members-row"][data-node="${node}"]`)!
  expect([row(BOX).dataset.eligible, testId("memory-members-detail", row(BOX))!.textContent, row(BOX).querySelector("button")!.disabled]).toEqual(["false", NO_GRANT_DETAIL, true])
  expect(row(NAS).querySelector("button")!.getAttribute("data-state")).toBe("checked")
  await click(row(NAS).querySelector("button"))
  await click(row(GPU).querySelector("button"))
  expect(testId("memory-members-adds")!.textContent).toContain("gpu")
  expect(testId("memory-members-removes")!.textContent).toContain("nas")
  expect(testId("memory-members-impact")!.textContent).toBe(syncsExisting(1, ["gpu"]))
  expect(sent).toHaveLength(0)
  await click(testId("memory-members-save"))
  expect(sent).toEqual([{ path: HUB_MEMORY_ASSIGNMENTS_PATH, method: "POST", ifMatch: '"cat-1"', ifNoneMatch: null, body: { changes: [{ collection: "work", add: [GPU], remove: [NAS] }] } }])
  expect(testId("memory-members")).toBeNull()
  expect(testId("memory-notice")!.textContent).toBe(membersSaved("work"))
})

test("Manage nodes lists each node the hub refused, and warns inline on default", async () => {
  await mount(<HubMemoryPage />, {
    write: () => Response.json({ revision: "cat-2", results: [{ collection: "default", node: GPU, outcome: "refused", reason: "no_memory_grant" }] }),
  })
  await menu(actionsFor("default"), "memory-manage-nodes")
  expect(testId("memory-share-default")!.textContent).toBe(SHARE_DEFAULT_DETAIL)
  await click(document.querySelector<HTMLElement>(`[data-testid="memory-members-row"][data-node="${NAS}"] button`))
  await click(testId("memory-members-save"))
  expect(testId("memory-members-result")!.dataset.outcome).toBe("refused")
})

test.each([
  ["once there is a space besides General", TEST_SPACES, GENERAL_ELSEWHERE],
  ["but not while a paused General is the only one", { ...withSpace(ONLY_GENERAL, GENERAL, { paused: true }), used: true }, null],
])("Manage nodes says where a node without the spaces of this hub keeps the collection, %s", async (_, spaces, said) => {
  const { store } = await mount(<HubMemoryPage />)
  act(() => store.setState({ spaces }))
  await menu(actionsFor("work"), "memory-manage-nodes")
  expect(testId("memory-members-spaces")?.textContent ?? null).toBe(said)
})

test.each(["added", "removed", "refused"] as const)("This hub reviews a self-only memory change and shows its %s result", async (outcome) => {
  const held = outcome === "removed"
  const reason = outcome === "refused" ? "mirrored" : undefined
  const { sent } = await mount(<HubMemoryPage />, {
    read: (path) => path === HUB_MEMORY_ASSIGNMENTS_PATH ? Response.json({ ...ASSIGNMENTS, nodes: [], assignments: [{ collection: WORK.id, nodes: held ? [SELF_NODE] : [] }] })
      : path === collectionsPath(HUB_MEMORY) ? Response.json({ ...CATALOG, collections: [{ ...WORK, used_here: held }] }) : null,
    write: () => Response.json({ revision: "cat-2", results: [{ collection: WORK.id, node: SELF_NODE, outcome, reason }] }),
  })
  expect(testId("memory-collection")!.textContent!.includes(HIDDEN_HERE)).toBe(!held)
  await menu(actionsFor(WORK.id), "memory-manage-nodes")
  expect(testId("memory-members-hub")!.getAttribute("aria-checked")).toBe(String(held))
  await click(testId("memory-members-hub"))
  expect(testId("memory-members-plan")!.textContent).toBe(hubVisibility(WORK.id, !held))
  expect(testId("memory-members-impact")).toBeNull()
  await click(testId("memory-members-save"))
  expect(sent).toEqual([{ path: HUB_MEMORY_ASSIGNMENTS_PATH, method: "POST", ifMatch: '"cat-1"', ifNoneMatch: null, body: { changes: [{ collection: WORK.id, add: held ? [] : [SELF_NODE], remove: held ? [SELF_NODE] : [] }] } }])
  const result = testId("memory-members-result")!
  expect(result.dataset.node).toBe(SELF_NODE)
  expect(result.textContent).toContain("This hub")
  expect(result.textContent).toContain(MEMBER_OUTCOMES[outcome])
  if (reason) expect(result.textContent).toContain(memberReason(reason)!)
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

const entry = (at_ms: number, name: string, action: MemoryActivityEntry["action"], extra: Partial<MemoryActivityEntry> = {}): MemoryActivityEntry => ({ at_ms, collection: "work", name, action, origin: { kind: "learner" }, present: false, ...extra })
const ACTIVITY_LIMIT = 50
const activityAt = (owner: MemoryOwner, query: Partial<ActivityQuery> = {}) => activityPath(owner, { collection: null, action: null, by: null, before: null, limit: ACTIVITY_LIMIT, ...query })
const mountActivity = (answers: Answers) => mount(<HubMemoryPage />, { ...answers, at: `/hub/memory?view=${ACTIVITY_VIEW}` })
const activityRows = () => all("memory-activity-entry")
const isActivity = (path: string) => path.includes("/activity?")

test("the activity view names who changed each note, links the notes the server says are there, and pages with the cursor", async () => {
  const first = activityAt(HUB_MEMORY)
  const second = activityAt(HUB_MEMORY, { before: "c1" })
  await mountActivity({
    read: (path) => {
      if (path === first) return Response.json({
        entries: [
          entry(3, "deploy.md", "moved", { from: "default", to: "work", origin: { kind: "dream", run: 4 }, placement: true, present: true }),
          entry(2, "gone.md", "deleted", { origin: { kind: "external" } }),
          entry(1, "gone.md", "created", { origin: { kind: "dream", run: 2 }, model: "gpt-5" }),
        ],
        next: "c1",
      })
      if (path === second) return Response.json({ entries: [entry(0, "deploy.md", "created", { collection: "default" })], next: null })
      return null
    },
  })
  expect(activityRows().map((row) => testId("memory-activity-who", row)!.textContent!.split(" · ").slice(1).join(" · "))).toEqual(["Placement review", "You", "Dream run 2 · gpt-5"])
  expect(activityRows().map((row) => testId("memory-activity-note", row) !== null)).toEqual([true, false, false])
  expect(activityRows()[0]!.textContent).toContain("Moved deploy.md from default to work")
  await click(testId("memory-activity-more"))
  expect(activityRows().map((row) => [row.dataset.name, row.dataset.action, testId("memory-activity-note", row) !== null])).toEqual([
    ["deploy.md", "moved", true], ["gone.md", "deleted", false], ["gone.md", "created", false], ["deploy.md", "created", false],
  ])
  expect(testId("memory-activity-more")).toBeNull()
})

test("a collection gone from the catalog shows as deleted text, and a note links only when the server says it is there", async () => {
  await mountActivity({
    read: (path) => (isActivity(path) ? Response.json({ entries: [entry(3, "kept.md", "moved", { from: "retired", to: "work", present: true }), entry(2, "old.md", "edited", { collection: "retired" }), entry(1, "edited.md", "edited")], next: null }) : null),
  })
  expect(activityRows()[0]!.textContent).toContain(`from ${deletedCollection("retired")} to work`)
  expect(activityRows().map((row) => [testId("memory-activity-note", row) !== null, testId("memory-activity-deleted", row)?.textContent ?? null])).toEqual([
    [true, deletedCollection("retired")], [false, deletedCollection("retired")], [false, null],
  ])
})

test("the filters ask the server for one action and writer, and entries group under each day's date", async () => {
  const day = new Intl.DateTimeFormat(undefined, { dateStyle: "full" })
  const today = new Date(2026, 11, 10, 9, 30).getTime()
  const yesterday = new Date(2026, 11, 9, 18).getTime()
  const { reads } = await mountActivity({
    read: (path) => (isActivity(path) ? Response.json({ entries: [entry(today, "a.md", "edited"), entry(today - 1, "b.md", "edited"), entry(yesterday, "c.md", "created")], next: null }) : null),
  })
  expect(all("memory-activity-day").map((group) => [group.querySelector("h3")!.textContent, group.querySelectorAll("li").length])).toEqual([[day.format(today), 2], [day.format(yesterday), 1]])
  await pick(testId("memory-activity-action"), "Moved")
  await pick(testId("memory-activity-by"), "Placement review")
  expect(reads.filter(isActivity).slice(-1)).toEqual([activityAt(HUB_MEMORY, { action: "moved", by: "placement" })])
})

test("a backdated entry keeps the order read, splitting its day into runs that each render once", async () => {
  const day = new Intl.DateTimeFormat(undefined, { dateStyle: "full" })
  const today = new Date(2026, 11, 10, 9, 30).getTime()
  const yesterday = new Date(2026, 11, 9, 18).getTime()
  const errors = spyOn(console, "error")
  try {
    await mountActivity({
      read: (path) => (isActivity(path) ? Response.json({ entries: [entry(today, "a.md", "edited"), entry(yesterday, "synced.md", "created", { origin: { kind: "synced" } }), entry(today - 1, "b.md", "edited")], next: null }) : null),
    })
    expect(all("memory-activity-day").map((group) => [group.querySelector("h3")!.textContent, [...group.querySelectorAll("li")].map((row) => row.dataset.name)])).toEqual([
      [day.format(today), ["a.md"]], [day.format(yesterday), ["synced.md"]], [day.format(today), ["b.md"]],
    ])
    expect(errors.mock.calls.filter((call) => call.some((argument) => String(argument).includes("same key")))).toEqual([])
  } finally {
    errors.mockRestore()
  }
})

test.each([
  ["a page with entries after an empty one", [0, 1], 2, false],
  ["only empty pages", [0, 0, 0, 0], EMPTY_PAGES, true],
] as const)("an empty page with a cursor reads on: %s", async (_, sizes, pagesRead, showMore) => {
  let scanned = 0
  await mountActivity({
    read: (path) => {
      if (!isActivity(path)) return null
      const size = sizes[scanned++]!
      return Response.json({ entries: Array.from({ length: size }, (_, index) => entry(index, `n${index}.md`, "edited")), next: scanned < sizes.length ? `c${scanned}` : null })
    },
  })
  expect(scanned).toBe(pagesRead)
  expect(testId("memory-activity-more") !== null).toBe(showMore)
  expect(document.body.textContent!.includes(NONE_READ_YET)).toBe(showMore)
})

test("a filter change drops the first page and Show more still on their way for the filter before", async () => {
  const pending = new Map<string, (reply: Response) => void>()
  const answer = (path: string, entries: MemoryActivityEntry[], next: string | null) => act(async () => pending.get(path)!(Response.json({ entries, next })))
  await mountActivity({ read: (path) => (isActivity(path) ? new Promise<Response>((resolve) => pending.set(path, resolve)) : null) })
  const names = () => activityRows().map((row) => row.dataset.name)
  await pick(testId("memory-activity-action"), "Moved")
  await answer(activityAt(HUB_MEMORY, { action: "moved" }), [entry(2, "moved.md", "moved", { from: "default" })], "m1")
  await answer(activityAt(HUB_MEMORY), [entry(1, "stale.md", "edited")], null)
  await settled()
  expect(names()).toEqual(["moved.md"])
  await click(testId("memory-activity-more"))
  await pick(testId("memory-activity-action"), "All")
  await answer(activityAt(HUB_MEMORY), [entry(5, "fresh.md", "edited")], null)
  await answer(activityAt(HUB_MEMORY, { action: "moved", before: "m1" }), [entry(0, "late.md", "moved")], null)
  await settled()
  expect(names()).toEqual(["fresh.md"])
})

test.each([
  ["a node without the route", GPU, {}, true],
  ["a node's refusal with a kind", GPU, { kind: "no_collection" }, false],
  ["the hub", HUB_MEMORY, {}, false],
] as const)("a 404 reads as too old only for %s", async (_, owner, kind, unsupported) => {
  const refused = (path: string) => (isActivity(path) ? Response.json({ error: "Not found", ...kind }, { status: NOT_FOUND }) : null)
  if (owner === HUB_MEMORY) await mountActivity({ read: refused })
  else await mount(<NodeMemoryPage node={owner} />, { read: refused })
  expect(testId("memory-activity-unsupported")?.textContent ?? null).toBe(unsupported ? ACTIVITY_UNSUPPORTED : null)
  expect(testId("memory-activity-failed") !== null).toBe(!unsupported)
  if (owner === GPU) expect(all("memory-collection").map((row) => row.dataset.collection)).toEqual([LOCAL.id])
})

function Pages() {
  const path = useRouterState({ select: (state) => state.location.pathname })
  return path === "/hub/memory" ? <HubMemoryPage /> : <CollectionView owner={HUB_MEMORY} id={WORK.id} />
}

test("deleting from a collection's page says so on the list it returns to", async () => {
  const { sent } = await mount(<Pages />, { at: `/hub/memory/${WORK.id}`, write: () => new Response(null, { status: 204 }) })
  await menu(actionsFor(WORK.id), "memory-delete-collection")
  await click(testId("memory-delete-notes-too"))
  await click(testId("memory-delete-confirm"))
  await settled()
  expect(sent.map(({ method }) => method)).toEqual(["DELETE"])
  expect(testId("memory-notice")!.textContent).toBe(deleted(WORK.id))
})

const isSearch = (path: string) => path.includes("/search?")
const flush = async () => { for (let round = 0; round < 5; round++) await act(async () => undefined) }
/** Lets the search's pause after typing run out, with fake timers on. */
const pause = async () => {
  await act(async () => void jest.advanceTimersByTime(SEARCH_DEBOUNCE_MS))
  await flush()
}
/** Types `text` into `field` and lets the pause run out, timers faked only for that. */
async function searchFor(field: HTMLElement | null, text: string) {
  jest.useFakeTimers()
  try {
    await type(field, text)
    await pause()
  } finally {
    jest.useRealTimers()
  }
  await settled()
}
const noteHit = (name: string, match: NoteHit["match"], collection = WORK.id): NoteHit => ({ collection, name, heading: "Deploys", tokens: 40, updated_ms: 0, match })
const searchReply = (notes: NoteHit[], extra: Partial<MemorySearchReply> = {}): MemorySearchReply => ({ collections: [], notes, truncated: false, ...extra })
const results = () => all("memory-search-result")
const marks = (within: ParentNode) => [...within.querySelectorAll("mark")].map((mark) => mark.textContent)

test("collection rows name each target's project, mute one the registry lacks, and never show an id", async () => {
  const { promise: projects, resolve: answerProjects } = Promise.withResolvers<Response>()
  await mount(<HubMemoryPage />, { read: (path) => (path === HUB_PROJECTS_PATH ? projects : null) })
  const meta = () => testId("memory-collection-meta", testId("memory-shared")!.querySelector<HTMLElement>('[data-collection="work"]')!)!
  expect(testId("memory-project-loading", meta())).not.toBeNull()
  expect(meta().textContent).not.toContain("prj_")
  await act(async () => answerProjects(Response.json({ projects: [hubProject(BILLING, BILLING_NAME)], unbound: [] })))
  await settled()
  expect(testId("memory-project-unknown", meta())!.textContent).toBe(UNKNOWN_PROJECT)
  expect(meta().innerHTML).not.toContain("prj_")
})

test("a target editor without the project list says names are unavailable, never that the project is gone, and offers no project id field", async () => {
  await mountCollection(HUB_MEMORY, WORK.id, { read: (path) => (path === HUB_PROJECTS_PATH ? Response.json({ error: "offline" }, { status: 503 }) : null) })
  expect(testId("memory-rule-shown")!.textContent).toBe(`${PROJECT_NAME_UNAVAILABLE} · api/`)
  await click(testId("memory-rules-edit"))
  expect(testId("memory-projects-unavailable")).not.toBeNull()
  expect(testId("memory-target-project")!.textContent).toBe(PROJECT_NAME_UNAVAILABLE)
  expect(document.querySelector('input[placeholder^="prj_"]')).toBeNull()
  expect((testId("memory-target-add") as HTMLButtonElement).disabled).toBe(true)
})

test("the notes table shows estimated tokens under its Tokens header, without the unit in each cell", async () => {
  await mountCollection(HUB_MEMORY, "default")
  expect([...testId("memory-notes")!.querySelectorAll("th")].map((cell) => cell.textContent)).toContain(NOTE_COLUMNS.tokens)
  const cells = [...all("memory-note")[0]!.querySelectorAll("td")].map((cell) => cell.textContent)
  expect(cells).toContain(approxTokens(1_234))
  expect(cells.join(" ")).not.toContain("tokens")
})

test("the quick search waits for typing to pause, and shows only the answer to the latest query", async () => {
  const pending = new Map<string, (reply: Response) => void>()
  const { reads } = await mount(<HubMemoryPage />, { read: (path) => (isSearch(path) ? new Promise<Response>((resolve) => pending.set(path, resolve)) : null) })
  const field = testId("memory-search-field")
  jest.useFakeTimers()
  try {
    for (const typed of ["d", "de", "deploy"]) await type(field, typed)
    expect(reads.filter(isSearch)).toEqual([])
    await pause()
    expect(reads.filter(isSearch)).toEqual([searchPath(HUB_MEMORY, { q: "deploy" })])
    await type(field, "habits")
    await pause()
    const answer = (q: string, name: string) => act(async () => pending.get(searchPath(HUB_MEMORY, { q }))!(Response.json(searchReply([noteHit(name, { field: "name", text: name, highlights: [[0, 3]] })]))))
    await answer("habits", "habits.md")
    await answer("deploy", "deploy.md")
    await flush()
    expect(results().map((row) => row.textContent)).toEqual([expect.stringContaining("habits.md")])
  } finally {
    jest.useRealTimers()
  }
})

test("quick search results group collections before notes, mark the hits, name a project's memory without its id, and open with the keyboard", async () => {
  const reply = searchReply([
    noteHit("deploy.md", { field: "body", text: "Tag 🚀 deploy on Tuesday", highlights: [[7, 13]] }),
    noteHit("ops.md", { field: "heading", text: "Deploy runbook", highlights: [[0, 6]] }, LOCAL.id),
  ], { collections: [{ id: "work", kind: "shared", description: "Deploys", note_count: 3, match: { field: "description", text: "How we deploy", highlights: [[7, 13]] } }], truncated: true })
  const { router } = await mount(<HubMemoryPage />, { read: (path) => (isSearch(path) ? Response.json(reply) : null) })
  const field = testId("memory-search-field")!
  await searchFor(field, "deploy")
  expect(results().map((row) => row.dataset.kind)).toEqual(["collection", "note", "note"])
  expect(results().map(marks)).toEqual([["deploy"], ["deploy"], ["Deploy"]])
  expect(testId("memory-search-snippet", results()[1])!.textContent).toBe("Tag 🚀 deploy on Tuesday")
  expect(testId("memory-search-note-collection", results()[2])!.textContent).toBe("caudra")
  expect(results()[1]!.textContent).toContain(SHARED_SECTION)
  expect(results()[2]!.textContent).toContain(LOCAL_SECTION)
  expect(testId("memory-search-limited")!.textContent).toBe(RESULTS_LIMITED)
  expect(testId("memory-search-status")!.textContent).toBe(resultCount(3))
  expect(field.getAttribute("aria-activedescendant")).toBe(results()[0]!.id)
  await key(field, "ArrowDown")
  await key(field, "ArrowDown")
  expect(results().map((row) => row.getAttribute("aria-selected"))).toEqual(["false", "false", "true"])
  await key(field, "ArrowDown")
  expect(field.getAttribute("aria-activedescendant")).toBe(results()[0]!.id)
  await key(field, "ArrowUp")
  await key(field, "Enter")
  expect(router.state.location.pathname).toBe(`/hub/memory/${encodeURIComponent(LOCAL.id)}/notes/ops.md`)
  expect(testId("memory-search-results")).toBeNull()
})

test("Escape closes the quick search results and leaves the field focused, and / focuses it unless a text field has the keyboard", async () => {
  await mount(<HubMemoryPage />, { read: (path) => (isSearch(path) ? Response.json(searchReply([])) : null) })
  const field = testId("memory-search-field") as HTMLInputElement
  const other = document.body.appendChild(document.createElement("input"))
  other.focus()
  await key(other, "/")
  expect(document.activeElement).toBe(other)
  await key(document.body, "/")
  expect(document.activeElement).toBe(field)
  await searchFor(field, "zzz")
  expect(testId("memory-search-empty")!.textContent).toBe(noMatches("zzz"))
  expect(testId("memory-search-status")!.textContent).toBe(noMatches("zzz"))
  expect(document.getElementById(field.getAttribute("aria-controls")!)!.getAttribute("role")).toBe("listbox")
  await key(field, "Escape")
  expect(testId("memory-search-results")).toBeNull()
  expect(field.getAttribute("aria-controls")).toBeNull()
  expect(testId("memory-search-status")!.textContent).toBe("")
  expect(document.activeElement).toBe(field)
  await key(field, "ArrowDown")
  expect(testId("memory-search-results")).not.toBeNull()
})

test("a refused quick search says why in the results", async () => {
  await mount(<HubMemoryPage />, { read: (path) => (isSearch(path) ? Response.json({ error: "Use 1 to 200 characters.", kind: "invalid", field: "q" }, { status: INVALID_STATUS }) : null) })
  await searchFor(testId("memory-search-field"), "x")
  expect(testId("memory-search-failed")!.textContent).toBe("Use 1 to 200 characters.")
})

test("the note filter keeps name matches at once and adds the notes a scoped search finds in their text, which select and act like any row", async () => {
  const scoped = searchPath(HUB_MEMORY, { q: "tuesday", collection: DEFAULT.id, limit: 200 })
  const { reads } = await mountCollection(HUB_MEMORY, DEFAULT.id, {
    read: (path) => (path === scoped ? Response.json(searchReply([noteHit("habits.md", { field: "body", text: "Ship on Tuesday 🚀", highlights: [[8, 15]] }, DEFAULT.id)], { truncated: true })) : null),
  })
  const filter = testId("memory-note-filter")
  jest.useFakeTimers()
  try {
    await type(filter, "tuesday")
    expect(all("memory-note")).toEqual([])
    expect(testId("memory-note-none")!.textContent).toBe(SEARCHING_TEXT)
    await pause()
  } finally {
    jest.useRealTimers()
  }
  await settled()
  expect(reads).toContain(scoped)
  expect(all("memory-note").map((row) => row.dataset.name)).toEqual(["habits.md"])
  const match = testId("memory-note-match")!
  expect([match.dataset.field, marks(match)]).toEqual(["body", ["Tuesday"]])
  expect(testId("memory-note-search-limited")!.textContent).toBe(TEXT_MATCHES_LIMITED)
  await click(testId("memory-note-select-all"))
  expect(testId("memory-selection-bar")!.textContent).toContain("1 selected")
  await type(filter, "deploy")
  expect(all("memory-note").map((row) => row.dataset.name)).toEqual(["habits.md", "deploy.md"])
  expect((testId("memory-note-select", all("memory-note")[0]!) as HTMLButtonElement).getAttribute("aria-checked")).toBe("true")
})

test("rows left from an earlier query dim and open nothing until the answer to the field's text arrives, and Enter while composing opens nothing", async () => {
  const pending = new Map<string, (reply: Response) => void>()
  const { router } = await mount(<HubMemoryPage />, { read: (path) => (isSearch(path) ? new Promise<Response>((resolve) => pending.set(path, resolve)) : null) })
  const field = testId("memory-search-field")!
  const listbox = () => document.querySelector('[role="listbox"]')!
  const answer = (q: string, name: string) => act(async () => pending.get(searchPath(HUB_MEMORY, { q }))!(Response.json(searchReply([noteHit(name, { field: "name", text: name, highlights: [[0, 3]] })]))))
  const enter = (isComposing = false) => act(async () => void field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", isComposing, bubbles: true })))
  jest.useFakeTimers()
  try {
    await type(field, "deploy")
    await pause()
    await answer("deploy", "deploy.md")
    await flush()
    expect(listbox().getAttribute("aria-busy")).toBe("false")
    await type(field, "habits")
    await flush()
    expect(results().map((row) => row.textContent)).toEqual([expect.stringContaining("deploy.md")])
    expect(listbox().getAttribute("aria-busy")).toBe("true")
    await enter()
    await act(async () => results()[0]!.click())
    expect(router.state.location.pathname).toBe("/hub/memory")
    await pause()
    await answer("habits", "habits.md")
    await flush()
  } finally {
    jest.useRealTimers()
  }
  await enter(true)
  await settled()
  expect(router.state.location.pathname).toBe("/hub/memory")
  await enter()
  await settled()
  expect(router.state.location.pathname).toBe(`/hub/memory/${WORK.id}/notes/habits.md`)
})

test("a project's own memory found by its name reads as the title the pages give it, never its directory", async () => {
  const hit = (text: string) => ({ id: LOCAL.id, kind: "local" as const, project: LOCAL.project, description: "", note_count: 3, match: { field: "name" as const, text, highlights: [[0, 3]] satisfies [number, number][] } })
  await mount(<HubMemoryPage />, { read: (path) => (path === searchPath(HUB_MEMORY, { q: "cau" }) ? Response.json({ ...searchReply([]), collections: [hit("caudra")] }) : isSearch(path) ? Response.json({ ...searchReply([]), collections: [hit(LOCAL.project!)] }) : null) })
  const field = testId("memory-search-field")
  await searchFor(field, "cau")
  expect(results()[0]!.textContent).toStartWith("caudra")
  expect(results()[0]!.textContent).toContain(LOCAL_SECTION)
  expect(marks(results()[0]!)).toEqual(["cau"])
  await searchFor(field, "caudra-0")
  expect(results()[0]!.textContent).toStartWith("caudra")
  expect(results()[0]!.textContent).not.toContain("0123456789abcdef")
})

test("a node without the search route hides every search of it after the first 404, and the note filter keeps filtering by name", async () => {
  const missing = (path: string) => (isSearch(path) ? Response.json({ error: "Not found" }, { status: NOT_FOUND }) : null)
  const { reads } = await mountCollection(GPU, DEFAULT.id, { read: (path) => (path === collectionPath(GPU, DEFAULT.id) ? Response.json(DEFAULT_DETAIL) : missing(path)) })
  expect(testId("memory-search")).not.toBeNull()
  const filter = testId("memory-note-filter") as HTMLInputElement
  await searchFor(filter, "tuesday")
  expect(testId("memory-search")).toBeNull()
  expect(testId("memory-note-search-failed")).toBeNull()
  expect(filter.placeholder).toBe(FILTER_NOTES_HINT)
  await searchFor(filter, "deploy")
  expect(all("memory-note").map((row) => row.dataset.name)).toEqual(["deploy.md"])
  expect(reads.filter(isSearch)).toHaveLength(1)
})
