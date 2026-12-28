import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { CITE_FOLLOWUP, CITE_FOLLOWUP_REPLY, CITE_PROMPT, CITE_QUOTE, CITE_REPLY } from "./model"
import { chooseTab } from "./tabs"
import { CITE_LABEL, CITE_PROMPT as CITE_PROMPT_LABEL, CITE_REPLY as CITE_REPLY_LABEL, QUOTE_ELSEWHERE } from "../client/src/chat/cite-words"
import { SEARCH_SESSIONS } from "../client/src/sessions/send-to"
import { addedToast, addToSession, startSession } from "./actions"
import { appAction } from "./menus"

const FILE_TEXT = "composer-cite-file-context-5521"
const FILE_CHIP = "fixture.txt:1"
const EDIT_QUOTE = `Edit ${CITE_REPLY_LABEL}`
const SAVE = "Save"
const EDIT_MARK = "edited-in-inspector-7731"
/** A token estimate as the server's count reads: `~12 tokens`, `~1.2k tokens`. */
const ESTIMATE = /~\d[\d.]*[kmb]? tokens?/
const exec = promisify(execFile)

async function select(target: Locator, phrase: string) {
  await target.evaluate((element, phrase) => {
    (document.activeElement as HTMLElement | null)?.blur()
    const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT)
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      const index = node.textContent!.indexOf(phrase)
      if (index < 0) continue
      const range = document.createRange()
      range.setStart(node, index)
      range.setEnd(node, index + phrase.length)
      document.getSelection()!.removeAllRanges()
      document.getSelection()!.addRange(range)
      return
    }
    throw new Error(`No text node holds ${phrase}`)
  }, phrase)
}

function sessionId(path: string): string {
  return path.split("/").at(-1)!
}

