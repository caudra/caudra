import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import type { ActionLogView } from "../client/src/lib/action-log"
import { choosePlace, openPlacePicker } from "./actions"
import { linkNode, nodeMachine, runtime, stop } from "./linked-machine"
import { openServerPage } from "./settings"
import { PREFILL_PROMPT, SMOKE_PROMPT, SMOKE_REPLY, STREAM_PROMPT, THINK_PROMPT, THINK_REPLY, THINK_TEXT, WAIT_PROMPT } from "./model"
import { expectPrefill, expectStreamingReply, expectWait, shoot } from "./timeline"
import { chooseTab, openNewTab } from "./tabs"

const exec = promisify(execFile)
const INCOGNITO = "Incognito"
const DISCLOSURE = "Read-only. Closing discards this chat. Caudra records usage and your provider receives the messages."
const START_INCOGNITO = "Start incognito chat"
const FOLLOW_UP = "Ask a follow-up"
const SEND = "Send"
const FOLLOW_UP_TEXT = "Say that once more for the private follow-up."
const BUN = process.versions.bun === undefined ? "bun" : process.execPath
const FIXTURE = "fixture.txt"
const CONTENT = "Hello from a private fixture."
const CHAT_OPTIONS = "Chat options"
const EFFORT_PICKER = "picker-effort"
const PERMISSIONS_PICKER = "picker-permissions"
const ASK = "Ask"
const YOLO = "YOLO"
const SHOTS = "prefill"

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
}

async function projectRoot(name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  await mkdir(root, { recursive: true })
  await writeFile(join(root, FIXTURE), CONTENT)
  return root
}

async function startIncognito(page: Page, root: string, question: string) {
  await openNewTab(page, "new-chat")
  const flow = await choosePlace(page, root)
  await flow.getByRole("switch", { name: INCOGNITO }).click()
  await expect(flow.getByTestId("incognito-disclosure")).toHaveText(DISCLOSURE)
  await flow.getByTestId("starter-prompt").fill(question)
  await flow.getByRole("button", { name: START_INCOGNITO }).click()
  const chat = page.getByTestId("incognito-chat").filter({ visible: true })
  await expect(chat).toBeVisible()
  return chat
}

const storedText = (page: Page) => page.evaluate(() => {
  const log = (window as unknown as { __caudraActions: ActionLogView }).__caudraActions
  return JSON.stringify([localStorage, sessionStorage, log.entries()])
})

test("an incognito reply grows before the turn ends", async ({ page }, info) => {
  const root = await projectRoot(`private-stream-${info.project.name}`)
  await signIn(page)
  await expectStreamingReply(await startIncognito(page, root, STREAM_PROMPT))
})

test("an incognito chat shows how fast each request's prompt is read until its response starts", async ({ page }, info) => {
  const root = await projectRoot(`private-prefill-${info.project.name}`)
  await signIn(page)
  const chat = await startIncognito(page, root, SMOKE_PROMPT)
  await expect(chat.getByText(SMOKE_REPLY, { exact: true })).toBeVisible()
  await chat.getByRole("textbox", { name: FOLLOW_UP }).fill(PREFILL_PROMPT)
  await expectPrefill(chat, () => chat.getByRole("button", { name: SEND }).click(), () => shoot(page, info, SHOTS, "incognito"))
})

test("an incognito chat says what its request waits for", async ({ page }, info) => {
  const root = await projectRoot(`private-wait-${info.project.name}`)
  await signIn(page)
  const chat = await startIncognito(page, root, SMOKE_PROMPT)
  await expect(chat.getByText(SMOKE_REPLY, { exact: true })).toBeVisible()
  await chat.getByRole("textbox", { name: FOLLOW_UP }).fill(WAIT_PROMPT)
  await expectWait(chat.getByTestId("request-wait"), () => chat.getByRole("button", { name: SEND }).click(), (stage) => shoot(page, info, "request-wait", `incognito-${stage}`))
})

test("an incognito chat answers and takes follow-ups in a tab of its own, and nothing of it outlives the page", async ({ page }, info) => {
  test.setTimeout(120_000)
  page.on("dialog", (dialog) => void dialog.accept())
  const root = await projectRoot(`incognito-${info.project.name}`)
  await signIn(page)
  const before = new URL(page.url()).pathname

  const chat = await startIncognito(page, root, SMOKE_PROMPT)

  await expect(chat.getByTestId("message-list").getByText(SMOKE_REPLY)).toBeVisible()
  await expect(chat.getByTestId("tool-card").first()).toContainText(FIXTURE)
  await expect(chat.getByTestId("incognito-disclosure")).toHaveText(DISCLOSURE)
  await expect(page).toHaveTitle(new RegExp(`^${INCOGNITO}`))
  expect(new URL(page.url()).pathname).toBe(before)

  await chat.getByRole("textbox", { name: FOLLOW_UP }).fill(FOLLOW_UP_TEXT)
  await chat.getByRole("button", { name: SEND }).click()
  await expect(chat.getByTestId("user-message")).toHaveCount(2)
  await expect(chat.getByTestId("message-list").getByText(SMOKE_REPLY)).toHaveCount(2)

  await chooseTab(page, (scope) => scope.getByTestId("home-tab"))
  await chooseTab(page, (scope) => scope.getByTestId("incognito-tab"))
  await expect(chat.getByTestId("user-message")).toHaveCount(2)
  const stored = await storedText(page)
  for (const text of [SMOKE_PROMPT, FOLLOW_UP_TEXT, SMOKE_REPLY, "incognito:"]) expect(stored).not.toContain(text)

  await page.reload()
  await expect(page.getByTestId("home-tab").first()).toBeAttached()
  await expect(page.getByTestId("incognito-tab")).toHaveCount(0)
  await expect(page.getByText(SMOKE_PROMPT)).toHaveCount(0)
})

