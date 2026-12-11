import { afterEach, beforeEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { SELF_NODE } from "@/lib/node"
import { parentPath } from "@/lib/paths"
import { foldersPath, type Folders, type Project } from "@/projects/api"
import { FolderPicker } from "#web/projects/folder-picker"
import { CREATE_AND, HOME, INIT_GIT, NEW_FOLDER, NO_FOLDERS, noFolderYet, OPEN, PROJECT_BADGE } from "#web/projects/folder-words"
import { createAppStore, StoreContext, type AppStore } from "@/store"

const HOME_DIR = "/home/me"
const CODE = "/home/me/code"
const APP = "/home/me/code/app"
const ELSEWHERE = "/srv/site"
const MANY = "/srv/many"
const NEW_INNER = "/home/me/new/inner"
const FRESH = "/home/me/fresh"
const TYPED_CODE = "/home/me/co"
const TYPED_ALPHA = "/srv/many/a"
const SHARED_ALPHA = "/srv/many/alp"
const NOT_FOUND = 404
const TYPED_HOME = "~/code"
const DOTTED = "/home/me/.local"
const HIDDEN_KEY = "caudra-folders-hidden"
const UNREADABLE = "/home/me/code cannot be read: Permission denied"
const REFUSED = "/home/me is already listed"
const FORBIDDEN = 403
const ACTION = "Add"
const PICKER = '[data-testid="folder-picker"]'
const ROW = '[data-testid="folder-row"]'
const SHORTCUT = '[data-testid="folder-shortcut"]'
const PICK = '[data-testid="folder-pick"]'
const PATH_INPUT = '[data-testid="folder-path"]'
const NAME_INPUT = '[data-testid="folder-name"]'
const NEW_BUTTON = '[data-testid="folder-new"]'
const GIT_BOX = '[data-testid="folder-git"]'
const ROW_ACTION = '[data-testid="folder-row-action"]'
const MISSING = '[data-testid="folder-missing"]'
const BADGE = '[data-testid="folder-project"]'
const ALERT = `${PICKER} [role="alert"]`
const SUBFOLDERS: Record<string, Folders["folders"]> = {
  [HOME_DIR]: [{ name: "code", repository: false }],
  [CODE]: [{ name: "app", repository: true }],
  [APP]: [],
  [MANY]: ["alpha", "alpine", "beta"].map((name) => ({ name, repository: false })),
}
const project = (root: string): Project => ({ id: root, root, name: root, worktrees: null, sessions: [] })

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

beforeEach(() => localStorage.clear())

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function folders(path: string): Folders {
  return { path, parent: path === HOME_DIR ? null : parentPath(path), repository: false, folders: SUBFOLDERS[path] ?? [], truncated: false, home: HOME_DIR, roots: null }
}

type Answer = (path: string | null, hidden: string | null) => Response | Promise<Response>

const listed = (path: string | null) => Response.json(folders(path ?? HOME_DIR))
const absent = (path: string) => Response.json({ error: `${path} does not exist`, missing: path }, { status: NOT_FOUND })

/** A store whose node answers each listing with `answer` and creates each
 * folder it is asked to, and the listings and creations it was asked for. */
function foldersStore(answer: Answer = listed) {
  const asked: { path: string | null; hidden: string | null }[] = []
  const created: string[] = []
  const store = createAppStore({
    fetch: (async (path: string, init?: RequestInit) => {
      const url = new URL(path, "http://localhost")
      if (url.pathname !== foldersPath()) return Response.json([])
      if (init?.method === "POST") {
        const { path: made } = JSON.parse(String(init.body)) as { path: string }
        created.push(made)
        return Response.json(folders(made), { status: 201 })
      }
      const request = { path: url.searchParams.get("path"), hidden: url.searchParams.get("hidden") }
      asked.push(request)
      return answer(request.path, request.hidden)
    }) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  return { store, asked, created }
}

const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)))

type Pick = (path: string, git: boolean) => Promise<string | null>

