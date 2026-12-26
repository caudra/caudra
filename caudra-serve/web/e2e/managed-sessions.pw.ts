import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { STOPPED_PLACEHOLDER } from "../client/src/headless/composer"
import { FORCE_HOST, RESTART_HOST, SESSION_HOSTS_PATH, STOP_HOST, type SessionHosts } from "../client/src/sessions/hosts"
import { startSession } from "./actions"
import { runtime, signIn } from "./linked-machine"
import { appAction } from "./menus"
import { HOLD_DONE, HOLD_PROMPT, HOLD_STATUS, SMOKE_PROMPT, SMOKE_REPLY, STREAM_PROMPT } from "./model"
import { expectDelayTold, expectStreamingReply, REQUEST_DELAYS } from "./timeline"
import { watchLinkStatuses } from "./tui"

const exec = promisify(execFile)
const DEVICE_TOKEN = "caudra-device-token"
const LOAD_METHOD = "session/load"
const HOSTS_PAGE = "/hub/session-hosts"
const SESSION_TITLE = "Release checklist"

/** The server's session hosts, as the browser signed in on `page` reads them. */
function hosts(page: Page): Promise<SessionHosts> {
  return page.evaluate(
    async ({ key, path }) => (await (await fetch(path, { headers: { Authorization: `Bearer ${localStorage.getItem(key)}` } })).json()) as SessionHosts,
    { key: DEVICE_TOKEN, path: SESSION_HOSTS_PATH },
  )
}

async function hostOf(page: Page, sessionId: string) {
  return (await hosts(page)).hosts.find((host) => host.session === sessionId) ?? null
}

test("a session holder's reply grows before the turn ends", async ({ page }) => {
  const hub = await runtime()
  await signIn(page, hub)
  const sessionId = (await startSession(page, hub.project, STREAM_PROMPT)).split("/").at(-1)!
  await expectStreamingReply(page.getByTestId("chat"), async () => {
    await expect.poll(() => hostOf(page, sessionId)).toMatchObject({ state: "running", busy: true })
  })
})

for (const delay of REQUEST_DELAYS) {
  test(`a session holder tells the server its request is ${delay.kind}`, async ({ page }, info) => {
    test.skip(info.project.name === "phone", "the status stream is the same on every screen")
    test.setTimeout(120_000)
    const hub = await runtime()
    await watchLinkStatuses(page)
    await signIn(page, hub)
    const sessionId = (await startSession(page, hub.project, delay.prompt)).split("/").at(-1)!
    await expect.poll(() => hostOf(page, sessionId)).toMatchObject({ state: "running" })
    await expectDelayTold(page, sessionId, delay)
  })
}

