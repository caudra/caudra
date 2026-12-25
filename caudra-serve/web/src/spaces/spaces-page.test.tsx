import { afterEach, expect, test } from "bun:test"
import { act } from "react"

import { nextSearch, spacesSearch, SPACES_PAGE, type SpacesSearch } from "#web/spaces/search"
import { SpacesPage } from "#web/spaces/spaces-page"
import { choose, click, mount, pause, press, saveButton, testId, testIds, type, unmount } from "#web/test/spaces"
import { toastsFromNow } from "#web/test/toasts"
import { undoHistory } from "@/lib/undo"
import type { LinkedNode } from "@/nodes/api"
import { ALL_SPACES, GENERAL, SPACE_HISTORY_PATH, SPACES_PATH } from "@/spaces/api"
import type { Part } from "@/spaces/model"
import {
  CHANGE_ON_HUB,
  HOLDS_EVERYWHERE,
  KEEP_WORK_APART,
  limitsSaved,
  LIST_FAILED,
  managedBy,
  modeCapped,
  modeSaved,
  NO_LIMIT,
  NOT_DOLLARS,
  SAME_AS_ABOVE,
  SPACES_FAILED,
  TRY_AGAIN,
  UNDO_CHANGE,
} from "@/spaces/text"
import { testNodeId } from "@/test/ids"
import { CANARY, CAUDRA, CLIENT, refused, RELEASE, spacesHub, TEST_SPACES, withSpace, written, type SpacesHub } from "@/test/spaces"

const SERVER_ERROR = 500
const UNPROCESSABLE = 422
const CONFLICT = 409
const EMPTY_NAME = "The limit tools holds an empty name."
const NOT_NOW = "The spaces are being written by another process."
const LIMITS_CHANGED = "Release limits changed"
const TOOLS = [{ group: "", names: ["file_read", "shell"] }, { group: "browser", names: ["browser:save"] }]
const GPU: LinkedNode = {
  id: testNodeId("gpu"), label: "gpu", kind: "remote", online: true, sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
  instances: [{ instance: "i-gpu", process_kind: "server", pid: 1, app_version: "0.3.0", linked_at: 0, policy: { revision: 1, paused: false, allow_new_sessions: true, max_permission_mode: "auto", services: [], roots: [] } }],
}

afterEach(unmount)

const at = (search: SpacesSearch) => `${SPACES_PAGE}?${new URLSearchParams(Object.entries(search).map(([key, value]) => [key, String(value)]))}`
const open = (hub: SpacesHub, search: SpacesSearch = {}, nodes: LinkedNode[] = []) => mount(hub, <SpacesPage />, { at: at(search), nodes })
const shownSpace = () => testId("space-details")?.dataset.space
const treeRow = (id: string) => document.querySelector<HTMLElement>(`[data-testid="space-row"][data-space="${id}"]`)!
const limitRow = (part: Part) => document.querySelector<HTMLElement>(`[data-testid="space-limit-row"][data-part="${part}"]`)!
const form = (name: "unset" | "only" | "except") => testId(`set-form-${name}`)
const nameBox = (name: string) => document.querySelector<HTMLElement>(`[data-testid="set-name"][data-name="${name}"]`)
const listedNames = () => testIds("set-name").map((box) => `${box.dataset.name}${box.getAttribute("aria-checked") === "true" ? " x" : ""}`)
const says = (part: Part) => ({ own: testId("space-limit-value", limitRow(part))?.textContent, around: testIds("space-limit-around", limitRow(part)).map((line) => line.textContent) })
const titles = (shown: ReturnType<typeof toastsFromNow>) => shown().map((entry) => "title" in entry && entry.title)

test("without spaces the page says what they are for, and opens the limits of everything", async () => {
  const unused = { ...TEST_SPACES, used: false, spaces: TEST_SPACES.spaces.slice(0, 2) }
  await open(spacesHub({ view: unused }))
  expect(testId("spaces-empty")?.textContent).toContain(KEEP_WORK_APART)
  expect(testId("space-tree")).toBeNull()
  await click(testId("spaces-empty")!.querySelector("button:last-of-type"))
  expect(shownSpace()).toBe(ALL_SPACES)
  expect(testId("space-limits")?.textContent).toContain(HOLDS_EVERYWHERE)
  expect(testId("space-mode")).toBeNull()
})

test("a limit shows what the space sets, and below it what each space around sets", async () => {
  await open(spacesHub(), { space: RELEASE })
  expect(says("tools")).toEqual({ own: "All except shell", around: ["Caudra: All except browser"] })
  expect(says("websites")).toEqual({ own: SAME_AS_ABOVE, around: ["All spaces: All except ads.example.com"] })
  expect(says("skills")).toEqual({ own: NO_LIMIT, around: [] })
  await click(testId("space-limit-around", limitRow("tools")))
  expect(shownSpace()).toBe(CAUDRA)
  expect(says("tools")).toEqual({ own: "All except browser", around: [] })
})

