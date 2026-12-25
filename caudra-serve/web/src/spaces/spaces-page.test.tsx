import { afterEach, expect, spyOn, test } from "bun:test"
import { act } from "react"

import { nextSearch, SPACES_PAGE, spacesSearch } from "#web/spaces/search"
import { buttonNamed, changeElsewhere, choose, click, flush, menuOf, openSpaces, pause, press, saveButton, shows, testId, testIds, toastsSaid, type, unmount } from "#web/test/spaces"
import { undoHistory } from "@/lib/undo"
import type { LinkedNode } from "@/nodes/api"
import { ALL_SPACES, GENERAL, SPACE_CHOICES_PATH, SPACE_HISTORY_PATH, SPACES_PATH, type Limits, type SpacesView, type Written } from "@/spaces/api"
import type { Part } from "@/spaces/model"
import {
  CHANGE_ON_HUB,
  HOLDS_EVERYWHERE,
  HOLDS_FOR_OPEN,
  KEEP_WORK_APART,
  DELETE,
  limitsSaved,
  LIST_FAILED,
  managedBy,
  modeCapped,
  modeSaved,
  MOVE_SPACE,
  NEW_SPACE_INSIDE,
  NO_LIMIT,
  notAdded,
  NOT_DOLLARS,
  NOT_TOKENS,
  OFFLINE_SPENDING,
  RENAME,
  SAME_AS_ABOVE,
  SHELL_GETS_AROUND,
  SLIGHTLY_OVER,
  SPACE_GONE,
  SPACES,
  SPACES_DETAIL,
  SPACES_FAILED,
  TRY_AGAIN,
  UNDO_CHANGE,
  WHO_THIS_AFFECTS,
} from "@/spaces/text"
import { CANARY, CAUDRA, CLIENT, NEW_SPACE, refused, RELEASE, SAVED_CHANGE, saves, spacesHub, TEST_SPACES, testItem, testMachine, unknownSpace, WITHOUT_CLIENT, withSpace, written } from "@/test/spaces"

const UNPROCESSABLE = 422
const CONFLICT = 409
const EMPTY_NAME = "The limit tools holds an empty name."
const NOT_NOW = "The spaces are being written by another process."
const LIMITS_CHANGED = "Release limits changed"
const UNUSED: SpacesView = { ...TEST_SPACES, used: false, spaces: TEST_SPACES.spaces.slice(0, 2) }
const TOOLS = [{ group: "", names: ["file_read", "shell"] }, { group: "browser", names: ["browser:save"] }]

afterEach(unmount)

const shownSpace = () => testId("space-details")?.dataset.space
const treeRow = (id: string) => document.querySelector<HTMLElement>(`[data-testid="space-row"][data-space="${id}"]`)!
const limitRow = (part: Part) => document.querySelector<HTMLElement>(`[data-testid="space-limit-row"][data-part="${part}"]`)!
const form = (name: "unset" | "only" | "except") => testId(`set-form-${name}`)
const nameBox = (name: string) => document.querySelector<HTMLElement>(`[data-testid="set-name"][data-name="${name}"]`)
const listedNames = () => testIds("set-name").map((box) => `${box.dataset.name}${box.getAttribute("aria-checked") === "true" ? " x" : ""}`)
const says = (part: Part) => ({ own: testId("space-limit-value", limitRow(part))?.textContent, around: testIds("space-limit-around", limitRow(part)).map((line) => line.textContent) })

test("without spaces the page says what they are for, and opens the limits of everything", async () => {
  await openSpaces(spacesHub({ view: UNUSED }))
  expect(testId("spaces-empty")?.textContent).toContain(KEEP_WORK_APART)
  expect(shows("space-tree")).toBe(false)
  await click(testId("spaces-empty")!.querySelector("button:last-of-type"))
  expect(shownSpace()).toBe(ALL_SPACES)
  expect(testId("space-limits")?.textContent).toContain(HOLDS_EVERYWHERE)
  expect(shows("space-mode")).toBe(false)
})

