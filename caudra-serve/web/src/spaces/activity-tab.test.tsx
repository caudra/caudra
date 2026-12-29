import { act } from "react"
import { afterEach, expect, test } from "bun:test"

import { addressOf, buttonNamed, changeElsewhere, click, flush, openPage, pause, saveButton, shows, testId, testIds, toastsSaid, unmount } from "#web/test/spaces"
import { ALL_SPACES, GENERAL, SPACE_HISTORY_PATH, SPACE_ITEMS_PATH, SPACES_PATH, type SetPart, type SpaceActivity, type SpaceChange } from "@/spaces/api"
import fixture from "@/spaces/fixtures/activity.json"
import { andMore, CANCEL, CHANGE_FAILED, CHANGES_FAILED, INSIDE_COMPUTERS, LATEST_COMMANDS, limitToUsed, noNewTool, NOTHING_BLOCKED, NOTHING_USED_YET, PAGES_OPENED, TRY_AGAIN, UNDID, USED_FAILED } from "@/spaces/text"
import { activityPath, CAUDRA, CLIENT, NEW_SPACE, NOTHING_DONE, ONLY_GENERAL, OUT_OF_REACH, refused, RELEASE, SAVED_CHANGE, saves, spacesHub, TEST_SPACES, testItem, testMachine, TWO_RELEASES, withSpace, type SpacesHub } from "@/test/spaces"

const CONFLICT = 409
const MINUTE_MS = 60_000
const HOUR_MS = 60 * MINUTE_MS
const CHANGED_AGAIN = "Caudra/Release changed again after that, so this can no longer be undone."
const OF_RELEASE = `${SPACE_HISTORY_PATH}?space=${RELEASE}`

const FILLED = fixture as SpaceActivity
const BLOCKED: SpaceActivity["blocked"][number] = {
  refusal: { refusal: "blocked", part: "tool", item: "browser:open", by: { space: { id: RELEASE, name: "Release" } } },
  text: 'The space "Release" blocks the tool browser:open',
  session: { id: "ses_2", title: "", at: 0 },
}

const used = (part: SetPart, item: string, sessions = 1, title = "Fix the build") => ({ part, item, sessions, first: { id: "ses_1", title, at: 0 } })
const usedItems = () => testIds("space-use").map(({ firstElementChild }) => firstElementChild!.textContent)
/** Which of `words` the part of the tab above the changes says. */
const says = (...words: string[]) => words.map((text) => testId("space-usage")!.textContent!.includes(text))
const activityReads = (hub: SpacesHub) => hub.read.filter((path) => path.endsWith("/activity"))
const entry = (change: number, extra: Partial<SpaceChange> = {}): SpaceChange => ({ change, at_ms: 0, actor: "cli", lines: [`change ${change}`], undo: true, ...extra })
const shown = () => testIds("space-change").map(({ dataset }) => Number(dataset.change))
const lastRead = (hub: SpacesHub) => hub.read.findLast((path) => path.startsWith(SPACE_HISTORY_PATH))
const describes = (element: HTMLElement) => document.getElementById(element.getAttribute("aria-describedby")!)?.textContent
/** The element of the page that takes the focus when what had it goes. */
const page = () => testId("space-page-scroller")!.firstElementChild
const undoOf = (change: number) => testId("space-change-undo", document.querySelector(`[data-testid="space-change"][data-change="${change}"]`)!)

afterEach(unmount)

test("the page shows all that the server tells of a space", async () => {
  await openPage(spacesHub({ activity: FILLED }), addressOf("activity", CLIENT))
  expect(usedItems().toSorted()).toEqual(FILLED.used.map(({ item }) => item).toSorted())
  expect(testIds("space-command").map(({ textContent }) => textContent)).toEqual(FILLED.commands)
  expect(testIds("space-blocked").map((row) => [row.querySelector("p")!.textContent, Date.parse(row.querySelector("time")!.dateTime)])).toEqual(FILLED.blocked.map(({ text, session }) => [text, session.at]))
  expect([shows("space-offer"), shows("space-not-counted")]).toEqual([FILLED.offer !== null, FILLED.nodes.length > 0])
  expect(says(NOTHING_USED_YET, NOTHING_BLOCKED)).toEqual([false, false])
})

