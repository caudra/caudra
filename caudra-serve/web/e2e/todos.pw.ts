import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import {
  TODO_ITEMS,
  TODOS_CHILD_ITEMS,
  TODOS_CHILD_LABEL,
  TODOS_LONG_FOCUS,
  TODOS_LONG_PROMPT,
  TODOS_LONG_REPLY,
  TODOS_LONG_STEPS,
  TODOS_NEXT_PROMPT,
  TODOS_NEXT_REPLY,
  TODOS_PARENT_PROMPT,
  TODOS_PARENT_REPLY,
  TODOS_PROMPT,
  TODOS_REPLY,
} from "./model"
import { delegationCard, openConversation, shoot } from "./timeline"
import { HIDE_TODOS, TODOS } from "../client/src/chat/todos/model"
import { startSession } from "./actions"

const SHOTS = "g3-todos"
const TOGGLE = "Alt+t"
/** The list's progress once the model wrote its first item, and once it wrote all of them. */
const DRAFTED = "1/1"
const WRITTEN = "1/3"
const CHILD_PROGRESS = "0/2"
/** What a session's card says of `TODO_ITEMS`. */
const CARD_PROGRESS = "1 of 3 steps"
/** What the card of the drafted list's one step says of where it sits. */
const DRAFTED_STEP = "Step 1 of 1"
const WORKING = TODO_ITEMS[1].content
/** The reply, and the same reply again after Caudra reminds the model that items are still open. */
const TODOS_REPLIES = 2

async function openSession(page: Page): Promise<{ modelOrigin: string; project: string }> {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
  return runtime
}

async function send(page: Page, prompt: string) {
  await page.getByTestId("prompt").fill(prompt)
  await page.getByTestId("send").click()
}

test("the strip's chip follows the list as the model writes it, only the reader opens the panel, and the timeline shows each update's list until later work folds it", async ({ page }, info) => {
  test.setTimeout(120_000)
  const phone = info.project.use.isMobile === true
  const runtime = await openSession(page)
  const chip = page.getByTestId("status-strip").getByTestId("todo-chip")
  const panel = page.getByRole("region", { name: `${TODOS} · ${WRITTEN}`, exact: true })
  await expect(chip).toHaveCount(0)
  await page.keyboard.press(TOGGLE)

  await send(page, TODOS_PROMPT)
  await expect(chip).toContainText(DRAFTED, { timeout: 15_000 })
  await page.request.post(`${runtime.modelOrigin}/release`)
  await expect(page.getByText(TODOS_REPLY, { exact: true })).toHaveCount(TODOS_REPLIES, { timeout: 15_000 })
  await expect(chip).toContainText(WRITTEN)
  await expect(chip).toHaveAttribute("aria-expanded", "false")
  await expect(chip).toHaveAttribute("title", new RegExp(`^${WORKING}`))
  await expect(page.getByTestId("todo-panel")).toHaveCount(0)
  await expect(page.getByTestId("todo-sheet")).toHaveCount(0)
  await expect(page.getByText(`todos · ${WRITTEN}`, { exact: true })).toBeVisible()
  const update = page.getByTestId("tool-card").filter({ hasText: `todos · ${WRITTEN}` })
  await expect(update).toHaveAttribute("data-open", "true")
  await expect(update.getByRole("listitem")).toHaveText(TODO_ITEMS.map((todo) => todo.content))
  await shoot(page, info, SHOTS, "00-update-open", update)

  await send(page, TODOS_NEXT_PROMPT)
  await expect(page.getByText(TODOS_NEXT_REPLY, { exact: true }).first()).toBeVisible({ timeout: 15_000 })
  await page.reload()
  await expect(page.getByText(TODOS_NEXT_REPLY, { exact: true }).first()).toBeVisible({ timeout: 15_000 })
  await expect(update).toHaveAttribute("data-open", "false")
  await expect(update.getByRole("listitem")).toHaveCount(0)

  if (phone) {
    await chip.click()
    const sheet = page.getByTestId("todo-sheet")
    await expect(sheet).toBeVisible()
    await expect(sheet.getByRole("listitem")).toHaveText(TODO_ITEMS.map((todo) => todo.content))
    await shoot(page, info, SHOTS, "01-sheet")
    await page.keyboard.press("Escape")
    await expect(sheet).toHaveCount(0)
    await page.keyboard.press(TOGGLE)
    await expect(sheet).toBeVisible()
    await page.keyboard.press("Escape")
    await expect(sheet).toHaveCount(0)
    await expect(page.getByTestId("todo-panel")).toHaveCount(0)
  } else {
    await shoot(page, info, SHOTS, "01-chip")
    await chip.click()
    await expect(panel).toBeVisible()
    await expect(chip).toHaveAttribute("aria-expanded", "true")
    await expect(chip).toHaveAttribute("aria-controls", (await panel.getAttribute("id"))!)
    await expect(panel.getByRole("listitem")).toHaveText(TODO_ITEMS.map((todo) => todo.content))
    await shoot(page, info, SHOTS, "02-panel")
    await page.keyboard.press(TOGGLE)
    await expect(panel).toHaveCount(0)
    await page.keyboard.press(TOGGLE)
    await expect(panel).toBeVisible()
  }

  await page.reload()
  await expect(chip).toContainText(WRITTEN, { timeout: 15_000 })
  await expect(page.getByText(TODOS_REPLY, { exact: true })).toHaveCount(TODOS_REPLIES)
  if (phone) return
  await expect(panel).toBeVisible()
  await panel.getByRole("button", { name: HIDE_TODOS, exact: true }).click()
  await expect(panel).toHaveCount(0)
  await expect(chip).toBeFocused()
  await page.reload()
  await expect(chip).toContainText(WRITTEN, { timeout: 15_000 })
  await expect(page.getByTestId("todo-panel")).toHaveCount(0)
})

