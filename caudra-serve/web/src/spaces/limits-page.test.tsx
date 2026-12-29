import { afterEach, expect, test } from "bun:test"
import { act } from "react"

import { addressOf, changeElsewhere, choose, click, flush, menuOf, openPage, pause, saveButton, shows, testId, testIds, toastsSaid, type, unmount } from "#web/test/spaces"
import { undoHistory } from "@/lib/undo"
import type { LinkedNode } from "@/nodes/api"
import { ALL_SPACES, GENERAL, SPACE_HISTORY_PATH, SPACES_PATH, type SpaceView, type Written } from "@/spaces/api"
import type { Part } from "@/spaces/model"
import {
  CHANGE_ON_HUB,
  DELETE,
  HOLDS_EVERYWHERE,
  HOLDS_FOR_OPEN,
  limitsSaved,
  managedBy,
  MODE_NAMES,
  modeCapped,
  modeSaved,
  MOVE_SPACE,
  NEW_SPACE_INSIDE,
  NO_LIMIT,
  OFFLINE_SPENDING,
  READ_ONLY_GETS_AROUND,
  RENAME,
  SAME_AS_ABOVE,
  SHELL_GETS_AROUND,
  SLIGHTLY_OVER,
  UNDO_CHANGE,
  WHO_THIS_AFFECTS,
} from "@/spaces/text"
import { CAUDRA, CLIENT, ONLY_GENERAL, refused, RELEASE, SAVED_CHANGE, saves, spacesHub, TEST_SPACES, testMachine, withSpace, written, type SpacesHub } from "@/test/spaces"

const CONFLICT = 409
const NOT_NOW = "The spaces are being written by another process."
const LIMITS_CHANGED = "Release limits changed"

afterEach(unmount)

const shownSpace = () => testId("limits-page")?.dataset.space
const limitRow = (part: Part) => document.querySelector<HTMLElement>(`[data-testid="space-limit-row"][data-part="${part}"]`)!
const form = (name: "unset" | "only") => testId(`set-form-${name}`)
const says = (part: Part) => ({ own: testId("space-limit-value", limitRow(part))?.textContent, around: testIds("space-limit-around", limitRow(part)).map((line) => line.textContent) })

test("a limit shows what the space sets, and below it what each space around sets", async () => {
  await openPage(spacesHub(), addressOf("limits", RELEASE))
  expect(says("tools")).toEqual({ own: "All except shell", around: ["Caudra: All except browser"] })
  expect(says("websites")).toEqual({ own: SAME_AS_ABOVE, around: ["All spaces: All except ads.example.com"] })
  expect(says("skills")).toEqual({ own: NO_LIMIT, around: [] })
  await click(testId("space-limit-around", limitRow("tools")))
  expect(shownSpace()).toBe(CAUDRA)
  expect(says("tools")).toEqual({ own: "All except browser", around: [] })
})

test.each<[string, Partial<SpaceView>, string[]]>([
  ["any command", {}, [SHELL_GETS_AROUND]],
  ["only commands that read, but can change files", { limits: { read_only_commands: true } }, [READ_ONLY_GETS_AROUND]],
  ["only commands that read", { limits: { read_only_commands: true }, writes: false }, []],
  ["no command", { shell: false }, []],
])("where agents run %s, only the row of the commands says how they get around that", async (_, extra, sentences) => {
  await openPage(spacesHub({ view: withSpace(TEST_SPACES, CLIENT, extra) }), addressOf("limits", CLIENT))
  expect(testIds("space-shell").map(({ textContent }) => textContent)).toEqual(sentences)
  expect(testIds("space-shell", limitRow("commands")).length).toBe(sentences.length)
})

test("while there is only General, the limits of everything name no space", async () => {
  await openPage(spacesHub({ view: ONLY_GENERAL }), addressOf("limits", ALL_SPACES))
  expect(says("websites").own).toBe("All except ads.example.com")
  expect([shows("space-mode"), shows("space-more"), testId("space-limits")!.textContent!.includes(HOLDS_EVERYWHERE)]).toEqual([false, false, false])
})