test("the page says what it holds, and its docs stay open beside it from space to space", async () => {
  const { router } = await openSpaces(spacesHub())
  expect(testId("spaces")?.textContent).toContain(SPACES_DETAIL)
  await click(document.querySelector(`[aria-label="Help with ${SPACES}"]`))
  await click(treeRow(RELEASE))
  expect(router.state.location.search).toEqual({ panel: "docs", doc: "spaces/web", space: RELEASE })
})

test("a limit shows what the space sets, and below it what each space around sets", async () => {
  await openSpaces(spacesHub(), { space: RELEASE })
  expect(says("tools")).toEqual({ own: "All except shell", around: ["Caudra: All except browser"] })
  expect(says("websites")).toEqual({ own: SAME_AS_ABOVE, around: ["All spaces: All except ads.example.com"] })
  expect(says("skills")).toEqual({ own: NO_LIMIT, around: [] })
  await click(testId("space-limit-around", limitRow("tools")))
  expect(shownSpace()).toBe(CAUDRA)
  expect(says("tools")).toEqual({ own: "All except browser", around: [] })
})

test("the tools say that an agent with shell gets around the space, unless none has it there", async () => {
  await openSpaces(spacesHub({ view: withSpace(TEST_SPACES, CLIENT, { shell: false }) }), { space: CAUDRA })
  expect(testId("space-shell", limitRow("tools"))?.textContent).toBe(SHELL_GETS_AROUND)
  await click(treeRow(CLIENT))
  expect(shows("space-shell")).toBe(false)
})

test("the tree shows where each space is, what it holds, and which one runs, is paused, or has spent its budget", async () => {
  const items = [testItem("project", "prj_1", "website", { home: CAUDRA }), testItem("project", "prj_2", "caudra", { home: CAUDRA })]
  const limits: Limits = { budget: { usd: 5, per: "day" } }
  const spent = withSpace(TEST_SPACES, CLIENT, { limits, spent: { usd: 5, tokens: 0, per: "day" } })
  const view = withSpace(withSpace(spent, GENERAL, { limits, spent: { usd: 1, tokens: 0, per: "day" } }), RELEASE, { paused: true })
  const { store } = await openSpaces(spacesHub({ view, items: { revision: 12, items } }))
  await act(async () => store.setState({ statuses: { s1: { session: "s1", state: "working", subagents: [], more: 0, holder: "server", space: CANARY } } }))
  expect(testIds("space-row").map(({ dataset }) => dataset.space)).toEqual([ALL_SPACES, GENERAL, CAUDRA, RELEASE, CANARY, CLIENT])
  expect(testId("space-summary", treeRow(CAUDRA))?.textContent).toBe("caudra and website · starts in YOLO · limits tools")
  expect([RELEASE, CANARY, CAUDRA].map((id) => shows("space-paused", treeRow(id)))).toEqual([true, true, false])
  expect([ALL_SPACES, CAUDRA, CANARY, CLIENT].map((id) => testId("space-running", treeRow(id))?.textContent)).toEqual(["1 running", "1 running", "1 running", undefined])
  expect(treeRow(CLIENT).textContent).toContain("$5.00 of $5 today")
  expect([GENERAL, CLIENT].map((id) => treeRow(id).querySelector('[data-slot="progress-indicator"]')!.classList.contains("bg-destructive"))).toEqual([false, true])
  await click(treeRow(CLIENT))
  expect(shownSpace()).toBe(CLIENT)
  expect(treeRow(CLIENT).getAttribute("aria-current")).toBe("page")
})

test("a space opens with its name in view, and the way back leads to its row", async () => {
  const scroll = spyOn(Element.prototype, "scrollIntoView")
  const focus = spyOn(HTMLElement.prototype, "focus")
  try {
    await openSpaces(spacesHub())
    for (const id of [RELEASE, CLIENT]) {
      scroll.mockClear()
      focus.mockClear()
      await click(treeRow(id))
      const details = testId("space-details")!
      expect(focus.mock.contexts.map((element) => element === details)).toEqual([true])
      expect((scroll.mock.contexts as Element[]).map((element) => [element.contains(details.querySelector("h2")), element === treeRow(id)])).toEqual([[true, false], [false, true]])
    }
    await click(testId("spaces-back"))
    expect([document.activeElement === treeRow(CLIENT), focus.mock.lastCall]).toEqual([true, []])
  } finally {
    scroll.mockRestore()
    focus.mockRestore()
  }
})

