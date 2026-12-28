import { expect, test, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { existsSync } from "node:fs"
import { rm } from "node:fs/promises"
import { basename, join } from "node:path"
import { promisify } from "node:util"

import { SEND_AGAIN } from "../client/src/hub-provider-accounts/text"
import { belongsTo, noUse } from "../client/src/hub-projects/text"
import { PLACE_SEPARATOR } from "../client/src/projects/api"
import { ALL_SPACES, SPACES_PATH, type ItemSet, type SpacesView } from "../client/src/spaces/api"
import { SHELL } from "../client/src/spaces/model"
import * as words from "../client/src/spaces/text"
import { askBeforeCalls, choosePlace, sessionAfter, showProjectList } from "./actions"
import { asOwner, runtime, signIn } from "./linked-machine"
import { appAction } from "./menus"
import { ASK_REGION, HOLD_DONE, HOLD_PROMPT, HOLD_STATUS, NODE_NOTE, NODE_PROMPT, NODE_REPLY, SMOKE_PROMPT, SMOKE_REPLY, WEB_ASK_NOTE_PROMPT, WEB_ASK_REPLY } from "./model"
import { hideSidebarSheet, sidebar } from "./settings"
import { chat, deleteSpaces, EVERY_SPACE, expectNoOverflow, limitRow, NEW_SESSION, newSpace, openLimits, openOverview, openSpacePage, pageErrors, pickSpace, reply, repositories, save, send, sessionRow, spaceRow, toast } from "./spaces"
import { releaseModel } from "./timeline"

const exec = promisify(execFile)
const ALL_PROJECTS = "All projects"
const UNNAMED = "General"
/** What the sidebar calls its pages while there is only General. */
const WORKSPACE = "Workspace"
const RELEASE = "Release"
const CLIENT = "Client"
const CAUDRA = "Caudra"
const NIGHTLY = "Nightly"
const MODEL = "scripted/scripted"
const NO_SHELL: ItemSet = { except: [SHELL] }
/** The tool of [`SMOKE_PROMPT`], which reads a file of the project without a question. */
const READ = "file_read"
/** How many chats in a row have to do without a new tool before the web UI offers the ones used so far. */
const CALM_CHATS = 5
const NIGHTLY_BUDGET = { tokens: 5_000_000, per: "day" } as const
const STEP_MS = 15_000
const REPLY_MS = 40_000
const JOURNEY_MS = 300_000

test.use({ actionTimeout: STEP_MS })

/** Opens the dialog of the tools and blocks `tool` in its draft. */
async function draftBlock(page: Page, tool: string) {
  await limitRow(page, "tools").getByTestId("space-limit-change").click()
  const dialog = page.getByTestId("space-limit")
  await dialog.getByTestId("set-form-except").click()
  await dialog.getByTestId("set-filter").fill(tool)
  await dialog.getByTestId("set-filter").press("Enter")
  return dialog
}

test.afterEach("each test starts with only General", ({ page }) => deleteSpaces(page))

test("a space blocks its chats without a question, a card allows it again, and an undo takes that back", async ({ page }, info) => {
  test.setTimeout(JOURNEY_MS)
  const errors = pageErrors(page)
  const hub = await runtime()
  const [app, site] = (await repositories(hub, info, "app", "site")) as [string, string]
  await signIn(page, hub)

  const first = await test.step("with only General the switcher, the list and Home name no space", async () => {
    let path = ""
    for (const root of [site, app]) {
      path = await chat(page, root, SMOKE_PROMPT)
      await expect(reply(page, SMOKE_REPLY)).toBeVisible({ timeout: REPLY_MS })
    }
    const bar = await sidebar(page)
    await expect(sessionRow(bar, path).getByTestId("session-place")).toHaveText(new RegExp(`^${basename(app)}`))
    await expect(bar.getByTestId("space-switcher")).toHaveCount(0)
    await expect(bar.getByTestId("space-pages-fold")).toHaveText(WORKSPACE)
    await showProjectList(bar)
    await expect(bar.getByTestId("project").filter({ hasText: basename(app) })).toBeVisible()
    await expect(bar.getByTestId("project-space")).toHaveCount(0)
    await bar.getByTestId("scope-overview").click()
    await hideSidebarSheet(page)
    await expect(page.getByTestId("home-heading").filter({ visible: true })).toHaveText(ALL_PROJECTS)
    await expect(page.locator(`[data-testid="home-session"][data-session-id="${basename(path)}"]`)).not.toContainText(UNNAMED)
    return path
  })

  await test.step("the overview lists General alone, and makes the first space with two projects", async () => {
    await openOverview(page)
    await expect(page.getByTestId("space-row")).toHaveCount(1)
    await expect(spaceRow(page, UNNAMED).getByTestId("space-summary")).toContainText(words.everythingIn(UNNAMED))
    await expectNoOverflow(page)
    await page.getByTestId("space-new-start").click()
    const dialog = page.getByTestId("space-new")
    await dialog.getByTestId("space-name").fill(RELEASE)
    for (const root of [app, site]) await dialog.getByRole("checkbox", { name: basename(root) }).click()
    await save(page, "space-new", words.createdSpace(RELEASE))
    await expect(spaceRow(page, RELEASE).getByTestId("space-summary")).toContainText(words.listText([app, site].map((root) => basename(root))))
  })

  await test.step("its limits block the shell", async () => {
    await openLimits(page, RELEASE)
    await draftBlock(page, SHELL)
    await save(page, "space-limit", words.limitsSaved(RELEASE))
    await expect(limitRow(page, "tools").getByTestId("space-limit-value")).toHaveText(words.partWords(NO_SHELL))
  })

  const card = page.getByTestId("refusal-card")
  const expectBlocked = async (root: string) => {
    await expect(reply(page, NODE_REPLY)).toBeVisible({ timeout: REPLY_MS })
    await expect(card).toContainText(words.blockedBy(RELEASE))
    await expect(page.getByTestId("attention-seat").locator("[data-shown=true]")).toHaveCount(0)
    expect(existsSync(join(root, NODE_NOTE))).toBe(false)
  }
  await test.step("a call in it is blocked without a question, until the card allows it", async () => {
    await page.goto(first)
    await expect(sessionRow(await pickSpace(page, EVERY_SPACE), first).getByTestId("session-place")).toHaveText(new RegExp(`^${RELEASE}${PLACE_SEPARATOR}${basename(app)}`))
    await chat(page, app, NODE_PROMPT)
    await expectBlocked(app)
    await expectNoOverflow(page)
    await card.getByTestId("refusal-allow").click()
    await expect(page.getByTestId("space-allow")).toContainText(words.SHELL_GETS_AROUND)
    await save(page, "space-allow", `${RELEASE} allows ${SHELL} now.`)
    await expect(card.getByTestId("refusal-allowed")).toBeVisible()
    await send(page, NODE_PROMPT)
    await expect.poll(() => existsSync(join(app, NODE_NOTE)), { timeout: REPLY_MS }).toBe(true)
  })

  await test.step("undoing that in Activity blocks the other project of the space too", async () => {
    await openLimits(page, RELEASE)
    await openSpacePage(page, "activity")
    await page.getByTestId("space-change").first().getByTestId("space-change-undo").click()
    await save(page, "space-undo", words.UNDID)
    await page.goto(first)
    await chat(page, site, NODE_PROMPT)
    await expectBlocked(site)
  })

  await test.step("a blocked model ends the turn, and its card allows the model again", async () => {
    const { spaces } = await asOwner<SpacesView>(page, "GET", SPACES_PATH)
    const { id } = spaces.find(({ name }) => name === RELEASE)!
    await asOwner(page, "PATCH", `${SPACES_PATH}/${id}`, { limits: { models: { chat: { except: [MODEL] } } } })
    await send(page, SMOKE_PROMPT)
    const ended = page.locator('[data-testid="refusal-card"][data-ended="error"]')
    await expect(ended).toContainText(words.blockedBy(RELEASE))
    await ended.getByTestId("refusal-allow").click()
    await save(page, "space-allow", `${RELEASE} allows the model ${MODEL} now.`)
    await expect(ended.getByTestId("refusal-allowed")).toContainText(SEND_AGAIN)
    await send(page, SMOKE_PROMPT)
    await expect(reply(page, SMOKE_REPLY)).toBeVisible({ timeout: REPLY_MS })
  })
  expect(errors).toEqual([])
})

test("spaces keep their chats apart, share a project, and pause with what runs in them", async ({ page }, info) => {
  test.setTimeout(JOURNEY_MS)
  const errors = pageErrors(page)
  const hub = await runtime()
  const [app, site, core] = (await repositories(hub, info, "release", "client", "caudra")) as [string, string, string]
  await signIn(page, hub)
  await newSpace(page, { name: RELEASE, parent: ALL_SPACES, limits: { tools: NO_SHELL } })
  for (const name of [CLIENT, CAUDRA]) await newSpace(page, { name, parent: ALL_SPACES })

  const waiting = [[RELEASE, app], [CLIENT, site]] as const
  const chats = await test.step("chats started in a picked space wait there, and Needs you says in which", async () => {
    const started: string[] = []
    for (const [space, root] of waiting) {
      await pickSpace(page, space)
      started.push(await chat(page, root, WEB_ASK_NOTE_PROMPT))
      await expect(page.getByTestId("attention-seat").getByText(ASK_REGION.question).filter({ visible: true })).toBeVisible({ timeout: REPLY_MS })
    }
    const needs = (await sidebar(page)).getByTestId("needs-you")
    for (const [index, [space]] of waiting.entries()) await expect(sessionRow(needs, started[index]!).getByTestId("session-space")).toHaveText(new RegExp(`^${space}`))
    return started
  })

  await test.step("the list of a picked space holds only its chats, once they wait for nobody", async () => {
    for (const path of chats) {
      await page.goto(path)
      const seat = page.getByTestId("attention-seat").filter({ visible: true })
      await seat.getByRole("radio").first().check()
      await seat.getByRole("button", { name: "Answer", exact: true }).click()
      await expect(reply(page, WEB_ASK_REPLY)).toBeVisible({ timeout: REPLY_MS })
    }
    for (const [index, [space]] of waiting.entries()) {
      const bar = await pickSpace(page, space)
      await expect(sessionRow(bar, chats[index]!)).toBeVisible()
      await expect(sessionRow(bar, chats[1 - index]!)).toHaveCount(0)
    }
  })

  const flow = page.getByTestId("new-session-flow").filter({ visible: true })
  await test.step("a new chat of a picked space opens in a project of that space, though another was used last", async () => {
    await pickSpace(page, RELEASE)
    await hideSidebarSheet(page)
    await appAction(page, NEW_SESSION)
    await expect(flow.getByTestId("place-chip")).toHaveAttribute("title", app)
    const before = new URL(page.url()).pathname
    await flow.getByTestId("starter-prompt").fill(SMOKE_PROMPT)
    await flow.getByTestId("new-session").click()
    const path = await sessionAfter(page, before)
    await expect(sessionRow(await sidebar(page), path)).toBeVisible()
  })

  await test.step("a project moves to another space and is shared with one from the list of projects", async () => {
    await pickSpace(page, CAUDRA)
    await chat(page, core, SMOKE_PROMPT)
    await expect(reply(page, SMOKE_REPLY)).toBeVisible({ timeout: REPLY_MS })
    const projectsOf = async (space: string) => {
      const bar = await pickSpace(page, space)
      await showProjectList(bar)
      return (root: string) => bar.getByTestId("project-item").filter({ hasText: basename(root) })
    }
    const put = async (project: Locator, way: "move" | "share", into: string, said: string) => {
      await expect(page.locator('[data-section="working"]'), "the list below has moved up").toHaveCount(0)
      await project.getByTestId("project").hover()
      await project.getByTestId("project-actions").click()
      await page.getByTestId(`item-${way}`).click()
      await page.getByTestId("space-item-into").click()
      await page.getByRole("option", { name: into }).click()
      await save(page, `space-item-${way}`, said)
    }
    await put((await projectsOf(CAUDRA))(core), "share", RELEASE, words.sharedItems([basename(core)], RELEASE))
    const inRelease = await projectsOf(RELEASE)
    await expect(inRelease(core).getByTestId("project-space")).toHaveText(CAUDRA)
    const moved = words.movedItems([basename(app)], CLIENT)
    await put(inRelease(app), "move", CLIENT, moved)
    await expect(inRelease(app)).toHaveCount(0)
    await toast(page, moved).getByRole("button", { name: words.UNDO, exact: true }).click()
    await save(page, "space-undo", words.UNDID)
    await expect((await projectsOf(RELEASE))(app)).toBeVisible()
  })

  await test.step("a project of Caudra works in the space that is picked", async () => {
    await page.goto(chats[0]!)
    await pickSpace(page, RELEASE)
    await hideSidebarSheet(page)
    await appAction(page, NEW_SESSION)
    await choosePlace(page, core)
    await expect(flow.getByTestId("starter-space")).toContainText(RELEASE)
    const before = new URL(page.url()).pathname
    await flow.getByTestId("starter-prompt").fill(NODE_PROMPT)
    await flow.getByTestId("new-session").click()
    const path = await sessionAfter(page, before)
    await expect(page.getByTestId("refusal-card")).toContainText(words.blockedBy(RELEASE))
    await expect(sessionRow(await sidebar(page), path)).toBeVisible()
    await expect(sessionRow(await pickSpace(page, CAUDRA), path)).toHaveCount(0)
  })

  await test.step("an inner space shows its budget and the limits around it", async () => {
    await openLimits(page, RELEASE)
    await page.getByTestId("space-more").click()
    await page.getByRole("menuitem", { name: words.NEW_SPACE_INSIDE, exact: true }).click()
    await page.getByTestId("space-new").getByTestId("space-name").fill(NIGHTLY)
    await save(page, "space-new", words.createdSpace(NIGHTLY))
    await limitRow(page, "budget").getByTestId("space-limit-change").click()
    await page.getByTestId("budget-tokens").fill(String(NIGHTLY_BUDGET.tokens))
    await page.getByTestId("budget-per").click()
    await page.getByRole("option", { name: words.PERIOD_NAMES[NIGHTLY_BUDGET.per], exact: true }).click()
    await save(page, "space-limit", words.limitsSaved(NIGHTLY))
    await expect(limitRow(page, "budget").getByTestId("space-limit-value")).toHaveText(words.partWords(NIGHTLY_BUDGET))
    await expect(limitRow(page, "tools").getByTestId("space-limit-value")).toHaveText(words.SAME_AS_ABOVE)
    await expect(limitRow(page, "tools").getByTestId("space-limit-around")).toHaveText(`${RELEASE}: ${words.partWords(NO_SHELL)}`)
  })

  await test.step("the overview counts a running chat, a pause stops it, and a resume lets it go on", async () => {
    await page.goto(chats[0]!)
    await pickSpace(page, RELEASE)
    const held = await chat(page, app, HOLD_PROMPT)
    await expect(reply(page, HOLD_STATUS)).toBeVisible({ timeout: REPLY_MS })
    await openOverview(page)
    const running = spaceRow(page, RELEASE).getByTestId("space-running")
    await expect(running).toHaveText(words.runningText(1))
    await openLimits(page, RELEASE)
    await page.getByTestId("space-pause-start").click()
    await expect(page.getByTestId("space-pause").getByTestId("space-review-affected")).toContainText(`in ${RELEASE} stops.`)
    await save(page, "space-pause", words.pausedSpace(RELEASE))
    await openOverview(page)
    await expect(running).toHaveCount(0)
    for (const [name, said] of [[RELEASE, words.PAUSED], [NIGHTLY, words.pausedByText(RELEASE)]] as const) await expect(spaceRow(page, name).getByTestId("space-paused")).toHaveText(said)
    await expectNoOverflow(page)
    await openLimits(page, RELEASE)
    await page.getByTestId("space-resume").click()
    await expect(toast(page, words.resumedSpace(RELEASE))).toBeVisible()
    await openOverview(page)
    await expect(running).toHaveText(words.runningText(1))
    await releaseModel(page)
    await page.goto(held)
    await expect(reply(page, HOLD_DONE)).toBeVisible({ timeout: REPLY_MS })
  })
  expect(errors).toEqual([])
})

test("a space whose chats need no new tool offers the ones they used as a limit", async ({ page }, info) => {
  test.setTimeout(JOURNEY_MS)
  const errors = pageErrors(page)
  const hub = await runtime()
  const [root] = (await repositories(hub, info, "learned")) as [string]
  const note = join(root, NODE_NOTE)
  await signIn(page, hub)
  const space = await newSpace(page, { name: RELEASE, parent: ALL_SPACES })
  await asOwner(page, "PATCH", `${SPACES_PATH}/${space}`, { default_mode: "ask" })
  const question = page.getByTestId("permission-card").filter({ visible: true })
  const hint = page.getByTestId("limits-hint").filter({ visible: true })
  const ask = async () => {
    const path = await chat(page, root)
    await askBeforeCalls(page)
    await send(page, NODE_PROMPT)
    await expect(question).toBeVisible({ timeout: REPLY_MS })
    return path
  }
  const allow = async () => {
    await question.locator('[data-kind="allow_once"]').click()
    await expect(reply(page, NODE_REPLY)).toBeVisible({ timeout: REPLY_MS })
  }

  const waiting = await test.step("the hint waits until five chats in a row needed no new tool", async () => {
    await pickSpace(page, RELEASE)
    await ask()
    await expect(hint).toHaveCount(0)
    await allow()
    await send(page, SMOKE_PROMPT)
    await expect(reply(page, SMOKE_REPLY)).toBeVisible({ timeout: REPLY_MS })
    for (let calm = 0; calm < CALM_CHATS; calm++) {
      await chat(page, root, SMOKE_PROMPT)
      await expect(reply(page, SMOKE_REPLY)).toBeVisible({ timeout: REPLY_MS })
    }
    const path = await ask()
    await expect(hint).toContainText(words.noNewTool(RELEASE))
    await expectNoOverflow(page)
    return path
  })

  await test.step("its limits are the tools the chats used, without the one the user takes off", async () => {
    await hint.getByRole("link", { name: words.REVIEW_LIMITS, exact: true }).click()
    const offer = page.getByTestId("space-offer")
    await expect(offer).toContainText(words.limitToUsed(RELEASE))
    await page.getByTestId("space-offer-review").click()
    const dialog = page.getByTestId("space-limit")
    const listed = (tool: string) => dialog.locator(`[data-testid="set-filter-option"][data-id="${tool}"]`)
    for (const tool of [SHELL, READ]) await expect(listed(tool)).toHaveAttribute("aria-selected", "true")
    await listed(READ).click()
    await dialog.getByTestId("space-stop-asking").click()
    await save(page, "space-limit", words.limitsSaved(RELEASE))
    await expect(offer).toHaveCount(0)
  })

  await test.step("a new chat runs a listed tool without a question and is refused another", async () => {
    await page.goto(waiting)
    await expect(question).toBeVisible({ timeout: REPLY_MS })
    await expect(hint).toHaveCount(0)
    await allow()
    await rm(note)
    await chat(page, root, NODE_PROMPT)
    await expect.poll(() => existsSync(note), { timeout: REPLY_MS }).toBe(true)
    await expect(reply(page, NODE_REPLY)).toBeVisible({ timeout: REPLY_MS })
    await send(page, SMOKE_PROMPT)
    const card = page.getByTestId("refusal-card")
    await expect(card).toContainText(words.blockedBy(RELEASE), { timeout: REPLY_MS })
    await expect(card).toContainText(READ)
  })
  expect(errors).toEqual([])
})

test("a change in a second window asks for another look before a save", async ({ page }) => {
  test.setTimeout(JOURNEY_MS)
  const errors = pageErrors(page)
  const hub = await runtime()
  await signIn(page, hub)
  await newSpace(page, { name: RELEASE, parent: ALL_SPACES })
  await openLimits(page, RELEASE)
  const dialog = await draftBlock(page, SHELL)
  await expect(dialog.getByTestId("space-edit-save")).toBeEnabled()
  await expect(dialog.getByTestId("space-changed")).toHaveCount(0)

  const other = await page.context().newPage()
  await other.goto("/")
  await openLimits(other, RELEASE)
  await draftBlock(other, "file_write")
  await save(other, "space-limit", words.limitsSaved(RELEASE))
  await other.close()

  await expect(dialog.getByTestId("space-changed")).toHaveText(words.SPACE_CHANGED)
  await save(page, "space-limit", words.limitsSaved(RELEASE))
  await expect(limitRow(page, "tools").getByTestId("space-limit-value")).toHaveText(words.partWords(NO_SHELL))
  expect(errors).toEqual([])
})

test("a folder that Caudra matched with a project asks once whether it belongs there", async ({ page }, info) => {
  test.setTimeout(JOURNEY_MS)
  const errors = pageErrors(page)
  const hub = await runtime()
  const [app] = (await repositories(hub, info, "matched")) as [string]
  const clone = `${app}-clone`
  const git = (cwd: string, ...args: string[]) => exec("git", args, { cwd, env: hub.env })
  const origin = `https://git.example.invalid/acme/${basename(app)}.git`
  await git(hub.project, "clone", "-q", app, clone)
  await git(clone, "remote", "set-url", "origin", origin)
  await git(app, "remote", "add", "origin", origin)
  await signIn(page, hub)
  for (const name of [RELEASE, CLIENT]) await newSpace(page, { name, parent: ALL_SPACES })
  await pickSpace(page, RELEASE)
  await chat(page, app, SMOKE_PROMPT)
  await expect(reply(page, SMOKE_REPLY)).toBeVisible({ timeout: REPLY_MS })

  await pickSpace(page, CLIENT)
  await hideSidebarSheet(page)
  await appAction(page, NEW_SESSION)
  const flow = await choosePlace(page, clone)
  const before = new URL(page.url()).pathname
  await flow.getByTestId("starter-prompt").fill(SMOKE_PROMPT)
  await flow.getByTestId("new-session").click()
  const question = page.getByTestId("project-question")
  await expect(question).toContainText(belongsTo(clone, basename(app), RELEASE))
  await expectNoOverflow(page)
  await question.getByRole("button", { name: noUse(CLIENT), exact: true }).click()
  const path = await sessionAfter(page, before)
  await expect(sessionRow(await sidebar(page), path)).toBeVisible()

  const again = await chat(page, clone, SMOKE_PROMPT)
  await expect(reply(page, SMOKE_REPLY)).toBeVisible({ timeout: REPLY_MS })
  await expect(sessionRow(await sidebar(page), again)).toBeVisible()
  expect(errors).toEqual([])
})
