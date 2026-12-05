import { afterEach, expect, spyOn, test } from "bun:test"
import { act } from "react"

import { tabId, worktreeKey, type WorktreeTab } from "@/center/model"
import { fallbackStructure } from "#web/diff/model"
import { maxWidthQuery, SMALL_SCREEN_PX } from "#web/lib/breakpoints"
import { SELF_NODE } from "@/lib/node"
import type { GitStatus } from "@/workbench/schema"
import DiffTab from "./diff-tab"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "./editors"
import { AFTER, BEFORE, NO_FILE, SHOWN_SIDE } from "./rendered-diff"
import { DIFF_VIEW, RENDERED_DIFF, setDiffView, TEXT_DIFF } from "./rendered-diff-setting"
import { mountInApp, unmountAll } from "./source-control/testing"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const MARKDOWN = "docs/README.md"
const PAGE = "site/index.html"
const OLD = "# Old heading"
const NEW = "# New heading"
const DIFF_VIEW_KEY = "caudra-diff-view"
const BEFORE_LABEL = `${BEFORE} · Index`
const AFTER_LABEL = `${AFTER} · Working tree`
const PAGES = "/api/n/self/worktrees/w1/pages"
const CAPABILITY = "c".repeat(43)
const BATCH = { sequence: 0, moved: 0, paths: new Set(), git: false, all: false }
const spies: { mockRestore: () => void }[] = []

afterEach(() => {
  unmountAll()
  retractWorkbench(KEY)
  for (const spy of spies.splice(0)) spy.mockRestore()
  setDiffView("text")
  localStorage.clear()
})

function screen(small: boolean) {
  spies.push(spyOn(window, "matchMedia").mockImplementation(query => ({ matches: small && query === maxWidthQuery(SMALL_SCREEN_PX), media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList))
}

/** The working diff of `path`, between `old` and `next`, in a tab on a wide screen unless `small`. */
async function mount(path: string, { old = OLD, next = NEW, binary = false, small = false } = {}) {
  screen(small)
  const status = { branch: "main", conflicts: [], staged: [], unstaged: [{ path, status: "M" }], untracked: [], truncated: false, operation: null } as unknown as GitStatus
  const diff = async () => ({ etag: "v1", value: { path, old, new: next, binary, structure: binary ? null : fallbackStructure(old, next) } })
  const workbench = { documents: {}, status, batch: BATCH, settle: async () => undefined }
  publishWorkbench(KEY, { worktree: {}, client: { worktreeId: WORKTREE.worktree, diff, previewDiff: () => new Promise(() => undefined) }, workbench } as unknown as HostedWorkbench)
  const tab: Extract<WorktreeTab, { kind: "diff" }> = { kind: "diff", ...WORKTREE, path, target: "working" }
  await mountInApp(<DiffTab id={tabId(tab)} tab={tab} />, store => store.setState({ connection: "online" }))
  await act(async () => undefined)
}

const toggle = () => document.querySelector(`[aria-label="${DIFF_VIEW}"]`)
const option = (label: string) => [...document.querySelectorAll("button")].find(button => button.textContent === label)!
const pane = (label: string) => document.querySelector(`section[aria-label="${label}"]`)

test.each([
  ["Markdown", MARKDOWN, false, true],
  ["HTML", PAGE, false, true],
  ["code", "src/main.ts", false, false],
  ["binary Markdown", MARKDOWN, true, false],
])("a %s diff offers the rendered view: %p", async (_kind, path, binary, offered) => {
  await mount(path, { binary })

  expect(toggle() !== null).toBe(offered)
})

test("rendered shows Before beside After, and the choice holds for the next diff", async () => {
  await mount(MARKDOWN)

  await act(async () => option(RENDERED_DIFF).click())

  expect(localStorage.getItem(DIFF_VIEW_KEY)).toBe("rendered")
  expect(pane(BEFORE_LABEL)?.querySelector("h1")?.textContent).toBe("Old heading")
  expect(pane(AFTER_LABEL)?.querySelector("h1")?.textContent).toBe("New heading")

  unmountAll()
  await mount(MARKDOWN)
  expect(pane(AFTER_LABEL)).not.toBeNull()

  await act(async () => option(TEXT_DIFF).click())
  expect(pane(AFTER_LABEL)).toBeNull()
})

test("a side without the file says so", async () => {
  setDiffView("rendered")
  await mount(MARKDOWN, { old: "" })

  expect(pane(BEFORE_LABEL)?.textContent).toContain(NO_FILE)
  expect(pane(AFTER_LABEL)?.querySelector("h1")?.textContent).toBe("New heading")
})

test("a small screen shows one side at a time", async () => {
  setDiffView("rendered")
  await mount(MARKDOWN, { small: true })

  expect(document.querySelector(`[aria-label="${SHOWN_SIDE}"]`)).not.toBeNull()
  expect(pane(BEFORE_LABEL)).toBeNull()
  expect(pane(AFTER_LABEL)).not.toBeNull()

  await act(async () => option(BEFORE).click())
  expect(pane(BEFORE_LABEL)?.querySelector("h1")?.textContent).toBe("Old heading")
  expect(pane(AFTER_LABEL)).toBeNull()
})

test("an HTML diff mints a page for each side, the Before side from its revision", async () => {
  const minted: unknown[] = []
  spies.push(spyOn(globalThis, "fetch").mockImplementation((async (input: RequestInfo | URL, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body))
    if (String(input) === PAGES) minted.push(body)
    return Response.json({ url: `/f/self/worktrees/w1/page/${CAPABILITY}/_/${PAGE}`, capability: CAPABILITY, remote: { allowed: false, remembered: false } })
  }) as typeof fetch))
  setDiffView("rendered")
  await mount(PAGE)

  expect(minted).toContainEqual({ path: PAGE, revision: { target: "working", side: "old" }, remote: "default" })
  expect(minted).toContainEqual({ path: PAGE, remote: "default" })
})