test("the selected linked node runs the private read without opening a session", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "one linked machine per run")
  test.setTimeout(120_000)
  const hub = await runtime()
  const machine = await nodeMachine(hub, "incognito")
  await writeFile(join(machine.root, FIXTURE), CONTENT)
  await signIn(page)
  await openServerPage(page, "nodes")
  const linked = await linkNode(page, hub, machine, "Incognito test machine")
  try {
    await page.goto("/")
    const flow = page.getByTestId("new-session-flow").filter({ visible: true })
    const places = await openPlacePicker(flow.getByTestId("place-chip"))
    await places.locator(`[data-node="${linked.id}"] [data-cwd="${machine.root}"]`).click()
    await flow.getByRole("switch", { name: INCOGNITO }).click()
    await flow.getByTestId("starter-prompt").fill(SMOKE_PROMPT)
    const opened = page.waitForEvent("websocket", socket => socket.url().endsWith(`/api/n/${linked.id}/incognito/connect`))
    await flow.getByRole("button", { name: START_INCOGNITO }).click()
    await opened
    const chat = page.getByTestId("incognito-chat").filter({ visible: true })
    await expect(chat.getByTestId("message-list").getByText(SMOKE_REPLY)).toBeVisible()
    await expect(chat.getByTestId("tool-card").first()).toContainText(FIXTURE)
    expect(await storedText(page)).not.toContain(SMOKE_PROMPT)
    const file = join(machine.env.XDG_STATE_HOME!, machine.env.CAUDRA_NAMESPACE!, "caudra.db")
    const { stdout } = await exec(BUN, ["--eval", `
      import { Database } from "bun:sqlite"
      const db = new Database(process.argv.at(-1), { readonly: true })
      console.log(JSON.stringify(db.query("SELECT (SELECT count(*) FROM sessions) AS sessions, sum(priced_turns + unpriced_turns) AS turns FROM usage_ledger WHERE purpose = 'incognito'").get()))
      db.close()
    `, file])
    expect(JSON.parse(stdout)).toEqual({ sessions: 0, turns: 2 })
  } finally {
    await stop(linked.node)
  }
})

test("an incognito chat picks its effort and permissions in the composer and shows its thinking before the answer", async ({ page }, info) => {
  test.setTimeout(120_000)
  const root = await projectRoot(`incognito-options-${info.project.name}`)
  await signIn(page)
  const chat = await startIncognito(page, root, SMOKE_PROMPT)
  await expect(chat.getByTestId("message-list").getByText(SMOKE_REPLY)).toBeVisible()

  const options = chat.getByRole("group", { name: CHAT_OPTIONS })
  await expect(options.getByTestId(EFFORT_PICKER)).toBeVisible()
  const permissions = options.getByTestId(PERMISSIONS_PICKER)
  await expect(permissions).toHaveText(ASK)
  await permissions.click()
  await page.getByRole("option", { name: YOLO, exact: true }).click()
  await expect(permissions).toHaveText(YOLO)

  await chat.getByRole("textbox", { name: FOLLOW_UP }).fill(THINK_PROMPT)
  await chat.getByRole("button", { name: SEND }).click()
  await expect(chat.getByTestId("thought").last()).toContainText(THINK_TEXT.split("\n").at(-1)!)
  await expect(chat.getByTestId("message-list").getByText(THINK_REPLY)).toHaveCount(0)
  const { modelOrigin } = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await page.request.post(`${modelOrigin}/release`)
  await expect(chat.getByTestId("message-list").getByText(THINK_REPLY)).toBeVisible()
  await expect(permissions).toHaveText(YOLO)
  if (info.project.name === "desktop") await page.screenshot({ path: info.outputPath("incognito-options.png") })
})

test("closing an incognito chat discards it and hands the keyboard to the tab shown next", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "the phone's tab bar shows one tab and closes from the list of every tab")
  test.setTimeout(120_000)
  const root = await projectRoot(`incognito-close-${info.project.name}`)
  await signIn(page)
  await startIncognito(page, root, SMOKE_PROMPT)

  await page.getByTestId("incognito-tab").locator("xpath=..").getByRole("button", { name: `Close ${INCOGNITO}` }).click()

  await expect(page.getByTestId("incognito-tab")).toHaveCount(0)
  await expect(page.locator('[data-tab-id] [role="tab"][aria-selected="true"]').filter({ visible: true }).first()).toBeFocused()
})