test("while there is only General, its own page resumes and pauses it, and says without its name how sessions start", async () => {
  const said = toastsSaid()
  const hub: SpacesHub = spacesHub({ view: withSpace(ONLY_GENERAL, GENERAL, { paused: true }), write: saves(GENERAL) })
  await openPage(hub, addressOf("limits", GENERAL))
  await choose(testId("space-mode"), "Auto")
  expect([said(), shows("space-more")]).toEqual([[["New sessions start in Auto.", true]], false])
  act(() => testId("space-resume")!.focus())
  hub.write = (sent) => {
    hub.view = ONLY_GENERAL
    return saves(GENERAL)(sent)
  }
  await click(testId("space-resume"))
  expect(hub.sent.at(-1)).toMatchObject({ path: `${SPACES_PATH}/${GENERAL}`, body: { paused: false } })
  expect([shows("space-resume"), document.activeElement === testId("space-pause-start")]).toEqual([false, true])
})

test.each([
  [ALL_SPACES, false, [NEW_SPACE_INSIDE]],
  [GENERAL, true, null],
  [RELEASE, true, [NEW_SPACE_INSIDE, RENAME, MOVE_SPACE, DELETE]],
])("the page of %s can pause it: %p, and its menu offers %j", async (space, pauses, actions) => {
  await openPage(spacesHub(), addressOf("limits", space))
  const menu = testId("space-more")
  expect([shows("space-pause-start"), menu && (await menuOf(menu))]).toEqual([pauses, actions])
})

test("the dialog of a limit says that nobody loses anything by its change, and when the limit changed elsewhere", async () => {
  const hub = spacesHub()
  const { store } = await openPage(hub, addressOf("limits", RELEASE, { edit: "skills" }))
  await click(form("only"))
  await pause()
  expect([testId("space-review")?.textContent, shows("space-changed")]).toEqual([`${WHO_THIS_AFFECTS}${HOLDS_FOR_OPEN}`, false])
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, RELEASE, { limits: { skills: { only: ["review"] } } }))
  expect(shows("space-changed")).toBe(true)
})

test("a saved limit closes its dialog, and is undone from its toast on the page of the space", async () => {
  const said = toastsSaid()
  const hub = spacesHub({ write: saves(RELEASE) })
  const { router } = await openPage(hub, addressOf("limits", RELEASE, { edit: "tools" }))
  await click(form("unset"))
  await pause()
  await click(saveButton())
  expect([shows("space-limit"), router.state.location.href, said()]).toEqual([false, addressOf("limits", RELEASE), [[limitsSaved("Release"), true]]])

  hub.write = () => written({ revision: 13 })
  hub.history = { changes: [{ change: SAVED_CHANGE, at_ms: 0, actor: "cli", lines: [LIMITS_CHANGED], undo: true }], more: false }
  await act(() => undoHistory.undo())
  await pause()
  expect([testId("space-undo")?.querySelector("h2")?.textContent, testId("space-undo-lines")?.textContent]).toEqual([UNDO_CHANGE, LIMITS_CHANGED])
  expect(hub.read.at(-1)).toBe(`${SPACE_HISTORY_PATH}?before=${SAVED_CHANGE + 1}`)
  expect(hub.sent.at(-1)).toMatchObject({ path: `${SPACE_HISTORY_PATH}/${SAVED_CHANGE}/undo`, preview: true })
  expect(router.state.location.href).toBe(addressOf("limits", RELEASE, { undo: SAVED_CHANGE }))
})

test("a budget is dollars, tokens or both in a period", async () => {
  const hub = spacesHub()
  await openPage(hub, addressOf("limits", CLIENT, { edit: "budget" }))
  await type(testId("budget-usd"), "7.50")
  await type(testId("budget-tokens"), "5,000,000")
  await choose(testId("budget-per"), "Week")
  await pause()
  expect(hub.sent.at(-1)?.body).toEqual({ limits: { budget: { usd: 7.5, tokens: 5_000_000, per: "week" } } })
})

test.each<[string, LinkedNode[], string]>([
  ["no machine", [], SLIGHTLY_OVER],
  ["a machine", [testMachine(["yolo"])], OFFLINE_SPENDING],
])("a budget on a hub that links %s says how it can be passed", async (_, nodes, sentence) => {
  await openPage(spacesHub(), addressOf("limits", CLIENT, { edit: "budget" }), nodes)
  expect(testId("space-limit")?.textContent).toContain(sentence)
})

