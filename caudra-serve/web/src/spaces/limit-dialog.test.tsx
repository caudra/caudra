import { act } from "react"
import { afterEach, expect, test } from "bun:test"

import { LimitsPage } from "#web/spaces/limits-page"
import { choose, click, mount, pause, press, saveButton, shows, testId, testIds, toastsSaid, type, unmount } from "#web/test/spaces"
import { SELF_NODE } from "@/lib/node"
import { imageModelsPath } from "@/models/api"
import { ALL_SPACES, GENERAL, SPACE_ACCESS_PATH, SPACE_CHOICES_PATH } from "@/spaces/api"
import type { Part } from "@/spaces/model"
import { blockedBy, coveredBy, LIST_FAILED, READING_LIST, sessionsText } from "@/spaces/text"
import { activityPath, CLIENT, NOTHING_DONE, ONLY_GENERAL, saves, spacesHub, TEST_SPACES, withSpace, written, type SpacesHub } from "@/test/spaces"

const CHOICES = { tools: [{ group: "", names: ["file_read", "file_write", "shell"] }], efforts: [], computers_only: null }
const MODULES = { ...CHOICES, tools: [...CHOICES.tools, { group: "browser", names: ["browser", "browser:click", "browser:open"] }] }
const IMAGE = { model: "local/draw", label: "Studio Pencil", backend: "Local", login_hint: null, price: null }
const IMAGES = { [imageModelsPath(SELF_NODE)]: { choices: [IMAGE], picked: null, in_use: null } }
const FIRST = { id: "s", title: "Drawing", at: 1 }
const opened = (...hosts: string[]) => ({ ...NOTHING_DONE, used: hosts.map((item) => ({ part: "websites" as const, item, sessions: 2, first: FIRST })) })
const USED = { ...NOTHING_DONE, used: [{ part: "models.images" as const, item: IMAGE.model, sessions: 2, first: FIRST }] }
const field = (id: string) => testId(id) as HTMLInputElement
const filter = () => field("set-filter")
const option = (id: string) => testIds("set-filter-option").find(({ dataset }) => dataset.id === id) ?? null
const group = (title: string) => testIds("set-filter-group").find(({ textContent }) => textContent!.startsWith(title)) ?? null
const ticked = () => testIds("set-filter-option").filter((row) => row.getAttribute("aria-selected") === "true").map(({ dataset }) => dataset.id)
const actual = (hub: SpacesHub) => hub.sent.filter(({ preview }) => !preview).map(({ body }) => body)

afterEach(unmount)

async function open(edit: Part, start: Partial<SpacesHub> = {}) {
  const hub = spacesHub({ choices: CHOICES, write: saves(CLIENT), ...start })
  await mount(hub, <LimitsPage />, { at: `/spaces/${CLIENT}/limits?edit=${edit}` })
  return hub
}

async function paste(text: string) {
  const clipboardData = new DataTransfer()
  clipboardData.setData("text/plain", text)
  await act(async () => void filter().dispatchEvent(new ClipboardEvent("paste", { clipboardData, bubbles: true, cancelable: true })))
}

test("the filter finds a used image model by its label among hundreds and saves its ID once", async () => {
  const choices = [IMAGE, ...Array.from({ length: 300 }, (_, i) => ({ ...IMAGE, label: `Camera ${i}`, model: `local/camera-${i}` }))]
  const hub = await open("models.images", { answers: { [imageModelsPath(SELF_NODE)]: { choices, picked: null, in_use: null } }, activity: USED })
  await click(testId("set-form-only"))
  expect(testIds("set-filter-option")[0]?.textContent).toBe(`${IMAGE.label}${IMAGE.model}${sessionsText(2)}`)
  await type(filter(), "pencil")
  expect(testIds("set-filter-option")).toHaveLength(1)
  await press(filter(), "ArrowDown")
  await press(filter(), "Enter")
  await pause()
  await click(saveButton())
  expect(actual(hub)).toEqual([{ limits: { models: { images: { only: [IMAGE.model] } } } }])
})