test("what sessions used stands by part in the order of the limits, each with the session that used it first", async () => {
  const activity = { ...NOTHING_DONE, used: [used("models.chat", "openai/gpt-6", 2, ""), used("websites", "docs.rs"), used("tools", "shell", 1200), used("tools", "file_read")] }
  await openPage(spacesHub({ activity }), addressOf("activity", RELEASE))
  const rows = (part: HTMLElement) => testIds("space-use", part).map(({ children }) => [...children].map(({ textContent }) => textContent))
  expect(testIds("space-uses").map((part) => [part.querySelector("h4")!.textContent, part.textContent!.includes(PAGES_OPENED), rows(part)])).toEqual([
    ["Tools", false, [["shell", "1,200 sessions", "First used in Fix the build"], ["file_read", "1 session", "First used in Fix the build"]]],
    ["Websites", true, [["docs.rs", "1 session", "First used in Fix the build"]]],
    ["Chat models", false, [["openai/gpt-6", "2 sessions", "First used in Untitled session"]]],
  ])
  expect(testId("space-session")?.getAttribute("href")).toBe("/sessions/ses_1")
})

test("ten names of a part show until all are asked for, and the focus stays with what was used", async () => {
  const names = Array.from({ length: 12 }, (_, index) => `tool_${index}`)
  await openPage(spacesHub({ activity: { ...NOTHING_DONE, used: names.map((name) => used("tools", name)) } }), addressOf("activity", RELEASE))
  const all = testId("space-uses-all")!
  expect([usedItems(), all.textContent, describes(all)]).toEqual([names.slice(0, 10), "Show all 12", "Tools"])
  act(() => all.focus())
  await click(all)
  expect([usedItems(), shows("space-uses-all"), document.activeElement === testId("space-usage")]).toEqual([names, false, true])
})

test("a space where nothing happened says so", async () => {
  await openPage(spacesHub(), addressOf("activity", RELEASE))
  expect(says(NOTHING_USED_YET, NOTHING_BLOCKED, LATEST_COMMANDS)).toEqual([true, true, false])
  expect(["space-offer", "space-not-counted", "space-computers"].map((id) => shows(id))).toEqual([false, false, false])
})

test("the page names the linked machines it does not count", async () => {
  const machine = testMachine([])
  await openPage(spacesHub({ activity: { ...NOTHING_DONE, nodes: [machine.id] } }), addressOf("activity", RELEASE), [machine])
  expect(testId("space-not-counted")?.textContent).toBe("Work on gpu is not counted, so Caudra suggests no limits here.")
})

test.each<[string, Partial<SpacesHub>]>([
  ["holds a computer", { items: { revision: 12, items: [testItem("computer", "c", "build-box", { home: RELEASE })] } }],
  ["could not be read", { down: [SPACE_ITEMS_PATH] }],
])("the page of a space that %s says that it leaves out what sessions inside computers used", async (_, start) => {
  await openPage(spacesHub(start), addressOf("activity", RELEASE))
  expect(testId("space-computers")?.textContent).toBe(INSIDE_COMPUTERS)
})

test("the activity is read when the page opens, and again only when the spaces changed or spent something", async () => {
  const hub = spacesHub({ activity: { ...NOTHING_DONE, used: [used("tools", "shell")] } })
  const { store } = await openPage(hub, addressOf("activity", RELEASE))
  hub.activity = { ...NOTHING_DONE, used: [used("tools", "memory")] }
  await changeElsewhere(hub, store, structuredClone(TEST_SPACES))
  expect([activityReads(hub), usedItems()]).toEqual([[activityPath(RELEASE)], ["shell"]])
  const spent = { ...withSpace(TEST_SPACES, RELEASE, { spent: { usd: 0, tokens: 900, per: "month" } }), revision: TEST_SPACES.revision }
  await changeElsewhere(hub, store, spent)
  expect([activityReads(hub).length, usedItems()]).toEqual([2, ["memory"]])
  hub.activity = NOTHING_DONE
  await changeElsewhere(hub, store, withSpace(spent, CLIENT, { paused: true }))
  expect([activityReads(hub).length, usedItems()]).toEqual([3, []])
})

