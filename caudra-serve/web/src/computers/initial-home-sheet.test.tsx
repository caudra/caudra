import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { computersPath, type Computer, type RuntimeStatus, type Template, type TemplateSystem } from "@/computers/api"
import {
  ACKNOWLEDGE,
  attentionText,
  deleteTitle,
  DRAFT_HOME_EXCLUDED,
  EXCLUDED_IMPORT,
  EXCLUDED_INITIAL,
  INITIAL_HOME_PUBLISH,
  SEALED_READ,
  type HomeChange,
  type HomeEntry,
} from "@/computers/initial-home"
import { SELF_NODE } from "@/lib/node"
import { createAppStore, StoreContext } from "@/store"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { TemplatePage } from "./template-page"

const LIST = computersPath()
const TEMPLATES = `${LIST}/_templates`
const INITIAL_HOME = `${LIST}/_initial_home`
const INSTALLED: RuntimeStatus = { installed: true, install: { state: "idle" }, failed: [] }
const TEMPLATE_ID = "cmp_draft"
const DRAFT = "web-dev"
const BOOT = 2
const REVISION = 9
const README: HomeEntry = { path: "README.txt", kind: "file", size: 6, executable: false, token: "readme-1" }
const BASHRC: HomeEntry = { path: ".bashrc", kind: "file", size: 9, executable: false, token: "bashrc-1", warning: "runs whenever a shell starts" }
const SSH: HomeEntry = { path: ".ssh", kind: "excluded", size: 0, executable: false, token: "ssh-1", warning: "holds private keys" }
const NOTES: HomeEntry = { path: "notes.txt", kind: "file", size: 4, executable: false, token: "notes-1" }
const PROFILE: HomeChange = { path: ".profile", kind: "file", size: 3, source: "profile-src", destination: null, warning: "runs at login" }
const NOTES_CHANGE: HomeChange = { path: "notes.txt", kind: "file", size: 4, source: "notes-src", destination: null }
const README_CHANGE: HomeChange = { path: "README.txt", kind: "file", size: 6, source: "readme-src", destination: README.token }

interface Sent {
  action: string
  [field: string]: unknown
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const draft: Computer = {
  name: DRAFT, id: TEMPLATE_ID, image: "ghcr.io/caudra/computer-desktop-ubuntu@sha256:1", image_id: "desktop-ubuntu", image_digest: "sha256:1", state: "running", cpus: 2, memory_mib: 4096, disk_gib: 16,
  next_start: null, revision: 0, network: "none", project: null, created_by: "user", created_ms: 1, used_ms: 0, capabilities: { desktop: false, a11y: false, user: "ubuntu" }, home_gib: 8,
  lifecycle: { kind: "draft", template: TEMPLATE_ID, pinned: null, system: null, boot: BOOT, revision: 4, pending: null, deadline_ms: null },
}
const candidate: TemplateSystem = { id: 3, template: TEMPLATE_ID, version: null, state: "tested", parent: null, size_bytes: 1 << 30, notes: "", sealed_ms: 3, published_ms: null, references: [] }
const template: Template = { id: TEMPLATE_ID, name: DRAFT, current: null, revision: REVISION, created_ms: 1, source: "local", mirrors: [], systems: [candidate] }

const testId = (id: string, within: ParentNode = document) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const all = (id: string, within: ParentNode = document) => [...within.querySelectorAll<HTMLElement>(`[data-testid="${id}"]`)]
const entry = (path: string, id = "initial-home-entry") => document.querySelector<HTMLElement>(`[data-testid="${id}"][data-path="${path}"]`)!
const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const click = async (element: HTMLElement) => {
  await act(async () => element.click())
  await settled()
}

async function openMenu(menu: HTMLElement) {
  await act(async () => menu.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
}

async function mount(answer: (body: Sent) => unknown, initialHome: number | null = 1) {
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      if (path === LIST && method === "GET") return Response.json([draft])
      if (path === `${LIST}/runtime`) return Response.json(INSTALLED)
      if (path === TEMPLATES && method === "GET") return Response.json({ protocol: 1, supported: true, ...(initialHome === null ? {} : { initial_home: initialHome }), templates: [template] })
      if (path === INITIAL_HOME) {
        const body = JSON.parse(String(init?.body)) as Sent
        sent.push(body)
        const answered = answer(body)
        return answered instanceof Response ? answered : Response.json(answered)
      }
      return new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: [`/hub/computers/${SELF_NODE}/templates/${TEMPLATE_ID}`] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider><TemplatePage node={SELF_NODE} id={TEMPLATE_ID} /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return sent
}

const draftScope = { protocol: 1, template: TEMPLATE_ID, revision: REVISION, boot: BOOT }

test("a node without Initial home support offers no Initial home", async () => {
  await mount(() => ({ entries: [] }), null)
  expect(testId("template-draft")).not.toBeNull()
  expect(testId("template-initial-home")).toBeNull()
})

test("the draft's Initial home lists hidden files and excluded ones, which still reach new computers and offer no actions", async () => {
  const sent = await mount(() => ({ entries: [README, BASHRC, SSH] }))
  await click(testId("template-initial-home")!)
  expect(sent).toEqual([{ ...draftScope, action: "list", area: "initial" }])
  expect(all("initial-home-entry").map((row) => row.dataset.path)).toEqual([".bashrc", ".ssh", "README.txt"])
  const ssh = entry(".ssh")
  expect(ssh.textContent).toContain(EXCLUDED_INITIAL)
  expect(testId("initial-home-entry-menu", ssh)).toBeNull()
  expect(ssh.querySelector("button")).toBeNull()
  expect(testId("initial-home-attention")!.textContent).toContain(attentionText(2))
})

test("saving a file sends its bytes with the token it was read at, and closing with unsaved changes asks first", async () => {
  let token = README.token
  const sent = await mount((body) => {
    if (body.action === "list") return { entries: [README] }
    if (body.action === "read") return { content: btoa("hello\n") }
    token = "readme-2"
    return { entries: [{ ...README, executable: true, token }] }
  })
  await click(testId("template-initial-home")!)
  await click(entry("README.txt").querySelector("button")!)
  expect(sent.at(-1)).toEqual({ ...draftScope, action: "read", area: "initial", path: README.path, token: README.token })
  const save = testId("initial-home-save") as HTMLButtonElement
  expect(save.disabled).toBe(true)
  await click(testId("initial-home-executable")!)
  expect(save.disabled).toBe(false)

  await act(async () => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })))
  await settled()
  expect(testId("initial-home-discard-confirm")).not.toBeNull()
  await act(async () => document.querySelector<HTMLElement>('[role="alertdialog"] button')!.click())
  await settled()
  expect(testId("initial-home-sheet")).not.toBeNull()

