import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { HubLibraryPage } from "#web/library/hub-page"
import { NodeLibraryPage } from "#web/library/node-library-page"
import { appRouter } from "#web/router"
import { HUB_ASSIGNMENTS_PATH, type AssignmentsReply } from "@/hub-credentials/api"
import { HUB_LIBRARY_PATH, hubLibraryEntryPath, LIBRARY_READ_OPERATION, LIBRARY_WRITE_OPERATION, libraryEntryPath, libraryPath, type HubLibraryReply, type LibraryEntry, type LibraryReply } from "@/library/api"
import { COPY_WAIT, deleteHubDetail, firstSkillDetail, HOLDER_LABELS, LIBRARY_READ_ONLY, LIBRARY_UNSUPPORTED, NO_MATCH, sameNameWarning, STALE_ENTRY, THIS_HUB } from "@/library/text"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { NODES_PATH } from "@/nodes/api"
import { capabilitiesPath } from "@/settings/api"
import { createAppStore, StoreContext } from "@/store"
import { testNodeId } from "@/test/ids"

const GPU = testNodeId("gpu")
const NAS = testNodeId("nas")
const STALE_STATUS = 412
const LAZY_TICKS = 200
const INVALID_STATUS = 422
const SKILLS_FOLDER = "/home/me/.config/caudra/skills"
const CLOSE = "Close"
const linked = (id: string, label: string) => ({
  id, label, kind: "remote", online: true, managed: true, no_manage: false, instances: [], sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
})
const own = (name: string, description: string, extra: Partial<LibraryEntry> = {}): LibraryEntry => ({ scope: "user", name, description, revision: `rev-${name}`, files: [], ...extra })
const directory = (exists: boolean) => ({ path: SKILLS_FOLDER, exists, compatibility: false })
const LIBRARY: LibraryReply = {
  skills: {
    own: [own("review", "Reviews a diff"), own("deploy", "Ships the build")],
    hub: [{ scope: "hub", name: "hub:review", id: "lib_review", description: "The team's review", revision: "h1", files: [] }],
    builtin: ["caudra-docs"],
  },
  profiles: { own: [], hub: [], builtin: ["builtin"] },
  commands: { own: [own("commit", "Writes a commit")], hub: [], builtin: [] },
  directories: { skills: directory(true), profiles: directory(true), commands: directory(true) },
}
const HUB: HubLibraryReply = {
  revision: "3",
  entries: [
    { id: "lib_terse", kind: "profile", name: "terse", description: "Short answers", revision: "2", holders: [] },
    { id: "lib_review", kind: "skill", name: "review", description: "The team's review", revision: "5", holders: [{ holder: SELF_NODE, status: "current" }, { holder: GPU, status: "failed", error: "disk full" }] },
    { id: "lib_audit", kind: "skill", name: "audit", revision: "1", holders: [] },
  ],
}
const ASSIGNMENTS: AssignmentsReply = {
  revision: "9",
  hub_library: ["lib_review"],
  nodes: [
    { node: GPU, label: "gpu", managed: true, credentials: [], endpoints: [], library: ["lib_review"] },
    { node: NAS, label: "nas", managed: true, credentials: [], endpoints: [] },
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
const names = (selector: string) => [...document.querySelectorAll<HTMLElement>(selector)].map((row) => row.dataset.name)

/** Waits for a lazily loaded part, which a cold module cache may take more than one tick to bring. */
async function shown(id: string) {
  for (let tick = 0; tick < LAZY_TICKS && testId(id) === null; tick += 1) await settled()
}

async function click(element: HTMLElement | null) {
  await act(async () => element!.click())
  await settled()
}

async function type(input: HTMLInputElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

async function openMenu(row: HTMLElement) {
  await act(async () => void testId("library-menu", row)!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
}

interface Answers {
  operations?: string[]
  library?: LibraryReply
  write?: (sent: Sent) => Response | Promise<Response> | null
  entry?: () => LibraryEntry
  read?: (path: string) => Response | null
  listNodes?: boolean
}

/** Mounts `page` on a store that answers as a hub would, recording every write. */
async function mount(page: ReactNode, { operations = [LIBRARY_READ_OPERATION, LIBRARY_WRITE_OPERATION], library = LIBRARY, write = () => null, entry, read = () => null, listNodes = false }: Answers = {}) {
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      if (method !== "GET") {
        const request = { path, method, ifMatch: new Headers(init?.headers).get("If-Match"), body: init?.body ? JSON.parse(String(init.body)) as unknown : null }
        sent.push(request)
        const answered = write(request)
        if (answered !== null) return answered
      }
      const reply = read(path)
      if (reply !== null) return reply
      if (path === NODES_PATH) return Response.json([linked(GPU, "gpu"), linked(NAS, "nas")])
      if (path === capabilitiesPath(SELF_NODE)) return Response.json({ version: 1, operations })
      if (path === libraryPath(SELF_NODE)) return Response.json(library)
      if (entry && path === libraryEntryPath(SELF_NODE, "skills", "review")) return Response.json(entry())
      if (path === HUB_LIBRARY_PATH) return Response.json(HUB)
      if (path === HUB_ASSIGNMENTS_PATH) return Response.json(ASSIGNMENTS)
      return new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  if (listNodes) await store.getState().refreshNodes()
  const router = appRouter(createMemoryHistory({ initialEntries: ["/hub/library"] }))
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
  return sent
}

const mountNode = (answers?: Answers) => mount(<NodeLibraryPage node={SELF_NODE as NodeId} />, answers)
const mountHub = (answers?: Answers) => mount(<HubLibraryPage />, answers)

test("each kind lists the node's own, the hub's copies linked to the hub library, and the builtin names, under one search", async () => {
  await mountNode()
  const skills = testId("library-skills")!
  expect(names('[data-testid="library-skills"] [data-testid="library-own"]')).toEqual(["review", "deploy"])
  expect(names('[data-testid="library-skills"] [data-testid="library-hub"]')).toEqual(["hub:review"])
  expect(testId("library-hub-link", skills)!.getAttribute("href")).toBe("/hub/library#entry-lib_review")
  expect(testId("library-skills-builtin")!.querySelector("p")!.textContent).toBe("caudra-docs")
  expect(names('[data-testid="library-commands"] [data-testid="library-own"]')).toEqual(["commit"])

  await type(testId("library-search") as HTMLInputElement, "ships")
  expect(names('[data-testid="library-own"]')).toEqual(["deploy"])
  expect(testId("library-commands-own")!.textContent).toContain(NO_MATCH)
})

test.each([
  ["reads only: no New, and a note says why", [LIBRARY_READ_OPERATION], "library-read-only", LIBRARY_READ_ONLY],
  ["has no library: the page says so", [], "library-unsupported", LIBRARY_UNSUPPORTED],
])("a node that %s", async (_, operations, shown, words) => {
  await mountNode({ operations })
  expect(testId(shown)!.textContent).toBe(words)
  expect(document.querySelector('[data-testid="library-new-skills"]')).toBeNull()
})

test("the first skill warns that saving makes the node's skills folder", async () => {
  await mountNode({ library: { ...LIBRARY, directories: { ...LIBRARY.directories, skills: directory(false) } } })
  await click(testId("library-new-skills"))
  expect(document.querySelector('[role="alertdialog"], [role="dialog"]')!.textContent).toContain(firstSkillDetail(SKILLS_FOLDER))
  expect(document.querySelector('[data-testid="library-editor"]')).toBeNull()
})

test("deleting the node's own entry asks first, then deletes at the revision the page read", async () => {
  const sent = await mountNode({ write: (request) => (request.method === "DELETE" ? new Response(null, { status: 204 }) : null) })
  await openMenu(document.querySelector<HTMLElement>('[data-testid="library-own"][data-name="deploy"]')!)
  await click(testId("library-delete"))
  expect(sent).toEqual([])
  await click(testId("library-delete-confirm"))
  expect(sent).toEqual([{ path: libraryEntryPath(SELF_NODE, "skills", "deploy"), method: "DELETE", ifMatch: '"rev-deploy"', body: null }])
})

const REVIEW: LibraryEntry = own("review", "Reviews a diff", {
  files: [
    { path: "SKILL.md", size: 1, executable: false, binary: false, content: "---\nname: review\ndescription: Reviews a diff\n---\nRead the diff.\n" },
    { path: "scripts/run.sh", size: 1, executable: true, binary: false, content: "echo hi\n" },
  ],
})
const LOADER_MESSAGE = "SKILL.md: description is missing"

test("a save renames at the revision read; a stale one offers a reload, and the loader's refusal shows as it said", async () => {
  const answers = [
    Response.json({ error: "changed", kind: "stale_revision" }, { status: STALE_STATUS }),
    Response.json({ error: LOADER_MESSAGE, kind: "invalid_entry" }, { status: INVALID_STATUS }),
  ]
  let reads = 0
  const sent = await mount(<NodeLibraryPage node={SELF_NODE as NodeId} />, {
    write: (request) => (request.method === "PUT" ? answers.shift()! : null),
    entry: () => {
      reads += 1
      return REVIEW
    },
  })
  await openMenu(document.querySelector<HTMLElement>('[data-testid="library-own"][data-name="review"]')!)
  await click(testId("library-edit"))
  await shown("library-editor-file")
  const editor = testId("library-editor")!
  expect([...editor.querySelectorAll<HTMLElement>('[data-testid="library-editor-file"]')].map((file) => file.textContent)).toEqual(["SKILL.md", "scripts/run.sh"])
  await type(testId("library-editor-name", editor) as HTMLInputElement, "review-2")
  await click(testId("library-editor-save", editor))

  const put = sent.find((request) => request.method === "PUT")!
  expect([put.path, put.ifMatch, (put.body as { rename?: string }).rename]).toEqual([libraryEntryPath(SELF_NODE, "skills", "review"), '"rev-review"', "review-2"])
  expect((put.body as { files: { path: string; content: string; executable?: boolean }[] }).files).toContainEqual({ path: "scripts/run.sh", content: "echo hi\n", executable: true })
  expect(testId("library-editor-problem", editor)!.textContent).toContain(STALE_ENTRY)

  const before = reads
  await click(testId("library-editor-reload", editor))
  expect(reads).toBe(before + 1)
  await click(testId("library-editor-save", editor))
  expect(testId("library-editor-problem", editor)!.textContent).toBe(LOADER_MESSAGE)
  expect(document.querySelector('[data-testid="library-editor-reload"]')).toBeNull()
})

test("a copy to nodes shows each node's result as it lands, and the dialog stays open until every node answers", async () => {
  const held = new Map<string, () => void>()
  await mountNode({
    listNodes: true,
    entry: () => REVIEW,
    read: (path) => {
      if (path === capabilitiesPath(GPU) || path === capabilitiesPath(NAS)) return Response.json({ version: 1, operations: [LIBRARY_WRITE_OPERATION] })
      if (path === libraryPath(GPU)) return Response.json(LIBRARY)
      if (path === libraryPath(NAS)) return Response.json({ ...LIBRARY, skills: { ...LIBRARY.skills, own: [] } })
      return null
    },
    write: (request) => new Promise((resolve) => held.set(request.path, () => resolve(Response.json({ name: "review", revision: "next" })))),
  })
  await openMenu(document.querySelector<HTMLElement>('[data-testid="library-own"][data-name="review"]')!)
  await click(testId("library-copy-open"))
  await shown("library-copy")
  const dialog = testId("library-copy")!
  for (const node of [GPU, NAS]) await click(dialog.querySelector(`[data-testid="library-copy-row"][data-node="${node}"] [role="checkbox"]`))
  await click(testId("library-copy-next", dialog))
  await shown("library-copy-review")
  await click(testId("library-copy-confirm", dialog))

  const outcomes = () => [...dialog.querySelectorAll<HTMLElement>('[data-testid="library-copy-result"]')].map((row) => [row.dataset.node, row.dataset.outcome])
  const escape = () => act(async () => void dialog.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })))
  const closable = () => [...dialog.querySelectorAll("button")].some((button) => button.textContent === CLOSE)
  expect(outcomes()).toEqual([[GPU, "copying"], [NAS, "copying"]])
  expect(testId("library-copy-wait", dialog)!.textContent).toBe(COPY_WAIT)
  expect((testId("library-copy-done", dialog) as HTMLButtonElement).disabled).toBe(true)
  expect(closable()).toBe(false)
  await escape()
  expect(testId("library-copy")).toBe(dialog)

  await act(async () => held.get(libraryEntryPath(NAS, "skills", "review"))!())
  await settled()
  expect(outcomes()).toEqual([[NAS, "created"], [GPU, "copying"]])
  await escape()
  expect(testId("library-copy")).toBe(dialog)

  await act(async () => held.get(libraryEntryPath(GPU, "skills", "review"))!())
  await settled()
  expect(outcomes()).toEqual([[NAS, "created"], [GPU, "replaced"]])
  expect(testId("library-copy-wait", dialog)).toBeNull()
  expect(closable()).toBe(true)
  await escape()
  await settled()
  expect(testId("library-copy")).toBeNull()
})

test("hub entries group by kind and name, each holder a badge of how far it is", async () => {
  await mountHub()
  expect(names('[data-testid="hub-library-skills"] [data-testid="hub-library-entry"]')).toEqual(["audit", "review"])
  expect(names('[data-testid="hub-library-profiles"] [data-testid="hub-library-entry"]')).toEqual(["terse"])
  const review = document.querySelector<HTMLElement>('[data-testid="hub-library-entry"][data-name="review"]')!
  const badges = [...review.querySelectorAll<HTMLElement>('[data-testid="hub-library-holder"]')]
  expect(badges.map((badge) => [badge.dataset.holder, badge.dataset.status, badge.textContent])).toEqual([
    [SELF_NODE, "current", `${THIS_HUB}: ${HOLDER_LABELS.current}`],
    [GPU, "failed", `gpu: ${HOLDER_LABELS.failed}`],
  ])
  expect(testId("hub-library-holder-error", review)!.textContent).toContain("disk full")
})

test("deleting a hub entry names who loses it, then deletes at its revision", async () => {
  const sent = await mountHub({ write: (request) => (request.method === "DELETE" ? Response.json({ withdrawn: [GPU] }) : null) })
  const review = document.querySelector<HTMLElement>('[data-testid="hub-library-entry"][data-name="review"]')!
  await click(testId("hub-library-delete", review))
  expect(document.body.textContent).toContain(deleteHubDetail([THIS_HUB, "gpu"]))
  await click(testId("hub-library-delete-confirm"))
  expect(sent).toEqual([{ path: hubLibraryEntryPath("lib_review"), method: "DELETE", ifMatch: '"5"', body: null }])
})

test("giving an entry to this hub and a node is one change, and a node with its own of the name is warned both stay", async () => {
  const sent = await mountHub({
    write: (request) => request.path === HUB_ASSIGNMENTS_PATH
      ? Response.json({
          ...ASSIGNMENTS,
          revision: "10",
          hub_library: ["lib_review", "lib_audit"],
          results: [
            { resource: { kind: "skill", id: "lib_audit" }, node: NAS, outcome: "assigned" },
            { resource: { kind: "skill", id: "lib_audit" }, node: SELF_NODE, outcome: "assigned" },
          ],
          same_name_on_node: [{ id: "lib_audit", kind: "skill", name: "audit", nodes: [NAS] }],
        })
      : null,
  })
  const audit = document.querySelector<HTMLElement>('[data-testid="hub-library-entry"][data-name="audit"]')!
  await click(testId("manage-nodes", audit))
  await shown("manage-nodes-dialog")
  const dialog = testId("manage-nodes-dialog")!
  await click(testId("manage-nodes-hub", dialog)!.querySelector<HTMLElement>('[role="checkbox"]'))
  await click(dialog.querySelector(`[data-testid="manage-nodes-row"][data-node="${NAS}"] [role="checkbox"]`))
  await click(testId("manage-nodes-review", dialog))
  await click(testId("manage-nodes-save", dialog))

  expect(sent).toEqual([{
    path: HUB_ASSIGNMENTS_PATH,
    method: "POST",
    ifMatch: `"${ASSIGNMENTS.revision}"`,
    body: { changes: [{ resource: { kind: "skill", id: "lib_audit" }, add: [{ node: NAS }, { node: SELF_NODE }], remove: [] }] },
  }])
  expect(testId("manage-nodes-same-name", dialog)!.textContent).toBe(sameNameWarning("nas", "audit"))
})
