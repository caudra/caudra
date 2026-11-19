import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { ACTION_LABELS, ROW_MENU_LABEL } from "../client/src/composer/lanes"
import { pasteLabel } from "../client/src/composer/pastes"
import { NEXT_LABEL } from "../client/src/composer/send-keys"
import { startSession } from "./actions"
import { HOLD_PROMPT, HOLD_STATUS, UNSCRIPTED_REPLY } from "./model"
import { trayRows } from "./queue"

const BEFORE = "Summarize "
const AFTER = " for the release notes."
const PASTED = "first pasted line\nsecond pasted line\nthird pasted line"
const EDITED = "first edited line\nsecond edited line"
const FIRST = pasteLabel({ id: 1, text: PASTED })
const SECOND = pasteLabel({ id: 2, text: EDITED })
const EXPANDED = `${BEFORE}${PASTED}${AFTER}`
const SENT_BLOCK = { type: "text", text: EXPANDED, _meta: { caudra: { pasteRanges: [{ start: BEFORE.length, end: BEFORE.length + PASTED.length }] } } }

const FILLER_LINES = 40
const WHEEL_PX = 120
const CHIP_NAME = "Edit pasted text, 3 lines"

type SentPrompt = { prompt: { type: string; text?: string }[] }

/** Pastes `text` into `input` through a clipboard event, as a paste from the system clipboard arrives. */
async function pasteText(input: Locator, text: string) {
  await input.evaluate((element, text) => {
    const data = new DataTransfer()
    data.setData("text/plain", text)
    element.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }))
  }, text)
}

async function caretAt(input: Locator, offset: number) {
  await input.evaluate((element: HTMLTextAreaElement, offset) => element.setSelectionRange(offset, offset), offset)
}

/** Signs in, starts a session in a fresh project named after `name`, and
 * returns the runtime and the `session/prompt` params the page sends. */
async function opened(page: Page, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, name)
  await mkdir(project, { recursive: true })
  await promisify(execFile)("git", ["init", "-b", "composer-pastes"], { cwd: project, env: runtime.env })
  const prompts: SentPrompt[] = []
  page.on("websocket", (socket) =>
    socket.on("framesent", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.method === "session/prompt") prompts.push(frame.params)
    })
  )
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, project)
  return { runtime, prompts }
}

