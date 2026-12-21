import { expect, test } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import {
  SLOTS_PATH,
  TASK_ID_SLOT,
  TASK_QUEUE_AGENT_GUIDANCE,
  TASK_QUEUE_AGENT_PROMPT,
  TASK_QUEUE_AGENT_REPLY,
  TASK_QUEUE_CHILD_LABEL,
  TASK_QUEUE_CHILD_WAIT,
  TASK_QUEUE_PROMPT,
  TASK_QUEUE_STARTED,
} from "./model"
import { closeConversation, delegationCard, openConversation, shoot, stopFromView } from "./timeline"
import { insideBox } from "./queue"
import { TASK_QUEUE_FEATURE } from "../client/src/acp/controls"
import { EDIT_SAVE } from "../client/src/composer/lanes"
import { FROM_AGENT_TEXT, GUIDANCE_CAME_BACK, GUIDANCE_ROW_MENU_LABEL, RETURNED_SEPARATOR, TASK_ACTION_LABELS } from "../client/src/composer/task-lanes"
import { CHILD_STATES, GUIDANCE_QUEUED, MOVE_TO_COMPOSER, UNREAD_GUIDANCE } from "../client/src/chat/children/words"
import { GUIDANCE_SENT, GUIDE_FIELD } from "../client/src/orchestration/model"
import { startSession } from "./actions"

/** Where the guidance queue shots go, beside the run's other artifacts. */
const SHOTS = "stage2-task-queue"
const TASK_GUIDE = "_caudra/task/guide"
const TASK_QUEUE_METHODS = "_caudra/task/queue/"
const FIRST = "Start with the opening paragraph."
const SECOND = "Then compare it with the summary."
const THIRD = "Skip the appendix."
const EDITED = "Start with the closing paragraph."

