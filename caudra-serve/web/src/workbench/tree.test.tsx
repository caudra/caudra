import { afterAll, afterEach, beforeAll, expect, jest, test } from "bun:test"
import { act, Profiler, useState } from "react"
import { toast } from "sonner"

import { activeTab, worktreeKey } from "@/center/model"
import * as icons from "#web/components/file-icon"
import { LONG_PRESS_MS } from "#web/lib/long-press"
import { SELF_NODE } from "@/lib/node"
import { undoHistory } from "@/lib/undo"
import { useApp, type AppStore } from "@/store"
import { hold, lift, type At } from "#web/test/touch"
import { NOTHING_SELECTED, SAME_ITEM, SELECT_A_FILE } from "@/workbench/compare"
import { COMPARE_LABELS } from "./compare-selection"
import type { HostedWorkbench } from "./editors"
import type { Document } from "@/workbench/model"
import type { Tree } from "@/workbench/schema"
import { mountInApp, unmountAll } from "./source-control/testing"
import { Listings } from "./listings"
import { UNSAVED_MOVE } from "./use-moves"
import { FileTree, HAS_NOTES, IGNORED, SHOW_NOTES_FILES } from "./tree"
import { EXPAND_ON_HOVER_MS } from "./uploads/use-drop"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const TARGET = "src/app/main.ts"
const entry = (path: string, kind: "file" | "directory") => ({ path, kind, symlink: false, bytes: 0, ignored: false })
const LISTINGS: Record<string, Tree> = {
  "": { entries: [entry("src", "directory"), entry("README.md", "file")], truncated: false },
  src: { entries: [entry("src/app", "directory"), entry("src/lib", "directory")], truncated: false },
  "src/app": { entries: [entry("src/app/view.ts", "file"), entry(TARGET, "file")], truncated: false },
  "src/lib": { entries: [], truncated: false },
}
const EMPTY: Tree = { entries: [], truncated: false }
const IMAGE = "shot.png"
const IMAGE_NOTES = "shot.png.caudra.json"
const NOTES_SETTING = "caudra-files-notes"
const VIEWPORT_PX = 600
const clientHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight")!

const AT: At = [40, 30]

beforeAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", { configurable: true, get: () => VIEWPORT_PX }) })
afterEach(() => {
  jest.useRealTimers()
  unmountAll()
  localStorage.removeItem(NOTES_SETTING)
})
afterAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", clientHeight) })

/** Lists a folder again, as the watch does once something in it changed. */
let relist = (_path: string, _tree: Tree) => undefined as void

/** The Files tree over a worktree whose folders list only once read, as the workbench reads them. */
function Files({ client = {}, documents = {} }: { client?: Partial<HostedWorkbench["client"]>; documents?: Record<string, Partial<Document>> }) {
  const [listings] = useState(() => new Listings({ "": LISTINGS[""]! }))
  relist = (path, tree) => listings.set(previous => ({ ...previous, [path]: tree }))
  const [expanded, setExpanded] = useState<Set<string>>(new Set())
  const current = useApp(state => {
    const tab = state.center.tabs[activeTab(state.center)]
    return tab?.kind === "file" && worktreeKey(tab) === worktreeKey(WORKTREE) ? tab.path : null
  })
  const loadChildren = async (path: string) => { await Promise.resolve(); listings.set(previous => ({ ...previous, [path]: LISTINGS[path] ?? EMPTY })) }
  const workbench = { listings, expanded, setExpanded, loadChildren, settle: async () => undefined, refresh: async () => undefined, status: null, documents }
  return <FileTree hosted={{ worktree: { id: "w1", root: "/repo" }, client, workbench } as unknown as HostedWorkbench} current={current} shown />
}

const item = (name: string) => [...document.querySelectorAll<HTMLElement>('[role="treeitem"]')].find(element => element.textContent === name)

