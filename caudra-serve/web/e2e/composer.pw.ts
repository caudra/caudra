import { test, expect, type Locator, type Page } from "@playwright/test"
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
  REPLACE_PROMPT,
  REPLACE_REPLY,
  SMOKE_PROMPT,
  SMOKE_REPLY,
  STEER_PROMPT,
  STEER_REPLY
} from "./model"
import { dragRow, insideBox, overlapDown, rowNeighbours, shownOnTop, slotNeighbours, trayRows, type Neighbours } from "./queue"
import { lastTurnMenu, revealEarlier } from "./timeline"
import { ATTACH_IMAGES, ATTACH_ITEMS, ATTACH_LABEL, UNSUPPORTED_IMAGE } from "../client/src/composer/draft"
import { ACTION_LABELS, ROW_MENU_LABEL, SECTION_NAMES, attachmentText, positionLabel, queuedText, sectionHeading, type QueueAction, type Section } from "../client/src/composer/lanes"
import { MENU_LABELS, NEXT_LABEL } from "../client/src/composer/send-keys"
import { SESSION_OPTIONS } from "../src/composer/pickers"
import { NEWER_SERVER, PDF_FEATURE, QUEUE_MESSAGE_IDS_FEATURE, RETRY_FEATURE } from "../client/src/acp/composer"
import { QUEUE_CHANGED, QUEUE_REFUSAL_TEXTS } from "../client/src/acp/controls"
import { startSession } from "./actions"

const UNSENT = "Keep this per-session draft."
const LARGE_TEXT = "Large pasted context.\n".repeat(1800)
const REMOVED_PROMPT = "Remove this queued prompt."
const FILE_CONTEXT = "composer-mention-context-624718"
const QUEUED_EDIT = "Edit this queued prompt."
const ACP_SOCKET = /\/api\/acp\?/
const ONE_IMAGE = attachmentText({ images: 1, documents: 0, commits: 0, mentions: 0 })!
/** How far the tray's edges may sit from the message box's, for subpixel rounding. */
const EDGE_SLACK_PX = 1
/** How far the lifted row's shadow reaches below it, which the tray keeps in view too. */
const SHADOW_PX = 4
/** A height near the top of a phone, above the queue sheet, where a tap lands on its overlay. */
const OUTSIDE_SHEET_Y = 80

/** Pastes the PNG `png` (base64) into `input` as a file named `name`. */
async function paste(input: Locator, png: string, name: string) {
  await input.evaluate(
    (element, [png, name]) => {
      const bytes = Uint8Array.from(atob(png), (char) => char.charCodeAt(0))
      const data = new DataTransfer()
      data.items.add(new File([bytes], name, { type: "image/png" }))
      element.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }))
    },
    [png, name] as const
  )
}

/** Checks that each of `parts` sits inside the message box, left to right, none covering the next. */
async function inMessageBox(page: Page, parts: Locator[]) {
  const box = page.getByTestId("composer").locator(".composer-editor")
  for (const part of parts) expect(await insideBox(part, box)).toBe(true)
  const bounds = await Promise.all(parts.map(async (part) => (await part.boundingBox())!))
  for (const [index, next] of bounds.slice(1).entries())
    expect(bounds[index].x + bounds[index].width).toBeLessThanOrEqual(next.x + EDGE_SLACK_PX)
}