  await click(testId("initial-home-save")!)
  expect(sent.at(-1)).toEqual({ ...draftScope, action: "write", path: README.path, content: btoa("hello\n"), expected: README.token, executable: true })
  expect(testId("initial-home-file")!.dataset.path).toBe(README.path)
  expect((testId("initial-home-save") as HTMLButtonElement).disabled).toBe(true)
})

test("deleting asks first and names the token it was listed with", async () => {
  const sent = await mount((body) => ({ entries: body.action === "list" ? [README] : [] }))
  await click(testId("template-initial-home")!)
  await openMenu(testId("initial-home-entry-menu", entry("README.txt"))!)
  await click(testId("initial-home-entry-delete")!)
  expect(document.querySelector('[role="alertdialog"]')!.textContent).toContain(deleteTitle(README.path))
  await click(testId("initial-home-delete-confirm")!)
  expect(sent.at(-1)).toEqual({ ...draftScope, action: "remove", path: README.path, token: README.token })
  expect(testId("initial-home-empty")).not.toBeNull()
})

test("an import reviews the chosen paths, skips conflicts unless replaced, and needs the warnings acknowledged", async () => {
  const sent = await mount((body) => {
    if (body.action === "list") return { entries: body.area === "draft" ? [NOTES, SSH] : [README] }
    if (body.action === "review") return { changes: [PROFILE, NOTES_CHANGE, README_CHANGE], exclusions: [SSH] }
    return { entries: [README, NOTES] }
  })
  await click(testId("template-initial-home")!)
  await click(testId("initial-home-import")!)
  expect(sent.filter((body) => body.action === "read")).toEqual([])
  const ssh = entry(".ssh", "initial-home-draft-entry")
  expect(ssh.textContent).toContain(EXCLUDED_IMPORT)
  expect(testId("initial-home-draft-pick", ssh)!.hasAttribute("disabled")).toBe(true)
  await click(testId("initial-home-draft-pick", entry("notes.txt", "initial-home-draft-entry"))!)
  await click(testId("initial-home-review-submit")!)
  expect(sent.at(-1)).toEqual({ ...draftScope, action: "review", paths: ["notes.txt"] })

  expect(all("initial-home-exclusion").map((row) => row.dataset.path)).toEqual([".ssh"])
  const conflict = entry("README.txt", "initial-home-change")
  expect(conflict.dataset.picked).toBe("false")
  const submit = testId("initial-home-import-submit") as HTMLButtonElement
  expect(submit.disabled).toBe(true)
  expect(document.body.textContent).toContain(ACKNOWLEDGE)
  await click(testId("initial-home-acknowledge")!)
  await click(testId("initial-home-replace", conflict)!)
  expect(submit.disabled).toBe(true)
  await click(testId("initial-home-acknowledge")!)
  await click(submit)
  expect(sent.at(-1)).toEqual({ ...draftScope, action: "import", changes: [PROFILE, NOTES_CHANGE, README_CHANGE] })
  expect(all("initial-home-entry").map((row) => row.dataset.path)).toEqual(["notes.txt", "README.txt"])
})

test("a candidate's Initial home opens read-only from its sealed system, with warnings and exclusions shown first", async () => {
  const sent = await mount(() => ({ entries: [README, BASHRC, SSH] }))
  await openMenu(testId("template-system-menu")!)
  await click(testId("template-initial-home-view")!)
  expect(sent).toEqual([{ protocol: 1, template: TEMPLATE_ID, revision: REVISION, system: candidate.id, action: "list", area: "initial" }])
  const sheet = testId("initial-home-sheet")!
  expect(sheet.dataset.editable).toBe("false")
  expect(sheet.textContent).toContain(SEALED_READ)
  expect([testId("initial-home-new-file"), testId("initial-home-upload"), testId("initial-home-import")]).toEqual([null, null, null])
  expect(all("initial-home-attention-entry").map((row) => row.dataset.path)).toEqual([".bashrc", ".ssh"])
})

test("publishing names the Initial home it copies and that the draft's own home folder stays out", async () => {
  await mount(() => ({ entries: [] }))
  await click(testId("template-publish")!)
  const dialog = testId("template-publish-dialog")!
  expect(testId("template-publish-initial-home", dialog)!.textContent).toContain(INITIAL_HOME_PUBLISH)
  expect(dialog.textContent).toContain(DRAFT_HOME_EXCLUDED)
})