test("a multi-line paste folds into a chip that edits, undoes, survives a reload and sends expanded", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { prompts } = await opened(page, `composer-pastes-${info.project.name}`)
  const input = page.getByTestId("prompt")

  await input.fill(`${BEFORE}${AFTER}`)
  await caretAt(input, BEFORE.length)
  await pasteText(input, PASTED)
  await expect(input).toHaveValue(`${BEFORE}${FIRST}${AFTER}`)

  const chip = page.getByRole("button", { name: CHIP_NAME, exact: true })
  await chip.hover()
  await expect(page.getByTestId("paste-preview")).toHaveText(PASTED)
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-composer-paste-chip.png`), animations: "disabled" })

  await chip.click()
  const editor = page.getByTestId("paste-editor")
  await expect(editor).toBeVisible()
  await editor.getByRole("textbox", { name: "Pasted text" }).click()
  await page.keyboard.press("ControlOrMeta+a")
  await page.keyboard.insertText(EDITED)
  await page.keyboard.press("Escape")
  await expect(editor.getByTestId("paste-discard")).toBeVisible()
  await editor.getByRole("button", { name: "Keep editing", exact: true }).click()
  await editor.getByRole("button", { name: "Save", exact: true }).click()
  await expect(editor).not.toBeVisible()
  await expect(input).toHaveValue(`${BEFORE}${SECOND}${AFTER}`)
  await expect(input).toBeFocused()
  expect(await input.evaluate((element: HTMLTextAreaElement) => element.selectionStart)).toBe(BEFORE.length + SECOND.length)

  await page.keyboard.press("ControlOrMeta+z")
  await expect(input).toHaveValue(`${BEFORE}${FIRST}${AFTER}`)

  await page.reload()
  await expect(input).toHaveValue(`${BEFORE}${FIRST}${AFTER}`)
  await expect(chip).toBeAttached()

  await input.focus()
  await caretAt(input, `${BEFORE}${FIRST}${AFTER}`.length)
  await input.press("Enter")
  await expect(page.getByText(UNSCRIPTED_REPLY).last()).toBeVisible()
  expect(prompts.at(-1)?.prompt).toEqual([SENT_BLOCK])
  await expect(page.getByTestId("chat").getByText(PASTED.split("\n")[0]).first()).toBeVisible()
  await expect(page.getByTestId("chat").getByText(FIRST)).toHaveCount(0)
})

test("a prompt queued with a chip opens for editing with the chip back", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { runtime, prompts } = await opened(page, `composer-pastes-queue-${info.project.name}`)
  const input = page.getByTestId("prompt")
  await input.fill(HOLD_PROMPT)
  await input.press("Enter")
  await expect(page.getByText(HOLD_STATUS, { exact: true })).toBeVisible()
  await expect(page.getByTestId("send")).toHaveText(NEXT_LABEL)

  await input.fill(`${BEFORE}${AFTER}`)
  await caretAt(input, BEFORE.length)
  await pasteText(input, PASTED)
  await expect(input).toHaveValue(`${BEFORE}${FIRST}${AFTER}`)
  await input.press("Enter")
  await expect(input).toHaveValue("")
  await expect.poll(() => prompts.at(-1)?.prompt).toEqual([SENT_BLOCK])

  const rows = await trayRows(page, info.project.name === "phone")
  await expect(rows).toHaveCount(1)
  await rows.first().getByRole("button", { name: ROW_MENU_LABEL, exact: true }).click()
  await page.getByRole("menuitem", { name: ACTION_LABELS.edit, exact: true }).click()
  await expect(page.getByTestId("queue-editing")).toBeVisible()
  await expect(input).toHaveValue(`${BEFORE}${FIRST}${AFTER}`)
  await expect(page.getByRole("button", { name: CHIP_NAME, exact: true })).toBeAttached()

  await page.getByTestId("queue-edit-save").click()
  await expect(page.getByTestId("queue-editing")).toHaveCount(0)
  await fetch(`${runtime.modelOrigin}/release`, { method: "POST" })
  await expect(page.getByTestId("user-message").filter({ hasText: PASTED.split("\n")[0] })).toBeVisible()
  await expect(page.getByTestId("chat").getByText(FIRST)).toHaveCount(0)
})

test("a wheel over a chip scrolls the field, and a right click on a chip reaches the field", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "a wheel and a right click are a mouse's")
  test.setTimeout(120_000)
  await opened(page, `composer-pastes-pointer-${info.project.name}`)
  const input = page.getByTestId("prompt")
  await input.fill("\n".repeat(FILLER_LINES))
  await caretAt(input, 0)
  await pasteText(input, PASTED)
  await input.evaluate((element) => (element.scrollTop = 0))
  const chip = page.getByRole("button", { name: CHIP_NAME, exact: true })

  await chip.hover()
  await page.mouse.wheel(0, WHEEL_PX)
  await expect.poll(() => input.evaluate((element) => element.scrollTop)).toBeGreaterThan(0)

  await input.evaluate((element) => (element.scrollTop = 0))
  await page.evaluate(() =>
    window.addEventListener("contextmenu", (event) => {
      document.body.dataset.menuTarget = (event.target as Element).getAttribute("data-testid") ?? ""
      event.preventDefault()
    })
  )
  await chip.click({ button: "right" })
  await expect(page.locator("body")).toHaveAttribute("data-menu-target", "prompt")
  await expect(page.getByTestId("paste-editor")).toHaveCount(0)
  await chip.click()
  await expect(page.getByTestId("paste-editor")).toBeVisible()
})