test("a reveal opens the folders above the file, reading them, and selects the file the open tab holds", async () => {
  const { store } = await mountInApp(<Files />)
  expect(item("main.ts")).toBeUndefined()

  await act(async () => {
    store.getState().openFile(WORKTREE, TARGET)
    store.getState().revealInFiles(WORKTREE, TARGET)
  })

  expect(item("src")!.getAttribute("aria-expanded")).toBe("true")
  expect(item("app")!.getAttribute("aria-expanded")).toBe("true")
  expect(item("lib")!.getAttribute("aria-expanded")).toBe("false")
  const main = item("main.ts")!
  expect(main.getAttribute("aria-current")).toBe("true")
  expect(main.tabIndex).toBe(0)
})

test("switching to another file's tab opens the folders above it and selects it, leaving focus where it was", async () => {
  const { store } = await mountInApp(<Files />)
  const focused = document.activeElement

  await act(async () => { store.getState().openFile(WORKTREE, TARGET) })

  expect(item("app")!.getAttribute("aria-expanded")).toBe("true")
  const main = item("main.ts")!
  expect(main.getAttribute("aria-current")).toBe("true")
  expect(main.tabIndex).toBe(0)
  expect(document.activeElement).toBe(focused)
})

test("a folder listed again draws again only the rows whose entry changed", async () => {
  await mountInApp(<Files />)
  const drawn = jest.spyOn(icons, "FileTypeIcon")
  const [folder, file] = LISTINGS[""]!.entries
  await act(async () => relist("", { entries: [{ ...folder }, { ...file, bytes: file.bytes + 1 }], truncated: false }))
  expect(drawn.mock.calls.map(([props]) => props.path)).toEqual([file.path])
  drawn.mockRestore()
})

test("an ignored entry is listed greyed, and a screen reader hears that it is ignored", async () => {
  await mountInApp(<Files />)
  const [folder, file] = LISTINGS[""]!.entries
  await act(async () => relist("", { entries: [folder, { ...file, ignored: true }], truncated: false }))

  const row = (name: string) => item(name)!.closest("[data-tree-row]")!
  expect(item("README.md")!.getAttribute("aria-description")).toBe(IGNORED)
  expect(row("README.md").hasAttribute("data-ignored")).toBe(true)
  expect(item("src")!.hasAttribute("aria-description")).toBe(false)
  expect(row("src").hasAttribute("data-ignored")).toBe(false)
})

test("opening a folder draws again only the rows it adds or moves", async () => {
  await mountInApp(<Files />)
  await act(async () => item("src")!.click())
  await act(async () => item("README.md")!.click())
  const drawn = jest.spyOn(icons, "FileTypeIcon")

  await act(async () => { item("app")!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true })) })

  expect(drawn.mock.calls.map(([props]) => props.path).toSorted()).toEqual(["README.md", "src/app", "src/app/main.ts", "src/app/view.ts", "src/lib"])
  drawn.mockRestore()
})

test("opening a file from the tree draws the tree once", async () => {
  let commits = 0
  await mountInApp(<Profiler id="tree" onRender={() => { commits++ }}><Files /></Profiler>)
  await act(async () => item("src")!.click())
  commits = 0

  await act(async () => item("README.md")!.click())

  expect(item("README.md")!.getAttribute("aria-current")).toBe("true")
  expect(commits).toBe(1)
})

const menu = () => document.querySelector<HTMLElement>('[role="menu"]')
const menuItem = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(element => element.textContent === label)
const ROW_ITEMS = ["New file…", "New folder…", "Copy path", "Download", "Rename…", "Delete…"]
const DOWNLOAD_URL = "/f/self/worktrees/w1/download?path=src&ticket=t"

test.each<[string, At[], boolean]>([
  ["a finger resting on a row opens its menu", [AT], true],
  ["a finger that scrolls opens no menu", [AT, [AT[0], AT[1] + 20]], false],
])("%s", async (_, points, opens) => {
  jest.useFakeTimers()
  await mountInApp(<Files />)
  const finger = { target: item("README.md")! }
  await hold(points, finger)
  await act(async () => jest.advanceTimersByTime(LONG_PRESS_MS))
  await lift(points.at(-1)!, finger)

  expect(menu() !== null).toBe(opens)
})