test("the tree shows where each space is, what it holds, and which one runs, is paused, or has spent its budget", async () => {
  const items = [["prj_1", "caudra"], ["prj_2", "website"]].map(([item = "", name = ""]) => ({ kind: "project" as const, item, name, detail: "", home: CAUDRA, shared: [] }))
  const spent = withSpace(TEST_SPACES, CLIENT, { paused: true, limits: { budget: { usd: 5, per: "day" } }, spent: { usd: 5, tokens: 0, per: "day" } })
  const { store } = await open(spacesHub({ view: withSpace(spent, RELEASE, { paused: true }), items: { revision: 12, items } }))
  await act(async () => store.setState({ statuses: { s1: { session: "s1", state: "working", subagents: [], more: 0, holder: "server", space: CANARY } } }))
  expect(testIds("space-row").map(({ dataset }) => dataset.space)).toEqual([ALL_SPACES, GENERAL, CAUDRA, RELEASE, CANARY, CLIENT])
  expect(testId("space-summary", treeRow(CAUDRA))?.textContent).toBe("caudra and website · starts in YOLO · limits tools")
  expect([RELEASE, CANARY, CAUDRA].map((id) => testId("space-paused", treeRow(id)) !== null)).toEqual([true, true, false])
  expect([ALL_SPACES, CAUDRA, CANARY, CLIENT].map((id) => testId("space-running", treeRow(id))?.textContent)).toEqual(["1 running", "1 running", "1 running", undefined])
  expect(treeRow(CLIENT).textContent).toContain("$5.00 of $5 today")
  expect(treeRow(CLIENT).querySelector('[role="progressbar"]')).not.toBeNull()
  await click(treeRow(CLIENT))
  expect(shownSpace()).toBe(CLIENT)
  expect(treeRow(CLIENT).getAttribute("aria-current")).toBe("page")
})

test("a set is left to the spaces around, allows only some names, or blocks some", async () => {
  const hub = spacesHub({ choices: { tools: TOOLS, efforts: [], computers_only: null } })
  await open(hub, { space: RELEASE, edit: "tools" })
  expect(listedNames()).toEqual(["file_read", "shell x", "browser:save"])
  expect(form("unset")!.closest("label")!.textContent).toContain("Caudra: All except browser")

  await click(form("only"))
  await click(nameBox("file_read"))
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ limits: { tools: { only: ["file_read", "shell"] } } })
  await click(form("unset"))
  expect(testId("set-filter")).toBeNull()
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ limits: {} })
  await click(form("except"))
  await click(nameBox("shell"))
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ limits: { tools: { except: ["file_read"] } } })
  expect(hub.sent.every(({ preview }) => preview)).toBe(true)
})

test("a typed name joins the list on top and is saved, and the toast offers to undo it", async () => {
  const shown = toastsFromNow()
  const hub = spacesHub({ choices: { tools: TOOLS, efforts: [], computers_only: null } })
  const { router } = await open(hub, { space: RELEASE, edit: "tools" })
  await type(testId("set-filter"), "browser:")
  expect(listedNames()).toEqual(["browser:save"])
  await type(testId("set-filter"), "browser:*")
  await press(testId("set-filter"), "Enter")
  expect(listedNames()).toEqual(["browser:* x", "file_read", "shell x", "browser:save"])
  await pause()
  hub.write = () => written({ revision: 13, change: 41, space: RELEASE })
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ path: `${SPACES_PATH}/${RELEASE}`, preview: false, body: { limits: { tools: { except: ["browser:*", "shell"] } } } })
  expect(testId("space-limit")).toBeNull()
  expect(router.state.location.search).toEqual({ space: RELEASE })
  expect(titles(shown)).toEqual([limitsSaved("Release")])

  hub.write = () => written({ revision: 13 })
  hub.history = { changes: [{ change: 41, at_ms: 0, actor: "cli", lines: [LIMITS_CHANGED], undo: true }], more: false }
  await act(() => undoHistory.undo())
  await pause()
  expect(testId("space-undo")?.textContent).toContain(UNDO_CHANGE)
  expect(testId("space-undo-lines")?.textContent).toBe(LIMITS_CHANGED)
  expect(hub.read.at(-1)).toBe(`${SPACE_HISTORY_PATH}?before=42`)
  expect(hub.sent.at(-1)).toMatchObject({ path: `${SPACE_HISTORY_PATH}/41/undo`, preview: true })
})

test("a list that does not load leaves a set to typed names", async () => {
  const hub = spacesHub()
  const { fetch } = hub
  hub.fetch = (path, init) => (path.endsWith("/choices") ? Promise.reject(new Error("down")) : fetch(path, init))
  await open(hub, { space: RELEASE, edit: "tools" })
  expect(testId("set-list-failed")?.textContent).toContain(LIST_FAILED)
  expect(listedNames()).toEqual(["shell x"])
})

test("what the server says of a limit stands at its field", async () => {
  await open(spacesHub({ write: () => refused(UNPROCESSABLE, { error: EMPTY_NAME, kind: "invalid", field: "limits.tools" }) }), { space: RELEASE, edit: "tools" })
  await click(nameBox("shell"))
  await pause()
  const filter = testId("set-filter")!
  expect(document.getElementById(filter.getAttribute("aria-describedby")!)?.textContent).toBe(EMPTY_NAME)
  expect(filter.getAttribute("aria-invalid")).toBe("true")
  expect(saveButton().disabled).toBe(true)
})

