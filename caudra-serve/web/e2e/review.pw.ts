import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { compileReview, REVIEW_PASSAGES, SEND_REVIEW } from "../client/src/chat/review"
import { startSession } from "./actions"
import { TIMELINE_PROMPT } from "./model"

const DONE = "The structured timeline check is complete."
const REPLY_NOTE = "Explain what was checked."
const TOOL_NOTE = "Include the command output in your summary."
const TOOL_OUTPUT = "timeline shell output"

async function newSession(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
}

test("review reply and tool result passages, then insert one paste without sending", async ({ page }, info) => {
  const errors: string[] = []
  const sent: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("websocket", (socket) => socket.on("framesent", ({ payload }) => {
    const frame = JSON.parse(payload.toString())
    if (frame.method === "session/prompt") sent.push(frame.params.prompt.filter((block: { type: string }) => block.type === "text").map((block: { text: string }) => block.text).join("\n"))
  }))
  await newSession(page)
  await page.getByTestId("prompt").fill(TIMELINE_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(DONE, { exact: true })).toBeVisible({ timeout: 45_000 })
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  await page.getByTestId("agent-message").filter({ hasText: DONE }).getByTestId("row-details").click()
  await page.getByRole("menuitem", { name: REVIEW_PASSAGES, exact: true }).click()
  let panel = page.getByRole("dialog", { name: REVIEW_PASSAGES })
  await expect(panel).toBeVisible()
  await panel.getByRole("listbox", { name: "Source lines", exact: true }).focus()
  await page.keyboard.press("Control+a")
  await page.keyboard.press("Home")
  await page.keyboard.press("Enter")
  await panel.getByRole("textbox", { name: "Note", exact: true }).fill(REPLY_NOTE)
  await page.keyboard.press("Control+Enter")
  await expect(panel.getByRole("textbox", { name: "Note", exact: true })).toHaveCount(0)
  await page.keyboard.press("Escape")
  await expect(page.getByTestId("pending-review")).toHaveText("1 pending note")

  await page.getByTestId("message-list").dispatchEvent("wheel", { deltaY: -1 })
  await page.getByTestId("message-list").evaluate((element) => { element.scrollTop = 0 })
  for (const group of await page.getByTestId("work-group").all()) {
    const trigger = group.getByRole("button").first()
    if ((await trigger.getAttribute("aria-expanded")) === "false") await trigger.click()
  }
  const shell = page.locator('[data-tool="shell"]').first()
  await shell.getByTestId("row-details").click()
  await page.getByRole("menuitem", { name: REVIEW_PASSAGES, exact: true }).click()
  panel = page.getByRole("dialog", { name: REVIEW_PASSAGES })
  await panel.getByRole("button", { name: "Tool result", exact: true }).click()
  await expect(panel).toContainText("Only output loaded in this row is available here.")
  const output = panel.getByRole("option", { name: `Line 1: ${TOOL_OUTPUT}`, exact: true })
  await expect(output).toContainText(TOOL_OUTPUT)
  await expect(panel.getByRole("listbox")).not.toContainText('"stdout"')
  if (info.project.name === "phone") {
    await panel.getByRole("option", { name: "Line 2: timeline diagnostic", exact: true }).tap()
    await panel.getByRole("button", { name: "Extend selection", exact: true }).tap()
    await output.tap()
    await expect(panel.locator('.review-line[data-selected="true"]')).toHaveCount(2)
    await panel.getByRole("button", { name: "Extend selection", exact: true }).tap()
    await output.tap()
  } else await output.click()
  await panel.getByRole("button", { name: "Add note", exact: true }).click()
  await panel.getByRole("textbox", { name: "Note", exact: true }).fill(TOOL_NOTE)
  await expect(panel.locator(".review-editor blockquote")).toHaveText(TOOL_OUTPUT)
  await expect(panel.getByRole("button", { name: "Save", exact: true })).toBeInViewport()
  await panel.getByRole("button", { name: "Save", exact: true }).click()
  await expect(panel.getByRole("region", { name: "Pending notes" })).toContainText("2 pending notes")
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-review.png`), animations: "disabled" })
  await panel.getByRole("button", { name: "Discard notes" }).click()
  await page.getByRole("alertdialog").getByRole("button", { name: "Cancel" }).click()
  await expect(panel.getByRole("region", { name: "Pending notes" })).toContainText(TOOL_NOTE)
  await panel.getByRole("button", { name: SEND_REVIEW, exact: true }).click()
  await expect(panel).toHaveCount(0)
  await expect(page.getByTestId("pending-review")).toHaveCount(0)
  await expect(page.getByTestId("attachment-chip")).toContainText("Review · 2 notes")
  await expect(page.getByTestId("prompt")).toHaveValue("")
  expect(sent).toEqual([TIMELINE_PROMPT])
  await page.reload()
  await expect(page.getByTestId("attachment-chip")).toContainText("Review · 2 notes")
  const expected = compileReview([{ label: "assistant reply", quote: DONE, comment: REPLY_NOTE }, { label: "tool result", quote: TOOL_OUTPUT, comment: TOOL_NOTE }])
  await page.getByTestId("send").click()
  await expect.poll(() => sent.at(-1)).toBe(expected)
  const card = page.getByTestId("review-card")
  await expect(card).toContainText("Review · 2 notes")
  await expect(card).toContainText(REPLY_NOTE)
  await expect(card).toContainText(TOOL_NOTE)
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
  expect(errors).toEqual([])
})