test.each(["slow", "failed"])("a %s list leaves the used options and hand-written entries available", async (state) => {
  const hub = await open("models.images", { activity: USED, down: state === "slow" ? [] : [imageModelsPath(SELF_NODE)] })
  await click(testId("set-form-except"))
  expect(testId("set-filter-list")?.textContent).toContain(state === "slow" ? READING_LIST : LIST_FAILED)
  await click(testId("set-filter-option"))
  await type(filter(), "  preview/paint ")
  await pause()
  expect(saveButton().disabled).toBe(true)
  await act(async () => saveButton().form!.requestSubmit())
  expect(actual(hub)).toEqual([])
  await press(filter(), "Enter")
  await type(filter(), "preview/paint")
  expect(field("set-filter-add").disabled).toBe(true)
  await pause()
  await click(saveButton())
  expect(actual(hub)).toEqual([{ limits: { models: { images: { except: [IMAGE.model, "preview/paint"] } } } }])
})

test("the box of a module blocks all of it by its one name", async () => {
  const hub = await open("tools", { choices: MODULES })
  await click(testId("set-form-except"))
  await click(option("browser:open"))
  await click(option("shell"))
  await click(group("browser"))
  expect([group("browser")!.textContent, ticked()]).toEqual(["browserAll, also what is added later", ["shell", "browser:click", "browser:open"]])
  await pause()
  await click(saveButton())
  expect(actual(hub)).toEqual([{ limits: { tools: { except: ["browser", "shell"] } } }])
})

test("leaving one tool out of a blocked module blocks the others by name", async () => {
  const hub = await open("tools", { choices: MODULES, view: withSpace(TEST_SPACES, CLIENT, { limits: { tools: { except: ["browser", "shell"] } } }) })
  await click(option("browser:open"))
  expect([group("browser")!.textContent, ticked()]).toEqual(["browser1 of 2", ["shell", "browser:click"]])
  await pause()
  await click(saveButton())
  expect(actual(hub)).toEqual([{ limits: { tools: { except: ["browser:click", "shell"] } } }])
})

test("the box of a group leaves alone what the search hides", async () => {
  await open("models.images", { answers: IMAGES, view: withSpace(TEST_SPACES, CLIENT, { limits: { models: { images: { except: ["local/preview"] } } } }) })
  for (const held of [["Local2 of 2", ["local/preview", IMAGE.model]], ["Local1 of 2", ["local/preview"]]]) {
    await type(filter(), "draw")
    await click(group("Local"))
    await type(filter(), "")
    expect([group("Local")!.textContent, ticked()]).toEqual(held)
  }
})

test("a search for the heading of a group shows all that its box checks", async () => {
  await open("tools", { activity: { ...NOTHING_DONE, used: [{ part: "tools", item: "shell", sessions: 2, first: FIRST }] } })
  await click(testId("set-form-only"))
  await type(filter(), "tools")
  await click(group("Tools"))
  expect(ticked()).toEqual(["shell", "file_read", "file_write"])
})

test("a wider entry does not hide that a space around blocks a name", async () => {
  const host = "ads.example.com"
  await open("websites", { activity: opened(host), answers: { [SPACE_ACCESS_PATH]: { blocked: { [host]: { [ALL_SPACES]: ALL_SPACES } } } }, view: withSpace(TEST_SPACES, CLIENT, { limits: { websites: { only: ["example.com"] } } }) })
  expect(option(host)!.textContent).toBe(`${host}${coveredBy("example.com")} · ${blockedBy("All spaces")}`)
})

test("a text that only searched is no name of the limit", async () => {
  const hub = await open("models.images", { answers: IMAGES })
  await click(testId("set-form-only"))
  await type(filter(), "local/dr")
  await pause()
  await click(group("Local"))
  await click(option(IMAGE.model))
  await pause()
  await click(saveButton())
  expect(actual(hub)).toEqual([{ limits: { models: { images: { only: [] } } } }])
})

test("a website stays in the limit as long as a wider one does", async () => {
  const hub = await open("websites", { activity: opened("docs.stripe.com", "github.com"), view: withSpace(TEST_SPACES, CLIENT, { limits: { websites: { except: ["stripe.com"] } } }) })
  await click(option("docs.stripe.com"))
  expect([ticked(), option("docs.stripe.com")!.textContent]).toEqual([["stripe.com", "docs.stripe.com"], `docs.stripe.com${coveredBy("stripe.com")}`])
  await click(group("Used here"))
  await pause()
  await click(saveButton())
  expect(actual(hub)).toEqual([{ limits: { websites: { except: ["github.com", "stripe.com"] } } }])
})

