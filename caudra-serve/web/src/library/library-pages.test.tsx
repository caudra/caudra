import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { HubLibraryPage } from "#web/library/hub-page"
import { NodeLibraryPage } from "#web/library/node-library-page"
import { appRouter } from "#web/router"
import { HUB_ASSIGNMENTS_PATH, type AssignmentsReply } from "@/hub-provider-accounts/api"
import {
  HUB_LIBRARY_BULK_PATH,
  HUB_LIBRARY_ENTRIES_PATH,
  HUB_LIBRARY_IMPORT_PATH,
  HUB_LIBRARY_PATH,
  hubAllNodesPath,
  hubLibraryEntryPath,
  LIBRARY_READ_OPERATION,
  LIBRARY_UNPACK_PATH,
  LIBRARY_WRITE_OPERATION,
  libraryEntryPath,
  libraryPath,
  type HubLibraryReply,
  type LibraryEntry,
  type LibraryReply,
} from "@/library/api"
import {
  ALL_NODES_ON,
  COPY_WAIT,
  deleteHubDetail,
  DELETES_OWN_FILE,
  firstSkillDetail,
  HOLDER_LABELS,
  IN_LIBRARY,
  LIBRARY_READ_ONLY,
  LIBRARY_UNSUPPORTED,
  NAME_IN_BATCH,
  NAME_IN_TARGET,
  newEntryTitle,
  NO_MATCH,
  problemWords,
  refusalWords,
  RUN_WAIT,
  sameNameWarning,
  selectedCount,
  shareOwnCount,
  SOURCE_LABELS,
  STALE_ENTRY,
  STALE_SWITCH,
  THIS_HUB,
} from "@/library/text"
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
    { id: "lib_terse", kind: "profile", name: "terse", description: "Short answers", revision: "2", source: "library", all_nodes: false, holders: [] },
    {
      id: "lib_review", kind: "skill", name: "review", description: "The team's review", revision: "5", source: "library", all_nodes: true,
      holders: [{ holder: SELF_NODE, status: "current", via: "assigned" }, { holder: GPU, status: "failed", error: "disk full", via: "all_nodes" }],
    },
    { id: "lib_audit", kind: "skill", name: "audit", revision: "1", source: "library", all_nodes: false, holders: [] },
    {
      id: "own:command:audit", kind: "command", name: "audit", revision: "own-1", source: "own", all_nodes: false,
      problem: { kind: "skill_command_clash", message: "clash", id: "lib_audit" }, holders: [{ holder: NAS, status: "withheld", via: "assigned" }],
    },
  ],
}
const ASSIGNMENTS: AssignmentsReply = {
  revision: "9",
  hub_library: ["lib_review"],
  nodes: [
    { node: GPU, label: "gpu", managed: true, provider_accounts: [], endpoints: [], library: ["lib_review"] },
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

async function openMenu(row: HTMLElement, menu = "library-menu") {
  await act(async () => void testId(menu, row)!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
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
  expect(testId("library-new-skills", skills)?.textContent).toBe(newEntryTitle("skills"))
  expect(testId("library-add-all-to-hub")).toBeNull()
  expect(testId("library-upload-open")).not.toBeNull()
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
  expect(testId("library-upload-open")).toBeNull()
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

test("adding a node entry under a new hub library name explicitly enables all nodes for the copy", async () => {
  const sent = await mountNode({ write: () => Response.json(HUB.entries[0]) })
  await openMenu(document.querySelector<HTMLElement>('[data-testid="library-own"][data-name="deploy"]')!)
  await click(testId("library-add-to-hub"))
  await type(testId("library-add-to-hub-name") as HTMLInputElement, "deploy-copy")
  await click(testId("library-add-to-hub-save"))
  expect(sent.map(({ body }) => body)).toEqual([{ node: SELF_NODE, kind: "skill", name: "deploy", rename: "deploy-copy", all_nodes: true }])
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
  const header = testId("hub-library-entry-name", review)!.parentElement!
  const manage = testId("manage-nodes", header)!
  expect(manage.querySelector("svg")).not.toBeNull()
  expect(manage.parentElement).toBe(testId("hub-library-edit", header)!.parentElement)
  expect(testId("hub-library-delete")).toBeNull()
  await openMenu(review, "hub-library-menu")
  await click(testId("hub-library-delete"))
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

const entryRow = (id: string) => document.querySelector<HTMLElement>(`[data-testid="hub-library-entry"][data-entry="${id}"]`)!

test("a hub's own entry says so, names what keeps it from nodes with a link to the clash, and shows a withheld holder", async () => {
  await mountHub()
  const audit = entryRow("own:command:audit")
  expect(testId("hub-library-source", audit)!.textContent).toBe(SOURCE_LABELS.own)
  expect(testId("hub-library-source", entryRow("lib_audit"))!.textContent).toBe(SOURCE_LABELS.library)
  expect(testId("hub-library-problem", audit)!.textContent).toContain(problemWords({ kind: "skill_command_clash", message: "" }))
  expect(testId("hub-library-problem-link", audit)!.getAttribute("href")).toBe("#entry-lib_audit")
  expect(testId("hub-library-holder", audit)!.textContent).toBe(`nas: ${HOLDER_LABELS.withheld}`)
  expect((testId("hub-library-all-nodes", audit) as HTMLButtonElement).disabled).toBe(true)
  const review = entryRow("lib_review")
  expect([...review.querySelectorAll<HTMLElement>('[data-testid="hub-library-holder"]')].map((holder) => holder.dataset.via)).toEqual(["assigned", "all_nodes"])
})

test("the All managed nodes switch sends the library revision read, warns of nodes with their own of the name, and a stale one says so", async () => {
  const answers = [
    Response.json({ ...HUB.entries[0], all_nodes: true, library_revision: "4", same_name_on_node: [{ id: "lib_terse", kind: "profile", name: "terse", nodes: [GPU] }] }),
    Response.json({ error: "changed", kind: "stale_revision" }, { status: STALE_STATUS }),
  ]
  const sent = await mountHub({ listNodes: true, write: (request) => (request.path === hubAllNodesPath("lib_terse") ? answers.shift()! : null) })
  await click(testId("hub-library-all-nodes", entryRow("lib_terse")))
  expect(sent).toEqual([{ path: hubAllNodesPath("lib_terse"), method: "PUT", ifMatch: `"${HUB.revision}"`, body: { on: true } }])
  expect(testId("hub-library-same-name")!.textContent).toBe(sameNameWarning("gpu", "terse"))

  await click(testId("hub-library-all-nodes", entryRow("lib_terse")))
  expect(sent[1]).toEqual({ path: hubAllNodesPath("lib_terse"), method: "PUT", ifMatch: '"4"', body: { on: false } })
  expect(testId("hub-library-failed")!.textContent).toBe(STALE_SWITCH)
})

test("sharing the hub's own entry waits for confirmation and locks other switches until the reply", async () => {
  const entry = { ...HUB.entries[0]!, id: "own:profile:terse", source: "own" }
  let answer!: (reply: Response) => void
  const sent = await mountHub({
    read: (path) => path === HUB_LIBRARY_PATH ? Response.json({ ...HUB, entries: [entry, ...HUB.entries.slice(1)] }) : null,
    write: () => new Promise((resolve) => { answer = resolve }),
  })
  const toggle = testId("hub-library-all-nodes", entryRow(entry.id))!
  const next = testId("hub-library-all-nodes", entryRow("lib_review")) as HTMLButtonElement
  await click(toggle)
  expect(sent).toEqual([])
  await click(testId("hub-library-share-confirm"))
  expect(next.disabled).toBe(true)
  await act(async () => answer(Response.json({ ...entry, all_nodes: true, library_revision: "4" })))
  expect(next.disabled).toBe(false)
  await click(next)
  expect(sent.map(({ ifMatch, body }) => [ifMatch, body])).toEqual([['"3"', { on: true }], ['"4"', { on: false }]])
})

test("All nodes on counts own entries in a mixed selection and waits before sending the bulk request", async () => {
  const sent = await mountHub({ write: () => Response.json({ library_revision: "4", results: [] }) })
  for (const id of ["lib_review", "own:command:audit"]) await click(testId("hub-library-select", entryRow(id)))
  await click(testId("hub-library-bulk-all_nodes_on"))
  expect(testId("hub-library-bulk")!.textContent).toContain(shareOwnCount(1))
  expect(sent).toEqual([])
  await click(testId("hub-library-bulk-run"))
  expect(sent.map(({ body }) => body)).toEqual([{ action: "all_nodes_on", ids: ["lib_review", "own:command:audit"] }])
})

test("Manage nodes keeps every managed node of an All nodes entry checked, and offers no This hub row for the hub's own", async () => {
  await mountHub()
  await click(testId("manage-nodes", entryRow("lib_review")))
  await shown("manage-nodes-dialog")
  const dialog = testId("manage-nodes-dialog")!
  for (const node of [GPU, NAS]) {
    const row = dialog.querySelector<HTMLElement>(`[data-testid="manage-nodes-row"][data-node="${node}"]`)!
    const box = row.querySelector<HTMLButtonElement>('[role="checkbox"]')!
    expect([box.getAttribute("aria-checked"), box.disabled, row.textContent?.includes(ALL_NODES_ON)]).toEqual(["true", true, true])
  }
  await act(async () => void dialog.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })))
  await settled()

  await click(testId("manage-nodes", entryRow("own:command:audit")))
  await shown("manage-nodes-dialog")
  expect(document.querySelector('[data-testid="manage-nodes-hub"]')).toBeNull()
})

test("choosing entries shows the action bar; a kind's box chooses them all; Delete lists each and its holders, then reads each result", async () => {
  const sent = await mountHub({
    write: (request) => request.path === HUB_LIBRARY_BULK_PATH
      ? Response.json({ library_revision: "4", results: [{ id: "lib_audit", ok: true, withdrawn: [] }, { id: "lib_review", ok: false, kind: "stale_revision", error: "changed" }] })
      : null,
  })
  expect(document.querySelector('[data-testid="hub-library-selection-bar"]')).toBeNull()
  const skills = testId("hub-library-select-skills")!
  await click(testId("hub-library-select", entryRow("lib_audit")))
  expect(skills.getAttribute("aria-checked")).toBe("mixed")
  await click(skills)
  expect(skills.getAttribute("aria-checked")).toBe("true")
  expect(testId("hub-library-selection-bar")!.textContent).toContain(selectedCount(2))

  await click(testId("hub-library-bulk-delete"))
  const dialog = testId("hub-library-bulk")!
  expect(testId("hub-library-bulk-deleting", dialog)!.textContent).toContain(deleteHubDetail([THIS_HUB, "gpu"]))
  expect(sent).toEqual([])
  await click(testId("hub-library-bulk-run", dialog))
  expect(sent).toEqual([{ path: HUB_LIBRARY_BULK_PATH, method: "POST", ifMatch: `"${HUB.revision}"`, body: { action: "delete", ids: ["lib_review", "lib_audit"], revisions: { lib_review: "5", lib_audit: "1" } } }])
  const rows = [...dialog.querySelectorAll<HTMLElement>('[data-testid="hub-library-bulk-results-row"]')]
  expect(rows.map((row) => [row.dataset.entry, row.dataset.ok])).toEqual([["lib_audit", "true"], ["lib_review", "false"]])
  expect(rows[1]!.textContent).toContain(refusalWords("stale_revision")!)
  expect(testId("hub-library-selection-bar")!.textContent).toContain(selectedCount(1))
})

test("a bulk delete of the hub's own entry says its file goes", async () => {
  await mountHub()
  await click(testId("hub-library-select", entryRow("own:command:audit")))
  await click(testId("hub-library-bulk-delete"))
  expect(testId("hub-library-bulk-own")!.textContent).toBe(DELETES_OWN_FILE)
})

const nodeLibrary = (skills: string[]): LibraryReply => ({ ...LIBRARY, skills: { ...LIBRARY.skills, own: skills.map((name) => own(name, `${name} here`)) }, commands: { ...LIBRARY.commands, own: [] } })
const ALL_OPERATIONS = { version: 1, operations: [LIBRARY_READ_OPERATION, LIBRARY_WRITE_OPERATION] }

test("Add all to hub library explicitly enables all nodes for each new entry", async () => {
  const sent = await mount(<NodeLibraryPage node={GPU} />, {
    listNodes: true,
    read: (path) => {
      if (path === capabilitiesPath(GPU)) return Response.json(ALL_OPERATIONS)
      if (path === libraryPath(GPU)) return Response.json(nodeLibrary(["lint", "ship"]))
      return null
    },
    write: () => Response.json(HUB.entries[0]),
  })
  await click(testId("library-add-all-to-hub"))
  for (const step of ["nodes", "entries", "clashes"]) {
    expect(testId("library-import")!.dataset.step).toBe(step)
    await click(testId("library-import-next"))
  }
  await click(testId("library-import-run"))
  expect(sent.filter(({ path }) => path === HUB_LIBRARY_IMPORT_PATH).map(({ body }) => body)).toEqual([
    { node: GPU, kind: "skill", name: "lint", all_nodes: true },
    { node: GPU, kind: "skill", name: "ship", all_nodes: true },
  ])
})

test("the import wizard reads the chosen nodes, settles a clash by rename, imports each entry as it lands, and stays open until done", async () => {
  const held = new Map<string, (entry: unknown) => void>()
  const sent = await mountHub({
    listNodes: true,
    read: (path) => {
      if (path === capabilitiesPath(GPU) || path === capabilitiesPath(NAS)) return Response.json(ALL_OPERATIONS)
      if (path === libraryPath(GPU)) return Response.json(nodeLibrary(["lint", "review"]))
      if (path === libraryPath(NAS)) return Response.json(nodeLibrary(["lint"]))
      return null
    },
    write: (request) => (request.path === HUB_LIBRARY_IMPORT_PATH
      ? new Promise((resolve) => {
          const body = request.body as { node: string; name: string; rename?: string }
          held.set(`${body.node}:${body.rename ?? body.name}`, (entry) => resolve(Response.json(entry, { status: 201 })))
        })
      : null),
  })
  await click(testId("hub-library-import-open"))
  await shown("library-import")
  const dialog = testId("library-import")!
  for (const node of [GPU, NAS]) await click(dialog.querySelector(`[data-testid="library-import-node"][data-node="${node}"] [role="checkbox"]`))
  await click(testId("library-import-next", dialog))
  await shown("library-import-entry")
  const review = dialog.querySelector<HTMLElement>(`[data-testid="library-import-entry"][data-key="${GPU}:skills:review"]`)!
  expect(testId("library-import-in-library", review)!.textContent).toBe(IN_LIBRARY)
  for (const group of dialog.querySelectorAll<HTMLElement>('[data-testid="library-import-all-node"]')) await click(group)
  await click(testId("library-import-next", dialog))

  const clashes = () => [...dialog.querySelectorAll<HTMLElement>('[data-testid="library-import-clash"]')].map((row) => row.dataset.key)
  expect(clashes()).toEqual([`${GPU}:skills:review`, `${NAS}:skills:lint`])
  await click(testId("library-import-for-all-rename", dialog))
  const renames = [...dialog.querySelectorAll<HTMLInputElement>('[data-testid="library-import-rename"]')]
  expect(renames.map((input) => input.value)).toEqual(["review-gpu", "lint-nas"])
  await type(renames[1]!, "lint")
  expect(testId("library-import-problem", dialog)!.textContent).toBe(NAME_IN_BATCH)
  expect((testId("library-import-next", dialog) as HTMLButtonElement).disabled).toBe(true)
  await type(renames[1]!, "lint-2")
  await click(testId("library-import-next", dialog))
  await click(testId("library-import-all-nodes", dialog))
  await click(testId("library-import-run", dialog))

  const imports = sent.filter((request) => request.path === HUB_LIBRARY_IMPORT_PATH).map((request) => request.body)
  expect(imports).toEqual([
    { node: GPU, kind: "skill", name: "lint", all_nodes: false },
    { node: GPU, kind: "skill", name: "review", rename: "review-gpu", all_nodes: false },
    { node: NAS, kind: "skill", name: "lint", rename: "lint-2", all_nodes: false },
  ])
  const outcomes = () => [...dialog.querySelectorAll<HTMLElement>('[data-testid="library-import-result"]')].map((row) => row.dataset.outcome)
  expect(outcomes()).toEqual(["running", "running", "running"])
  expect(testId("library-import-wait", dialog)!.textContent).toBe(RUN_WAIT)
  await act(async () => void dialog.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })))
  expect(testId("library-import")).toBe(dialog)

  for (const key of [`${NAS}:lint-2`, `${GPU}:lint`, `${GPU}:review-gpu`]) {
    await act(async () => held.get(key)!({ ...HUB.entries[2], id: `lib_${key}` }))
    await settled()
  }
  expect(outcomes()).toEqual(["created", "created", "created"])
  expect((testId("library-import-done", dialog) as HTMLButtonElement).disabled).toBe(false)
})

