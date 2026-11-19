import { test, expect, type Locator } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { pasteLabel } from "../client/src/composer/pastes"
import { startSession } from "./actions"
import { UNSCRIPTED_REPLY } from "./model"

const BEFORE = "Summarize "
const AFTER = " for the release notes."
const PASTED = "first pasted line\nsecond pasted line\nthird pasted line"
const EDITED = "first edited line\nsecond edited line"
const FIRST = pasteLabel({ id: 1, text: PASTED })
const SECOND = pasteLabel({ id: 2, text: EDITED })
const EXPANDED = `${BEFORE}${PASTED}${AFTER}`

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

test("a multi-line paste folds into a chip that edits, undoes, survives a reload and sends expanded", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, `composer-pastes-${info.project.name}`)
  await mkdir(project, { recursive: true })
  await promisify(execFile)("git", ["init", "-b", "composer-pastes"], { cwd: project, env: runtime.env })
  const prompts: { prompt: { type: string; text?: string }[] }[] = []
  page.on("websocket", (socket) =>
    socket.on("framesent", ({ payload }) => {
      const frame = JSON.parse(payload.toString())
      if (frame.method === "session/prompt") prompts.push(frame.params)
    })
  )
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, project)
  const input = page.getByTestId("prompt")

  await input.fill(`${BEFORE}${AFTER}`)
  await caretAt(input, BEFORE.length)
  await pasteText(input, PASTED)
  await expect(input).toHaveValue(`${BEFORE}${FIRST}${AFTER}`)

  const chip = page.getByRole("button", { name: "Edit pasted text, 3 lines", exact: true })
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

  await page.keyboard.press("ControlOrMeta+z")
  await expect(input).toHaveValue(`${BEFORE}${FIRST}${AFTER}`)

  await page.reload()
  await expect(input).toHaveValue(`${BEFORE}${FIRST}${AFTER}`)
  await expect(chip).toBeAttached()

  await input.focus()
  await caretAt(input, `${BEFORE}${FIRST}${AFTER}`.length)
  await input.press("Enter")
  await expect(page.getByText(UNSCRIPTED_REPLY).last()).toBeVisible()
  expect(prompts.at(-1)?.prompt).toEqual([{ type: "text", text: EXPANDED }])
  await expect(page.getByTestId("chat").getByText(PASTED.split("\n")[0]).first()).toBeVisible()
  await expect(page.getByTestId("chat").getByText(FIRST)).toHaveCount(0)
})