test("All spaces and General offer no rename, and only All spaces no pause", async () => {
  await openSpaces(spacesHub())
  expect([shows("space-pause-start"), await menuOf(testId("space-more"))]).toEqual([false, [NEW_SPACE_INSIDE]])
  await click(treeRow(GENERAL))
  expect(await menuOf(testId("space-more"))).toEqual([NEW_SPACE_INSIDE])
  expect(shows("space-pause-start")).toBe(true)
  await click(treeRow(RELEASE))
  expect(await menuOf(testId("space-more"))).toEqual([NEW_SPACE_INSIDE, RENAME, MOVE_SPACE, DELETE])
})

test("a set is left to the spaces around, allows only some names, or blocks some", async () => {
  const hub = spacesHub({ choices: { tools: TOOLS, efforts: [], computers_only: null } })
  await openSpaces(hub, { space: RELEASE, edit: "tools" })
  expect(listedNames()).toEqual(["file_read", "shell x", "browser:save"])
  expect(form("unset")!.closest("label")!.textContent).toContain("Caudra: All except browser")

  await click(form("only"))
  await click(nameBox("file_read"))
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ limits: { tools: { only: ["file_read", "shell"] } } })
  await click(form("unset"))
  expect(shows("set-filter")).toBe(false)
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ limits: {} })
  await click(form("except"))
  await click(nameBox("shell"))
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ limits: { tools: { except: ["file_read"] } } })
  expect(hub.sent.every(({ preview }) => preview)).toBe(true)
})

test("a typed name joins the list on top and is saved, and the toast offers to undo it", async () => {
  const said = toastsSaid()
  const hub = spacesHub({ choices: { tools: TOOLS, efforts: [], computers_only: null }, write: saves(RELEASE) })
  const { router } = await openSpaces(hub, { space: RELEASE, edit: "tools" })
  await type(testId("set-filter"), "browser:")
  expect(listedNames()).toEqual(["browser:save"])
  await type(testId("set-filter"), "browser:*")
  await press(testId("set-filter"), "Enter")
  expect(listedNames()).toEqual(["browser:* x", "file_read", "shell x", "browser:save"])
  await pause()
  await click(saveButton())
  expect(hub.sent.at(-1)).toMatchObject({ path: `${SPACES_PATH}/${RELEASE}`, preview: false, body: { limits: { tools: { except: ["browser:*", "shell"] } } } })
  expect(shows("space-limit")).toBe(false)
  expect(router.state.location.search).toEqual({ space: RELEASE })
  expect(said()).toEqual([[limitsSaved("Release"), true]])

  hub.write = () => written({ revision: 13 })
  hub.history = { changes: [{ change: SAVED_CHANGE, at_ms: 0, actor: "cli", lines: [LIMITS_CHANGED], undo: true }], more: false }
  await act(() => undoHistory.undo())
  await pause()
  expect(testId("space-undo")?.textContent).toContain(UNDO_CHANGE)
  expect(testId("space-undo-lines")?.textContent).toBe(LIMITS_CHANGED)
  expect(hub.read.at(-1)).toBe(`${SPACE_HISTORY_PATH}?before=${SAVED_CHANGE + 1}`)
  expect(hub.sent.at(-1)).toMatchObject({ path: `${SPACE_HISTORY_PATH}/${SAVED_CHANGE}/undo`, preview: true })
})

