import { expect, test, type Page } from "@playwright/test"

import { ALL_SPACES } from "../client/src/spaces/api"
import * as words from "../client/src/spaces/text"
import { pasteText } from "./actions"
import { runtime, signIn } from "./linked-machine"
import { NODE_NOTE, NODE_PROMPT, NODE_REPLY, SMOKE_PROMPT, SMOKE_REPLY } from "./model"
import { isPhone, sidebar } from "./settings"
import { chat, deleteSpaces, EVERY_SPACE, expectNoOverflow, limitRow, newSpace, openLimits, openOverview, openSpacePage, pageErrors, pickSpace, reply, repositories, save, send, sessionRow, spaceRow, switchPage } from "./spaces"

const RELEASE = "Release"
const CLIENT = "Client"
const MODEL = "scripted/scripted"
const LINK = "https://docs.example.com/guide/start?from=mail#top"
const SITE = "docs.example.com"
/** The program of the command that [`NODE_PROMPT`] runs, with whatever follows it. */
const PROGRAM = "printf *"
/** A module of the `code` tool with more in it than a list shows at once. */
const MODULE = "browser"
const STEP_MS = 15_000
const REPLY_MS = 40_000
const JOURNEY_MS = 240_000

test.use({ actionTimeout: STEP_MS })

const expectAt = (page: Page, path: string) => expect(page).toHaveURL((url) => url.pathname === path)

test.afterEach("each test starts with only General", ({ page }) => deleteSpaces(page))

test("a page follows the switcher and closes to the chat behind it, and the overview moves a space", async ({ page }, info) => {
  test.setTimeout(JOURNEY_MS)
  const errors = pageErrors(page)
  const hub = await runtime()
  const [root] = (await repositories(hub, info, "followed")) as [string]
  await signIn(page, hub)
  const release = await newSpace(page, { name: RELEASE, parent: ALL_SPACES })
  const client = await newSpace(page, { name: CLIENT, parent: ALL_SPACES })
  const memory = (space: string) => `/spaces/${space}/memory`

  const path = await test.step("a chat stays open while another space is picked", async () => {
    await pickSpace(page, RELEASE)
    const path = await chat(page, root, SMOKE_PROMPT)
    await expect(reply(page, SMOKE_REPLY)).toBeVisible({ timeout: REPLY_MS })
    const bar = await pickSpace(page, CLIENT)
    await expect(sessionRow(bar, path)).toHaveCount(0)
    await expectAt(page, path)
    return path
  })

  await test.step("an open page follows the switcher, and Back and Forward go from space to space", async () => {
    await openSpacePage(page, "memory")
    await expectAt(page, memory(client))
    await switchPage(page, RELEASE)
    await expectAt(page, memory(release))
    await switchPage(page, EVERY_SPACE)
    await expectAt(page, "/hub/memory")
    for (const [go, at] of [["goBack", release], ["goBack", client], ["goForward", release]] as const) {
      await page[go]()
      await expectAt(page, memory(at))
    }
    await expectNoOverflow(page)
  })

  await test.step("the chat is as it was once the page closes", async () => {
    if (isPhone(page)) await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Tabs", exact: true }).click()
    else await page.getByTestId("close-page").click()
    await expectAt(page, path)
    await expect(reply(page, SMOKE_REPLY)).toBeVisible()
  })

  await test.step("the overview moves a space into another one", async () => {
    await openOverview(page)
    await spaceRow(page, CLIENT).getByTestId("space-more").click()
    await page.getByRole("menuitem", { name: words.MOVE_SPACE, exact: true }).click()
    await page.getByTestId("space-move-into").click()
    await page.getByRole("option", { name: RELEASE, exact: true }).click()
    await save(page, "space-move", words.movedSpace(CLIENT, RELEASE))
    await pickSpace(page, `${RELEASE} / ${CLIENT}`)
  })

  await test.step("the addresses of the old page lead to the new ones", async () => {
    for (const [old, now] of [
      ["/hub/spaces", "/spaces"],
      [`/hub/spaces?space=${release}`, `/spaces/${release}/limits`],
      [`/hub/spaces?space=${release}&tab=activity`, `/spaces/${release}/activity`],
      [`/hub/spaces?space=${release}&tab=contents`, memory(release)],
    ] as const) {
      await page.goto(old)
      await expectAt(page, now)
    }
  })
  expect(errors).toEqual([])
})