async function shown(store: AppStore, pick: Pick = async () => null, options: { listed?: string[] } = {}) {
  const close = mock(() => undefined)
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <FolderPicker
          node={SELF_NODE}
          title="Add project"
          action={ACTION}
          pick={pick}
          close={close}
          offerGit
          isListed={(path) => options.listed?.includes(path) ?? false}
        />
      </StoreContext.Provider>
    )
  )
  await settle()
  return close
}

async function click(element: Element | null | undefined) {
  expect(element).toBeInstanceOf(HTMLElement)
  act(() => (element as HTMLElement).click())
  await settle()
}

async function press(element: Element | null, key: string) {
  expect(element).toBeInstanceOf(HTMLElement)
  act(() => {
    element!.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }))
  })
  await settle()
}

async function type(text: string, field = PATH_INPUT) {
  const input = document.querySelector(field) as HTMLInputElement
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

async function submit() {
  act(() => (document.querySelector(PATH_INPUT) as HTMLInputElement).form!.requestSubmit())
  await settle()
}

const rows = () => [...document.querySelectorAll(ROW)].map((row) => row.textContent)
const crumb = (name: string) => [...document.querySelectorAll(`${PICKER} nav button`)].find((button) => button.textContent === name)
const up = () => document.querySelector(`${PICKER} button[aria-label="Up"]`)

test("the first listing asks for no path, and a row, the breadcrumb, and Up step through folders", async () => {
  const { store, asked } = foldersStore()
  await shown(store)

  expect(asked[0]).toEqual({ path: null, hidden: "false" })
  expect(rows()).toEqual(["code"])
  expect(document.querySelector(ROW)?.hasAttribute("data-repository")).toBe(false)
  await click(document.querySelector(ROW))
  await click(document.querySelector(ROW))
  expect(document.querySelector(PICKER)?.textContent).toContain(NO_FOLDERS)
  expect(document.querySelector(PICK)?.textContent).toBe(`${ACTION} app`)

  await click(crumb("code"))
  expect(rows()).toEqual(["app"])
  expect(document.querySelector(ROW)?.hasAttribute("data-repository")).toBe(true)
  await click(up())
  expect(asked.map((request) => request.path)).toEqual([null, CODE, APP, CODE, HOME_DIR])
  expect((up() as HTMLButtonElement).disabled).toBe(true)
})

test("the shortcuts hold home and the folders of the listed projects, each once", async () => {
  const { store } = foldersStore()
  store.setState({ projectTree: [project(APP), project(`${CODE}/site`), project(`${ELSEWHERE}/web`)] })
  await shown(store)

  expect([...document.querySelectorAll(SHORTCUT)].map((shortcut) => shortcut.textContent)).toEqual([HOME, CODE, ELSEWHERE])
})

test("show hidden lists the folder again with hidden folders, and this browser remembers it", async () => {
  const { store, asked } = foldersStore()
  await shown(store)
  await click(document.querySelector(ROW))

  await click(document.querySelector(`${PICKER} input[type="checkbox"]`))

  expect(asked.at(-1)).toEqual({ path: CODE, hidden: "true" })
  expect(localStorage.getItem(HIDDEN_KEY)).toBe("true")
})

test("a refused listing says why and keeps the folder shown", async () => {
  const { store } = foldersStore((path) => (path === CODE ? new Response(`${UNREADABLE}\n`, { status: FORBIDDEN }) : listed(path)))
  await shown(store)

  await click(document.querySelector(ROW))

  expect(document.querySelector(ALERT)?.textContent).toBe(UNREADABLE)
  expect(rows()).toEqual(["code"])
})

test("an answer that arrives after a later one is ignored", async () => {
  let late!: (response: Response) => void
  const { store } = foldersStore((path) => (path === CODE ? new Promise((resolve) => (late = resolve)) : listed(path)))
  await shown(store)

  act(() => (document.querySelector(ROW) as HTMLElement).click())
  await click(crumb("/"))
  await act(async () => late(listed(CODE)))

  expect((document.querySelector('[data-testid="folder-path"]') as HTMLInputElement).value).toBe("/")
})

test.each([
  { refusal: null, open: false },
  { refusal: REFUSED, open: true },
])("the action sends the folder shown, and stays open saying why when refused: %j", async ({ refusal, open }) => {
  const { store } = foldersStore()
  const pick = mock(async (_path: string, _git: boolean) => refusal)
  const close = await shown(store, pick)

  await click(document.querySelector(PICK))

  expect(pick.mock.calls).toEqual([[HOME_DIR, false]])
  expect(close.mock.calls.length).toBe(open ? 0 : 1)
  expect(document.querySelector(ALERT)?.textContent ?? null).toBe(refusal)
})

test("an edited path is listed first and sent as the server names it", async () => {
  const { store, asked } = foldersStore((path) => listed(path === TYPED_HOME ? CODE : path))
  const pick = mock(async (_path: string, _git: boolean) => null)
  await shown(store, pick)

  await type(TYPED_HOME)
  expect(document.querySelector(PICK)?.textContent).toBe(`${ACTION} code`)
  await click(document.querySelector(PICK))

  expect(asked.at(-1)?.path).toBe(TYPED_HOME)
  expect(pick.mock.calls).toEqual([[CODE, false]])
})

test("an edited path that does not list is not sent, and the browser says why", async () => {
  const { store } = foldersStore((path) => (path === CODE ? new Response(`${UNREADABLE}\n`, { status: FORBIDDEN }) : listed(path)))
  const pick = mock(async (_path: string, _git: boolean) => null)
  const close = await shown(store, pick)

  await type(CODE)
  await click(document.querySelector(PICK))

  expect(pick.mock.calls).toEqual([])
  expect(close.mock.calls.length).toBe(0)
  expect(document.querySelector(ALERT)?.textContent).toBe(UNREADABLE)
})

test("a path through a dot folder lists its dot folders without remembering it, and unticking hides them", async () => {
  const { store, asked } = foldersStore()
  await shown(store)
  const checkbox = () => document.querySelector(`${PICKER} input[type="checkbox"]`) as HTMLInputElement

  await type(DOTTED)
  await submit()

  expect(asked.at(-1)).toEqual({ path: DOTTED, hidden: "true" })
  expect(checkbox().checked).toBe(true)
  expect(localStorage.getItem(HIDDEN_KEY)).toBeNull()
  await click(checkbox())
  expect(asked.at(-1)).toEqual({ path: DOTTED, hidden: "false" })
  expect(checkbox().checked).toBe(false)
  await click(crumb("me"))
  expect(asked.at(-1)).toEqual({ path: HOME_DIR, hidden: "false" })
})

const gitBox = () => document.querySelector(GIT_BOX) as HTMLInputElement | null
const missingStore = () => foldersStore((path) => (path === NEW_INNER ? absent(NEW_INNER) : listed(path)))

test.each([
  { untick: false, git: true },
  { untick: true, git: false },
])("a typed path that does not exist turns the action into creating it, git ticked: %j", async ({ untick, git }) => {
  const { store, created } = missingStore()
  const pick = mock(async (_path: string, _git: boolean) => null)
  const close = await shown(store, pick)

  await type(NEW_INNER)
  await click(document.querySelector(PICK))
  expect(pick.mock.calls).toEqual([])
  expect(created).toEqual([])
  expect(document.querySelector(MISSING)?.textContent).toBe(noFolderYet(NEW_INNER))
  expect(document.querySelector(ALERT)).toBeNull()
  expect(document.querySelector(PICK)?.textContent).toBe(`${CREATE_AND} ${ACTION.toLowerCase()} inner`)
  expect(gitBox()?.checked).toBe(true)
  expect(gitBox()?.parentElement?.textContent).toBe(INIT_GIT)
  if (untick) await click(gitBox())
  await click(document.querySelector(PICK))

  expect(created).toEqual([NEW_INNER])
  expect(pick.mock.calls).toEqual([[NEW_INNER, git]])
  expect(close.mock.calls.length).toBe(1)
})

test("editing a path that does not exist leaves the missing state", async () => {
  const { store } = missingStore()
  await shown(store)

  await type(NEW_INNER)
  await submit()
  await type(CODE)

  expect(document.querySelector(MISSING)).toBeNull()
  expect(document.querySelector(PICK)?.textContent).toBe(`${ACTION} code`)
  expect(gitBox()).toBeNull()
})

test("new folder creates a folder in the one shown and opens it, offering git", async () => {
  const { store, created } = foldersStore()
  const pick = mock(async (_path: string, _git: boolean) => null)
  await shown(store, pick)
  expect(gitBox()).toBeNull()

  await click(document.querySelector(NEW_BUTTON))
  await type("fresh", NAME_INPUT)
  await act(async () => (document.querySelector(NAME_INPUT) as HTMLInputElement).form!.requestSubmit())
  await settle()

  expect(created).toEqual([FRESH])
  expect(document.querySelector(NAME_INPUT)).toBeNull()
  expect((document.querySelector(PATH_INPUT) as HTMLInputElement).value).toBe(FRESH)
  expect(gitBox()?.checked).toBe(true)
  await click(document.querySelector(PICK))
  expect(pick.mock.calls).toEqual([[FRESH, true]])
})

test("Escape while naming a new folder closes the name field and keeps the dialog", async () => {
  const { store, created } = foldersStore()
  const close = await shown(store)

  await click(document.querySelector(NEW_BUTTON))
  expect(document.querySelector(NEW_BUTTON)?.getAttribute("aria-label")).toBe(NEW_FOLDER)
  await press(document.querySelector(NAME_INPUT), "Escape")

  expect(document.querySelector(NAME_INPUT)).toBeNull()
  expect(document.querySelector(PICKER)).not.toBeNull()
  expect(close.mock.calls.length).toBe(0)
  expect(created).toEqual([])
})

test("a folder that is a project already shows so, and opens rather than adds", async () => {
  const { store } = foldersStore()
  await shown(store, undefined, { listed: [CODE] })

  expect(document.querySelector(ROW)?.querySelector(BADGE)?.textContent).toBe(PROJECT_BADGE)
  expect(document.querySelector(ROW_ACTION)?.textContent).toBe(OPEN)
  expect(document.querySelector(ROW_ACTION)?.getAttribute("aria-label")).toBe(`${OPEN} code`)
  expect(document.querySelector(PICK)?.textContent).toBe(`${ACTION} me`)
  await click(document.querySelector(ROW))
  expect(document.querySelector(PICK)?.textContent).toBe(`${OPEN} code`)
})

test("a row's own button picks its folder without opening it", async () => {
  const { store, asked } = foldersStore()
  const pick = mock(async (_path: string, _git: boolean) => null)
  const close = await shown(store, pick)
  expect(document.querySelector(ROW_ACTION)?.textContent).toBe(ACTION)

  await click(document.querySelector(ROW_ACTION))

  expect(pick.mock.calls).toEqual([[CODE, false]])
  expect(asked.map((request) => request.path)).toEqual([null])
  expect(close.mock.calls.length).toBe(1)
})

test("the arrow keys, Home and End move between rows, and Down leaves the path field for the first", async () => {
  const { store } = foldersStore()
  await shown(store)
  await type(MANY)
  await submit()
  const focused = () => document.activeElement?.textContent
  const field = document.querySelector(PATH_INPUT) as HTMLInputElement
  act(() => field.focus())

  await press(field, "ArrowDown")
  expect(focused()).toBe("alpha")
  await press(document.activeElement, "ArrowDown")
  expect(focused()).toBe("alpine")
  await press(document.activeElement, "End")
  expect(focused()).toBe("beta")
  await press(document.activeElement, "ArrowDown")
  expect(focused()).toBe("beta")
  await press(document.activeElement, "ArrowUp")
  expect(focused()).toBe("alpine")
  await press(document.activeElement, "Home")
  expect(focused()).toBe("alpha")
})

test.each([
  { typed: TYPED_CODE, completed: `${CODE}/`, rows: ["app"] },
  { typed: TYPED_ALPHA, completed: SHARED_ALPHA, rows: ["alpha", "alpine", "beta"] },
])("Tab completes the folder name typed: $typed", async ({ typed, completed, rows: expected }) => {
  const { store } = foldersStore()
  await shown(store)
  await type(typed)

  await press(document.querySelector(PATH_INPUT), "Tab")

  expect((document.querySelector(PATH_INPUT) as HTMLInputElement).value).toBe(completed)
  expect(rows()).toEqual([...expected])
})