test("a typed name that is not added is not saved without a word, and a filter keeps Save on", async () => {
  const hub = spacesHub({ choices: { tools: TOOLS, efforts: [], computers_only: null } })
  await openSpaces(hub, { space: RELEASE, edit: "tools" })
  await click(nameBox("file_read"))
  const typing = async (text: string) => {
    await type(testId("set-filter"), text)
    await pause()
    return [saveButton().disabled, testId("set-waiting")?.textContent]
  }
  expect(await typing("browser")).toEqual([false, undefined])
  expect(await typing("task")).toEqual([true, notAdded("task")])
  await click(testId("set-add"))
  await pause()
  expect([saveButton().disabled, shows("set-waiting")]).toEqual([false, false])
  expect(hub.sent.at(-1)?.body).toEqual({ limits: { tools: { except: ["file_read", "shell", "task"] } } })

  await typing("later")
  await click(form("unset"))
  await pause()
  expect(saveButton().disabled).toBe(false)
})

test("a list that does not load leaves a set to typed names", async () => {
  await openSpaces(spacesHub({ down: [SPACE_CHOICES_PATH] }), { space: RELEASE, edit: "tools" })
  expect(testId("set-list-failed")?.textContent).toContain(LIST_FAILED)
  expect(listedNames()).toEqual(["shell x"])
})

test("what the server says of a limit stands at its field", async () => {
  await openSpaces(spacesHub({ write: () => refused(UNPROCESSABLE, { error: EMPTY_NAME, kind: "invalid", field: "limits.tools" }) }), { space: RELEASE, edit: "tools" })
  await click(nameBox("shell"))
  await pause()
  const filter = testId("set-filter")!
  expect(document.getElementById(filter.getAttribute("aria-describedby")!)?.textContent).toBe(EMPTY_NAME)
  expect(filter.getAttribute("aria-invalid")).toBe("true")
  expect(saveButton().disabled).toBe(true)
})

test("blocked commands name a tool and a pattern each, without the blanks around it, and an empty one is not saved", async () => {
  const hub = spacesHub({ view: withSpace(TEST_SPACES, CLIENT, { limits: { blocked: [{ tool: "shell", scope: "git push *" }] } }), choices: { tools: TOOLS, efforts: [], computers_only: null } })
  await openSpaces(hub, { space: CLIENT, edit: "blocked" })
  await click(testId("blocked-add"))
  const [, second] = testIds("blocked-row")
  await choose(second!.querySelector('[role="combobox"]'), "browser:save")
  expect(hub.sent).toEqual([])
  await type(testId("blocked-pattern", second), " *.exe ")
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ limits: { blocked: [{ tool: "shell", scope: "git push *" }, { tool: "browser:save", scope: "*.exe" }] } })
  await click(testId("blocked-remove", testIds("blocked-row")[1]))
  await click(testId("blocked-remove", testIds("blocked-row")[0]))
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ limits: {} })
})

test("the dialog of a limit says that nobody loses anything by its change, and when the limit changed elsewhere", async () => {
  const hub = spacesHub()
  const { store } = await openSpaces(hub, { space: RELEASE, edit: "skills" })
  await click(form("only"))
  await pause()
  expect([testId("space-review")?.textContent, shows("space-changed")]).toEqual([`${WHO_THIS_AFFECTS}${HOLDS_FOR_OPEN}`, false])
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, RELEASE, { limits: { skills: { only: ["review"] } } }))
  expect(shows("space-changed")).toBe(true)
})

test("a budget is dollars, tokens or both in a period", async () => {
  const hub = spacesHub()
  await openSpaces(hub, { space: CLIENT, edit: "budget" })
  await type(testId("budget-usd"), "7.50")
  await type(testId("budget-tokens"), "5,000,000")
  await choose(testId("budget-per"), "Week")
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ limits: { budget: { usd: 7.5, tokens: 5_000_000, per: "week" } } })
})