test.each<[string, (row: HTMLElement) => Promise<void>]>([
  ["a right click", row => act(async () => { row.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 1, clientY: 1 })) })],
  ["the row's actions button", row => act(async () => {
    const button = row.parentElement!.querySelector<HTMLElement>('[aria-label="Actions for README.md"]')!
    button.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0, pointerType: "mouse" }))
  })],
  ["Shift+F10 on the focused row", row => act(async () => { row.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "F10", shiftKey: true })) })],
])("%s opens the row's menu, whose Rename asks for the new path", async (_, opening) => {
  await mountInApp(<Files />)
  await opening(item("README.md")!)

  expect(document.querySelectorAll('[role="menu"]')).toHaveLength(1)
  expect(ROW_ITEMS.every(label => menuItem(label))).toBe(true)
  await act(async () => menuItem("Rename…")!.click())
  expect(menu()).toBeNull()
  expect(document.querySelector('[role="dialog"]')?.textContent).toContain("Rename")
  expect(document.querySelector<HTMLInputElement>('[role="dialog"] input')!.value).toBe("README.md")
})

test.each<[string, string]>([
  ["README.md", "Download"],
  ["src", "Download as .zip"],
])("the menu of %s offers %s, which saves what its ticket opens", async (name, label) => {
  const downloadTicket = jest.fn(async () => ({ url: DOWNLOAD_URL, expiresAt: new Date().toISOString() }))
  const saved: string[] = []
  const click = jest.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) { saved.push(this.getAttribute("href")!) })
  await mountInApp(<Files client={{ downloadTicket }} />)
  await act(async () => { item(name)!.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 1, clientY: 1 })) })

  await act(async () => menuItem(label)!.click())

  click.mockRestore()
  expect(downloadTicket).toHaveBeenCalledWith(name)
  expect(saved).toEqual([DOWNLOAD_URL])
})

const rightClick = (target: Element) => act(async () => { target.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 1, clientY: 1 })) })
const ROOT_ITEMS = ["New file…", "New folder…", "Upload files…", "Upload folder…", "Download as .zip", "Copy full path", "Refresh", "Collapse all folders"]

test("a right click on the tree's empty space opens the tree's own menu", async () => {
  await mountInApp(<Files />)
  await rightClick(document.querySelector('[aria-label="File tree"]')!)

  expect(document.querySelectorAll('[role="menu"]')).toHaveLength(1)
  expect(ROOT_ITEMS.every(label => menuItem(label))).toBe(true)
  expect(menuItem("Rename…")).toBeUndefined()
})

test("a file with notes shows a badge, and its notes file is listed only once the tree's menu shows notes files", async () => {
  await mountInApp(<Files />)
  await act(async () => relist("", { entries: [entry(IMAGE, "file"), entry(IMAGE_NOTES, "file")], truncated: false }))
  expect(item(IMAGE)!.querySelector(`[aria-label="${HAS_NOTES}"]`)).not.toBeNull()
  expect(item(IMAGE_NOTES)).toBeUndefined()

  await rightClick(document.querySelector('[aria-label="File tree"]')!)
  await act(async () => [...document.querySelectorAll<HTMLElement>('[role="menuitemcheckbox"]')].find(element => element.textContent === SHOW_NOTES_FILES)!.click())

  expect(item(IMAGE_NOTES)).toBeDefined()
})

test.each<[string, boolean]>([
  ["src", true],
  ["README.md", false],
])("the menu of %s offers uploads into it: %p", async (name, offered) => {
  await mountInApp(<Files />)
  await rightClick(item(name)!)
  expect(menuItem("Upload files…") !== undefined).toBe(offered)
  expect(menuItem("Upload folder…") !== undefined).toBe(offered)
})

