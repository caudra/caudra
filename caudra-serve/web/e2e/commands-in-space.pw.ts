import { expect, test } from "@playwright/test"
import { existsSync } from "node:fs"
import { join } from "node:path"

import { ALL_SPACES } from "../client/src/spaces/api"
import { SHELL } from "../client/src/spaces/model"
import * as words from "../client/src/spaces/text"
import { runtime, signIn } from "./linked-machine"
import { LOOK_PROMPT, LOOK_REPLY, NODE_NOTE, NODE_PROMPT, NODE_REPLY, SMOKE_PROMPT, SMOKE_REPLY } from "./model"
import { chat, deleteSpaces, expectNoOverflow, limitRow, newSpace, openLimits, pageErrors, pickSpace, reply, repositories, save, send } from "./spaces"

const RELEASE = "Release"
const STEP_MS = 15_000
const REPLY_MS = 40_000
const JOURNEY_MS = 180_000

test.use({ actionTimeout: STEP_MS })
test.afterEach("each test starts with only General", ({ page }) => deleteSpaces(page))

test("a space runs only the commands that read, then none, and a card brings back those that read", async ({ page }, info) => {
  test.setTimeout(JOURNEY_MS)
  const errors = pageErrors(page)
  const hub = await runtime()
  const [root] = (await repositories(hub, info, "looked")) as [string]
  await signIn(page, hub)
  await newSpace(page, { name: RELEASE, parent: ALL_SPACES })
  await pickSpace(page, RELEASE)
  const path = await chat(page, root, SMOKE_PROMPT)
  await expect(reply(page, SMOKE_REPLY)).toBeVisible({ timeout: REPLY_MS })

  const dialog = page.getByTestId("space-limit")
  const commands = limitRow(page, "commands")
  const card = page.getByTestId("refusal-card").last()
  const ranLast = () => expect(page.getByTestId("tool-card").last()).toHaveAttribute("data-status", "succeeded", { timeout: REPLY_MS })

  await test.step("the dialog says how agents get around read-only commands, and so does the row", async () => {
    await openLimits(page, RELEASE)
    await commands.getByTestId("space-limit-change").click()
    await dialog.getByTestId("commands-read_only").check()
    await expect(dialog.getByTestId("commands-warning")).toHaveText(words.READ_ONLY_GETS_AROUND)
    await save(page, "space-limit", words.limitsSaved(RELEASE))
    await expect(commands.getByTestId("space-limit-value")).toHaveText(words.READ_ONLY_COMMANDS)
    await expect(commands.getByTestId("space-shell")).toHaveText(words.READ_ONLY_GETS_AROUND)
  })

  await test.step("a command that reads runs", async () => {
    await page.goto(path)
    await send(page, LOOK_PROMPT)
    await expect(reply(page, LOOK_REPLY)).toBeVisible({ timeout: REPLY_MS })
    await ranLast()
    await expect(page.getByTestId("refusal-card")).toHaveCount(0)
  })

  await test.step("a command that writes is refused, and its card opens the choice", async () => {
    await send(page, NODE_PROMPT)
    await expect(reply(page, NODE_REPLY)).toBeVisible({ timeout: REPLY_MS })
    expect(existsSync(join(root, NODE_NOTE))).toBe(false)
    await expect(card).toContainText(words.blockedBy(RELEASE))
    await expect(card).toContainText(words.ONLY_READS_HERE)
    await expectNoOverflow(page)
    await card.getByTestId("refusal-open").click()
    await expect(dialog.getByTestId("commands-read_only")).toBeChecked()
  })

  await test.step("with no commands the tools leave out the shell too", async () => {
    await dialog.getByTestId("commands-none").check()
    await save(page, "space-limit", words.limitsSaved(RELEASE))
    await expect(commands.getByTestId("space-limit-value")).toHaveText(words.NO_COMMANDS)
    await expect(limitRow(page, "tools").getByTestId("space-limit-value")).toHaveText(words.partWords({ except: [SHELL] }))
    await expect(page.getByTestId("space-shell")).toHaveCount(0)
  })

  await test.step("the command that reads is refused now, and its card allows such commands before the whole shell", async () => {
    await page.goto(path)
    await send(page, LOOK_PROMPT)
    const allow = card.getByTestId("refusal-allow")
    await expect(allow).toHaveText([words.allowIn(RELEASE, { read_only_commands: true }), words.allowIn(RELEASE)], { timeout: REPLY_MS })
    await expectNoOverflow(page)
    await allow.first().click()
    await save(page, "space-allow", `${RELEASE} allows read-only commands now.`)
    await expect(card.getByTestId("refusal-allowed")).toBeVisible()
    await send(page, LOOK_PROMPT)
    await ranLast()
  })
  expect(errors).toEqual([])
})