test.each<[string, () => Response]>([
  ["answers", () => Response.json({ ...NOTHING_DONE, used: [used("tools", "shell")] })],
  ["fails", () => { throw new Error("The disk is full.") }],
])("a read of the activity that %s after a newer one did changes nothing", async (_, answer) => {
  const late = Promise.withResolvers<void>()
  const hub = spacesHub({ activity: { ...NOTHING_DONE, used: [used("tools", "memory")] } })
  const { fetch } = hub
  let first = true
  hub.fetch = (path, init) => {
    if (path !== activityPath(RELEASE) || !first) return fetch(path, init)
    first = false
    return late.promise.then(answer)
  }
  const { store } = await openPage(hub, addressOf("activity", RELEASE))
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, CLIENT, { paused: true }))
  await act(async () => late.resolve())
  await flush()
  expect([usedItems(), shows("space-usage-failed")]).toEqual([["memory"], false])
})

test("while there is only General, the page shows what was used and changed, and names no space", async () => {
  const hub = spacesHub({ view: ONLY_GENERAL, history: { changes: [entry(9)], more: false }, activity: { ...NOTHING_DONE, used: [used("tools", "shell")] } })
  await openPage(hub, addressOf("activity", GENERAL))
  expect([shown(), usedItems(), page()!.textContent!.includes("General")]).toEqual([[9], ["shell"], false])
})

test("what was blocked is allowed in the space that refused it, by the name that it has now, and the focus stays on the page", async () => {
  const renamed = withSpace(TEST_SPACES, RELEASE, { name: "Launch" })
  const hub: SpacesHub = spacesHub({
    view: renamed,
    activity: { ...NOTHING_DONE, blocked: [BLOCKED] },
    write: (sent) => {
      if (!sent.preview) Object.assign(hub, { view: withSpace(renamed, RELEASE, { limits: {} }), activity: NOTHING_DONE })
      return saves(RELEASE)(sent)
    },
  })
  await openPage(hub, addressOf("activity", CAUDRA))
  const allow = testId("space-allow-start")!
  expect([allow.textContent, describes(allow)]).toEqual(["Allow in Launch", BLOCKED.text])
  expect([testId("space-session")?.textContent, testId("space-session")?.getAttribute("href")]).toEqual(["Untitled session", "/sessions/ses_2"])
  act(() => allow.focus())
  await click(allow)
  await click(saveButton())
  expect(hub.sent.at(-1)).toEqual({ method: "POST", path: `${SPACES_PATH}/${RELEASE}/allow`, revision: '"12"', preview: false, body: { part: "tool", item: "browser:open" } })
  expect([shows("space-allow"), shows("space-blocked"), document.activeElement === testId("space-usage")]).toEqual([false, false, true])
})

test("of a blocked command that only reads, such commands can be allowed before the whole shell", async () => {
  const blocked = { ...BLOCKED, refusal: { ...BLOCKED.refusal, item: "shell", reads: true } }
  const hub = spacesHub({ activity: { ...NOTHING_DONE, blocked: [blocked] }, write: saves(RELEASE) })
  await openPage(hub, addressOf("activity", RELEASE))
  expect(testIds("space-allow-start").map(({ textContent }) => textContent)).toEqual(["Allow read-only commands in Release", "Allow in Release"])
  for (const [at, body] of [{ read_only_commands: true }, { part: "tool", item: "shell" }].entries()) {
    await click(testIds("space-allow-start")[at]!)
    await click(saveButton())
    expect(hub.sent.at(-1)).toMatchObject({ path: `${SPACES_PATH}/${RELEASE}/allow`, preview: false, body })
  }
})

test("what was blocked tells how long ago its session was active, which can be after the block", async () => {
  const session = { ...BLOCKED.session, at: Date.now() - HOUR_MS }
  await openPage(spacesHub({ activity: { ...NOTHING_DONE, blocked: [{ ...BLOCKED, session }] } }), addressOf("activity", RELEASE))
  expect(testId("space-session")?.parentElement?.textContent).toBe("Untitled session, last active 1 hour ago")
})