test("files picked into a folder that already holds one of them ask once whether to replace it", async () => {
  const uploadCheck = jest.fn(async (_paths: string[]) => ({ existing: ["src/README.md"], blocked: [] }))
  await mountInApp(<Files client={{ uploadCheck }} />)
  await rightClick(item("src")!)
  await act(async () => menuItem("Upload files…")!.click())
  const input = document.querySelector<HTMLInputElement>('input[aria-label="Files to upload"]')!
  Object.defineProperty(input, "files", { configurable: true, value: [new File(["a"], "README.md"), new File(["b"], "new.md")] })
  await act(async () => { input.dispatchEvent(new Event("change", { bubbles: true })) })

  expect(uploadCheck).toHaveBeenCalledWith(["src/README.md", "src/new.md"])
  const dialog = document.querySelector('[role="alertdialog"]')!
  expect(dialog.textContent).toContain("A file already exists in src")
  expect(dialog.querySelector('[aria-label="Files already there"]')!.textContent).toBe("src/README.md")
  await act(async () => [...dialog.querySelectorAll("button")].find(button => button.textContent === "Cancel")!.click())
  expect(document.querySelector('[role="alertdialog"]')).toBeNull()
})

/** A drag event of files from the desktop, held over or dropped on `target`. */
function drag(type: "dragover" | "drop", target: Element, names: string[]) {
  const entries = names.map(name => ({ name, isFile: true, isDirectory: false, file: (done: (file: File) => void) => done(new File([name], name)) }))
  const event = new Event(type, { bubbles: true, cancelable: true })
  Object.defineProperty(event, "dataTransfer", { value: { types: ["Files"], dropEffect: "none", files: [], items: entries.map(entry => ({ kind: "file", webkitGetAsEntry: () => entry })) } })
  return act(async () => { target.dispatchEvent(event) })
}
const rowOf = (name: string) => item(name)!.closest<HTMLElement>("[data-tree-row]")!

test("files held over a folder mark it, and dropped there go to it", async () => {
  const uploadCheck = jest.fn(async (_paths: string[]) => ({ existing: ["src/a.txt"], blocked: [] }))
  await mountInApp(<Files client={{ uploadCheck }} />)
  await drag("dragover", item("src")!, ["a.txt"])
  expect(rowOf("src").dataset.drop).toBe("target")
  await drag("drop", item("src")!, ["a.txt"])
  await act(async () => { await Promise.resolve() })

  expect(rowOf("src").dataset.drop).toBeUndefined()
  expect(uploadCheck).toHaveBeenCalledWith(["src/a.txt"])
})

test.each<[string, () => Element, string]>([
  ["a file's row", () => item("README.md")!, "a.txt"],
  ["the empty space", () => document.querySelector('[aria-label="File tree"]')!, "a.txt"],
])("files dropped on %s at the top go to the root", async (_, target, expected) => {
  const uploadCheck = jest.fn(async (_paths: string[]) => ({ existing: [expected], blocked: [] }))
  await mountInApp(<Files client={{ uploadCheck }} />)
  await drag("dragover", target(), ["a.txt"])
  expect(document.querySelector('[aria-label="File tree"]')!.getAttribute("data-drop")).toBe("root")
  await drag("drop", target(), ["a.txt"])
  await act(async () => { await Promise.resolve() })
  expect(uploadCheck).toHaveBeenCalledWith([expected])
})

test("files held over a closed folder open it after a moment", async () => {
  jest.useFakeTimers()
  await mountInApp(<Files />)
  await drag("dragover", item("src")!, ["a.txt"])
  expect(item("src")!.getAttribute("aria-expanded")).toBe("false")
  await act(async () => jest.advanceTimersByTime(EXPAND_ON_HOVER_MS))
  expect(item("src")!.getAttribute("aria-expanded")).toBe("true")
})

