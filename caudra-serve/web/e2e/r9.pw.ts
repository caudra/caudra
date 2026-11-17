import { expect, test, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { QUEUE_MESSAGE_IDS_FEATURE, RETRY_FEATURE } from "../src/acp/composer"
import { RENAME_FEATURE, RENAME_METHOD } from "../src/sessions/rename"
import { NEXT_LABEL } from "../src/composer/send-keys"
import { trayRows } from "./queue"
import { lastTurnMenu } from "./timeline"
import {
  HOLD_PROMPT,
  HOLD_STATUS,
  IMAGE_PROMPT,
  IMAGE_REPLY,
  MENTION_PROMPT,
  MENTION_REPLY,
  QUEUE_PROMPT,
  QUEUE_REPLY,
  RETRY_PROMPT,
  RETRY_FIRST_REPLY,
  RETRY_NEXT_REPLY
} from "./model"

const REWIND_FEATURE = "session/rewind"
const FILE_PATH = "notes/fixture.txt"
const FILE_CONTEXT = "r9-rewind-file-context-624718"
const exec = promisify(execFile)

async function session(page: Page, info: TestInfo, feature: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, `r9-${info.project.name}-${info.line}`)
  await mkdir(join(project, "notes"), { recursive: true })
  await writeFile(join(project, FILE_PATH), FILE_CONTEXT)
  await writeFile(join(project, "fixture.txt"), FILE_CONTEXT)
  await exec("git", ["init", "-b", "r9-test"], { cwd: project, env: runtime.env })
  let features: string[] = []
  const requests: { method: string; params: Record<string, unknown> }[] = []
  const echoes: string[] = []
  page.on("websocket", (socket) => {
    socket.on("framereceived", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.result?.agentCapabilities)
        features = frame.result.agentCapabilities._meta?.caudra?.features ?? []
      const update = frame.params?.update
      if (update?.sessionUpdate === "user_message_chunk" && update.content?.type === "text")
        echoes.push(update.content.text)
    })
    socket.on("framesent", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.method) requests.push(frame)
    })
  })
  const { stdout } = await exec(runtime.binary, ["serve"], {
    env: runtime.env,
    cwd: runtime.project
  })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!(await page.getByTestId("cwd").isVisible()))
    await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(project)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeEnabled()
  test.skip(!features.includes(feature), `Server does not advertise ${feature}`)
  return { runtime, requests, echoes, id: new URL(page.url()).pathname.split("/").at(-1)! }
}

async function send(page: Page, prompt: string) {
  await page.getByTestId("prompt").fill(prompt)
  await page.getByTestId("send").click()
}

async function idle(page: Page) {
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
}

async function once(page: Page, prompt: string) {
  const message = page.getByTestId("user-message").filter({ hasText: prompt })
  await expect(message).toHaveCount(1)
  await expect(message.getByText(prompt, { exact: true })).toHaveCount(1)
}

async function sidebar(page: Page, info: TestInfo) {
  if (info.project.name === "phone") {
    await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()
    await expect(page.getByRole("dialog", { name: "Sidebar", exact: true })).toBeVisible()
  }
}

test("retry replaces the last exchange in both open tabs", async ({ page, context }, info) => {
  const { requests, id } = await session(page, info, RETRY_FEATURE)
  const prompt = `${RETRY_PROMPT} ${info.project.name}`
  await send(page, prompt)
  await expect(page.getByText(RETRY_FIRST_REPLY, { exact: true })).toBeVisible()
  await idle(page)
  const second = await context.newPage()
  await second.goto(page.url())
  await expect(second.getByText(RETRY_FIRST_REPLY, { exact: true })).toBeVisible()
  await idle(second)

  await (await lastTurnMenu(page)).click()
  await page.getByRole("menuitem", { name: "Retry", exact: true }).click()
  await expect
    .poll(() =>
      requests
        .filter((frame) => frame.method === "_caudra/session/retry")
        .map((frame) => frame.params)
    )
    .toEqual([{ sessionId: id }])
  for (const tab of [page, second]) {
    await expect(tab.getByText(RETRY_NEXT_REPLY, { exact: true })).toBeVisible()
    await idle(tab)
    await expect(tab.getByText(RETRY_FIRST_REPLY, { exact: true })).toHaveCount(0)
    await expect(tab.getByText(RETRY_NEXT_REPLY, { exact: true })).toHaveCount(1)
    await once(tab, prompt)
  }
})