test("the offer and the button that allows something tell two spaces of one name apart", async () => {
  await openPage(spacesHub({ view: TWO_RELEASES, activity: { ...NOTHING_DONE, blocked: [BLOCKED], offer: { tools: ["shell"] } } }), addressOf("activity", NEW_SPACE))
  expect([testId("space-offer")?.textContent, testId("space-allow-start")?.textContent]).toEqual([limitToUsed("Client/Release") + noNewTool("Client/Release"), "Allow in Caudra/Release"])
})

test.each(OUT_OF_REACH)("the question about a space that %s stays open and says why, and the focus stays on the page once it closes", async (_, view, write, why) => {
  const hub = spacesHub({ activity: { ...NOTHING_DONE, blocked: [BLOCKED] } })
  const { store } = await openPage(hub, addressOf("activity", CAUDRA))
  act(() => testId("space-allow-start")!.focus())
  await click(testId("space-allow-start"))
  act(() => saveButton().focus())
  hub.write = write
  // The browser takes the focus from "Allow" once that is turned off.
  act(() => saveButton().blur())
  await changeElsewhere(hub, store, view)
  await pause()
  expect([testId("space-edit-failed")?.textContent, shows("space-changed"), saveButton().disabled]).toEqual([why, false, true])
  expect([shows("space-allow-start"), document.activeElement === testId("space-usage")]).toEqual([false, false])
  await click(buttonNamed(CANCEL))
  await pause()
  expect([shows("space-allow"), document.activeElement === testId("space-usage")]).toEqual([false, true])
})

test("a machine that a hub manages shows what was blocked without a way to allow it", async () => {
  await openPage(spacesHub({ view: { ...TEST_SPACES, managed_by: "Home hub" }, activity: { ...NOTHING_DONE, blocked: [BLOCKED] } }), addressOf("activity", RELEASE))
  expect([shows("space-blocked"), shows("space-allow-start")]).toEqual([true, false])
})

test("a change is undone after a look at what that does, unless it has no way back", async () => {
  const said = toastsSaid()
  const hub = spacesHub({ history: { changes: [entry(9), entry(8, { undo: false })], more: false }, write: saves(null) })
  await openPage(hub, addressOf("activity", RELEASE))
  expect([9, 8].map((change) => undoOf(change) !== null)).toEqual([true, false])
  expect(describes(undoOf(9)!)).toBe("change 9")

  await click(undoOf(9))
  await pause()
  expect(testId("space-undo-lines")?.textContent).toBe("change 9")
  await click(saveButton())
  expect(hub.sent.map(({ path, preview }) => [path, preview])).toEqual([[`${SPACE_HISTORY_PATH}/9/undo`, true], [`${SPACE_HISTORY_PATH}/9/undo`, false]])
  expect([said(), shows("space-undo")]).toEqual([[[UNDID, true]], false])
})

test("an undo that the server refuses says why and cannot be saved", async () => {
  await openPage(spacesHub({ write: () => refused(CONFLICT, { error: CHANGED_AGAIN, kind: "undo_refused" }) }), addressOf("activity", RELEASE, { undo: 9 }))
  await pause()
  expect(testId("space-edit-failed")?.textContent).toBe(CHANGED_AGAIN)
  expect(saveButton().disabled).toBe(true)
})

test("a change that does not load cannot be undone unseen", async () => {
  const hub = spacesHub({ history: { changes: [entry(9)], more: false }, down: [SPACE_HISTORY_PATH] })
  await openPage(hub, "/spaces?undo=9")
  await pause()
  expect([testId("space-undo-failed")?.textContent, hub.sent.length, saveButton().disabled]).toEqual([CHANGE_FAILED, 0, true])
  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  await pause()
  expect([testId("space-undo-lines")?.textContent, saveButton().disabled]).toEqual(["change 9", false])
})

