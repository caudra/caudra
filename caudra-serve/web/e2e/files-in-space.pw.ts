import { expect, test } from "@playwright/test"
import { existsSync } from "node:fs"
import { mkdir, readFile } from "node:fs/promises"
import { basename, join } from "node:path"

import { ALL_SPACES } from "../client/src/spaces/api"
import * as words from "../client/src/spaces/text"
import { runtime, signIn } from "./linked-machine"
import { NOTE_FILE, NOTE_PROMPT, NOTE_REPLY, NOTE_TEXT, SMOKE_PROMPT, SMOKE_REPLY } from "./model"
import { chat, deleteSpaces, expectNoOverflow, limitRow, newSpace, openLimits, pageErrors, pickSpace, reply, repositories, save, send } from "./spaces"

const SUPPORT = "Support"
const STEP_MS = 15_000
const REPLY_MS = 40_000
const JOURNEY_MS = 180_000

test.use({ actionTimeout: STEP_MS })
test.afterEach("each test starts with only General", ({ page }) => deleteSpaces(page))

test("an agent can write in the space's project but not in an ordinary folder", async ({ page }, info) => {
  test.setTimeout(JOURNEY_MS)
  const errors = pageErrors(page)
  const hub = await runtime()
  const [project] = (await repositories(hub, info, "support-tools")) as [string]
  const plain = join(hub.project, `plain-${info.project.name}`)
  await mkdir(plain)
  await signIn(page, hub)
  await newSpace(page, { name: SUPPORT, parent: ALL_SPACES })
  await pickSpace(page, SUPPORT)
  const path = await chat(page, project, SMOKE_PROMPT)
  await expect(reply(page, SMOKE_REPLY)).toBeVisible({ timeout: REPLY_MS })

  const dialog = page.getByTestId("space-limit")
  const files = limitRow(page, "changes_only_in_projects")
  await test.step("the choice lists the project and warns about commands", async () => {
    await openLimits(page, SUPPORT)
    await files.getByTestId("space-limit-change").click()
    await dialog.getByTestId("files-projects").check()
    await expect(dialog.getByTestId("files-project-list")).toContainText(basename(project))
    await expect(dialog.getByTestId("files-warning")).toHaveText(words.COMMANDS_CHANGE_ELSEWHERE)
    await save(page, "space-limit", words.limitsSaved(SUPPORT))
    await expect(files.getByTestId("space-limit-value")).toHaveText(words.ONLY_IN_PROJECTS)
  })

  await test.step("a chat in a plain folder gets a refusal that opens the limit", async () => {
    await pickSpace(page, SUPPORT)
    await chat(page, plain, NOTE_PROMPT)
    await expect(reply(page, NOTE_REPLY)).toBeVisible({ timeout: REPLY_MS })
    expect(existsSync(join(plain, NOTE_FILE))).toBe(false)
    const card = page.getByTestId("refusal-card")
    await expect(card).toContainText(words.blockedBy(SUPPORT))
    await expect(card).toContainText(words.ONLY_IN_PROJECTS_HERE)
    await expectNoOverflow(page)
    await card.getByRole("link", { name: words.openNamed(SUPPORT) }).click()
    await expect(dialog.getByTestId("files-projects")).toBeChecked()
  })

  await test.step("the same call in the project writes the note", async () => {
    await page.goto(path)
    await send(page, NOTE_PROMPT)
    await expect(reply(page, NOTE_REPLY)).toBeVisible({ timeout: REPLY_MS })
    await expect(page.getByTestId("tool-card").last()).toHaveAttribute("data-status", "succeeded")
    await expect(page.getByTestId("refusal-card")).toHaveCount(0)
    expect(await readFile(join(project, NOTE_FILE), "utf8")).toBe(NOTE_TEXT)
  })
  expect(errors).toEqual([])
})