test("what is made on a page of a space is in that space, and all spaces list it with its space", async ({ page }, info) => {
  test.setTimeout(JOURNEY_MS)
  const errors = pageErrors(page)
  const hub = await runtime()
  const [root] = (await repositories(hub, info, "made")) as [string]
  await signIn(page, hub)
  for (const name of [RELEASE, CLIENT]) await newSpace(page, { name, parent: ALL_SPACES })
  const device = info.project.name
  const [collection, agent, secret] = [`notes-${device}`, `reviewer-${device}`, `DEPLOY_TOKEN_${device.toUpperCase()}`]
  const showCollections = () => page.getByTestId("memory-tab-shared").click()
  const things = {
    memory: {
      row: page.locator(`[data-testid="memory-collection"][data-collection="${collection}"]`),
      show: showCollections,
      make: async () => {
        await page.getByTestId("memory-new-collection-open").click()
        await page.getByTestId("memory-new-name").fill(collection)
        await page.getByTestId("memory-new-save").click()
      },
    },
    agents: {
      row: page.getByTestId("agent-row").filter({ hasText: agent }),
      show: async () => {},
      make: async () => {
        await page.getByTestId("agent-new").click()
        await page.getByTestId("agent-name").fill(agent)
        await page.getByTestId("agent-folder").fill(root)
        await page.getByTestId("agent-save").click()
        await expect(page.getByTestId("agent-editor")).toHaveCount(0)
      },
    },
    secrets: {
      row: page.locator(`[data-testid="env-secret"][data-name="${secret}"]`),
      show: async () => {},
      make: async () => {
        await page.getByTestId("env-secret-add").click()
        await page.getByTestId("env-secret-name").fill(secret)
        await page.getByTestId("env-secret-value").fill("only for this test")
        await page.getByTestId("env-secret-save").click()
        await expect(page.getByTestId("env-secret-form")).toHaveCount(0)
      },
    },
  }

  await pickSpace(page, RELEASE)
  for (const id of ["memory", "agents", "secrets"] as const) {
    const { row, show, make } = things[id]
    await test.step(id, async () => {
      await openSpacePage(page, id)
      await show()
      await make()
      await openSpacePage(page, id)
      await show()
      await expect(row).toBeVisible()
      await expectNoOverflow(page)
      await switchPage(page, CLIENT)
      const elsewhere = page.getByTestId("page-foot-elsewhere")
      await expect(elsewhere).toBeVisible()
      await expect(row).toHaveCount(0)
      await elsewhere.click()
      await expect(row).toContainText(RELEASE)
      await expectNoOverflow(page)
      await switchPage(page, RELEASE)
    })
  }
  expect(errors).toEqual([])
})

