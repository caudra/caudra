import { expect, test } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import {
  ORCHESTRATION_PROMPT,
  ORCHESTRATION_LABEL,
  ORCHESTRATION_GUIDE,
  ORCHESTRATION_GUIDED,
  ORCHESTRATION_GUIDE_WAIT,
  ORCHESTRATION_REPLACE,
  ORCHESTRATION_REPLACED,
  ORCHESTRATION_REPLACE_WAIT
} from "./model"

test("guide, replace and cancel a real subagent through the Tasks panel", async ({
  page,
  request
}, info) => {
  const errors: string[] = []
  const external: string[] = []
  const guidance: { text: string; interrupt: boolean }[] = []
  const requests: { method: string; params: Record<string, unknown> }[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("console", (message) => {
    if (message.type() === "error" && message.text().includes("Content Security Policy"))
      errors.push(message.text())
  })
  page.on("request", (req) => {
    if (new URL(req.url()).origin !== process.env.E2E_ORIGIN) external.push(req.url())
  })
  page.on("websocket", (socket) => {
    socket.on("framereceived", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.params?.event?.type === "task_guidance_queued") guidance.push(frame.params.event)
    })
    socket.on("framesent", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.method?.startsWith("_caudra/task/") || frame.method === "_caudra/subagent/cancel")
        requests.push(frame)
    })
  })
  try {
    const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
    const modelLog = join(process.env.E2E_ARTIFACTS!, "model.jsonl")
    const modelStart = (await readFile(modelLog, "utf8").catch(() => "")).length
    const modelReached = (text: string) =>
      expect
        .poll(async () =>
          (await readFile(modelLog, "utf8")).slice(modelStart).includes(JSON.stringify(text))
        )
        .toBe(true)
    const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], {
      env: runtime.env,
      cwd: runtime.project
    })
    await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
    await expect(page.getByTestId("new-session-flow")).toBeVisible()
    if (!(await page.getByTestId("cwd").isVisible()))
      await page.getByText("Advanced directory", { exact: true }).click()
    await page.getByTestId("cwd").fill(runtime.project)
    await page.getByTestId("new-session").click()
    await page.getByTestId("prompt").fill(ORCHESTRATION_PROMPT)
    await page.getByTestId("send").click()
    await expect(
      page.getByText("The orchestration child is running.", { exact: true })
    ).toBeVisible()
    if (info.project.name === "desktop")
      await page.getByRole("button", { name: "Open right panel" }).click()
    await page
      .getByRole("navigation", {
        name: info.project.name === "desktop" ? "Right panel" : "Workspace",
        exact: true
      })
      .getByRole("button", { name: "Tasks", exact: true })
      .click()
    const panel = page.getByTestId("orchestration-panel")
    const task = panel
      .getByRole("list", { name: "Task lineage" })
      .getByRole("button", { name: new RegExp(ORCHESTRATION_LABEL) })
    await expect(task).toContainText("running")
    await page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-orchestration-list.png`),
      animations: "disabled"
    })
    await task.click()
    await expect(page).toHaveURL(/panel=tasks.*task=/)
    const selectedUrl = page.url()
    const transcript = panel.getByTestId("task-transcript")
    await expect(transcript).toBeVisible()
    await expect(transcript.getByRole("button", { name: /Fork|Retry|Edit prompt/ })).toHaveCount(0)
    const input = panel.getByRole("textbox", { name: "Guide subagent", exact: true })
    await input.fill(ORCHESTRATION_GUIDE)
    await input.scrollIntoViewIfNeeded()
    await page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-orchestration-guide.png`),
      animations: "disabled"
    })
    await input.press("Enter")
    await expect(panel.getByRole("status")).toHaveText("Guidance queued for the next step.")
    expect(guidance).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          text: expect.stringContaining(ORCHESTRATION_GUIDE),
          interrupt: false
        })
      ])
    )
    await request.post(`${runtime.modelOrigin}/release`)
    await modelReached(ORCHESTRATION_GUIDE_WAIT)
    await input.fill(ORCHESTRATION_REPLACE)
    await panel.getByRole("button", { name: "Replace…", exact: true }).click()
    await expect(panel.getByRole("group", { name: "Confirm replacement" })).toContainText(
      "cannot undo work already done"
    )
    expect(requests.filter((frame) => frame.method === "_caudra/task/guide")).toHaveLength(1)
    await panel.getByRole("button", { name: "Replace current turn", exact: true }).click()
    await expect(panel.getByRole("status")).toHaveText("Replacement accepted.")
    await modelReached(ORCHESTRATION_REPLACE_WAIT)
    await panel.getByRole("button", { name: "Cancel subagent", exact: true }).click()
    await expect(panel.getByTestId("task-detail")).toContainText(/Cancelling|cancelled/)
    await expect(input).toBeDisabled()
    await expect
      .poll(async () => {
        await panel.getByRole("button", { name: "Refresh tasks", exact: true }).click()
        return panel.getByTestId("task-detail").textContent()
      })
      .toContain("cancelled")
    await expect
      .poll(async () => {
        await panel.getByRole("button", { name: "Refresh transcript", exact: true }).click()
        return transcript.textContent()
      })
      .toContain(ORCHESTRATION_REPLACED)
    await expect(transcript).toContainText(ORCHESTRATION_GUIDED)
    await transcript.scrollIntoViewIfNeeded()
    await page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-orchestration-transcript.png`),
      animations: "disabled"
    })
    await page.reload()
    await expect(page).toHaveURL(selectedUrl)
    await expect(transcript).toContainText(ORCHESTRATION_REPLACED)
    await expect(input).toBeDisabled()
    await expect(panel.getByRole("button", { name: "Cancel subagent", exact: true })).toBeDisabled()
    expect(guidance).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          text: expect.stringContaining(ORCHESTRATION_REPLACE),
          interrupt: true
        })
      ])
    )
    expect(requests.filter((frame) => frame.method === "_caudra/task/guide")).toHaveLength(2)
    expect(requests.some((frame) => frame.method === "_caudra/subagent/cancel")).toBe(true)
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true)
    expect(errors).toEqual([])
    expect(external).toEqual([])
  } finally {
    await writeFile(
      join(process.env.E2E_ARTIFACTS!, `${info.project.name}-orchestration-errors.json`),
      JSON.stringify({ errors, external, guidance, requests })
    )
  }
})