test("/continue resumes a completed conversation without adding a user message", async ({ page }) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
  const input = page.getByTestId("prompt")
  const chat = page.getByTestId("chat")
  await input.fill(SMOKE_PROMPT)
  await input.press("Enter")
  const replies = chat.getByTestId("message-list").getByText(SMOKE_REPLY)
  await expect(replies).toBeVisible()
  await expect(chat).toHaveAttribute("data-busy", "false")
  await input.fill("/contin")
  await expect(page.getByRole("option", { name: /\/continue/ })).toBeVisible()
  await input.press("Enter")
  await expect(input).toHaveValue("/continue ")
  await input.press("Enter")
  await expect(replies).toHaveCount(2)
  await expect(chat.getByText("/continue", { exact: true })).toHaveCount(0)
  await page.reload()
  await expect(replies).toHaveCount(2)
  await expect(chat.getByText("/continue", { exact: true })).toHaveCount(0)
})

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
  await startSession(page, project)
  const input = page.getByTestId("prompt")
  await expect(input).toBeVisible()
  await input.fill(UNSENT)
  await page.reload()
  await expect(input).toHaveValue(UNSENT)
  await expect(page.getByTestId("send")).toBeEnabled()
  const attach = page.getByRole("button", { name: ATTACH_LABEL, exact: true })
  await inMessageBox(page, [attach, input, page.getByTestId("send")])

  const phone = info.project.name === "phone"
  const statusLine = page.getByTestId("composer").getByTestId("status-strip")
  await expect(statusLine).toBeVisible()
  if (!phone) {
    const [options, status] = [(await page.getByRole("group", { name: SESSION_OPTIONS, exact: true }).boundingBox())!, (await statusLine.boundingBox())!]
    expect(Math.abs(options.y + options.height / 2 - (status.y + status.height / 2))).toBeLessThanOrEqual(EDGE_SLACK_PX)
  }
  await page.getByRole("group", { name: SESSION_OPTIONS, exact: true }).getByRole("button", { name: "Model", exact: true }).click()
  await page.getByRole("textbox", { name: "Search models" }).fill("scripted")
  const star = page.getByRole("button", { name: "Star scripted", exact: true })
  if (await star.count()) await star.click()
  await expect(page.getByRole("list", { name: "Favorites", exact: true })).toContainText("scripted")
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-composer-favourites.png`),
    animations: "disabled"
  })
  await page.getByRole("list", { name: "Models" }).getByRole("button").first().click()
  await expect(page.getByRole("dialog", { name: "Choose a model" })).not.toBeVisible()
  await page.getByRole("button", { name: ATTACH_LABEL, exact: true }).click()
  const attachMenu = page.getByRole("menu")
  await expect(attachMenu.getByRole("menuitem", { name: ATTACH_ITEMS.images, exact: true })).toBeEnabled()
  const pdfItem = attachMenu.getByRole("menuitem", { name: ATTACH_ITEMS.pdf })
  if (features.includes(PDF_FEATURE)) await expect(pdfItem).toBeEnabled()
  else {
    await expect(pdfItem).toBeDisabled()
    await expect(pdfItem).toContainText(NEWER_SERVER)
  }
  await page.keyboard.press("Escape")
  await expect(page.getByRole("button", { name: ATTACH_LABEL, exact: true })).toBeFocused()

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

  const upload = page.locator(`input[type="file"][aria-label="${ATTACH_IMAGES}"]`)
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

  const shot = async (name: string) => {
    for (const scheme of ["light", "dark"] as const) {
      await page.emulateMedia({ colorScheme: scheme })
      await expect
        .poll(() => page.evaluate(() => document.documentElement.classList.contains("dark")))
        .toBe(scheme === "dark")
      await page.screenshot({
        path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-queue-${name}-${scheme}.png`),
        animations: "disabled"
      })
    }
    await page.emulateMedia({ colorScheme: "light" })
  }
  await input.fill(HOLD_PROMPT)
  await input.press("Enter")
  await expect(page.getByText(HOLD_STATUS, { exact: true })).toBeVisible()
  await expect(page.getByTestId("send")).toHaveText(NEXT_LABEL)
  await input.fill(QUEUED_EDIT)
  await inMessageBox(page, [attach, input, page.getByTestId("stop"), page.getByTestId("send"), page.getByTestId("send-menu")])
  await page.getByTestId("send-menu").click()
  await expect(page.getByRole("menuitem")).toHaveText([new RegExp(`^${MENU_LABELS.guide}`), new RegExp(`^${MENU_LABELS.replace}`)])
  await shot("send-menu")
  await page.keyboard.press("Escape")
  await expect(page.getByTestId("send-menu")).toBeFocused()
  await paste(input, png, "queued.png")
  await expect(page.getByTestId("attachment-chip")).toContainText("queued.png")
  await input.press("Enter")
  await input.fill(QUEUE_SECOND_PROMPT)
  await input.press("Enter")
  await input.fill(REMOVED_PROMPT)
  await input.press("Enter")
  await expect(statusLine.getByTestId("queue-summary")).toHaveText(queuedText(3))
  await expect(page.getByTestId("queue-tray")).toHaveCount(0)
  await expect(await trayRows(page, phone)).toHaveCount(3)
  await expect((await trayRows(page, phone)).first()).toContainText(ONE_IMAGE)
  if (!phone) {
    const [tray, box] = [(await page.locator(".queue-tray").boundingBox())!, (await page.locator(".composer-editor").boundingBox())!]
    expect(Math.abs(tray.x - box.x)).toBeLessThanOrEqual(EDGE_SLACK_PX)
    expect(Math.abs(tray.x + tray.width - (box.x + box.width))).toBeLessThanOrEqual(EDGE_SLACK_PX)
  }
  await shot("tray")
  const second = await context.newPage()
  let holdingQueueChanges = false
  const heldQueueChanges: (() => void)[] = []
  await second.routeWebSocket(ACP_SOCKET, (socket) => {
    const server = socket.connectToServer()
    server.onMessage((message) => {
      if (holdingQueueChanges && String(message).includes(QUEUE_CHANGED)) heldQueueChanges.push(() => socket.send(message))
      else socket.send(message)
    })
  })
  await second.goto(page.url())
  const secondRows = await trayRows(second, phone)
  await expect(secondRows).toHaveCount(3)
  await page.reload()
  await expect(page.getByTestId("send")).toHaveText(NEXT_LABEL)
  if (phone) {
    const sheet = page.getByRole("dialog", { name: /^Queue/ })
    const openers = [
      () => page.getByTestId("queue-summary").tap(),
      async () => {
        await input.fill("/queue")
        await input.press("Escape")
        await input.press("Enter")
      },
    ]
    for (const open of openers) {
      await input.focus()
      await open()
      await expect(sheet).toHaveAttribute("data-state", "open")
      await expect(input).not.toBeFocused()
      await page.touchscreen.tap(page.viewportSize()!.width / 2, OUTSIDE_SHEET_Y)
      await expect(sheet).toHaveCount(0)
      await expect(input).not.toBeFocused()
      await expect(page.getByTestId("queue-summary")).toBeFocused()
    }
  }
  const rows = await trayRows(page, phone)
  await expect(rows).toHaveCount(3)
  await rows.first().getByRole("button", { name: ROW_MENU_LABEL, exact: true }).click()
  await page.getByRole("menuitem", { name: ACTION_LABELS.edit, exact: true }).click()
  await expect(page.getByTestId("queue-editing")).toBeVisible()
  await expect(input).toHaveValue(QUEUED_EDIT)
  await expect(page.getByTestId("attachment-chip")).toHaveCount(1)
  await input.fill(QUEUE_PROMPT)
  await page.getByTestId("queue-edit-save").click()
  await expect(page.getByTestId("queue-editing")).toHaveCount(0)
  await expect(secondRows.first()).toContainText(QUEUE_PROMPT)
  await expect(secondRows.first()).toContainText(ONE_IMAGE)

  await input.fill("/queue")
  await input.press("Escape")
  await input.press("Enter")
  await expect(rows.first()).toBeFocused()
  await page.keyboard.press("Alt+ArrowDown")
  await expect(secondRows.first()).toContainText(QUEUE_SECOND_PROMPT)
  await expect(page.getByTestId("queue-announcement")).toHaveText(positionLabel(2, 3, "next"))
  await expect(rows.nth(1)).toBeFocused()

  const queuedRow = (text: string) => rows.filter({ has: page.getByTestId("queue-row-text").getByText(text, { exact: true }) })
  const drags: [string, string, string, "before" | "after", Neighbours][] = [
    ["first-slot", QUEUE_PROMPT, QUEUE_SECOND_PROMPT, "before", { above: SECTION_NAMES.next, below: QUEUE_SECOND_PROMPT }],
    ["last-slot", QUEUE_SECOND_PROMPT, REMOVED_PROMPT, "after", { above: REMOVED_PROMPT, below: null }],
    ["dragging", QUEUE_SECOND_PROMPT, REMOVED_PROMPT, "before", { above: QUEUE_PROMPT, below: REMOVED_PROMPT }],
  ]
  for (const [name, moved, onto, side, landing] of drags) {
    const dragged = queuedRow(moved)
    await dragRow(page, phone, dragged, queuedRow(onto), async () => {
      await expect.poll(() => slotNeighbours(page)).toEqual(landing)
      await expect.poll(() => overlapDown(dragged, page.getByTestId("queue-drop-slot"))).toBe(true)
      await expect.poll(() => shownOnTop(dragged.getByTestId("queue-row-text"))).toBe(true)
      await expect.poll(() => insideBox(dragged, page.locator(".queue-list"), SHADOW_PX)).toBe(true)
      await expect(page.locator("[data-queue-drop-area]")).toHaveCSS("border-top-style", "dashed")
      await shot(name)
    }, side)
    await expect.poll(() => rowNeighbours(queuedRow(moved))).toEqual(landing)
  }
  await expect(page.getByTestId("queue-row-text")).toHaveText([QUEUE_PROMPT, QUEUE_SECOND_PROMPT, REMOVED_PROMPT])
  await expect(secondRows.first()).toContainText(QUEUE_PROMPT)
  holdingQueueChanges = true
  await rows
    .filter({ hasText: REMOVED_PROMPT })
    .getByRole("button", { name: ROW_MENU_LABEL, exact: true })
    .click()
  await page.getByRole("menuitem", { name: ACTION_LABELS.delete, exact: true }).click()
  await expect(rows).toHaveCount(2)
  const stale = secondRows.filter({ hasText: REMOVED_PROMPT })
  await expect(stale).toHaveCount(1)
  await stale.focus()
  await second.keyboard.press("Alt+ArrowUp")
  await expect(second.getByTestId("queue-notice")).toContainText(QUEUE_REFUSAL_TEXTS.gone)
  await expect(secondRows).toHaveCount(2)
  holdingQueueChanges = false
  for (const deliver of heldQueueChanges.splice(0)) deliver()
  expect(prompts.filter((entry) => entry._meta?.caudra?.delivery === "queue")).toHaveLength(3)

  const emptyLane = (name: string) => page.locator(`[data-queue-section][aria-label="${name}"] [data-queue-drop-area]`)
  const laneDrags: [string | null, string, Section, QueueAction][] = [
    ["empty-lane-target", QUEUE_SECOND_PROMPT, "guide", "guide"],
    [null, QUEUE_PROMPT, "next", "next"],
  ]
  for (const [name, text, section, action] of laneDrags) {
    const row = queuedRow(text)
    await dragRow(page, phone, row, emptyLane(SECTION_NAMES[section]), async () => {
      const target = page.locator("[data-queue-section][data-drop-target]")
      await expect(target).toHaveAttribute("aria-label", SECTION_NAMES[section])
      await expect(target.locator("h3")).toHaveText(sectionHeading(section, 0))
      await expect(row.getByTestId("queue-drag-badge")).toHaveText(ACTION_LABELS[action])
      await expect.poll(() => overlapDown(row, emptyLane(SECTION_NAMES[section]))).toBe(true)
      if (name) await shot(name)
    })
    await expect(row).toHaveAttribute("data-lane", section === "guide" ? "steer" : "queue")
    await expect(page.locator("[data-queue-drop-area]")).toHaveCount(0)
    if (section === "guide") {
      await queuedRow(QUEUE_PROMPT).focus()
      await page.keyboard.press("g")
      await expect(queuedRow(QUEUE_PROMPT)).toHaveAttribute("data-lane", "steer")
    }
  }
  await queuedRow(QUEUE_SECOND_PROMPT).focus()
  await page.keyboard.press("n")
  await expect(page.getByTestId("queue-row-text")).toHaveText([QUEUE_PROMPT, QUEUE_SECOND_PROMPT])
  await expect(page.locator('[data-testid="owner-queued-prompt"][data-lane="queue"]')).toHaveCount(2)
  if (phone) await page.keyboard.press("Escape")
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
  await expect(await trayRows(page, phone)).toHaveCount(3)
  const guided = page.locator('[data-testid="owner-queued-prompt"][data-lane="steer"]')
  await expect(guided).toContainText(STEER_PROMPT)
  await expect(page.getByTestId("user-message").filter({ hasText: STEER_PROMPT })).toHaveCount(0)

  const moving = queuedRow(QUEUE_SECOND_PROMPT)
  const guidedFirst = { above: SECTION_NAMES.guide, below: STEER_PROMPT }
  await dragRow(page, phone, moving, guided, async () => {
    await expect(page.locator("[data-queue-section][data-drop-target]")).toHaveAttribute("aria-label", SECTION_NAMES.guide)
    const [badge, text] = [moving.getByTestId("queue-drag-badge"), moving.getByTestId("queue-row-text")]
    await expect(badge).toHaveText(ACTION_LABELS.guide)
    await expect(moving.getByRole("button", { name: ROW_MENU_LABEL, exact: true })).toBeHidden()
    await expect.poll(() => slotNeighbours(page)).toEqual(guidedFirst)
    await expect.poll(() => overlapDown(moving, page.getByTestId("queue-drop-slot"))).toBe(true)
    await expect.poll(() => shownOnTop(text)).toBe(true)
    const [badgeBox, textBox] = [(await badge.boundingBox())!, (await text.boundingBox())!]
    expect(badgeBox.x).toBeGreaterThanOrEqual(textBox.x + textBox.width)
    await shot("lane-target")
  })
  await expect(secondRows.filter({ hasText: QUEUE_SECOND_PROMPT })).toHaveAttribute("data-lane", "steer")
  await expect.poll(() => rowNeighbours(moving)).toEqual(guidedFirst)
  await moving.focus()
  await page.keyboard.press("n")
  await expect(secondRows.filter({ hasText: QUEUE_SECOND_PROMPT })).toHaveAttribute("data-lane", "queue")
  await shot("tray-lanes")
  if (phone) await page.keyboard.press("Escape")
  await fetch(`${runtime.modelOrigin}/release`, { method: "POST" })
  await expect(page.getByText(STEER_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("user-message").filter({ hasText: STEER_PROMPT })).toBeVisible()
  await expect(page.getByText(QUEUE_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByText(QUEUE_SECOND_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("owner-queued-prompt")).toHaveCount(0)
  await expect
    .poll(async () =>
      (await readFile(join(process.env.E2E_ARTIFACTS!, "model.jsonl"), "utf8"))
        .split("\n")
        .filter(Boolean)
        .flatMap((line) => JSON.parse(line).userMessages as { content: unknown }[])
        .map((message) => JSON.stringify(message.content))
        .some((content) => content.includes(QUEUE_PROMPT) && content.includes('"image_url"'))
    )
    .toBe(true)
  if (features.includes(QUEUE_MESSAGE_IDS_FEATURE))
    await expect(page.getByTestId("user-message").filter({ hasText: QUEUE_PROMPT })).toBeVisible()
  else
    info.annotations.push({
      type: "server-gap",
      description: "Queue sender echo requires queue/messageId; today's server shows it after reload."
    })
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")

  await input.fill(HOLD_PROMPT)
  await input.press("Enter")
  await expect(page.getByTestId("send")).toHaveText(NEXT_LABEL)
  await input.fill(REPLACE_PROMPT)
  await input.press("Enter")
  const replacing = (await trayRows(page, phone)).filter({ hasText: REPLACE_PROMPT })
  await replacing.getByRole("button", { name: ROW_MENU_LABEL, exact: true }).click()
  await page.getByRole("menuitem", { name: ACTION_LABELS.replace, exact: true }).click()
  await expect(page.getByText(REPLACE_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("owner-queued-prompt")).toHaveCount(0)
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  await (await lastTurnMenu(page)).click()
  if (features.includes(RETRY_FEATURE))
    await expect(page.getByRole("menuitem", { name: "Retry", exact: true })).toBeEnabled()
  else
    await expect(page.getByRole("menuitem", { name: "Retry", exact: true })).toHaveCount(0)
  await page.keyboard.press("Escape")
  await expect(page.getByRole("menu")).toHaveCount(0)
  const imageTurnMenu = page.getByTestId("user-message").filter({ hasText: imagePrompt }).getByTestId("row-details")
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
  await (info.project.use.hasTouch ? expect(input).not : expect(input)).toBeFocused()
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
