import { test, expect, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { BTW_ANSWER, BTW_FOLLOWUP, BTW_FOLLOWUP_ANSWER, BTW_HOLD, BTW_HOLD_TEXT, BTW_QUESTION, BTW_THOUGHT_BODY, BTW_THOUGHT_TITLE, W8D_PROMPT, W8D_REPLY, W8D_SHELL_PROMPT, W8D_SHELL_REPLY } from "./model"
import { chatAction, clickOutside } from "./menus"
import { BTW_STOPPED } from "../src/btw/reducer"
import { thoughtHeader } from "../src/chat/reasoning-summary"
import { ABOUT_CHANGES, unreportedEditsExplanation } from "../src/changes/tree"

const exec = promisify(execFile)

async function shot(page: Page, name: string) {
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${name}.png`), animations: "disabled" })
}

async function dark(page: Page, on: boolean) {
  await page.evaluate((on) => document.documentElement.classList.toggle("dark", on), on)
}

/** Opens a session in a fresh repository, failing the test on a CSP violation or a request off the page's origin. */
async function start(page: Page, info: TestInfo, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, `${name}-${info.project.name}`)
  await mkdir(project, { recursive: true })
  await exec("git", ["init", "-b", `${name}-test`], { cwd: project, env: runtime.env })
  const origin = new URL(process.env.E2E_ORIGIN!).origin
  const errors: string[] = []
  const watch = (target: Page) => {
    target.on("pageerror", (error) => errors.push(error.message))
    target.on("console", (message) => { if (message.type() === "error" && message.text().includes("Content Security Policy")) errors.push(message.text()) })
    target.on("request", (request) => { if (!/^(data|blob):/.test(request.url()) && new URL(request.url()).origin !== origin) errors.push(`external request ${request.url()}`) })
  }
  watch(page)
  const sent: { method?: string; params?: { question?: string; newThread?: boolean } }[] = []
  page.on("websocket", (socket) => socket.on("framesent", ({ payload }) => { sent.push(JSON.parse(payload.toString())) }))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(project)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
  return { errors, watch, sent, session: new URL(page.url()).pathname }
}

async function prompt(page: Page, text: string, reply: string) {
  const input = page.getByTestId("prompt")
  await input.fill(text)
  await input.press("Enter")
  await expect(page.getByText(reply, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
}

test("side questions answer beside the conversation in every tab and never join it", async ({ page, context }, info) => {
  test.setTimeout(120_000)
  const { errors, watch, sent, session } = await start(page, info, "w8d-btw")
  const phone = info.project.name !== "desktop"
  const input = page.getByTestId("prompt")
  const panel = page.getByTestId("btw-panel")
  const side = panel.getByTestId("btw-input")
  const exchanges = panel.getByTestId("btw-exchange")
  const openSide = async () => {
    await chatAction(page, "open-btw", phone)
    if (phone) {
      await expect(side).toBeVisible()
      await expect(side).not.toBeFocused()
      await side.tap()
    }
    await expect(side).toBeFocused()
  }

  await openSide()
  await side.fill(BTW_QUESTION)
  await side.press("Enter")
  await expect(exchanges.last()).toHaveAttribute("data-outcome", "answered")
  await panel.getByRole("button", { name: "New thread" }).click()
  await expect(exchanges).toHaveCount(0)
  await side.press("Escape")
  await expect(panel).toHaveCount(0)
  await openSide()
  await clickOutside(page, panel)

  await prompt(page, W8D_SHELL_PROMPT, W8D_SHELL_REPLY)
  const other = phone ? null : await context.newPage()
  if (other) {
    watch(other)
    await other.goto(session)
    await expect(other.getByText(W8D_SHELL_REPLY, { exact: true })).toBeVisible()
    await other.getByTestId("open-btw").click()
  }
  await input.fill(`/btw ${BTW_QUESTION}`)
  await input.press("Enter")
  await expect(panel).toBeVisible()
  const thought = panel.getByTestId("thought")
  await expect(thought).toContainText(thoughtHeader(BTW_THOUGHT_TITLE, false))
  await expect(thought).not.toContainText(BTW_THOUGHT_BODY)
  await thought.getByRole("button", { name: thoughtHeader(BTW_THOUGHT_TITLE, false), exact: true }).click()
  await expect(thought).toContainText(BTW_THOUGHT_BODY)
  await expect(panel.getByText(BTW_ANSWER, { exact: true })).toBeVisible()
  await expect(exchanges.last()).toHaveAttribute("data-outcome", "answered")
  await expect(input).toHaveValue("")
  if (other) {
    const mirrored = other.getByTestId("btw-exchange")
    await expect(mirrored).toContainText(BTW_QUESTION)
    await expect(mirrored.getByTestId("btw-from")).toContainText("Asked from ")
    await expect(mirrored).toContainText(BTW_ANSWER)
    await other.close()
  }
  await side.fill(BTW_FOLLOWUP)
  await side.press("Enter")
  await expect(panel.getByText(BTW_FOLLOWUP_ANSWER, { exact: true })).toBeVisible()
  await expect(exchanges.last()).toHaveAttribute("data-outcome", "answered")
  expect(sent.filter((frame) => frame.method === "_caudra/btw/ask").map(({ params }) => [params?.question, params?.newThread ?? false])).toEqual([
    [BTW_QUESTION, false], [BTW_QUESTION, true], [BTW_FOLLOWUP, false]
  ])
  await expect(page.getByTestId("user-message")).toHaveCount(1)
  await shot(page, `${info.project.name}-w8d-btw`)

  await side.fill(BTW_HOLD)
  await side.press("Enter")
  await expect(panel.getByText(BTW_HOLD_TEXT, { exact: true })).toBeVisible()
  await panel.getByRole("button", { name: "Stop" }).click()
  await expect(exchanges.last()).toHaveAttribute("data-outcome", "cancelled")
  await expect(exchanges.last()).toContainText(BTW_STOPPED)
  await dark(page, true)
  await shot(page, `${info.project.name}-w8d-btw-dark`)
  await dark(page, false)
  await panel.getByRole("button", { name: "Close side question" }).click()
  await expect(panel).toHaveCount(0)
  await expect(page.getByTestId("user-message")).toHaveCount(1)
  expect(errors).toEqual([])
})

test("each turn lists the files it changed and opens their diffs", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { errors } = await start(page, info, "w8d-changes")
  await prompt(page, W8D_PROMPT, W8D_REPLY)
  const changes = page.getByTestId("turn-changes")
  const changed = changes.getByRole("button", { name: /^2 files changed \(\+4 −0\)$/ })
  await expect(changed).toBeVisible()
  const notice = changes.getByRole("button", { name: ABOUT_CHANGES })
  const explanation = page.getByRole("dialog", { name: ABOUT_CHANGES })
  const explanationText = unreportedEditsExplanation([{ tool: "shell", count: 1 }])
  await expect(notice).toBeVisible()
  await expect(explanation).toHaveCount(0)
  await dark(page, false)
  await shot(page, `${info.project.name}-g5-footer`)
  if (info.project.name === "desktop") {
    await notice.focus()
    await notice.press("Enter")
  } else {
    await notice.tap()
  }
  await expect(explanation).toHaveText(explanationText)
  await expect(changed).toHaveAttribute("aria-expanded", "false")
  await shot(page, `${info.project.name}-g5-popover`)
  await page.keyboard.press("Escape")
  await expect(explanation).toHaveCount(0)
  await changed.click()
  const files = changes.getByRole("list", { name: "Changed files" })
  await expect(files.getByRole("button", { name: /^w8d/ })).toBeVisible()
  await files.getByRole("button", { name: /second\.ts/ }).click()
  await expect(changes.getByTestId("change-diff")).toBeVisible()
  await expect(changes.getByRole("link", { name: "Open in Files" })).toBeVisible()
  await shot(page, `${info.project.name}-w8d-changes`)

  await prompt(page, W8D_SHELL_PROMPT, W8D_SHELL_REPLY)
  await expect(changes).toHaveCount(1)
  await page.reload()
  await expect(changed).toBeVisible()
  await expect(changes).toHaveCount(1)
  await notice.click()
  await expect(explanation).toHaveText(explanationText)
  await page.keyboard.press("Escape")
  await dark(page, true)
  await changed.click()
  await expect(files).toBeVisible()
  await shot(page, `${info.project.name}-w8d-changes-dark`)
  await dark(page, false)
  expect(errors).toEqual([])
})
