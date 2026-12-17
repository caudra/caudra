import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { TURN_LABELS } from "../client/src/chat/turn/facts"
import { TIMELINE_PROMPT } from "./model"
import { chooseTheme } from "./settings"
import { startSession } from "./actions"

const DIAGRAM_WAIT_MS = 15000
const DONE_FILL = "rgb(46, 125, 50)"
const TIMELINE_MATH = 3
const SIDE_BY_SIDE = "Side by side"
const TIMELINE_DONE = "The structured timeline check is complete."
/** The model every e2e session runs on, which each reply names. */
const SCRIPTED_MODEL = "scripted/scripted"
/** The `printf`s in the shell call's heredoc body, each its own token only
 * when the body is coloured as shell commands rather than one heredoc string. */
const HEREDOC_COMMANDS = 2

async function newSession(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], {
    env: runtime.env,
    cwd: runtime.project
  })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
}

test("structured cards, highlighted markdown, diagrams and find survive replay", async ({
  page
}, info) => {
  const errors: string[] = []
  const external: string[] = []
  const structured: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("console", (message) => {
    if (message.type() === "error" && message.text().includes("Content Security Policy"))
      errors.push(
        `${message.text().slice(0, 150)} @ ${message.location().url}:${message.location().lineNumber}`
      )
  })
  page.on("request", (request) => {
    if (new URL(request.url()).origin !== process.env.E2E_ORIGIN) external.push(request.url())
  })
  page.on("websocket", (socket) =>
    socket.on("framereceived", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      const output = frame.params?.update?._meta?.caudra?.output
      if (output) structured.push(Object.keys(output)[0])
    })
  )
  await newSession(page)
  await page.getByTestId("prompt").fill(TIMELINE_PROMPT)
  await page.getByTestId("send").click()
  await expect(
    page.getByText(TIMELINE_DONE, { exact: true })
  ).toBeVisible({ timeout: 45_000 })
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  await page.getByTestId("agent-message").filter({ hasText: TIMELINE_DONE }).getByTestId("row-details").click()
  const replyDetails = page.getByTestId("row-details-panel")
  await expect(replyDetails.getByRole("menuitem", { name: "Copy response", exact: true })).toBeVisible()
  await expect(replyDetails.locator("dt")).toContainText([TURN_LABELS.model])
  await expect(replyDetails.locator("dd")).toContainText([SCRIPTED_MODEL])
  await page.keyboard.press("Escape")
  await expect(replyDetails).toHaveCount(0)
  await expect(page.getByTestId("mermaid").getByRole("img", { name: "Diagram" })).toBeVisible({
    timeout: DIAGRAM_WAIT_MS
  })
  await expect(page.getByTestId("mermaid").locator('[data-id="Verify"] rect')).toHaveCSS("fill", DONE_FILL)
  await expect(page.locator("math")).toHaveCount(TIMELINE_MATH)
  await expect(page.locator('math[display="block"]')).toBeVisible()
  expect(structured).toEqual(
    expect.arrayContaining(["Patch", "ReadCode", "GrepResult", "Shell", "TodoList"])
  )
  await expect(page.locator(".code-token[style]").first()).toBeAttached()
  await page.getByTestId("message-list").evaluate((element) => {
    element.scrollTop = 0
  })
  await expect(page.locator('[data-card-kind="Patch"]').first()).toBeVisible()
  await expect(page.getByTestId("change-diff").first()).toBeVisible()
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-timeline.png`),
    animations: "disabled"
  })
  const changeDiff = page.getByTestId("change-diff").first()
  const sideBySide = changeDiff.getByRole("button", { name: SIDE_BY_SIDE, exact: true })
  if (info.project.name === "desktop") {
    await changeDiff.hover()
    await sideBySide.click()
    await expect(sideBySide).toHaveAttribute("aria-pressed", "true")
    await expect(changeDiff.getByRole("region")).toHaveAttribute("data-layout", "split")
    await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-timeline-split.png`), animations: "disabled" })
    await sideBySide.click()
    await expect(changeDiff.getByRole("region")).toHaveAttribute("data-layout", "unified")
  } else {
    await expect(sideBySide).toHaveCount(0)
  }
  const groups = page.getByTestId("work-group")
  for (const group of await groups.all()) {
    const trigger = group.getByRole("button").first()
    if ((await trigger.getAttribute("aria-expanded")) === "false") await trigger.click()
  }
  const shell = page.locator('[data-tool="shell"]').first()
  if ((await shell.getByRole("button").first().getAttribute("aria-expanded")) === "false")
    await shell.getByRole("button").first().click()
  await expect(shell).toContainText("timeline shell output")
  await expect(shell.getByTestId("code-block").first().locator(".code-token[style]", { hasText: /^printf$/ })).toHaveCount(HEREDOC_COMMANDS)
  await expect(shell).toHaveAttribute("data-status", "succeeded")
  await page.getByTestId("prompt").focus()
  await page.keyboard.press("Control+f")
  await page
    .getByRole("textbox", { name: "Find in conversation", exact: true })
    .fill("structured timeline check")
  await page.keyboard.press("Enter")
  await expect(
    page.getByRole("search", { name: "Find in conversation", exact: true })
  ).toContainText("1/1")
  await page.keyboard.press("Escape")
  await page.reload()
  await expect(
    page.getByText(TIMELINE_DONE, { exact: true })
  ).toBeVisible()
  await expect(
    page.getByTestId("mermaid").getByRole("img", { name: "Diagram", exact: true })
  ).toBeVisible({ timeout: DIAGRAM_WAIT_MS })
  await chooseTheme(page, "Dark")
  await expect(page.locator("html")).toHaveClass("dark")
  await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())))
  await expect(
    page.getByTestId("mermaid").getByRole("img", { name: "Diagram", exact: true })
  ).toBeVisible({ timeout: DIAGRAM_WAIT_MS })
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-timeline-dark.png`),
    animations: "disabled"
  })
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
  await writeFile(
    join(process.env.E2E_ARTIFACTS!, `${info.project.name}-timeline-errors.json`),
    JSON.stringify({ errors, external, structured })
  )
  expect(errors).toEqual([])
  expect(external).toEqual([])
})