test("older changes follow the ones shown, and stay when a new one comes", async () => {
  const hub = spacesHub({ history: { changes: [entry(9), entry(8)], more: true } })
  const { store } = await openPage(hub, addressOf("activity", RELEASE))
  hub.history = { changes: [entry(7), entry(6)], more: false }
  await click(testId("space-changes-older"))
  expect(lastRead(hub)).toBe(`${OF_RELEASE}&before=8`)
  expect([shown(), shows("space-changes-older")]).toEqual([[9, 8, 7, 6], false])

  hub.history = { changes: [entry(SAVED_CHANGE), entry(9)], more: true }
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, RELEASE, { paused: true }))
  expect(lastRead(hub)).toBe(OF_RELEASE)
  expect([shown(), shows("space-changes-older")]).toEqual([[SAVED_CHANGE, 9, 8, 7, 6], false])

  hub.history = { changes: [entry(99), entry(98)], more: true }
  await changeElsewhere(hub, store, withSpace(hub.view, RELEASE, { paused: false }))
  expect(shown()).toEqual([99, 98])
})

test("older changes that arrive once the list began anew are left out", async () => {
  const older = Promise.withResolvers<Response>()
  const hub = spacesHub({ history: { changes: [entry(9), entry(8)], more: true } })
  const { fetch } = hub
  hub.fetch = (path, init) => (path.endsWith("before=8") ? older.promise : fetch(path, init))
  const { store } = await openPage(hub, addressOf("activity", RELEASE))
  await click(testId("space-changes-older"))
  hub.history = { changes: [entry(99), entry(98)], more: true }
  await changeElsewhere(hub, store, withSpace(TEST_SPACES, RELEASE, { paused: true }))
  await act(async () => older.resolve(Response.json({ changes: [entry(7)], more: false })))
  await flush()
  expect([shown(), shows("space-changes-older")]).toEqual([[99, 98], true])
})

test("All spaces shows the changes of every space, and a long one in part", async () => {
  const lines = Array.from({ length: 14 }, (_, index) => `line ${index}`)
  const hub = spacesHub({ history: { changes: [entry(9, { lines, actor: "web:Living room laptop" })], more: false } })
  await openPage(hub, addressOf("activity", ALL_SPACES))
  expect(lastRead(hub)).toBe(SPACE_HISTORY_PATH)
  const [change] = testIds("space-change")
  expect([...change!.querySelectorAll("li")].map(({ textContent }) => textContent)).toEqual([...lines.slice(0, 10), andMore(4)])
  expect(change!.textContent).toContain("Living room laptop, ")
})

test("a change made since the page last read the time was made now", async () => {
  await openPage(spacesHub({ history: { changes: [entry(9, { at_ms: Date.now() + MINUTE_MS })], more: false } }), addressOf("activity", RELEASE))
  expect(testId("space-change")?.querySelector("time")?.textContent).toBe("now")
})

test.each([
  ["space-usage-failed", USED_FAILED, activityPath(RELEASE), [[], [9]]],
  ["space-changes-failed", CHANGES_FAILED, SPACE_HISTORY_PATH, [["shell"], []]],
])("%s says so beside what did load, which is read again when asked", async (failed, words, path, loaded) => {
  const hub = spacesHub({ activity: { ...NOTHING_DONE, used: [used("tools", "shell")] }, history: { changes: [entry(9)], more: false }, down: [path] })
  await openPage(hub, addressOf("activity", RELEASE))
  expect([testId(failed)?.textContent, [usedItems(), shown()]]).toEqual([words, loaded])
  hub.down = []
  await click(buttonNamed(TRY_AGAIN))
  expect([shows(failed), usedItems(), shown()]).toEqual([false, ["shell"], [9]])
})

test.each(["space-changes-older", "space-change-undo"])("the focus stays at %s, or goes to the page when that is gone", async (focused) => {
  const hub = spacesHub({ history: { changes: [entry(9)], more: true } })
  await openPage(hub, addressOf("activity", RELEASE))
  hub.history = { changes: [entry(8)], more: false }
  for (const id of ["space-changes-older", focused]) act(() => testId(id)!.focus())
  await click(testId("space-changes-older"))
  expect([shows("space-changes-older"), document.activeElement === (testId(focused) ?? page())]).toEqual([false, true])
})