test("guidance waiting for a subagent is reordered, edited and deleted in its tray, the agent's stays read-only, and unread guidance comes back", async ({ page, request }, info) => {
  test.setTimeout(180_000)
  const errors: string[] = []
  const sent: { method: string; params: Record<string, unknown> }[] = []
  let features: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("websocket", (socket) => {
    socket.on("framesent", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.method === TASK_GUIDE || frame.method?.startsWith(TASK_QUEUE_METHODS)) sent.push(frame)
    })
    socket.on("framereceived", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.result?._meta?.caudra?.features && frame.result.sessionId) features = frame.result._meta.caudra.features
    })
  })
  const sentOf = (method: string) => sent.filter((frame) => frame.method === `${TASK_QUEUE_METHODS}${method}`)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const modelLog = join(process.env.E2E_ARTIFACTS!, "model.jsonl")
  const modelStart = (await readFile(modelLog, "utf8").catch(() => "")).length
  try {
    const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
    await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
    await startSession(page, runtime.project)
    await page.getByTestId("prompt").fill(TASK_QUEUE_PROMPT)
    await page.getByTestId("send").click()
    const parentId = decodeURIComponent(new URL(page.url()).pathname.split("/").at(-1)!)
    await expect(page.getByText(TASK_QUEUE_STARTED, { exact: true })).toBeVisible()
    await expect.poll(async () => (await readFile(modelLog, "utf8").catch(() => "")).slice(modelStart).includes(JSON.stringify(TASK_QUEUE_CHILD_WAIT)), { timeout: 30_000 }).toBe(true)
    expect(features).toContain(TASK_QUEUE_FEATURE)
    const card = delegationCard(page, { label: TASK_QUEUE_CHILD_LABEL })
    await expect(card).toHaveAttribute("data-state", "working")

    let view = await openConversation(card)
    const guide = view.getByRole("textbox", { name: GUIDE_FIELD, exact: true })
    for (const text of [FIRST, SECOND, THIRD]) {
      await guide.fill(text)
      await guide.press("Enter")
      await expect(view.getByRole("status").filter({ hasText: GUIDANCE_SENT })).toBeVisible()
    }
    await expect.poll(() => sent.filter((frame) => frame.method === TASK_GUIDE).map((frame) => frame.params.sessionId)).toEqual([parentId, parentId, parentId])
    const taskId = sent.find((frame) => frame.method === TASK_GUIDE)!.params.taskId as string
    const tray = view.getByTestId("guidance-tray")
    const texts = tray.getByTestId("guidance-text")
    const row = (text: string) => tray.getByTestId("task-guidance").filter({ has: page.getByText(text, { exact: true }) })
    const act = async (text: string, action: keyof typeof TASK_ACTION_LABELS) => {
      await row(text).getByRole("button", { name: GUIDANCE_ROW_MENU_LABEL, exact: true }).click()
      await page.getByRole("menuitem", { name: TASK_ACTION_LABELS[action], exact: true }).click()
    }
    await expect(texts).toHaveText([FIRST, SECOND, THIRD])
    await shoot(page, info, SHOTS, "01-tray", view)

    await act(SECOND, "up")
    await expect(texts).toHaveText([SECOND, FIRST, THIRD])
    await expect.poll(() => sentOf("move").at(-1)?.params).toMatchObject({ sessionId: parentId, taskId, up: true, expectedRevision: expect.any(Number) })

    await act(FIRST, "edit")
    const frame = tray.getByTestId("task-guidance-editor").locator(".composer-editor")
    const editor = frame.getByRole("textbox")
    const save = frame.getByRole("button", { name: EDIT_SAVE, exact: true })
    await expect(editor).toHaveValue(FIRST)
    expect(await insideBox(save, frame)).toBe(true)
    expect((await editor.boundingBox())!.width).toBeGreaterThan((await save.boundingBox())!.width)
    await editor.fill(EDITED)
    await save.click()
    await expect(texts).toHaveText([SECOND, EDITED, THIRD])
    await expect.poll(() => sentOf("edit").at(-1)?.params).toMatchObject({ taskId, text: EDITED })

    await act(THIRD, "delete")
    await expect(texts).toHaveText([SECOND, EDITED])
    await expect.poll(() => sentOf("remove").length).toBe(1)
    await closeConversation(view)
    await expect(card).toHaveAttribute("data-standing", GUIDANCE_QUEUED)
    const warning = page.getByText(`${TASK_QUEUE_CHILD_LABEL} ended before reading the guidance.`, { exact: true })
    await expect(warning).toHaveCount(0)

    await request.post(`${runtime.modelOrigin}${SLOTS_PATH}`, { data: { [TASK_ID_SLOT]: taskId } })
    await page.getByTestId("prompt").fill(TASK_QUEUE_AGENT_PROMPT)
    await page.getByTestId("send").click()
    await expect(page.getByText(TASK_QUEUE_AGENT_REPLY, { exact: true })).toBeVisible()
    view = await openConversation(card)
    await expect(texts).toHaveText([SECOND, EDITED, TASK_QUEUE_AGENT_GUIDANCE])
    const agentRow = row(TASK_QUEUE_AGENT_GUIDANCE)
    await expect(agentRow).toHaveAttribute("data-from-agent", "")
    await expect(agentRow).toContainText(FROM_AGENT_TEXT)
    await expect(agentRow.getByRole("button", { name: GUIDANCE_ROW_MENU_LABEL, exact: true })).toHaveCount(0)
    await row(EDITED).getByRole("button", { name: GUIDANCE_ROW_MENU_LABEL, exact: true }).click()
    await expect(page.getByRole("menuitem", { name: TASK_ACTION_LABELS.up, exact: true })).toBeVisible()
    await expect(page.getByRole("menuitem", { name: TASK_ACTION_LABELS.down, exact: true })).toHaveCount(0)
    await page.keyboard.press("Escape")
    await shoot(page, info, SHOTS, "02-agent-row", view)

    await stopFromView(view)
    await expect(view.getByTestId("child-state")).toHaveText(CHILD_STATES.stopped)
    const unread = view.getByTestId("unread-guidance")
    await expect(unread).toContainText(UNREAD_GUIDANCE)
    await expect(unread).toContainText(SECOND)
    await expect(unread).toContainText(EDITED)
    await expect(unread).not.toContainText(TASK_QUEUE_AGENT_GUIDANCE)
    await shoot(page, info, SHOTS, "03-unread", view)
    await closeConversation(view)
    await expect(card.getByTestId("guidance-came-back")).toHaveText(GUIDANCE_CAME_BACK)
    await expect(warning).toBeVisible()

    // A reloaded page lists an ended background child on the Tasks panel, which opens its conversation.
    await page.reload()
    const phone = info.project.name === "phone"
    if (!phone) await page.getByRole("button", { name: "Open right panel" }).click()
    await page.getByRole("navigation", { name: phone ? "Workspace" : "Right panel", exact: true }).getByRole("button", { name: "Tasks", exact: true }).click()
    const panel = page.getByTestId("orchestration-panel")
    await panel.getByRole("list", { name: "Task lineage" }).getByRole("button", { name: new RegExp(TASK_QUEUE_CHILD_LABEL) }).click()
    const reopened = page.getByTestId("child-view")
    const kept = reopened.getByTestId("unread-guidance")
    await expect(kept).toContainText(SECOND)
    await expect(kept).toContainText(EDITED)
    await kept.getByRole("button", { name: MOVE_TO_COMPOSER, exact: true }).click()
    await expect(kept).toHaveCount(0)
    await closeConversation(reopened)
    await expect(page.getByTestId("prompt")).toHaveValue([SECOND, EDITED].join(RETURNED_SEPARATOR))
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
    expect(errors).toEqual([])
  } finally {
    await request.post(`${runtime.modelOrigin}${SLOTS_PATH}`, { data: { [TASK_ID_SLOT]: null } })
    await request.post(`${runtime.modelOrigin}/release`)
  }
})
