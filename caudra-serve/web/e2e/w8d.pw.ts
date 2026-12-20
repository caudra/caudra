import { test, expect, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { dirname, join } from "node:path"
import { promisify } from "node:util"

import {
  BTW_ANSWER, BTW_CATCHUP_ANSWER, BTW_CATCHUP_FOCUS, BTW_COMMAND, BTW_COMMAND_ANSWER, BTW_COMMAND_ARGUMENTS, BTW_COMMAND_TEMPLATE, BTW_FOLLOWUP,
  BTW_FOLLOWUP_ANSWER, BTW_HOLD, BTW_HOLD_TEXT, BTW_QUESTION, BTW_SUMMARY_ANSWER, BTW_THOUGHT_BODY, BTW_THOUGHT_TITLE, BTW_TOOL_ANSWER,
  BTW_TOOL_QUESTION,
  W8D_PROMPT, W8D_REPLY, W8D_SHELL_PROMPT, W8D_SHELL_REPLY,
} from "./model"
import { chatAction, clickOutside } from "./menus"
import { sideCommandRefusal } from "../client/src/btw/commands"
import { BTW_STOPPED, CATCHUP_QUESTION } from "../client/src/btw/reducer"
import { RESULT_ACTIONS, SUMMARY_ACTIONS } from "../client/src/btw/words"
import { thoughtHeader } from "../client/src/chat/reasoning-summary"
import { unreportedEditsExplanation } from "../src/changes/tree"
import { startSession } from "./actions"

const exec = promisify(execFile)
const MIN_TOUCH_TARGET = 44

async function shot(page: Page, name: string) {
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${name}.png`), animations: "disabled" })
}

async function dark(page: Page, on: boolean) {
  await page.evaluate((on) => document.documentElement.classList.toggle("dark", on), on)
}

/** Opens a session in a fresh repository, failing the test on a CSP violation or a request off the page's origin. */
async function start(page: Page, info: TestInfo, name: string, files: Record<string, string> = {}) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, `${name}-${info.project.name}`)
  await mkdir(project, { recursive: true })
  await exec("git", ["init", "-b", `${name}-test`], { cwd: project, env: runtime.env })
  for (const [path, text] of Object.entries(files)) {
    await mkdir(dirname(join(project, path)), { recursive: true })
    await writeFile(join(project, path), text)
  }
  const origin = new URL(process.env.E2E_ORIGIN!).origin
  const errors: string[] = []
  const watch = (target: Page) => {
    target.on("pageerror", (error) => errors.push(error.message))
    target.on("console", (message) => { if (message.type() === "error" && message.text().includes("Content Security Policy")) errors.push(message.text()) })
    target.on("request", (request) => { if (!/^(data|blob):/.test(request.url()) && new URL(request.url()).origin !== origin) errors.push(`external request ${request.url()}`) })
  }
  watch(page)
  const sent: { method?: string; params?: { question?: string; newThread?: boolean; catchUp?: { focus: string }; summarize?: { target: string } } }[] = []
  page.on("websocket", (socket) => socket.on("framesent", ({ payload }) => { sent.push(JSON.parse(payload.toString())) }))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, project)
  return { errors, watch, sent, session: new URL(page.url()).pathname }
}

async function prompt(page: Page, text: string, reply: string) {
  const input = page.getByTestId("prompt")
  await input.fill(text)
  await input.press("Enter")
  await expect(page.getByText(reply, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
}

async function openSidePanel(page: Page, phone: boolean) {
  const side = page.getByTestId("btw-panel").getByTestId("btw-input")
  await chatAction(page, "open-btw", phone)
  if (phone) {
    await expect(side).toBeVisible()
    await expect(side).not.toBeFocused()
    await side.tap()
  }
  await expect(side).toBeFocused()
}

test("side questions answer beside the conversation in every tab and never join it", async ({ page, context }, info) => {
  test.setTimeout(120_000)
  const { errors, watch, sent, session } = await start(page, info, "w8d-btw")
  const phone = info.project.name !== "desktop"
  const input = page.getByTestId("prompt")
  const panel = page.getByTestId("btw-panel")
  const side = panel.getByTestId("btw-input")
  const exchanges = panel.getByTestId("btw-exchange")
  const openSide = () => openSidePanel(page, phone)

  await openSide()
  await side.fill(BTW_QUESTION)
  const editor = panel.locator(".composer-editor")
  const ask = editor.getByRole("button", { name: "Ask", exact: true })
  if (phone) {
    const box = (await ask.boundingBox())!
    expect(Math.min(box.width, box.height)).toBeGreaterThanOrEqual(MIN_TOUCH_TARGET)
  }
  await ask.click()
  await expect(exchanges.last()).toHaveAttribute("data-outcome", "answered")
  await panel.locator("header").getByRole("button", { name: "New thread" }).click()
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
  await expect(thought).toContainText(BTW_THOUGHT_BODY)
  await thought.getByRole("button", { name: thoughtHeader(BTW_THOUGHT_TITLE, false), exact: true }).click()
  await expect(thought).not.toContainText(BTW_THOUGHT_BODY)
  await expect(panel.getByText(BTW_ANSWER, { exact: true })).toBeVisible()
  await expect(exchanges.last()).toHaveAttribute("data-outcome", "answered")
  await expect(input).toHaveValue("")
  if (other) {
    const mirrored = other.getByTestId("btw-exchange")
    await expect(mirrored).toContainText(BTW_QUESTION)
    await expect(mirrored.getByTestId("btw-from")).toContainText("Asked from ")
    await expect(other.getByTestId("btw-panel").getByText(BTW_ANSWER, { exact: true })).toBeVisible()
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
  await expect(ask).toHaveCount(0)
  await side.fill(BTW_FOLLOWUP)
  await side.press("Enter")
  await expect(panel.getByTestId("btw-busy")).toBeVisible()
  await shot(page, `${info.project.name}-w8d-btw-running`)
  await editor.getByRole("button", { name: "Stop", exact: true }).click()
  await expect(exchanges.last()).toHaveAttribute("data-outcome", "cancelled")
  await expect(ask).toBeEnabled()
  await expect(side).toHaveValue(BTW_FOLLOWUP)
  await expect(panel.getByTestId("notice").last()).toContainText(BTW_STOPPED)
  await dark(page, true)
  await shot(page, `${info.project.name}-w8d-btw-dark`)
  await dark(page, false)
  await panel.getByRole("button", { name: "Close side question" }).click()
  await expect(panel).toHaveCount(0)
  await expect(page.getByTestId("user-message")).toHaveCount(1)
  expect(errors).toEqual([])
})

test("side questions show their tool calls and take the panel's commands", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { errors, sent } = await start(page, info, "w8d-btw-commands", {
    "fixture.txt": "one line\n",
    [`.caudra/commands/${BTW_COMMAND}.md`]: `---\ndescription: Summarize the side thread\nargument-hint: <topic>\n---\n${BTW_COMMAND_TEMPLATE}\n`,
  })
  const phone = info.project.name !== "desktop"
  const panel = page.getByTestId("btw-panel")
  const side = panel.getByTestId("btw-input")
  const exchanges = panel.getByTestId("btw-exchange")
  const ask = async (text: string, answer: string) => {
    await side.fill(text)
    await side.press("Enter")
    await expect(panel.getByText(answer, { exact: true })).toBeVisible()
    await expect(exchanges.last()).toHaveAttribute("data-outcome", "answered")
  }

  await prompt(page, W8D_SHELL_PROMPT, W8D_SHELL_REPLY)
  const input = page.getByTestId("prompt")
  await input.fill(W8D_PROMPT)
  await openSidePanel(page, phone)
  await ask(BTW_TOOL_QUESTION, BTW_TOOL_ANSWER)
  await expect(panel.locator('[data-testid="tool-card"][data-tool="file_read"]')).toBeVisible()
  await shot(page, `${info.project.name}-w8d-btw-tool`)

  await ask(`/catchup ${BTW_CATCHUP_FOCUS}`, BTW_CATCHUP_ANSWER)
  await expect(exchanges.last()).toContainText(`${CATCHUP_QUESTION}: ${BTW_CATCHUP_FOCUS}`)

  await side.fill("/")
  const palette = panel.getByRole("listbox", { name: "Commands" })
  await expect(palette.getByRole("option", { name: /\/new/ })).toBeVisible()
  await expect(palette.getByRole("option", { name: /\/catchup/ })).toBeVisible()
  await expect(palette.getByRole("option", { name: new RegExp(`/project:${BTW_COMMAND}`) })).toBeVisible()
  await expect(palette.getByRole("option", { name: /\/compact/ })).toHaveCount(0)
  await ask(`/project:${BTW_COMMAND} ${BTW_COMMAND_ARGUMENTS}`, BTW_COMMAND_ANSWER)
  await expect(exchanges.last()).toContainText(`/project:${BTW_COMMAND} ${BTW_COMMAND_ARGUMENTS}`)

  await side.fill("/compact")
  await side.press("Enter")
  await expect(page.getByText(sideCommandRefusal("compact"), { exact: true })).toBeVisible()
  await expect(side).toHaveValue("/compact")
  await expect(exchanges).toHaveCount(3)

  await panel.getByRole("button", { name: SUMMARY_ACTIONS.chat, exact: true }).click()
  await expect(panel.getByText(BTW_SUMMARY_ANSWER, { exact: true })).toBeVisible()
  await expect(exchanges.last()).toHaveAttribute("data-outcome", "answered")
  const use = panel.getByTestId("message-list").getByRole("button", { name: RESULT_ACTIONS.chat, exact: true })
  await expect(use).toBeInViewport()
  await shot(page, `${info.project.name}-w8d-btw-result`)
  await use.click()
  await expect(panel).toHaveCount(0)
  await expect(input).toHaveValue(`${W8D_PROMPT}\n\n${BTW_SUMMARY_ANSWER}`)
  if (!phone) await expect(input).toBeFocused()
  await input.fill("")
  await openSidePanel(page, phone)
  await expect(exchanges).toHaveCount(4)

  await side.fill("/ne")
  await side.press("Enter")
  await expect(side).toHaveValue("/new ")
  await side.press("Enter")
  await expect(exchanges).toHaveCount(0)
  expect(sent.filter((frame) => frame.method === "_caudra/btw/ask").map(({ params }) => [params?.question ?? "", params?.catchUp ?? params?.summarize ?? null])).toEqual([
    [BTW_TOOL_QUESTION, null], ["", { focus: BTW_CATCHUP_FOCUS }], [`/project:${BTW_COMMAND} ${BTW_COMMAND_ARGUMENTS}`, null], ["", { target: "chat" }],
  ])
  await expect(page.getByTestId("user-message")).toHaveCount(1)
  expect(errors).toEqual([])
})

test("each turn lists the files it changed and opens their diffs", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { errors } = await start(page, info, "w8d-changes")
  await prompt(page, W8D_PROMPT, W8D_REPLY)
  await expect(page.getByTestId("turn-changes")).toHaveCount(0)
  await expect(page.getByRole("button", { name: /files changed/ })).toHaveCount(0)
  const infoButton = page.getByTestId("turn-facts").first()
  const changes = page.getByTestId("turn-facts-details")
  const explanationText = unreportedEditsExplanation([{ tool: "shell", count: 1 }])
  await dark(page, false)
  await shot(page, `${info.project.name}-g5-footer`)
  if (info.project.name === "desktop") {
    await infoButton.focus()
    await infoButton.press("Enter")
  } else {
    await infoButton.tap()
  }
  await expect(changes).toContainText("2 files changed (+4 −0)")
  await expect(changes).toContainText(explanationText)
  await shot(page, `${info.project.name}-g5-popover`)
  const files = changes.getByRole("list", { name: "Changed files" })
  await expect(files.getByRole("button", { name: /^w8d/ })).toBeVisible()
  await files.getByRole("button", { name: /second\.ts/ }).click()
  await expect(changes.getByTestId("change-diff")).toBeVisible()
  await expect(files.getByRole("button", { name: /second\.ts/ }), "an open file's row stays in sight over its diff").toHaveCSS("position", "sticky")
  await expect(changes.getByRole("link", { name: "Open in Files" })).toBeVisible()
  await shot(page, `${info.project.name}-w8d-changes`)
  await page.keyboard.press("Escape")
  await expect(changes).toHaveCount(0)

  await prompt(page, W8D_SHELL_PROMPT, W8D_SHELL_REPLY)
  await page.reload()
  await infoButton.click()
  await expect(changes).toContainText(explanationText)
  await dark(page, true)
  await expect(files).toBeVisible()
  await shot(page, `${info.project.name}-w8d-changes-dark`)
  await dark(page, false)
  expect(errors).toEqual([])
})