test.each([
  ["budget-usd", NOT_DOLLARS, ["a lot", "-5", "0x10", "1,50", "1.000"]],
  ["budget-tokens", NOT_TOKENS, ["500.000", "-5", "0x10", "1e6", "5,"]],
])("%s says %j of an amount that cannot be meant, and saves none", async (field, problem, texts) => {
  const hub = spacesHub({ view: withSpace(TEST_SPACES, CLIENT, { limits: { budget: { usd: 5, tokens: 1000, per: "day" } } }) })
  await openSpaces(hub, { space: CLIENT, edit: "budget" })
  for (const text of texts) {
    await type(testId(field), text)
    await pause()
    expect([text, saveButton().disabled, testId("space-limit")!.textContent!.includes(problem)]).toEqual([text, true, true])
  }
  expect(hub.sent).toEqual([])
})

test.each<[string, LinkedNode[], string]>([
  ["no machine", [], SLIGHTLY_OVER],
  ["a machine", [testMachine(["yolo"])], OFFLINE_SPENDING],
])("a budget on a hub that links %s says how it can be passed", async (_, nodes, sentence) => {
  await openSpaces(spacesHub(), { space: CLIENT, edit: "budget" }, nodes)
  expect(testId("space-limit")?.textContent).toContain(sentence)
})

test("the starting mode is saved at once, or the server says why not", async () => {
  const said = toastsSaid()
  const hub = spacesHub({ write: saves(RELEASE) })
  await openSpaces(hub, { space: RELEASE })
  hub.view = withSpace(TEST_SPACES, RELEASE, { default_mode: "auto" })
  await choose(testId("space-mode"), "Auto")
  expect(hub.sent).toEqual([{ method: "PATCH", path: `${SPACES_PATH}/${RELEASE}`, revision: '"12"', preview: false, body: { default_mode: "auto" } }])
  expect(testId("space-mode")?.textContent).toBe("Auto")
  hub.write = () => refused(CONFLICT, { error: NOT_NOW, kind: "managed" })
  await choose(testId("space-mode"), "The machine's default")
  expect(testId("space-mode")?.textContent).toBe("Auto")
  expect(said()).toEqual([[modeSaved("Release", "auto"), true], [NOT_NOW, false]])
})

test("a mode chosen while another is being saved is saved after it", async () => {
  const first = Promise.withResolvers<Written>()
  const hub = spacesHub({ write: () => first.promise })
  await openSpaces(hub, { space: RELEASE })
  await choose(testId("space-mode"), "Ask")
  await choose(testId("space-mode"), "Auto")
  hub.write = saves(RELEASE)
  hub.view = withSpace(TEST_SPACES, RELEASE, { default_mode: "ask" })
  await act(async () => first.resolve(written({ revision: 13, change: 40 })))
  await flush()
  expect(hub.sent.map(({ revision, body }) => [revision, body])).toEqual([['"12"', { default_mode: "ask" }], ['"13"', { default_mode: "auto" }]])
})

test.each<[string, Written | Response, [string, boolean]]>([
  ["is saved", written({ revision: 13, change: SAVED_CHANGE }), [limitsSaved("Release"), true]],
  ["the server refuses", refused(CONFLICT, { error: NOT_NOW, kind: "managed" }), [NOT_NOW, false]],
])("a limit that %s after the user left says so, and leaves them where they are", async (_, answer, toast) => {
  const said = toastsSaid()
  const save = Promise.withResolvers<Written | Response>()
  const { router } = await openSpaces(spacesHub({ write: ({ preview }) => (preview ? written() : save.promise) }), { space: RELEASE, edit: "tools" })
  await click(form("unset"))
  await pause()
  await click(saveButton())
  await act(() => router.navigate({ to: "/" }))
  await act(async () => save.resolve(answer))
  await flush()
  expect([router.state.location.pathname, said()]).toEqual(["/", [toast]])
})

test("a machine that starts sessions lower than the space says so, and one that has not heard of a pause", async () => {
  const gpu = testMachine(["auto"], { spaces: { confirmed: 12, blocked: null } })
  await openSpaces(spacesHub({ view: withSpace(TEST_SPACES, CAUDRA, { paused: true }) }), { space: RELEASE }, [gpu])
  expect(testId("space-mode-capped")?.textContent).toBe(modeCapped("gpu", "auto"))
  expect(testId("space-mode-capped")?.getAttribute("href")).toBe(`/nodes/${gpu.id}/overview`)
  expect(testId("space-machines")?.textContent).toBe("Caudra is pausing this space. gpu has not confirmed revision 13 yet.")
})