test("the upload wizard sends a folder's files by path, reviews the entries found, and creates each in the hub library", async () => {
  const sent = await mountHub({
    write: (request) => {
      if (request.path === LIBRARY_UNPACK_PATH) {
        return Response.json({
          entries: [
            { kind: "skill", name: "review", source: "picked/review", files: [{ path: "SKILL.md", size: 1, executable: false, binary: false, content: "---\nname: review\ndescription: d\n---\nx\n" }], guess: "certain", reason: "Its folder holds a SKILL.md", problems: [] },
            { kind: "command", name: "notes", source: "picked/notes.md", files: [{ path: "notes.md", size: 1, executable: false, binary: false, content: "Check.\n" }], guess: "guessed", reason: "Nothing says", problems: [] },
          ],
          skipped: [{ path: "picked/logo.png", reason: "It is not a Markdown file" }],
        })
      }
      if (request.path === HUB_LIBRARY_ENTRIES_PATH) return Response.json({ ...HUB.entries[2], id: "lib_new" }, { status: 201 })
      return null
    },
  })
  await click(testId("hub-library-upload-open"))
  await shown("library-upload")
  const dialog = testId("library-upload")!
  const input = testId("library-upload-folder-input", dialog) as HTMLInputElement
  const picked = new File(["x"], "SKILL.md")
  Object.defineProperty(picked, "webkitRelativePath", { value: "picked/review/SKILL.md" })
  Object.defineProperty(input, "files", { value: [picked], configurable: true })
  await act(async () => void input.dispatchEvent(new Event("change", { bubbles: true })))
  await shown("library-upload-entry")
  await settled()

  expect(sent[0]).toEqual({ path: LIBRARY_UNPACK_PATH, method: "POST", ifMatch: null, body: { files: [{ path: "picked/review/SKILL.md", content: btoa("x") }] } })
  const rows = () => [...dialog.querySelectorAll<HTMLElement>('[data-testid="library-upload-entry"]')]
  expect(rows().map((row) => row.dataset.name)).toEqual(["review", "notes"])
  expect(testId("library-upload-guess", rows()[1])).not.toBeNull()
  expect(testId("library-upload-skipped", dialog)!.textContent).toContain("picked/logo.png")
  expect(testId("library-upload-problem", rows()[0])!.textContent).toBe(NAME_IN_TARGET)
  await click(testId("library-upload-include", rows()[1]))
  await type(testId("library-upload-name", rows()[0]) as HTMLInputElement, "review-2")
  await click(testId("library-upload-run", dialog))
  await settled()

  const created = sent.filter((request) => request.path === HUB_LIBRARY_ENTRIES_PATH).map((request) => request.body)
  expect(created).toEqual([{ kind: "skill", name: "review-2", files: [{ path: "SKILL.md", content: "---\nname: review-2\ndescription: d\n---\nx\n" }], all_nodes: true }])
  expect([...dialog.querySelectorAll<HTMLElement>('[data-testid="library-upload-result"]')].map((row) => row.dataset.outcome)).toEqual(["skipped", "created"])
})
