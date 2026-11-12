import { test, expect } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import {
  HOLD_PROMPT,
  HOLD_STATUS,
  IMAGE_PROMPT,
  IMAGE_REPLY,
  QUEUE_PROMPT,
  QUEUE_REPLY,
  QUEUE_SECOND_PROMPT,
  QUEUE_SECOND_REPLY,
  MENTION_PROMPT,
  MENTION_REPLY,
  STEER_PROMPT,
  STEER_REPLY
} from "./model"
import { lastTurnMenu, revealEarlier } from "./timeline"
import { turnActionsLabel } from "../src/chat/turn/facts"
import { UNSUPPORTED_IMAGE } from "../src/composer/draft"
import { NEWER_SERVER, PDF_FEATURE, QUEUE_MESSAGE_IDS_FEATURE, RETRY_FEATURE } from "../src/acp/composer"

const UNSENT = "Keep this per-session draft."
const LARGE_TEXT = "Large pasted context.\n".repeat(1800)
const REMOVED_PROMPT = "Remove this queued prompt."
const FILE_CONTEXT = "composer-mention-context-624718"

test("composer shares its server queue, favourites, file context and rewind across tabs", async ({
  page,
  context
}, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, `composer-${info.project.name}`)
  await mkdir(project, { recursive: true })
  await writeFile(join(project, "fixture.txt"), FILE_CONTEXT)
  await promisify(execFile)("git", ["init", "-b", "composer-test"], { cwd: project, env: runtime.env })
  let features: string[] = []
  const prompts: {
    prompt: { type: string; text?: string; data?: string; mimeType?: string; uri?: string }[]
    _meta?: { caudra?: { delivery: string } }
  }[] = []
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("console", (message) => {
    if (message.type() === "error" && message.text().includes("Content Security Policy"))
      errors.push(message.text())
  })
  page.on("websocket", (socket) => {
    socket.on("framereceived", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.result?.agentCapabilities)
        features = frame.result.agentCapabilities._meta?.caudra?.features ?? []
    })
    socket.on("framesent", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.method === "session/prompt") prompts.push(frame.params)
    })
  })
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], {
    env: runtime.env,
    cwd: runtime.project
  })
  const login = stdout.match(/#code=[A-Za-z0-9_-]+/)![0]
  await page.goto(`/${login}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(project)
  await page.getByTestId("new-session").click()
  const input = page.getByTestId("prompt")
  await expect(input).toBeVisible()
  await input.fill(UNSENT)
  await page.reload()
  await expect(input).toHaveValue(UNSENT)
  await expect(page.getByTestId("send")).toBeEnabled()

  const phone = info.project.name === "phone"
  if (phone) await page.getByRole("button", { name: "Session settings", exact: true }).click()
  await page.getByRole("button", { name: "Model", exact: true }).click()
  await page.getByRole("textbox", { name: "Search models" }).fill("scripted")
  const star = page.getByRole("button", { name: /^Star / })
  if (await star.count()) await star.click()
  await expect(page.getByRole("list", { name: "Favorites", exact: true })).toContainText("scripted")
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-composer-favourites.png`),
    animations: "disabled"
  })
  await page.getByRole("list", { name: "Models" }).getByRole("button").first().click()
  await expect(page.getByRole("dialog", { name: "Choose a model" })).not.toBeVisible()
  if (phone)
    await page
      .getByRole("dialog", { name: "Session settings", exact: true })
      .getByRole("button", { name: "Close", exact: true })
      .click()
  await expect(page.getByRole("dialog", { name: "Session settings", exact: true })).not.toBeVisible()
  if (features.includes(PDF_FEATURE))
    await expect(page.getByRole("button", { name: "Attach PDF", exact: true })).toBeEnabled()
  else
    await expect(page.getByRole("button", { name: `Attach PDF · ${NEWER_SERVER}`, exact: true })).toBeDisabled()

  await input.click()
  await input.fill("/comp")
  await expect(input).toBeFocused()
  await expect(page.getByRole("option", { name: /\/compact/ })).toBeVisible()
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-composer-commands.png`),
    animations: "disabled"
  })
  await input.press("Enter")
  await expect(input).toHaveValue("/compact ")
  await input.press("Enter")
  await expect
    .poll(() => prompts.some((entry) => entry.prompt.some((block) => block.text?.trim() === "/compact")))
    .toBe(true)
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")

  const imagePrompt = `${IMAGE_PROMPT} ${info.project.name}`
  await input.fill(imagePrompt)
  const png = await input.evaluate((element) => {
    const canvas = document.createElement("canvas")
    canvas.width = 32
    canvas.height = 32
    const context = canvas.getContext("2d")!
    context.fillStyle = "#308050"
    context.fillRect(0, 0, 32, 32)
    const png = canvas.toDataURL("image/png").split(",")[1]
    const bytes = Uint8Array.from(atob(png), (char) => char.charCodeAt(0))
    const data = new DataTransfer()
    data.items.add(new File([bytes], "clipboard.png", { type: "image/png" }))
    element.dispatchEvent(
      new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true })
    )
    return png
  })
  await expect(page.getByTestId("attachment-chip")).toContainText("clipboard.png")
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-composer-image.png`),
    animations: "disabled"
  })
  await input.press("Enter")
  await expect(page.getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  expect(
    prompts.find((entry) => entry.prompt.some((block) => block.text === imagePrompt))?.prompt
  ).toContainEqual(
    expect.objectContaining({ type: "image", mimeType: "image/png", data: expect.any(String) })
  )
  await expect
    .poll(async () => {
      const lines = (await readFile(join(process.env.E2E_ARTIFACTS!, "model.jsonl"), "utf8"))
        .trim()
        .split("\n")
        .map((line) => JSON.parse(line))
      return lines.some((entry) =>
        entry.userMessages?.some(
          (message: { content: unknown }) =>
            JSON.stringify(message.content).includes(imagePrompt) &&
            JSON.stringify(message.content).includes('"image_url"')
        )
      )
    })
    .toBe(true)
  await input.press("ArrowUp")
  await expect(input).toHaveValue(imagePrompt)
  await input.press("ArrowDown")
  await expect(input).toHaveValue("")

  await input.evaluate((element, text) => {
    const data = new DataTransfer()
    data.setData("text/plain", text)
    element.dispatchEvent(
      new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true })
    )
  }, LARGE_TEXT)
  await expect(page.getByTestId("attachment-chip")).toContainText("Pasted text.txt")
  await expect(input).toHaveValue("")
  await page.getByRole("button", { name: "Remove Pasted text.txt", exact: true }).click()

  const upload = page.locator('input[type="file"][aria-label="Attach images"]')
  await upload.setInputFiles({
    name: "unsupported.heic",
    mimeType: "image/heic",
    buffer: Buffer.from("unsupported")
  })
  await expect(page.getByText(UNSUPPORTED_IMAGE, { exact: true })).toBeVisible()
  await expect(page.getByTestId("attachment-chip")).toHaveCount(0)
  await upload.setInputFiles({
    name: "upload.png",
    mimeType: "image/png",
    buffer: Buffer.from(png, "base64")
  })
  await expect(page.getByTestId("attachment-chip")).toContainText("upload.png")
  await page.getByRole("button", { name: "Remove upload.png", exact: true }).click()
  await page.getByTestId("chat").evaluate((element, png) => {
    const bytes = Uint8Array.from(atob(png), (char) => char.charCodeAt(0))
    const data = new DataTransfer()
    data.items.add(new File([bytes], "drop.png", { type: "image/png" }))
    element.dispatchEvent(new DragEvent("drop", { dataTransfer: data, bubbles: true, cancelable: true }))
  }, png)
  await expect(page.getByTestId("attachment-chip")).toContainText("drop.png")
  await page.getByRole("button", { name: "Remove drop.png", exact: true }).click()

  await input.fill(`${MENTION_PROMPT} @fixture`)
  await input.focus()
  await expect(page.getByRole("option", { name: /fixture.txt/ })).toBeVisible()
  await input.press("Enter")
  await expect(page.getByTestId("attachment-chip")).toContainText("fixture.txt")
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-composer-mention.png`),
    animations: "disabled"
  })
  await input.press("Enter")
  await expect(page.getByText(MENTION_REPLY, { exact: true })).toBeVisible()
  expect(
    prompts.find((entry) => entry.prompt.some((block) => block.text?.includes(MENTION_PROMPT)))?.prompt
  ).toContainEqual(expect.objectContaining({ type: "resource_link", uri: `file://${project}/fixture.txt` }))
  await expect
    .poll(async () =>
      (await readFile(join(process.env.E2E_ARTIFACTS!, "model.jsonl"), "utf8"))
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line))
        .some(
          (entry) =>
            JSON.stringify(entry.userMessages).includes(MENTION_PROMPT) &&
            JSON.stringify(entry.userMessages).includes(FILE_CONTEXT)
        )
    )
    .toBe(true)
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")

  await input.fill(HOLD_PROMPT)
  await input.press("Enter")
  await expect(page.getByText(HOLD_STATUS, { exact: true })).toBeVisible()
  await expect(page.getByTestId("send")).toHaveText("Queue")
  await input.fill("Edit this queued prompt.")
  await input.press("Enter")
  await input.fill(QUEUE_SECOND_PROMPT)
  await input.press("Enter")
  await input.fill(REMOVED_PROMPT)
  await input.press("Enter")
  await expect(page.getByTestId("owner-queued-prompt")).toHaveCount(3)
  const second = await context.newPage()
  await second.goto(page.url())
  await expect(second.getByTestId("owner-queued-prompt")).toHaveCount(3)
  await page.reload()
  await expect(page.getByTestId("owner-queued-prompt")).toHaveCount(3)
  await expect(page.getByTestId("send")).toHaveText("Queue")
  await page.getByRole("button", { name: "Edit queued prompt", exact: true }).first().click()
  await page.getByRole("textbox", { name: "Queued prompt", exact: true }).fill(QUEUE_PROMPT)
  await page.getByRole("button", { name: "Save queued prompt", exact: true }).click()
  await expect(second.getByTestId("owner-queued-prompt").first()).toContainText(QUEUE_PROMPT)
  await page.getByRole("button", { name: "Move queued prompt 1 down", exact: true }).click()
  await expect(second.getByTestId("owner-queued-prompt").first()).toContainText(QUEUE_SECOND_PROMPT)
  await page.getByRole("button", { name: "Move queued prompt 2 up", exact: true }).click()
  await expect(second.getByTestId("owner-queued-prompt").first()).toContainText(QUEUE_PROMPT)
  await second
    .getByTestId("owner-queued-prompt")
    .filter({ hasText: REMOVED_PROMPT })
    .getByRole("button", { name: "Delete queued prompt" })
    .click()
  await expect(page.getByTestId("owner-queued-prompt")).toHaveCount(2)
  expect(prompts.filter((entry) => entry._meta?.caudra?.delivery === "queue")).toHaveLength(3)
  await input.fill(STEER_PROMPT)
  await input.press("Control+Enter")
  await expect
    .poll(() =>
      prompts.some(
        (entry) =>
          entry._meta?.caudra?.delivery === "steer" &&
          entry.prompt.some((block) => block.text === STEER_PROMPT)
      )
    )
    .toBe(true)
  await expect(page.getByTestId("owner-queued-prompt")).toHaveCount(3)
  await expect(page.locator('[data-testid="owner-queued-prompt"][data-lane="steer"]')).toContainText(STEER_PROMPT)
  await expect(page.getByTestId("user-message").filter({ hasText: STEER_PROMPT })).toHaveCount(0)
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-composer-queue.png`),
    animations: "disabled"
  })
  await fetch(`${runtime.modelOrigin}/release`, { method: "POST" })
  await expect(page.getByText(STEER_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("user-message").filter({ hasText: STEER_PROMPT })).toBeVisible()
  await expect(page.getByText(QUEUE_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByText(QUEUE_SECOND_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("owner-queued-prompt")).toHaveCount(0)
  if (features.includes(QUEUE_MESSAGE_IDS_FEATURE))
    await expect(page.getByTestId("user-message").filter({ hasText: QUEUE_PROMPT })).toBeVisible()
  else
    info.annotations.push({
      type: "server-gap",
      description: "Queue sender echo requires queue/messageId; today's server shows it after reload."
    })
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  await (await lastTurnMenu(page)).click()
  if (features.includes(RETRY_FEATURE))
    await expect(page.getByRole("menuitem", { name: "Retry", exact: true })).toBeEnabled()
  else
    await expect(page.getByRole("menuitem", { name: `Retry · ${NEWER_SERVER}`, exact: true })).toBeDisabled()
  await page.keyboard.press("Escape")
  await expect(page.getByRole("menu")).toHaveCount(0)
  const imageTurnMenu = page.getByRole("button", { name: turnActionsLabel(imagePrompt) })
  await revealEarlier(page, imageTurnMenu)
  await imageTurnMenu.focus()
  await page.keyboard.press("Enter")
  await page.getByRole("menuitem", { name: "Edit", exact: true }).focus()
  await page.keyboard.press("Enter")
  await expect(page.getByRole("dialog", { name: "Edit this prompt?" })).toContainText(
    "Files are not reverted."
  )
  await page.getByRole("button", { name: "Edit prompt", exact: true }).click()
  await expect(input).toHaveValue(imagePrompt)
  await expect(input).toBeFocused()
  await expect(page.getByTestId("attachment-chip")).toContainText("Image")
  await expect(second.getByText(QUEUE_SECOND_REPLY, { exact: true })).not.toBeVisible()
  await expect(second.getByText(IMAGE_REPLY, { exact: true })).not.toBeVisible()
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-composer-rewind.png`),
    animations: "disabled"
  })
  await second.close()
  await page.getByRole("button", { name: "Remove Image", exact: true }).click()

  await input.fill(UNSENT)
  await input.press("Shift+Enter")
  await expect(input).toHaveValue(`${UNSENT}\n`)
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-composer.png`),
    animations: "disabled"
  })
  if (phone) {
    await page.setViewportSize({ width: 390, height: 500 })
    await input.focus()
    await expect
      .poll(async () => {
        const bounds = (await page.getByTestId("composer").boundingBox())!
        return bounds.y + bounds.height
      })
      .toBeLessThanOrEqual(500)
    expect(
      await input.evaluate((element) => parseFloat(getComputedStyle(element).fontSize))
    ).toBeGreaterThanOrEqual(16)
    await page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, "phone-composer-keyboard.png"),
      animations: "disabled"
    })
  }
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true)
  expect(errors).toEqual([])
})