test("a machine that a hub manages shows its spaces and offers no change", async () => {
  await openSpaces(spacesHub({ view: { ...TEST_SPACES, managed_by: "Home hub" } }), { space: RELEASE, edit: "tools" })
  expect(testId("spaces-managed")?.textContent).toBe(`${managedBy("Home hub")}${CHANGE_ON_HUB}`)
  expect(["space-limit-change", "space-mode", "space-limit"].map((id) => shows(id))).toEqual([false, false, false])
  expect(says("tools").own).toBe("All except shell")
})

test.each([
  [null, "Only file_read, file_edit and 2 more"],
  ["Home hub", "Only file_read, file_edit, file_write and shell"],
])("a limit of four tools on a machine managed by %p reads %p", async (managed_by, words) => {
  const limits = { tools: { only: ["file_read", "file_edit", "file_write", "shell"] } }
  await openSpaces(spacesHub({ view: withSpace({ ...TEST_SPACES, managed_by }, CAUDRA, { limits }) }), { space: RELEASE })
  expect(says("tools").around).toEqual([`Caudra: ${words}`])
  await click(treeRow(CAUDRA))
  expect(says("tools").own).toBe(words)
})

test("a machine that a hub manages offers nothing while it has no spaces", async () => {
  await openSpaces(spacesHub({ view: { ...UNUSED, managed_by: "Home hub" } }))
  expect(testId("spaces-empty")?.querySelectorAll("button").length).toBe(0)
})

test("a space deleted elsewhere says so where its details were, which take the focus, and only the user leaves it", async () => {
  const hub = spacesHub()
  const { router, store } = await openSpaces(hub, { space: CLIENT, edit: "tools" })
  await changeElsewhere(hub, store, WITHOUT_CLIENT)
  expect([testId("space-gone")?.textContent, shows("space-limit"), shows("space-limit-change")]).toEqual([SPACE_GONE, false, false])
  expect(document.activeElement === testId("space-details")).toBe(true)
  await click(testId("spaces-back"))
  expect([router.state.location.search, shownSpace()]).toEqual([{}, ALL_SPACES])
  expect(document.activeElement === testId("space-tree")!.parentElement).toBe(true)
})

test("a dialog whose space is gone goes with it, and only the page says so", async () => {
  const said = toastsSaid()
  const hub = spacesHub({ write: () => unknownSpace(CLIENT) })
  await openSpaces(hub, { space: CLIENT, edit: "skills" })
  hub.view = WITHOUT_CLIENT
  await click(form("only"))
  await pause()
  expect([testId("space-gone")?.textContent, shows("space-limit"), said()]).toEqual([SPACE_GONE, false, []])
})

test("a space the page has not read yet is shown once it is, and said to be gone only when it is not there then", async () => {
  const hub = spacesHub({ view: WITHOUT_CLIENT })
  const { router } = await openSpaces(hub)
  const open = async (space: string) => {
    await act(() => router.navigate({ to: SPACES_PAGE, search: { space } }))
    await flush()
  }
  hub.view = { ...TEST_SPACES, revision: 14 }
  await open(CLIENT)
  expect(shownSpace()).toBe(CLIENT)

  hub.down = [SPACES_PATH]
  await open(NEW_SPACE)
  expect([testId("spaces-failed")?.textContent, shows("space-gone")]).toEqual([SPACES_FAILED, false])
  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  expect([shows("spaces-failed"), testId("space-gone")?.textContent]).toEqual([false, SPACE_GONE])
})

test("the address keeps what the page can show, and the keys of other pages", () => {
  expect(spacesSearch({ space: RELEASE, tab: "limits", edit: "nothing", undo: "4" })).toEqual({ space: RELEASE })
  expect(nextSearch({ docs: "spaces", space: RELEASE, edit: "budget" }, { edit: undefined })).toEqual({ docs: "spaces", space: RELEASE })
})