test("a session's card counts the steps its status tells while its transcript is not loaded", async ({ page }, info) => {
  test.skip(info.project.use.isMobile === true, "the card opens on hover")
  test.setTimeout(120_000)
  const runtime = await openSession(page)
  const written = new URL(page.url()).pathname.split("/").pop()!
  await send(page, TODOS_PROMPT)
  await expect(page.getByTestId("status-strip").getByTestId("todo-chip")).toContainText(DRAFTED, { timeout: 15_000 })
  const row = page.locator(`[data-testid="session-row"][data-session-id="${written}"]`)
  await expect(row.getByTestId("session-plan")).toHaveText(DRAFTED)
  await row.getByTestId("plan-dot").first().hover()
  await expect(page.getByTestId("plan-step-card")).toContainText(DRAFTED_STEP)
  await expect(page.getByTestId("rail-card")).toHaveCount(0)
  await page.request.post(`${runtime.modelOrigin}/release`)
  await expect(page.getByText(TODOS_REPLY, { exact: true })).toHaveCount(TODOS_REPLIES, { timeout: 15_000 })

  await page.getByTestId("sidebar-buttons").getByRole("button", { name: "New session", exact: true }).click()
  await startSession(page, runtime.project)
  await page.reload()
  await row.hover()
  await expect(page.getByTestId("rail-card").getByTestId("card-plan-progress")).toHaveText(CARD_PROGRESS, { timeout: 15_000 })
})

/** A sidebar a little wider than its narrowest, which a drag further left would fold into its rail. */
const NARROW_SIDEBAR_PX = 190

async function dragSidebarTo(page: Page, x: number) {
  const handle = (await page.getByRole("separator", { name: "Resize sidebar", exact: true }).boundingBox())!
  await page.mouse.move(handle.x + handle.width / 2, handle.y + handle.height / 2)
  await page.mouse.down()
  await page.mouse.move(x, handle.y + handle.height / 2, { steps: 8 })
  await page.mouse.up()
}

test("a working session's plan line shows as many steps as the sidebar's width holds, and stacks the rest", async ({ page }, info) => {
  test.skip(info.project.use.isMobile === true, "the sidebar is dragged wider only on a desktop")
  test.setTimeout(120_000)
  const runtime = await openSession(page)
  const written = new URL(page.url()).pathname.split("/").pop()!
  await send(page, TODOS_LONG_PROMPT)
  const row = page.locator(`[data-testid="session-row"][data-session-id="${written}"]`)
  await expect(row.getByTestId("session-plan")).toHaveText(`${TODOS_LONG_FOCUS}/${TODOS_LONG_STEPS}`, { timeout: 15_000 })
  const dots = row.getByTestId("plan-dot")
  const stacks = row.getByTestId("plan-stack")

  await dragSidebarTo(page, NARROW_SIDEBAR_PX)
  await expect(stacks).toHaveCount(2)
  const narrow = await dots.count()
  expect(narrow).toBeLessThan(TODOS_LONG_STEPS)
  await expect(dots.and(page.locator('[data-status="in_progress"]'))).toBeVisible()
  await shoot(page, info, SHOTS, "03-plan-narrow", row)

  await dragSidebarTo(page, page.viewportSize()!.width)
  await expect(dots).toHaveCount(TODOS_LONG_STEPS)
  await expect(stacks).toHaveCount(0)
  await shoot(page, info, SHOTS, "04-plan-wide", row)

  await page.request.post(`${runtime.modelOrigin}/release`)
  await expect(page.getByText(TODOS_LONG_REPLY, { exact: true }).first()).toBeVisible({ timeout: 15_000 })
})

test("a child's conversation shows its own list, named for its task", async ({ page }, info) => {
  test.setTimeout(120_000)
  const phone = info.project.use.isMobile === true
  await openSession(page)
  await send(page, TODOS_PARENT_PROMPT)
  await expect(page.getByText(TODOS_PARENT_REPLY, { exact: true })).toBeVisible({ timeout: 30_000 })
  await expect(page.getByTestId("status-strip").getByTestId("todo-chip")).toHaveCount(0)

  const view = await openConversation(delegationCard(page, { label: TODOS_CHILD_LABEL }))
  const chip = view.getByTestId("todo-chip")
  await expect(chip).toContainText(CHILD_PROGRESS)
  await expect(chip).toHaveAttribute("title", new RegExp(`^Task: ${TODOS_CHILD_LABEL}\n${TODOS_CHILD_ITEMS[0].content}`))
  await chip.click()
  const list = phone ? page.getByTestId("todo-sheet") : view.getByRole("region", { name: `${TODOS} · Task: ${TODOS_CHILD_LABEL} · ${CHILD_PROGRESS}`, exact: true })
  await expect(list).toBeVisible()
  await expect(list.getByRole("listitem")).toHaveText(TODOS_CHILD_ITEMS.map((todo) => todo.content))
  await shoot(page, info, SHOTS, "03-child")
})