/** Drags the row `from` over `to`, as a browser fires the events, and answers the effect the last hold showed. */
async function dragRow(from: string, to: () => Element, { drop = true, ...keys }: { drop?: boolean; ctrlKey?: boolean } = {}) {
  const types: string[] = []
  const dataTransfer = { types, dropEffect: "none", effectAllowed: "none", setData: (type: string) => { types.push(type) }, setDragImage: () => undefined }
  const fire = (type: string, target: Element) => act(async () => {
    const event = new MouseEvent(type, { bubbles: true, cancelable: true, ...keys })
    Object.defineProperty(event, "dataTransfer", { value: dataTransfer })
    target.dispatchEvent(event)
  })
  const source = rowOf(from)
  await fire("dragstart", source)
  await fire("dragover", to())
  if (drop && dataTransfer.dropEffect !== "none") await fire("drop", to())
  await fire("dragend", source)
  return dataTransfer.dropEffect
}
const root = () => document.querySelector('[aria-label="File tree"]')!
const alertButton = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="alertdialog"] button')].find(button => button.textContent === label)!
/** A client that lists {@link LISTINGS} and records what it is asked to move and copy. */
function movingClient() {
  const asked: unknown[][] = []
  const record = (name: string) => async (...args: unknown[]) => { asked.push([name, ...args]) }
  const client = { tree: async (path = "") => LISTINGS[path]!, rename: record("rename"), copy: record("copy") }
  return { asked, client }
}

test("a picked row drags every picked row, into the folder of the file under the pointer", async () => {
  const { asked, client } = movingClient()
  await mountInApp(<Files client={client} />)
  await click("src")
  await click("app")
  await click("lib")
  await click("README.md", { ctrlKey: true })

  await dragRow("lib", () => item("main.ts")!)

  expect(asked).toEqual([["rename", "src/lib", "src/app/lib", false], ["rename", "README.md", "src/app/README.md", false]])
})

test("a row that is not picked drags alone, and Ctrl copies it", async () => {
  const { asked, client } = movingClient()
  await mountInApp(<Files client={client} />)
  await click("src")
  expect(await dragRow("README.md", () => item("src")!, { ctrlKey: true })).toBe("copy")
  expect(asked).toEqual([["copy", "README.md", "src/README.md", false]])
})

test("a copy dropped into its own folder takes a free name", async () => {
  const { asked, client } = movingClient()
  await mountInApp(<Files client={client} />)
  await dragRow("README.md", root, { ctrlKey: true })
  expect(asked).toEqual([["copy", "README.md", "README copy.md", false]])
})

test.each<[string, string, () => Element]>([
  ["a folder over a folder in it", "src", () => item("app")!],
  ["a folder over itself", "src", () => item("src")!],
  ["a file over the folder it is in", "README.md", root],
])("%s shows no target and moves nothing", async (_, from, to) => {
  const { asked, client } = movingClient()
  await mountInApp(<Files client={client} />)
  await click("src")
  expect(await dragRow(from, to)).toBe("none")
  expect(document.querySelector('[data-drop]')).toBeNull()
  expect(asked).toEqual([])
})

test("a moved file's tab stays open on it, and Undo moves both back", async () => {
  const { asked, client } = movingClient()
  const { store } = await mountInApp(<Files client={client} />)
  const open = () => Object.values(store.getState().center.tabs).flatMap(tab => tab.kind === "file" ? [tab.path] : [])
  await act(async () => { store.getState().openFile(WORKTREE, "README.md") })

  await dragRow("README.md", () => item("src")!)
  expect(open()).toEqual(["src/README.md"])
  await act(() => undoHistory.undo())

  expect(asked).toEqual([["rename", "README.md", "src/README.md", false], ["rename", "src/README.md", "README.md", false]])
  expect(open()).toEqual(["README.md"])
})

test.each<[string, unknown[][]]>([
  ["Replace", [["rename", "src/app", "app", true], ["rename", "src/lib", "lib", false]]],
  ["Skip existing", [["rename", "src/lib", "lib", false]]],
  ["Cancel", []],
])("a name in the way asks once before anything moves, and %s does as it says", async (choice, expected) => {
  const { asked, client } = movingClient()
  const taken = { entries: [...LISTINGS[""]!.entries, entry("app", "directory")], truncated: false }
  await mountInApp(<Files client={{ ...client, tree: async () => taken }} />)
  await click("src")
  await click("app")
  await click("lib", { ctrlKey: true })
  await dragRow("lib", root)

  expect(asked).toEqual([])
  expect(document.querySelector('[role="alertdialog"]')!.textContent).toContain("An item already exists in repo")
  await act(async () => alertButton(choice).click())
  expect(asked).toEqual(expected)
})

