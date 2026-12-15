import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { tabId } from "@/center/model"
import { maxWidthQuery, SMALL_SCREEN_PX } from "#web/lib/breakpoints"
import { SELF_NODE } from "@/lib/node"
import type { Project } from "@/projects/api"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext } from "@/store"
import type { TextView } from "@/store/center"
import { workbenchClient } from "@/workbench/client"
import { EMPTY_DRAWING, type NewFileKind } from "@/workbench/new-file"
import { PLAN_CHANGED_REASON } from "@/workbench/typst"
import { takenNote } from "./save-as-dialog"

const BLANK_BOOK = new Uint8Array([7, 7, 7])
const SAVED_HASH = { hash: "a".repeat(64) }
const TREE = "main"
const ROOT = "/work/app"
const EXISTS = 409
const GROUP = "main"
const NEW_NAME = "untitled.md"
const PROJECT: Project = { id: "app", root: ROOT, name: "app", worktrees: [{ id: TREE, root: ROOT, branch: "main", main: true, sessions: [] }], sessions: [] }

const sheetInstance = await import("#web/media/sheet-instance")
void mock.module("#web/media/sheet-instance", () => ({ ...sheetInstance, blankWorkbook: async () => BLANK_BOOK }))
const { default: CreateFileDialog, CREATE, PICK_TEMPLATE, SOURCE_LABELS, writeNewFile } = await import("./create-file-dialog")

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const realFetch = globalThis.fetch
const mounted: Root[] = []
const spies: { mockRestore: () => void }[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  globalThis.fetch = realFetch
  for (const spy of spies.splice(0)) spy.mockRestore()
})

type Sent = { url: string; method: string; body: unknown }

function recording(status = 200) {
  const sent: Sent[] = []
  const fetch = async (url: string, init: RequestInit = {}) => {
    const body = typeof init.body === "string" ? JSON.parse(init.body) : init.body
    sent.push({ url, method: init.method ?? "GET", body })
    if (status === EXISTS) return Response.json({ error: "taken" }, { status })
    return Response.json(url === TYPST_NEW_URL ? { files: [body.path], main: body.path } : SAVED_HASH)
  }
  return { sent, fetch }
}

const CREATE_URL = "/api/n/self/worktrees/main/create"
const TYPST_NEW_URL = "/api/n/self/worktrees/main/typst/new"
const TYPST_TEMPLATES_URL = "/api/n/self/worktrees/main/typst/templates"
const TYPST_PLAN_URL = "/api/n/self/worktrees/main/typst/plan?path=letter.typ&template=letter"
const LETTER = "letter"
const NEW_DOCUMENT = "letter.typ"
const SIDECAR = ".github/workflows/ci.yml"
const PLAN_CHANGED = 412
const PLAN_CHANGED_NOTE = "The template's files changed"
const TEMPLATES = [
  { name: "invoice", description: "An invoice with line items", source: "builtin" },
  { name: LETTER, description: "A business letter", source: "project" },
] as const
const LETTER_PLAN = { source: "project", files: [NEW_DOCUMENT, SIDECAR] } as const
const CHANGED_PLAN = { source: "project", files: [NEW_DOCUMENT] } as const

test.each<[NewFileKind, string, Sent]>([
  ["markdown", "notes/plan.md", { url: CREATE_URL, method: "POST", body: { path: "notes/plan.md", contents: "", parents: true } }],
  ["drawing", "notes/plan.excalidraw", { url: CREATE_URL, method: "POST", body: { path: "notes/plan.excalidraw", contents: EMPTY_DRAWING, parents: true } }],
  ["sheet", "notes/plan.xlsx", { url: "/api/n/self/worktrees/main/sheet?path=notes%2Fplan.xlsx", method: "PUT", body: BLANK_BOOK }],
  ["document", "notes/plan.typ", { url: TYPST_NEW_URL, method: "POST", body: { path: "notes/plan.typ", template: LETTER, ...LETTER_PLAN } }],
])("a new %s file is made where nothing is, never over a file", async (kind, path, expected) => {
  const { sent, fetch } = recording()

  await writeNewFile(kind, workbenchClient(TREE, { token: () => null, fetch }), path, { template: LETTER, plan: { ...LETTER_PLAN, files: [...LETTER_PLAN.files] } })

  expect(sent).toEqual([expected])
})

test("a Typst document needs a template", async () => {
  const { sent, fetch } = recording()

  await expect(writeNewFile("document", workbenchClient(TREE, { token: () => null, fetch }), NEW_DOCUMENT)).rejects.toThrow(PICK_TEMPLATE)
  expect(sent).toEqual([])
})

/** Mounts the dialog making a file of `kind` in pane `main`, its server answered by `fetch`. */
async function mountDialog(kind: NewFileKind, fetch: (url: string, init?: RequestInit) => Promise<Response>) {
  globalThis.fetch = fetch as typeof globalThis.fetch
  const store = createAppStore({
    fetch: (() => new Promise<Response>(() => undefined)) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.getState().hearProjects(SELF_NODE, [PROJECT])
  const creating = { kind, group: GROUP }
  store.setState({ creatingFile: creating })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}><CreateFileDialog creating={creating} /></StoreContext.Provider>
    </RouterContextProvider>
  ))
  return store
}

const submit = () => act(async () => document.querySelector<HTMLFormElement>('[data-testid="save-as"] form')!.requestSubmit())