async function shot(page: Page, name: string) {
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${name}.png`), animations: "disabled" })
}

test("composer highlights tokens, quotes a selection and sends the quote with the next prompt", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, `w8c-${info.project.name}`)
  const phone = info.project.name !== "desktop"
  await mkdir(project, { recursive: true })
  await writeFile(join(project, "fixture.txt"), `${FILE_TEXT}\n`)
  await exec("git", ["init", "-b", "w8c-test"], { cwd: project, env: runtime.env })
  const prompts: { prompt: { type: string; text?: string; resource?: { uri: string; text?: string } }[] }[] = []
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("console", (message) => { if (message.type() === "error" && message.text().includes("Content Security Policy")) errors.push(message.text()) })
  page.on("websocket", (socket) => socket.on("framesent", ({ payload }) => {
    const frame = JSON.parse(payload.toString())
    if (frame.method === "session/prompt") prompts.push(frame.params)
  }))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, project)
  const input = page.getByTestId("prompt")
  await expect(input).toBeVisible()
  const session = new URL(page.url()).pathname

  const marks = page.locator(".composer-backdrop mark")
  await page.reload()
  await input.fill("/compact @fixture.txt")
  await expect(page.getByRole("option", { name: /fixture\.txt/ })).toBeVisible()
  await input.press("Escape")
  await expect(marks.and(page.locator('[data-kind="command"]'))).toHaveText("/compact")
  await expect(marks.and(page.locator('[data-kind="mention"]'))).toHaveText("@fixture.txt")
  await input.fill("/unknown @missing.txt")
  await expect(marks).toHaveCount(0)
  await input.fill("/compact @fixture.txt")
  await input.press("Escape")
  await expect(marks).toHaveCount(2)
  await shot(page, `${info.project.name}-w8c-highlight`)
  await input.fill(CITE_PROMPT)
  await expect(page.getByTestId("send")).toBeEnabled()
  await input.press("Enter")
  const reply = page.getByTestId("agent-message").filter({ hasText: CITE_REPLY })
  await expect(reply).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")

  const offer = page.getByRole("button", { name: CITE_LABEL, exact: true })
  const chips = page.getByTestId("context-chip")
  if (phone) await select(reply, CITE_QUOTE)
  else await reply.getByText(CITE_REPLY).click({ clickCount: 3 })
  await expect(offer).toBeVisible()
  await shot(page, `${info.project.name}-w8c-cite`)
  await offer.click()
  await expect(offer).not.toBeVisible()
  await expect(chips).toHaveCount(1)
  await expect(chips).toContainText(CITE_REPLY_LABEL)
  await expect(chips).toContainText(CITE_QUOTE)
  if (!phone) {
    await select(page.getByTestId("user-message").filter({ hasText: CITE_PROMPT }), CITE_PROMPT)
    await page.keyboard.press("Control+Shift+L")
    await expect(chips.filter({ hasText: CITE_PROMPT_LABEL })).toBeVisible()
    await page.getByRole("button", { name: `Remove ${CITE_PROMPT_LABEL}`, exact: true }).click()
  }

  await page.goto(`${session}?panel=files`)
  await page.getByRole("tree", { name: "Worktree files" }).getByRole("treeitem", { name: /^fixture\.txt/ }).click()
  const editor = page.getByRole("textbox", { name: "Editor for fixture.txt", exact: true })
  await expect(editor).toContainText(FILE_TEXT)
  await editor.press("Control+a")
  const editorOffer = addToSession(page)
  await expect(editorOffer, "a file's selection offers the session it adds to").toBeVisible()
  await expect(offer).toHaveCount(0)
  await shot(page, `${info.project.name}-w8c-cite-editor`)
  await editorOffer.click()
  await expect(addedToast(page, FILE_CHIP)).toBeVisible()
  await expect(page, "adding the selection shows the session's chat").toHaveURL((url) => url.pathname === session)
  await page.evaluate(() => localStorage.setItem("caudra-theme", "dark"))
  await page.goto(`${session}?panel=chat`)
  await chooseTab(page, (scope) => scope.getByTestId("chat-tab"), page.getByTestId("center-pane"))
  await expect(chips).toHaveCount(2)
  await expect(chips.filter({ hasText: FILE_CHIP })).toContainText(FILE_TEXT)
  await expect(reply).toBeVisible()
  await expect(chips.getByTestId("attachment-tokens")).toHaveText([ESTIMATE, ESTIMATE])
  await shot(page, `${info.project.name}-w8c-chips-dark`)
  await input.fill("/compact")
  await input.press("Escape")
  await expect(marks).toHaveCount(1)
  await shot(page, `${info.project.name}-w8c-highlight-dark`)
  await page.getByRole("button", { name: `Remove ${FILE_CHIP}`, exact: true }).click()
  await expect(chips).toHaveCount(1)
  await page.reload()
  await expect(chips).toHaveCount(1)
  await expect(chips).toContainText(CITE_REPLY_LABEL)
  await chips.getByRole("button", { name: EDIT_QUOTE, exact: true }).click()
  const inspector = page.getByTestId("attachment-inspector")
  const quote = inspector.getByRole("textbox", { name: CITE_REPLY_LABEL, exact: true })
  await expect(quote).toContainText(CITE_QUOTE)
  await expect(inspector).toContainText(ESTIMATE)
  await shot(page, `${info.project.name}-w8c-inspector`)
  await quote.press("Control+End")
  await quote.pressSequentially(` ${EDIT_MARK}`)
  await inspector.getByRole("button", { name: SAVE, exact: true }).click()
  await expect(inspector).toHaveCount(0)

  await input.fill(CITE_FOLLOWUP)
  await expect(page.getByTestId("send")).toBeEnabled()
  await input.press("Enter")
  await expect(page.getByText(CITE_FOLLOWUP_REPLY, { exact: true })).toBeVisible()
  await expect(chips).toHaveCount(0)
  expect(prompts.find((entry) => entry.prompt.some((block) => block.text === CITE_FOLLOWUP))?.prompt).toContainEqual({
    type: "resource",
    resource: { uri: `context:${CITE_REPLY_LABEL}`, mimeType: "text/plain", text: expect.stringMatching(`${CITE_QUOTE}.* ${EDIT_MARK}$`) }
  })
  await expect
    .poll(async () =>
      (await readFile(join(process.env.E2E_ARTIFACTS!, "model.jsonl"), "utf8"))
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.stringify(JSON.parse(line).userMessages ?? []))
        .some((messages) => messages.includes(CITE_FOLLOWUP) && messages.includes(CITE_QUOTE) && messages.includes(EDIT_MARK))
    )
    .toBe(true)
  await page.reload()
  await expect(input).toBeVisible()
  await expect(chips).toHaveCount(0)
  await page.evaluate(() => localStorage.removeItem("caudra-theme"))
  expect(errors).toEqual([])
})

test("a quote from a chat goes to another session picked for it, which shows", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, `w8c-quote-${info.project.name}`)
  const phone = info.project.name !== "desktop"
  await mkdir(project, { recursive: true })
  await exec("git", ["init", "-b", "w8c-quote"], { cwd: project, env: runtime.env })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  const receiver = await startSession(page, project)
  await appAction(page, "New session")
  const quoting = await startSession(page, project)
  const input = page.getByTestId("prompt").filter({ visible: true })
  await input.fill(CITE_PROMPT)
  await input.press("Enter")
  const reply = page.getByTestId("agent-message").filter({ hasText: CITE_REPLY })
  await expect(reply).toBeVisible()
  await expect(page.getByTestId("chat").filter({ visible: true })).toHaveAttribute("data-busy", "false")

  const trigger = reply.getByTestId("row-details")
  await trigger.click()
  await page.getByRole("menuitem", { name: QUOTE_ELSEWHERE, exact: true }).click()
  const search = page.getByRole("dialog").getByRole("combobox", { name: SEARCH_SESSIONS })
  await expect(search).toBeVisible()
  if (!phone) await expect(search).toBeFocused()
  await page.keyboard.press("Escape")
  await expect(trigger).toBeFocused()

  if (phone) await select(reply, CITE_QUOTE)
  else await reply.getByText(CITE_REPLY).click({ clickCount: 3 })
  await page.getByRole("button", { name: QUOTE_ELSEWHERE, exact: true }).click()
  const rows = page.getByRole("option").and(page.locator("[data-session-id]"))
  await expect(rows.and(page.locator(`[data-session-id="${sessionId(receiver)}"]`))).toBeVisible()
  await expect(rows.and(page.locator(`[data-session-id="${sessionId(quoting)}"]`)), "the chat quoted from is not offered").toHaveCount(0)
  await shot(page, `${info.project.name}-w8c-quote-elsewhere`)
  await rows.and(page.locator(`[data-session-id="${sessionId(receiver)}"]`)).click()

  await expect(addedToast(page, CITE_REPLY_LABEL)).toBeVisible()
  await expect(page, "the session the quote went to shows").toHaveURL((url) => url.pathname === receiver)
  const chips = page.getByTestId("context-chip").filter({ visible: true })
  await expect(chips).toHaveCount(1)
  await expect(chips).toContainText(CITE_QUOTE)
})