test("a file with unsaved edits stays where it is", async () => {
  const { asked, client } = movingClient()
  const refused = jest.spyOn(toast, "error")
  await mountInApp(<Files client={client} documents={{ "README.md": { path: "README.md", saving: true } }} />)
  await dragRow("README.md", () => item("src")!)
  expect(asked).toEqual([])
  expect(refused).toHaveBeenCalledWith(UNSAVED_MOVE)
  refused.mockRestore()
})

const click = (name: string, keys: MouseEventInit = {}) => act(async () => { item(name)!.dispatchEvent(new MouseEvent("click", { bubbles: true, ...keys })) })
const press = (name: string, key: string, keys: KeyboardEventInit = {}) => act(async () => { item(name)!.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, key, ...keys })) })
const selectedNames = () => [...document.querySelectorAll('[role="treeitem"][aria-selected="true"]')].map(element => element.textContent)
const dialog = () => document.querySelector<HTMLElement>('[role="dialog"], [role="alertdialog"]')

test("Ctrl and Shift clicks pick rows without opening them", async () => {
  const { store } = await mountInApp(<Files />)
  await click("src")
  await click("README.md", { ctrlKey: true })
  expect(selectedNames()).toEqual(["src", "README.md"])

  await click("app", { metaKey: true })
  await click("app", { ctrlKey: true })
  expect(item("app")!.getAttribute("aria-expanded")).toBe("false")
  await click("lib", { shiftKey: true })
  expect(selectedNames()).toEqual(["app", "lib"])
  await click("README.md", { ctrlKey: true, shiftKey: true })
  expect(selectedNames()).toEqual(["app", "lib", "README.md"])
  expect(Object.values(store.getState().center.tabs).some(tab => tab.kind === "file")).toBe(false)

  await click("lib")
  expect(selectedNames()).toEqual(["lib"])
})

test("the menu of a picked row acts on every picked row, deleting the deepest first", async () => {
  const deleted: string[] = []
  await mountInApp(<Files client={{ delete: async (path: string) => { deleted.push(path) } }} />)
  await click("src")
  await click("lib", { ctrlKey: true })
  await rightClick(item("lib")!)

  expect(menu()!.textContent).toContain("2 items selected")
  expect(["Copy paths", "Delete…"].every(label => menuItem(label))).toBe(true)
  expect(menuItem("Rename…")).toBeUndefined()
  await act(async () => menuItem("Delete…")!.click())
  expect(dialog()!.textContent).toContain("2 items will be deleted permanently")
  await act(async () => [...dialog()!.querySelectorAll("button")].find(button => button.textContent === "Delete")!.click())

  expect(deleted).toEqual(["src/lib", "src"])
})

test("the menu of a row outside the picked ones acts on that row alone", async () => {
  await mountInApp(<Files />)
  await click("src")
  await click("lib", { ctrlKey: true })
  await rightClick(item("README.md")!)
  expect(menuItem("Rename…")).toBeDefined()
})

const VIEW = "src/app/view.ts"
const shownTab = (store: AppStore, kind: string) => Object.values(store.getState().center.tabs).find(tab => tab.kind === kind)
const disabled = (label: string) => menuItem(label)!.hasAttribute("data-disabled")
const openApp = async () => { await click("src"); await click("app") }
/** Picks `label` from the menu of the row named `name`, or of the tree's empty space when null. */
async function fromMenu(name: string | null, label: string) {
  await rightClick(name === null ? document.querySelector('[aria-label="File tree"]')! : item(name)!)
  await act(async () => menuItem(label)!.click())
}

