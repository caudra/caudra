import { afterAll, afterEach, beforeAll, expect, jest, test } from "bun:test"
import { act, useState } from "react"

import { activeTab, worktreeKey } from "@/center/model"
import { LONG_PRESS_MS } from "@/lib/long-press"
import { SELF_NODE } from "@/lib/node"
import { useApp } from "@/store"
import { hold, lift, type At } from "@/test/touch"
import type { HostedWorkbench } from "./editors"
import type { Tree } from "./schema"
import { mountInApp, unmountAll } from "./source-control/testing"
import { FileTree } from "./tree"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const TARGET = "src/app/main.ts"
const entry = (path: string, kind: "file" | "directory") => ({ path, kind, symlink: false, bytes: 0 })
const LISTINGS: Record<string, Tree> = {
  "": { entries: [entry("src", "directory"), entry("README.md", "file")], truncated: false },
  src: { entries: [entry("src/app", "directory"), entry("src/lib", "directory")], truncated: false },
  "src/app": { entries: [entry("src/app/view.ts", "file"), entry(TARGET, "file")], truncated: false },
}
const VIEWPORT_PX = 600
const clientHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight")!

const AT: At = [40, 30]

beforeAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", { configurable: true, get: () => VIEWPORT_PX }) })
afterEach(() => {
  jest.useRealTimers()
  unmountAll()
})
afterAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", clientHeight) })

/** The Files tree over a worktree whose folders list only once read, as the workbench reads them. */
function Files() {
  const [children, setChildren] = useState<Record<string, Tree>>({ "": LISTINGS[""]! })
  const [expanded, setExpanded] = useState<Set<string>>(new Set())
  const current = useApp(state => {
    const tab = state.center.tabs[activeTab(state.center)]
    return tab?.kind === "file" && worktreeKey(tab) === worktreeKey(WORKTREE) ? tab.path : null
  })
  const loadChildren = async (path: string) => { await Promise.resolve(); setChildren(previous => ({ ...previous, [path]: LISTINGS[path]! })) }
  const workbench = { children, expanded, setExpanded, loadChildren, includeIgnored: false, setIncludeIgnored: () => undefined, status: null, documents: {} }
  return <FileTree hosted={{ worktree: { id: "w1", root: "/repo" }, client: {}, workbench } as unknown as HostedWorkbench} current={current} shown />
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

const fileActions = () => document.querySelector('[aria-label="File actions"]')

test.each<[string, At[], boolean]>([
  ["a finger resting on a row opens its actions, and the tap it lifts with opens no file", [AT], true],
  ["a finger that scrolls opens no actions", [AT, [AT[0], AT[1] + 20]], false],
])("%s", async (_, points, opens) => {
  jest.useFakeTimers()
  const { store } = await mountInApp(<Files />)
  const finger = { target: item("README.md")! }
  await hold(points, finger)
  await act(async () => jest.advanceTimersByTime(LONG_PRESS_MS))
  await lift(points.at(-1)!, finger)
  await act(async () => item("README.md")!.click())

  expect(fileActions()?.textContent?.includes("README.md") ?? false).toBe(opens)
  expect(Object.values(store.getState().center.tabs).some(tab => tab.kind === "file")).toBe(!opens)
})