test("the box of a module stays checked as long as a wider entry holds for all of it", async () => {
  await open("tools", { choices: MODULES, view: withSpace(TEST_SPACES, CLIENT, { limits: { tools: { except: ["browser*"] } } }) })
  await click(group("browser"))
  expect([group("browser")!.textContent, ticked()]).toEqual(["browser2 of 2", ["browser*", "browser:click", "browser:open"]])
})

test("a link that is pasted after a search is no search, so nobody saves without adding it", async () => {
  await open("websites", { activity: opened("docs.stripe.com") })
  await click(testId("set-form-except"))
  await type(filter(), "stripe.com")
  await click(option("docs.stripe.com"))
  await pause()
  expect(saveButton().disabled).toBe(false)
  await type(filter(), "")
  await paste("https://www.stripe.com/")
  await pause()
  expect([filter().value, field("set-filter-add").disabled, saveButton().disabled]).toEqual(["stripe.com", false, true])
})

test("a search stays while several of its matches are ticked and keeps nobody from saving, but a name that is not added does", async () => {
  const hub = await open("tools")
  await click(testId("set-form-only"))
  await type(filter(), "file")
  await pause()
  expect(saveButton().disabled).toBe(true)
  for (const id of ["file_read", "file_write"]) await click(option(id))
  await pause()
  expect([filter().value, ticked(), saveButton().disabled]).toEqual(["file", ["file_read", "file_write"], false])
  await type(filter(), "file_mov")
  await pause()
  expect([field("set-filter-add").disabled, saveButton().disabled]).toEqual([false, true])
  await type(filter(), "file_read")
  await pause()
  expect([testId("set-filter-said")?.textContent, field("set-filter-add").disabled, saveButton().disabled]).toEqual(["file_read is in the list already.", true, false])
  await click(saveButton())
  expect(actual(hub)).toEqual([{ limits: { tools: { only: ["file_read", "file_write"] } } }])
})

test("a failed activity read still leaves choices and picked names visible", async () => {
  await open("tools", { down: [activityPath(CLIENT)], view: withSpace(TEST_SPACES, CLIENT, { limits: { tools: { only: ["removed"] } } }) })
  expect(testIds("set-filter-option").map(({ dataset }) => dataset.id)).toEqual(["removed", "file_read", "file_write", "shell"])
  expect(testId("set-filter-list")?.textContent).toContain(LIST_FAILED)
})

test("paste takes the host alone, not several lines, and the server identifies the space blocking it", async () => {
  const host = "api.ads.example.com"
  const hub = await open("websites", { answers: { [SPACE_ACCESS_PATH]: { blocked: { [host]: { [ALL_SPACES]: ALL_SPACES } } } } })
  await click(testId("set-form-only"))
  await paste("one.test\ntwo.test")
  expect([filter().value, filter().getAttribute("aria-invalid")]).toEqual(["", "true"])
  await paste(` http://user:password@${host}:8443/path?x=1\n`)
  expect(filter().value).toBe(host)
  await pause()
  expect(testId("set-filter-said")?.textContent).toContain(blockedBy("All spaces"))
  await press(filter(), "Enter")
  await pause()
  expect(testId("set-filter-option")?.textContent).toContain(blockedBy("All spaces"))
  await click(saveButton())
  expect(actual(hub)).toEqual([{ limits: { websites: { only: [host] } } }])
})

test("a command and its reach only fill the field until Add, then Save also keeps a non-shell block", async () => {
  const command = "git push origin main"
  const hub = await open("commands", { activity: { ...NOTHING_DONE, commands: [command] } })
  await click(testId("blocked-command-option"))
  expect([field("blocked-command").value, saveButton().disabled]).toEqual([command, true])
  await click(testIds("blocked-reach-choice")[1]!)
  await pause()
  expect([field("blocked-command").value, hub.sent, shows("blocked-row")]).toEqual(["git push *", [], false])
  await click(testId("blocked-command-add"))
  await type(field("blocked-command"), "git push *")
  expect(field("blocked-command-add").disabled).toBe(true)
  await choose(testId("blocked-tool"), "file_write")
  expect(field("blocked-command").placeholder).toBe("src/**")
  expect(testId("blocked-command-said")?.textContent).toContain("src/**")
  await type(field("blocked-command"), "https://example.com/src/*")
  expect(field("blocked-command-add").disabled).toBe(false)
  await type(field("blocked-command"), "  src/* ")
  await pause()
  expect([saveButton().disabled, field("blocked-command-add").disabled]).toEqual([true, true])
  await click(testId("blocked-command-fix"))
  expect([field("blocked-command").value, testIds("blocked-row").length]).toEqual(["src/**", 1])
  await press(field("blocked-command"), "Enter")
  await pause()
  await click(saveButton())
  expect(actual(hub)).toEqual([{ limits: { blocked: [{ tool: "shell", scope: "git push *" }, { tool: "file_write", scope: "src/**" }] } }])
})