/** Started with `bun e2e/run.ts e2e/managed-sessions.pw.ts`, which turns session hosts on for this server alone. */
test("stopped hosts leave Manage and reopen with the chat and its draft", async ({ page }, info) => {
  test.skip(info.project.name === "phone", "the sidebar session menu is the desktop's")
  test.setTimeout(180_000)
  page.setDefaultTimeout(20_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `managed-${info.project.name}`)
  await mkdir(root)
  await writeFile(join(root, "fixture.txt"), "Hello from the managed sessions fixture.\n")
  const loads: string[] = []
  page.on("websocket", (socket) =>
    socket.on("framesent", ({ payload }) => {
      const message = JSON.parse(payload.toString())
      if (message.method === LOAD_METHOD) loads.push(message.params.sessionId)
    }),
  )
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)

  const path = await startSession(page, root)
  const sessionId = path.split("/").at(-1)!
  const chat = page.locator(`[data-testid="chat"][data-session-id="${sessionId}"]`)
  const input = chat.getByTestId("prompt")
  await input.fill(SMOKE_PROMPT)
  await input.press("Enter")
  await expect(chat.getByText(SMOKE_REPLY, { exact: true })).toBeVisible()
  await expect.poll(async () => (await hostOf(page, sessionId))?.state).toBe("running")
  expect((await hosts(page)).enabled).toBe(true)

  const sessionRow = page.locator(`[data-testid="session-row"][data-session-id="${sessionId}"]`)
  await sessionRow.press("F2")
  const title = page.getByRole("textbox", { name: "Session title" })
  await title.fill(SESSION_TITLE)
  await title.press("Enter")
  await expect(sessionRow).toContainText(SESSION_TITLE)

  await input.fill(HOLD_PROMPT)
  await input.press("Enter")
  await expect(chat.getByText(HOLD_STATUS, { exact: true })).toBeVisible()
  await expect.poll(async () => (await hostOf(page, sessionId))?.busy).toBe(true)

  await page.goto(HOSTS_PAGE)
  const row = page.locator(`[data-testid="session-host"][data-session-id="${sessionId}"]`)
  await expect(row).toHaveAttribute("data-state", "running")
  await expect(row.getByRole("button", { name: SESSION_TITLE, exact: true })).toBeVisible()
  await expect(row).not.toContainText(SMOKE_PROMPT)
  await row.getByTestId("host-restart").click()
  await expect(page.getByRole("alertdialog", { name: FORCE_HOST.restart.title })).toBeVisible()
  await page.getByRole("button", { name: "Cancel" }).click()
  await expect(page.getByTestId("session-hosts")).toBeVisible()
  await expect(page.getByTestId("server-build")).toBeVisible()
  await page.getByTestId("restart-idle-hosts").click()
  const results = page.getByTestId("host-results")
  await expect(results.locator(`[data-session-id="${sessionId}"]`)).toHaveAttribute("data-failed", "true")
  await expect(results.getByText(SESSION_TITLE, { exact: true })).toBeVisible()

  await fetch(`${runtime.modelOrigin}/release`, { method: "POST" })
  await expect.poll(async () => (await hostOf(page, sessionId))?.busy).toBe(false)
  await page.getByTestId("session-hosts-refresh").click()
  const generation = (await hostOf(page, sessionId))?.generation
  await row.getByTestId("host-restart").click()
  await expect(results.locator(`[data-session-id="${sessionId}"]`)).toHaveAttribute("data-failed", "false")
  await expect.poll(async () => (await hostOf(page, sessionId))?.generation).not.toBe(generation)
  await expect(row).toHaveAttribute("data-state", "running")

  await row.click({ position: { x: 8, y: 8 } })
  await expect(page).toHaveURL(url => url.pathname === path)
  await expect(chat.getByText(HOLD_DONE, { exact: true })).toBeVisible()
  await expect(chat).toHaveAttribute("data-busy", "false")
  await input.fill(SMOKE_PROMPT)
  await sessionRow.locator("..").getByRole("button", { name: /^Actions for / }).click()
  await page.getByRole("menuitem", { name: STOP_HOST }).click()
  await expect(chat.getByTestId("host-stopped")).toBeVisible()
  await expect(input).toHaveValue(SMOKE_PROMPT)
  await expect(input).toHaveAttribute("placeholder", STOPPED_PLACEHOLDER)
  await expect.poll(() => hostOf(page, sessionId)).toBeNull()

  loads.length = 0
  await sessionRow.click()
  await expect(chat.getByTestId("send")).toBeEnabled()
  await expect(chat.getByTestId("host-stopped")).toHaveCount(0)
  await expect(input).toHaveValue(SMOKE_PROMPT)
  expect(loads.filter((id) => id === sessionId)).toHaveLength(1)
  await expect.poll(async () => (await hostOf(page, sessionId))?.state).toBe("running")

  await exec(runtime.binary, ["serve", "sessions", "stop", sessionId], { env: runtime.env, cwd: runtime.project })
  await expect(chat.getByTestId("host-stopped")).toBeVisible()
  await expect.poll(() => hostOf(page, sessionId)).toBeNull()
  loads.length = 0
  await page.reload()
  await expect(chat.getByTestId("send")).toBeEnabled()
  await expect(chat.getByTestId("host-stopped")).toHaveCount(0)
  await expect(input).toHaveValue(SMOKE_PROMPT)
  expect(loads.filter((id) => id === sessionId)).toHaveLength(1)

  await expect.poll(async () => (await hostOf(page, sessionId))?.state).toBe("running")
  await page.goto(HOSTS_PAGE)
  await expect(row).toHaveAttribute("data-state", "running")
  await row.getByTestId("host-stop").click()
  await expect(row).toHaveCount(0)
  await expect.poll(() => hostOf(page, sessionId)).toBeNull()
  await page.goto(path)
  await expect(chat.getByTestId("send")).toBeEnabled()
  await expect(chat.getByTestId("host-stopped")).toHaveCount(0)
  await expect(input).toHaveValue(SMOKE_PROMPT)
  await expect.poll(async () => (await hostOf(page, sessionId))?.state).toBe("running")
  await input.press("Enter")
  await expect(chat.getByText(SMOKE_REPLY, { exact: true })).toHaveCount(2)
  await expect.poll(async () => (await hostOf(page, sessionId))?.state).toBe("running")
  loads.length = 0
  await sessionRow.locator("..").getByRole("button", { name: /^Actions for / }).click()
  await page.getByRole("menuitem", { name: "Delete…", exact: true }).click()
  await page.getByTestId("confirm-delete-session").click()
  await expect(sessionRow).toHaveCount(0)
  await expect(chat).toHaveCount(0)
  await expect.poll(() => hostOf(page, sessionId)).toBeNull()
  expect(loads).not.toContain(sessionId)
  await page.goto(HOSTS_PAGE)
  await expect(page.getByTestId("server-build")).toBeVisible()
  await expect(row).toHaveCount(0)
})