test("the starting mode is saved at once, or the server says why not", async () => {
  const said = toastsSaid()
  const hub = spacesHub({ write: saves(RELEASE) })
  await openPage(hub, addressOf("limits", RELEASE))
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
  await openPage(hub, addressOf("limits", RELEASE))
  await choose(testId("space-mode"), "Ask")
  await choose(testId("space-mode"), "Auto")
  hub.write = saves(RELEASE)
  hub.view = withSpace(TEST_SPACES, RELEASE, { default_mode: "ask" })
  await act(async () => first.resolve(written({ revision: 13, change: 40 })))
  await flush()
  expect(hub.sent.map(({ revision, body }) => [revision, body])).toEqual([['"12"', { default_mode: "ask" }], ['"13"', { default_mode: "auto" }]])
})

test("a mode chosen on the page of another space goes to that space, also while one is being saved", async () => {
  const first = Promise.withResolvers<Written>()
  const hub = spacesHub({ write: () => first.promise })
  const { router } = await openPage(hub, addressOf("limits", RELEASE))
  await choose(testId("space-mode"), "Ask")
  await act(() => router.navigate({ to: addressOf("limits", CLIENT) }))
  await flush()
  expect(testId("space-mode")?.textContent).toBe(MODE_NAMES.yolo)
  await choose(testId("space-mode"), "Auto")
  await act(async () => first.resolve(written()))
  await flush()
  expect(hub.sent.map(({ path, body }) => [path, body])).toEqual([[`${SPACES_PATH}/${RELEASE}`, { default_mode: "ask" }], [`${SPACES_PATH}/${CLIENT}`, { default_mode: "auto" }]])
})

test.each<[string, Written | Response, [string, boolean]]>([
  ["is saved", written({ revision: 13, change: SAVED_CHANGE }), [limitsSaved("Release"), true]],
  ["the server refuses", refused(CONFLICT, { error: NOT_NOW, kind: "managed" }), [NOT_NOW, false]],
])("a limit that %s after the user left says so, and leaves them where they are", async (_, answer, toast) => {
  const said = toastsSaid()
  const save = Promise.withResolvers<Written | Response>()
  const { router } = await openPage(spacesHub({ write: ({ preview }) => (preview ? written() : save.promise) }), addressOf("limits", RELEASE, { edit: "tools" }))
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
  await openPage(spacesHub({ view: withSpace(TEST_SPACES, CAUDRA, { paused: true }) }), addressOf("limits", RELEASE), [gpu])
  expect(testId("space-mode-capped")?.textContent).toBe(modeCapped("gpu", "auto"))
  expect(testId("space-mode-capped")?.getAttribute("href")).toBe(`/nodes/${gpu.id}/overview`)
  expect(testId("space-machines")?.textContent).toBe("Caudra is pausing this space. gpu has not confirmed revision 13 yet.")
})

test("a machine that a hub manages shows its spaces and offers no change", async () => {
  await openPage(spacesHub({ view: { ...TEST_SPACES, managed_by: "Home hub" } }), addressOf("limits", RELEASE, { edit: "tools" }))
  expect(testId("spaces-managed")?.textContent).toBe(`${managedBy("Home hub")}${CHANGE_ON_HUB}`)
  expect(["space-limit-change", "space-mode", "space-limit"].map((id) => shows(id))).toEqual([false, false, false])
  expect(says("tools").own).toBe("All except shell")
})

test.each([
  [null, "Only file_read, file_edit and 2 more"],
  ["Home hub", "Only file_read, file_edit, file_write and shell"],
])("a limit of four tools on a machine managed by %p reads %p", async (managed_by, words) => {
  const limits = { tools: { only: ["file_read", "file_edit", "file_write", "shell"] } }
  await openPage(spacesHub({ view: withSpace({ ...TEST_SPACES, managed_by }, CAUDRA, { limits }) }), addressOf("limits", RELEASE))
  expect(says("tools").around).toEqual([`Caudra: ${words}`])
  await click(testId("space-limit-around", limitRow("tools")))
  expect(says("tools").own).toBe(words)
})