test("without a tool list, the keyboard can still pick and then add a command from activity", async () => {
  const hub = await open("commands", { down: [SPACE_CHOICES_PATH], activity: { ...NOTHING_DONE, commands: ["bun test"] } })
  expect(testId("blocked-command-option")?.textContent).toBe("bun test")
  await press(field("blocked-command"), "ArrowDown")
  await press(field("blocked-command"), "Enter")
  expect([field("blocked-command").value, shows("blocked-row"), hub.sent]).toEqual(["bun test", false, []])
  await press(field("blocked-command"), "Enter")
  expect([testId("blocked-pattern")?.textContent, actual(hub)]).toEqual(["bun test", []])
})

test.each([["budget", null], ["websites", "set-form-only"], ["commands", "commands-read_only"]])("with only General the %s dialog names no space, nor does it for a session that loses something", async (part, choice) => {
  const said = toastsSaid()
  const affected = [{ session: "s1", name: "Ship it", space: GENERAL, stops: false, loses: ["the tool shell"] }]
  const view = withSpace(ONLY_GENERAL, ALL_SPACES, { limits: { changes_only_in_projects: true } })
  await mount(spacesHub({ view, write: (sent) => (sent.preview ? written({ affected }) : saves(ALL_SPACES)(sent)) }), <LimitsPage />, { at: `/spaces/${ALL_SPACES}/limits?edit=${part}` })
  if (choice === null) await type(field("budget-usd"), "20")
  else await click(testId(choice))
  await pause()
  expect(testId("space-review-affected")?.textContent).toBe("Ship it loses the tool shell.")
  expect(testId("space-limit")!.textContent).not.toMatch(/space/i)
  await click(saveButton())
  expect(said()).toEqual([["Saved the limits.", true]])
})

test("General alone is told when the budget of all spaces runs out before its own", async () => {
  const view = withSpace(ONLY_GENERAL, ALL_SPACES, { limits: { budget: { usd: 10, per: "month" } } })
  await mount(spacesHub({ view, write: saves(GENERAL) }), <LimitsPage />, { at: `/spaces/${GENERAL}/limits?edit=budget` })
  await type(field("budget-usd"), "50")
  expect(testId("budget-said")?.textContent).toBe("All spaces has $10.00 a month for everything in it, so that runs out first.")
})

test("changing the budget period keeps the saved fraction of a cent", async () => {
  const hub = await open("budget", { view: withSpace(TEST_SPACES, CLIENT, { limits: { budget: { usd: 0.125, per: "day" } } }) })
  expect([field("budget-usd").value, shows("budget-fix")]).toEqual(["0.125", false])
  await choose(testId("budget-per"), "Week")
  await pause()
  await click(saveButton())
  expect(actual(hub)).toEqual([{ limits: { budget: { usd: 0.125, per: "week" } } }])
})

test("budget corrections and spending suggestions fill the fields, and only Save sends both caps", async () => {
  const spent_in = { day: { usd: 0, tokens: 0 }, week: { usd: 46.2, tokens: 120 }, month: { usd: 184.6, tokens: 300 } }
  const hub = await open("budget", { view: withSpace(TEST_SPACES, CLIENT, { spent_in, limits: { effort: "low" } }) })
  expect(testId("budget-spent")?.textContent).toContain("UTC")
  await type(field("budget-usd"), "1.000")
  await pause()
  expect([saveButton().disabled, hub.sent]).toEqual([true, []])
  await click(testIds("budget-fix")[1]!)
  expect([field("budget-usd").value, testId("budget-said")?.textContent]).toEqual(["1.00", expect.stringContaining("stop now")])
  await type(field("budget-tokens"), "200k")
  await click(testId("budget-fix"))
  await click(testId("budget-near"))
  await pause()
  expect([field("budget-usd").value, field("budget-tokens").value, actual(hub)]).toEqual(["50", "200,000", []])
  await click(saveButton())
  expect(actual(hub)).toEqual([{ limits: { effort: "low", budget: { per: "week", usd: 50, tokens: 200000 } } }])
})