test("a busy host restarts once confirmed, and the chat goes on", async ({ page }, info) => {
  test.skip(info.project.name === "phone", "the sidebar session menu is the desktop's")
  test.setTimeout(180_000)
  const hub = await runtime()
  await signIn(page, hub)
  const sessionId = (await startSession(page, hub.project, HOLD_PROMPT)).split("/").at(-1)!
  const chat = page.locator(`[data-testid="chat"][data-session-id="${sessionId}"]`)
  await expect(chat.getByText(HOLD_STATUS, { exact: true })).toBeVisible()
  await expect.poll(async () => (await hostOf(page, sessionId))?.busy).toBe(true)
  const generation = (await hostOf(page, sessionId))?.generation

  await page.locator(`[data-testid="session-row"][data-session-id="${sessionId}"]`).locator("..").getByRole("button", { name: /^Actions for / }).click()
  await expect(page.getByTestId("host-details")).toContainText("busy")
  await page.getByRole("menuitem", { name: RESTART_HOST }).click()
  await page.getByRole("button", { name: FORCE_HOST.restart.confirm }).click()
  await expect.poll(async () => (await hostOf(page, sessionId))?.generation, { timeout: 60_000 }).not.toBe(generation)

  await expect.poll(async () => (await hostOf(page, sessionId))?.busy).toBe(false)
  await expect(chat.getByText(HOLD_STATUS, { exact: true })).toBeVisible()
  await chat.getByTestId("prompt").fill(SMOKE_PROMPT)
  await expect(chat.getByTestId("send")).toBeEnabled()
  await chat.getByTestId("prompt").press("Enter")
  await expect(chat.getByText(SMOKE_REPLY, { exact: true })).toBeVisible()
})

test("a session host ending reloads only the chat it ran, over the socket the page kept", async ({ page }, info) => {
  test.skip(info.project.name === "phone", "the sidebar session list is the desktop's")
  test.setTimeout(180_000)
  page.setDefaultTimeout(20_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const loads: string[] = []
  const closed: string[] = []
  page.on("websocket", (socket) => {
    socket.on("close", () => closed.push(socket.url()))
    socket.on("framesent", ({ payload }) => {
      const message = JSON.parse(payload.toString())
      if (message.method === LOAD_METHOD) loads.push(message.params.sessionId)
    })
  })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)

  const chats: string[] = []
  for (const name of ["ended", "kept"]) {
    const root = join(runtime.project, `host-${name}-${info.project.name}`)
    await mkdir(root)
    await writeFile(join(root, "fixture.txt"), "Hello from the managed sessions fixture.\n")
    if (chats.length > 0) await appAction(page, "New session")
    const sessionId = (await startSession(page, root)).split("/").at(-1)!
    const input = page.locator(`[data-testid="chat"][data-session-id="${sessionId}"]`).getByTestId("prompt")
    await input.fill(SMOKE_PROMPT)
    await input.press("Enter")
    await expect(page.locator(`[data-testid="chat"][data-session-id="${sessionId}"]`).getByText(SMOKE_REPLY, { exact: true })).toBeVisible()
    await expect.poll(async () => (await hostOf(page, sessionId))?.state).toBe("running")
    chats.push(sessionId)
  }
  const [ended, kept] = chats as [string, string]
  const generation = (await hostOf(page, ended))?.generation
  loads.length = 0
  closed.length = 0

  await exec(runtime.binary, ["serve", "sessions", "restart", ended], { env: runtime.env, cwd: runtime.project })
  await expect.poll(async () => (await hostOf(page, ended))?.generation).not.toBe(generation)
  await expect.poll(() => loads).toContain(ended)

  await page.locator(`[data-testid="session-row"][data-session-id="${ended}"]`).click()
  const chat = page.locator(`[data-testid="chat"][data-session-id="${ended}"]`)
  await chat.getByTestId("prompt").fill(SMOKE_PROMPT)
  await expect(chat.getByTestId("send")).toBeEnabled()
  await chat.getByTestId("prompt").press("Enter")
  await expect(chat.getByText(SMOKE_REPLY, { exact: true })).toHaveCount(2)
  expect(loads).not.toContain(kept)
  expect(closed).toEqual([])
})