/** Mounts the dialog making a Markdown file in pane `main`, its server answering `status`, and submits it. */
async function submitDialog(status: number) {
  const { sent, fetch } = recording(status)
  const store = await mountDialog("markdown", (url, init) =>
    url.includes("/worktrees/") && init?.method !== undefined ? fetch(url, init) : Promise.resolve(Response.json({ entries: [], mounts: [] })))
  await submit()
  return { store, sent }
}

test.each<[string, boolean, TextView]>([
  ["beside its preview", false, "split"],
  ["alone on a small screen", true, "source"],
])("a Markdown file made opens kept in its pane, its editor %s, and counts as one opened lately", async (_, small, view) => {
  if (small) spies.push(spyOn(window, "matchMedia").mockImplementation(query => ({ matches: query === maxWidthQuery(SMALL_SCREEN_PX), media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList))
  const { store } = await submitDialog(200)

  const file = tabId({ kind: "file", node: SELF_NODE, worktree: TREE, path: NEW_NAME })
  const pane = store.getState().center.groups[GROUP]!
  expect(pane.active).toBe(file)
  expect(pane.preview).not.toBe(file)
  expect(store.getState().textView[file]).toBe(view)
  expect(store.getState().recentFiles.map(({ path }) => path)).toEqual([NEW_NAME])
  expect(store.getState().creatingFile).toBeNull()
})

/** Mounts the dialog starting a Typst document, its server listing {@link TEMPLATES}, planning
 * each in turn from `plans`, and answering Create with `created`. Gives what Create sent. */
async function mountDocumentDialog(plans: readonly unknown[], created: () => Response) {
  const sent: Sent[] = []
  const asked = [...plans]
  const store = await mountDialog("document", async (url, init = {}) => {
    if (url === TYPST_TEMPLATES_URL) return Response.json({ templates: TEMPLATES })
    if (url === TYPST_PLAN_URL) return Response.json(asked.length > 1 ? asked.shift() : asked[0])
    if (init.method === undefined) return Response.json({ entries: [], mounts: [] })
    sent.push({ url, method: init.method, body: JSON.parse(String(init.body)) })
    return created()
  })
  return { store, sent }
}

const create = () => [...document.querySelectorAll<HTMLButtonElement>('[data-testid="save-as"] button[type="submit"]')].find(button => button.textContent === CREATE)!
const planned = () => [...document.querySelectorAll('[data-testid="typst-plan"] li')].map(item => item.textContent)
const choices = () => [...document.querySelectorAll<HTMLInputElement>('[data-testid="typst-templates"] input[type="radio"]')]

test("a Typst document starts from the template picked, named after it, and opens in its pane", async () => {
  const { store, sent } = await mountDocumentDialog([LETTER_PLAN], () => Response.json({ files: [NEW_DOCUMENT], main: NEW_DOCUMENT }, { status: 201 }))

  expect(choices().map(choice => [choice.value, document.getElementById(choice.getAttribute("aria-describedby")!)?.textContent])).toEqual(TEMPLATES.map(({ name, description }) => [name, description]))
  expect(create().disabled).toBe(true)
  await act(async () => choices()[1]!.click())
  expect(create().disabled).toBe(false)
  expect(document.querySelector<HTMLInputElement>('input[aria-label="File name"]')!.value).toBe(NEW_DOCUMENT)
  await submit()

  expect(sent).toEqual([{ url: TYPST_NEW_URL, method: "POST", body: { path: NEW_DOCUMENT, template: LETTER, ...LETTER_PLAN } }])
  const file = tabId({ kind: "file", node: SELF_NODE, worktree: TREE, path: NEW_DOCUMENT })
  expect(store.getState().center.groups[GROUP]!.active).toBe(file)
  expect(store.getState().creatingFile).toBeNull()
})

test("each template says where it comes from, and one from the project lists every file it writes", async () => {
  await mountDocumentDialog([LETTER_PLAN], () => Response.json({}, { status: 201 }))

  expect([...document.querySelectorAll('[data-testid="typst-template-source"]')].map(label => label.textContent)).toEqual(TEMPLATES.map(({ source }) => SOURCE_LABELS[source]))
  await act(async () => choices()[1]!.click())

  expect(planned()).toEqual([...LETTER_PLAN.files])
})

test("a template whose plan changed before Create shows its new files and is not started", async () => {
  const { store, sent } = await mountDocumentDialog([LETTER_PLAN, CHANGED_PLAN], () => Response.json({ error: PLAN_CHANGED_NOTE, reason: PLAN_CHANGED_REASON }, { status: PLAN_CHANGED }))
  await act(async () => choices()[1]!.click())

  await submit()

  expect(sent.map(({ body }) => body)).toEqual([{ path: NEW_DOCUMENT, template: LETTER, ...LETTER_PLAN }])
  expect(planned()).toEqual([...CHANGED_PLAN.files])
  expect(document.querySelector('[data-testid="save-as"] [role="alert"]')?.textContent).toBe(PLAN_CHANGED_NOTE)
  expect(store.getState().creatingFile).not.toBeNull()
})

test("a name already taken keeps the dialog open and asks for another", async () => {
  const { store, sent } = await submitDialog(EXISTS)

  expect(sent.map(({ method }) => method)).toEqual(["POST"])
  expect(document.querySelector('[role="alert"]')?.textContent).toBe(takenNote(NEW_NAME))
  expect(document.querySelector('[data-testid="save-as"]')).not.toBeNull()
  expect(store.getState().creatingFile).not.toBeNull()
})