test("blocked commands name a tool and a pattern each, and an empty pattern is not saved", async () => {
  const hub = spacesHub({ view: withSpace(TEST_SPACES, CLIENT, { limits: { blocked: [{ tool: "shell", scope: "git push *" }] } }), choices: { tools: TOOLS, efforts: [], computers_only: null } })
  await open(hub, { space: CLIENT, edit: "blocked" })
  await click(testId("blocked-add"))
  const [, second] = testIds("blocked-row")
  await choose(second!.querySelector('[role="combobox"]'), "browser:save")
  expect(hub.sent).toEqual([])
  await type(testId("blocked-pattern", second), "*.exe")
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ limits: { blocked: [{ tool: "shell", scope: "git push *" }, { tool: "browser:save", scope: "*.exe" }] } })
  await click(testId("blocked-remove", testIds("blocked-row")[1]))
  await click(testId("blocked-remove", testIds("blocked-row")[0]))
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ limits: {} })
})

test("a budget is dollars, tokens or both in a period, and only a number is previewed", async () => {
  const hub = spacesHub()
  await open(hub, { space: CLIENT, edit: "budget" })
  await type(testId("budget-usd"), "7.50")
  await type(testId("budget-tokens"), "5,000,000")
  await choose(testId("budget-per"), "Week")
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ limits: { budget: { usd: 7.5, tokens: 5_000_000, per: "week" } } })
  const previews = hub.sent.length
  await type(testId("budget-usd"), "a lot")
  await pause()
  expect([hub.sent.length, saveButton().disabled]).toEqual([previews, true])
  expect(testId("space-limit")?.textContent).toContain(NOT_DOLLARS)
})

test("the starting mode is saved at once, or the server says why not", async () => {
  const shown = toastsFromNow()
  const hub = spacesHub()
  await open(hub, { space: RELEASE })
  hub.write = () => written({ revision: 13, change: 41, space: RELEASE })
  hub.view = withSpace(TEST_SPACES, RELEASE, { default_mode: "auto" })
  await choose(testId("space-mode"), "Auto")
  expect(hub.sent).toEqual([{ method: "PATCH", path: `${SPACES_PATH}/${RELEASE}`, revision: '"12"', preview: false, body: { default_mode: "auto" } }])
  expect(testId("space-mode")?.textContent).toBe("Auto")
  hub.write = () => refused(CONFLICT, { error: NOT_NOW, kind: "managed" })
  await choose(testId("space-mode"), "The machine's default")
  expect(testId("space-mode")?.textContent).toBe("Auto")
  expect(titles(shown)).toEqual([modeSaved("Release", "auto"), NOT_NOW])
})

test("a machine that starts sessions lower than the space says so, and one that has not heard of a pause", async () => {
  const paused = withSpace(TEST_SPACES, CAUDRA, { paused: true })
  await open(spacesHub({ view: paused }), { space: RELEASE }, [{ ...GPU, spaces: { confirmed: 12, blocked: null } }])
  expect(testId("space-mode-capped")?.textContent).toBe(modeCapped("gpu", "auto"))
  expect(testId("space-mode-capped")?.getAttribute("href")).toBe(`/nodes/${GPU.id}/overview`)
  expect(testId("space-machines")?.textContent).toBe("Caudra is pausing this space. gpu has not confirmed revision 13 yet.")
})

test("a machine that a hub manages shows its spaces and offers no change", async () => {
  await open(spacesHub({ view: { ...TEST_SPACES, managed_by: "Home hub" } }), { space: RELEASE, edit: "tools" })
  expect(testId("spaces-managed")?.textContent).toBe(`${managedBy("Home hub")}${CHANGE_ON_HUB}`)
  expect([testId("space-limit-change"), testId("space-mode"), testId("space-limit")]).toEqual([null, null, null])
  expect(says("tools").own).toBe("All except shell")
})

test("a space that is gone leaves the address, and a failed load can be tried again", async () => {
  const hub = spacesHub({ view: new Response("down", { status: SERVER_ERROR }) })
  const { router } = await open(hub, { space: "spc_gone", edit: "tools" })
  expect(testId("spaces-failed")?.textContent).toBe(SPACES_FAILED)
  hub.view = TEST_SPACES
  await click([...document.querySelectorAll("button")].find((button) => button.textContent === TRY_AGAIN) ?? null)
  expect([testId("spaces-failed"), shownSpace()]).toEqual([null, ALL_SPACES])
  expect(router.state.location.search).toEqual({})
})

test("the address keeps what the page can show, and the keys of other pages", () => {
  expect(spacesSearch({ space: RELEASE, tab: "limits", edit: "nothing", undo: "4" })).toEqual({ space: RELEASE })
  expect(nextSearch({ docs: "spaces", space: RELEASE, edit: "budget" }, { edit: undefined })).toEqual({ docs: "spaces", space: RELEASE })
})