test("sender echoes deduplicate normal and queued prompts across tabs", async ({
  page,
  context
}, info) => {
  const { runtime, requests, echoes } = await session(page, info, QUEUE_MESSAGE_IDS_FEATURE)
  const second = await context.newPage()
  await second.goto(page.url())
  await expect(second.getByTestId("prompt")).toBeEnabled()
  const normal = `${IMAGE_PROMPT} ${info.project.name}`
  await send(page, normal)
  for (const tab of [page, second]) {
    await expect(tab.getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
    await idle(tab)
    await once(tab, normal)
  }

  await send(page, HOLD_PROMPT)
  await expect(page.getByText(HOLD_STATUS, { exact: true })).toBeVisible()
  await expect(page.getByTestId("send")).toHaveText(NEXT_LABEL)
  const queued = `${QUEUE_PROMPT} ${info.project.name}`
  try {
    await send(page, queued)
    for (const tab of [page, second]) {
      const rows = await trayRows(tab, info.project.name === "phone")
      await expect(rows).toHaveCount(1)
      await expect(rows).toContainText(queued)
    }
    expect(
      requests.filter((frame) => frame.method === "session/prompt").at(-1)?.params
    ).toMatchObject({ _meta: { caudra: { delivery: "queue" } } })
  } finally {
    await page.request.post(`${runtime.modelOrigin}/release`)
  }
  await expect.poll(() => echoes.includes(queued)).toBe(true)
  for (const tab of [page, second]) {
    await expect(tab.getByText(QUEUE_REPLY, { exact: true })).toBeVisible()
    await idle(tab)
    await expect(tab.getByTestId("owner-queued-prompt")).toHaveCount(0)
    await once(tab, normal)
    await once(tab, queued)
  }
})

test("rewind restores a whole-line file mention as a relative-path chip", async ({
  page
}, info) => {
  const { requests } = await session(page, info, REWIND_FEATURE)
  const prompt = `${MENTION_PROMPT}\n@${FILE_PATH}`
  await send(page, prompt)
  await expect(page.getByText(MENTION_REPLY, { exact: true })).toBeVisible()
  await idle(page)
  expect(requests.find((frame) => frame.method === "session/prompt")?.params.prompt).toEqual([
    { type: "text", text: prompt }
  ])

  await (await lastTurnMenu(page)).click()
  await page.getByRole("menuitem", { name: "Edit", exact: true }).click()
  await page.getByRole("button", { name: "Edit prompt", exact: true }).click()
  await expect(page.getByTestId("prompt")).toHaveValue(MENTION_PROMPT)
  await expect(page.getByTestId("attachment-chip")).toHaveCount(1)
  await expect(page.getByTestId("attachment-chip")).toContainText(FILE_PATH)
  await expect(page.getByRole("button", { name: `Remove ${FILE_PATH}`, exact: true })).toBeVisible()
  await expect(page.getByText(MENTION_REPLY, { exact: true })).toHaveCount(0)
})

test("rename an open session over ACP and update both sidebars live", async ({
  page,
  context
}, info) => {
  const { requests, id } = await session(page, info, RENAME_FEATURE)
  await send(page, IMAGE_PROMPT)
  await expect(page.getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
  await idle(page)
  const second = await context.newPage()
  await second.goto(page.url())
  await expect(second.getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
  await idle(second)
  const row = (tab: Page) => tab.locator(`[data-testid="session-row"][data-session-id="${id}"]`)
  await sidebar(page, info)
  await sidebar(second, info)
  await expect(row(page)).toBeVisible()
  await expect(row(second)).toBeVisible()
  await expect(row(page).getByTestId("status-spinner")).toHaveCount(0)
  await expect(row(second).getByTestId("status-spinner")).toHaveCount(0)
  await row(page)
    .locator("..")
    .getByRole("button", { name: /^Actions for / })
    .click()
  await page.getByRole("menuitem", { name: "Rename", exact: true }).click()
  const title = `R9 renamed ${info.project.name}`
  await page.getByRole("textbox", { name: "Session title", exact: true }).fill(title)
  await page.getByRole("button", { name: "Save", exact: true }).click()
  await expect
    .poll(() =>
      requests.filter((frame) => frame.method === RENAME_METHOD).map((frame) => frame.params)
    )
    .toEqual([{ sessionId: id, title }])
  await expect(row(page)).toContainText(title)
  await expect(row(second)).toContainText(title)
})