test("Compare with selected is left out until something is selected", async () => {
  await mountInApp(<Files />)
  await rightClick(item("README.md")!)
  expect(menuItem(COMPARE_LABELS.withSelected)).toBeUndefined()
  expect(menu()!.textContent).not.toContain(NOTHING_SELECTED)
})

test.each<[string, string, string]>([
  ["a file with a folder selected", "src", SELECT_A_FILE],
  ["the file selected", "README.md", SAME_ITEM],
])("Compare with selected is off for %s, saying why", async (_, selected, reason) => {
  await mountInApp(<Files />)
  await fromMenu(selected, COMPARE_LABELS.select)
  await rightClick(item("README.md")!)
  expect(disabled(COMPARE_LABELS.withSelected)).toBe(true)
  expect(menu()!.textContent).toContain(reason)
})

test("a file selected for compare opens as the old side of a diff with the file compared", async () => {
  const { store } = await mountInApp(<Files />)
  await openApp()
  await fromMenu("view.ts", COMPARE_LABELS.select)
  expect(store.getState().compareSelection).toMatchObject({ path: VIEW, kind: "file", label: "view.ts (Working tree)" })

  await fromMenu("main.ts", COMPARE_LABELS.withSelected)

  expect(shownTab(store, "diff")).toEqual({ kind: "diff", ...WORKTREE, path: TARGET, target: "compare", from: VIEW, label: "view.ts (Working tree) ↔ main.ts (Working tree)" })
})

test("a folder selected for compare opens a direct compare tab with the folder compared, and the root with the root menu", async () => {
  const { store } = await mountInApp(<Files />)
  await click("src")
  await fromMenu("src", COMPARE_LABELS.select)
  await fromMenu("lib", COMPARE_LABELS.withSelected)
  await fromMenu(null, COMPARE_LABELS.withSelected)

  const compared = Object.values(store.getState().center.tabs).flatMap(tab => tab.kind === "compare" ? [{ base: tab.base, head: tab.head, direct: tab.direct }] : [])
  expect(compared).toEqual([{ base: { path: "src" }, head: { path: "src/lib" }, direct: true }, { base: { path: "src" }, head: {}, direct: true }])
})

test("Compare selected compares two picked rows of one kind, the first picked as the old side", async () => {
  const { store } = await mountInApp(<Files />)
  await openApp()
  await click("main.ts")
  await click("view.ts", { ctrlKey: true })
  await rightClick(item("view.ts")!)
  await act(async () => menuItem(COMPARE_LABELS.selected)!.click())
  expect(shownTab(store, "diff")).toMatchObject({ path: VIEW, from: TARGET, target: "compare" })

  await click("README.md")
  await click("lib", { ctrlKey: true })
  await rightClick(item("lib")!)
  expect(menu()!.textContent).toContain("2 items selected")
  expect(menuItem(COMPARE_LABELS.selected)).toBeUndefined()
})

test("Compare with revision asks for the revision to compare the row with", async () => {
  const { store } = await mountInApp(<Files />)
  await fromMenu("src", COMPARE_LABELS.withRevision)
  expect(store.getState().comparingRevision).toEqual({ worktree: WORKTREE, path: "src", kind: "folder" })
})

test("the keyboard extends, picks all, narrows and deletes the picked rows", async () => {
  await mountInApp(<Files />)
  await click("src")
  await press("src", "ArrowDown", { shiftKey: true })
  await press("app", "ArrowDown", { shiftKey: true })
  expect(selectedNames()).toEqual(["src", "app", "lib"])

  await press("lib", "Escape")
  expect(selectedNames()).toEqual(["lib"])
  await press("lib", "ArrowUp")
  expect(selectedNames()).toEqual(["app"])
  await press("app", "a", { ctrlKey: true })
  expect(selectedNames()).toEqual(["src", "app", "lib", "README.md"])

  await press("app", "Delete")
  expect(dialog()!.textContent).toContain("4 items will be deleted permanently")
})