test("a limit takes the website of a pasted link, a command that ran and a whole module, and the next chat is held to it", async ({ page }, info) => {
  test.setTimeout(JOURNEY_MS)
  const errors = pageErrors(page)
  const hub = await runtime()
  const [root] = (await repositories(hub, info, "picked")) as [string]
  await signIn(page, hub)
  await newSpace(page, { name: RELEASE, parent: ALL_SPACES })
  await pickSpace(page, RELEASE)
  const path = await chat(page, root, NODE_PROMPT)
  await expect(reply(page, NODE_REPLY)).toBeVisible({ timeout: REPLY_MS })
  await openLimits(page, RELEASE)
  const dialog = page.getByTestId("space-limit")

  await test.step("a pasted link becomes its website", async () => {
    await limitRow(page, "websites").getByTestId("space-limit-change").click()
    await dialog.getByTestId("set-form-only").click()
    await pasteText(dialog.getByTestId("set-filter"), LINK)
    await expect(dialog.getByTestId("set-filter")).toHaveValue(SITE)
    await dialog.getByTestId("set-filter-add").click()
    await expect(dialog.locator(`[data-testid="set-filter-option"][data-id="${SITE}"]`)).toHaveAttribute("aria-selected", "true")
    await save(page, "space-limit", words.limitsSaved(RELEASE))
    await expect(limitRow(page, "websites").getByTestId("space-limit-value")).toHaveText(words.partWords({ only: [SITE] }))
  })

  await test.step("a command from the list only fills the field, and is blocked once it is added", async () => {
    await limitRow(page, "commands").getByTestId("space-limit-change").click()
    await dialog.getByTestId("blocked-command-option").filter({ hasText: NODE_NOTE }).first().click()
    await expect(dialog.getByTestId("blocked-row")).toHaveCount(0)
    await dialog.getByTestId("blocked-reach-choice").last().check()
    await dialog.getByTestId("blocked-command-add").click()
    await expect(dialog.getByTestId("blocked-pattern")).toHaveText(PROGRAM)
    await save(page, "space-limit", words.limitsSaved(RELEASE))
  })

  await test.step("one box blocks a whole module, and its heading stays in sight over the tools below it", async () => {
    await limitRow(page, "tools").getByTestId("space-limit-change").click()
    await dialog.getByTestId("set-form-except").click()
    await dialog.getByTestId("set-filter").fill(MODULE)
    const heading = dialog.getByTestId("set-filter-group").filter({ hasText: new RegExp(`^${MODULE}`) })
    await heading.click()
    await expect(heading).toHaveAttribute("aria-selected", "true")
    const list = dialog.getByTestId("set-filter-list")
    await list.evaluate((element) => { element.scrollTop = element.scrollHeight })
    await expect(heading).toBeInViewport()
    await expect(dialog.getByTestId("set-filter-option").last()).toBeInViewport()
    if (isPhone(page)) await expect(dialog.locator("[data-slot=dialog-body]")).toHaveCSS("overflow-y", "visible")
    await save(page, "space-limit", words.limitsSaved(RELEASE))
    await expect(limitRow(page, "tools").getByTestId("space-limit-value")).toHaveText(words.partWords({ except: [MODULE] }))
  })

  await test.step("the chat is refused that command", async () => {
    await page.goto(path)
    await send(page, NODE_PROMPT)
    await expect(page.getByTestId("refusal-card")).toContainText(words.blockedBy(RELEASE), { timeout: REPLY_MS })
  })
  expect(errors).toEqual([])
})

test("the providers page tells which spaces may use a chat model, and blocks it in one", async ({ page }, info) => {
  test.setTimeout(JOURNEY_MS)
  const errors = pageErrors(page)
  const hub = await runtime()
  const [root] = (await repositories(hub, info, "providers")) as [string]
  await signIn(page, hub)
  const release = await newSpace(page, { name: RELEASE, parent: ALL_SPACES })
  await pickSpace(page, RELEASE)
  const path = await chat(page, root, SMOKE_PROMPT)
  await expect(reply(page, SMOKE_REPLY)).toBeVisible({ timeout: REPLY_MS })

  await page.goto("/hub/providers")
  await page.getByTestId("chat-models-fold").and(page.getByRole("button", { name: /: scripted$/i })).click()
  const model = page.getByTestId("chat-model").filter({ has: page.getByText(MODEL, { exact: true }) })
  const access = model.getByTestId("item-access-fold")
  await expect(access).toHaveText(words.allowedIn(2, 2))
  await access.click()
  const inRelease = model.locator(`[data-testid="item-access-space"][data-space="${release}"]`)
  await inRelease.getByTestId("item-access-change").click()
  await save(page, "space-allow", `${RELEASE} blocks the model ${MODEL} now.`)
  await expect(inRelease).toContainText(words.BLOCKED_HERE)
  await expect(access).toHaveText(words.allowedIn(1, 2))
  await expectNoOverflow(page)

  await page.goto(path)
  await send(page, SMOKE_PROMPT)
  await expect(page.locator('[data-testid="refusal-card"][data-ended="error"]')).toContainText(words.blockedBy(RELEASE), { timeout: REPLY_MS })
  await expect(sessionRow(await sidebar(page), path)).toBeVisible()
  expect(errors).toEqual([])
})
