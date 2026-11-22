import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { startSession } from "./actions"
import { openNewTab } from "./tabs"

const DISK_TIMEOUT = 20_000
const NOTES = "notes from the desktop\n"
const TYPED = "typed by the drop\n"
const exec = promisify(execFile)

type Dropped = { name: string; type: string; text?: string }

/** Drags `files` from the desktop over `target`, checks the page marks where they would land, and drops them. */
async function drop(page: Page, target: Locator, files: Dropped[]) {
  const transfer = await page.evaluateHandle(async (files) => {
    const transfer = new DataTransfer()
    for (const { name, type, text } of files) {
      if (text !== undefined) {
        transfer.items.add(new File([text], name, { type }))
        continue
      }
      const canvas = document.createElement("canvas")
      canvas.width = canvas.height = 4
      const blob = await new Promise<Blob>((resolve) => canvas.toBlob((blob) => resolve(blob!), type))
      transfer.items.add(new File([blob], name, { type }))
    }
    return transfer
  }, files)
  await target.dispatchEvent("dragenter", { dataTransfer: transfer })
  await expect(page.getByTestId("drop-overlay")).toBeVisible()
  await target.dispatchEvent("dragover", { dataTransfer: transfer })
  await target.dispatchEvent("drop", { dataTransfer: transfer })
  await expect(page.getByTestId("drop-overlay")).toHaveCount(0)
}

test("files dropped on the chat attach or upload to an ignored folder, and on a terminal upload beside it and type their paths", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers drops from the desktop")
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, "drop-uploads")
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await mkdir(root, { recursive: true })
  await writeFile(join(root, "README.md"), "# Drop fixture\n")
  await git("init", "-q", "-b", "main")
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  const card = (title: string) => page.getByTestId("upload-card").filter({ hasText: title })
  const disk = (path: string) => expect.poll(() => readFile(join(root, path), "utf8").catch(() => null), { timeout: DISK_TIMEOUT })

  await drop(page, page.getByTestId("chat").filter({ visible: true }), [{ name: "shot.png", type: "image/png" }, { name: "notes.txt", type: "text/plain", text: NOTES }])
  await expect(card("Uploaded 1 file")).toBeVisible()
  await disk(".caudra/uploads/notes.txt").toBe(NOTES)
  await disk(".caudra/uploads/.gitignore").toBe("*\n")
  const composer = page.getByTestId("composer").filter({ visible: true })
  await expect(composer.getByRole("button", { name: "Remove shot.png", exact: true })).toBeVisible()
  await expect(composer.getByRole("button", { name: "Remove .caudra/uploads/notes.txt", exact: true })).toBeVisible()
  expect((await git("status", "--porcelain")).stdout).not.toContain(".caudra")

  await openNewTab(page, "new-terminal")
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  await page.keyboard.type("cat ")
  await drop(page, page.getByTestId("terminal-screen").filter({ visible: true }), [{ name: "my notes.txt", type: "text/plain", text: TYPED }])
  await disk("my notes.txt").toBe(TYPED)
  await expect(page.locator(".xterm-rows")).toContainText(`'${root}/my notes.txt'`)
  await page.keyboard.press("Enter")
  await expect(page.locator(".xterm-rows")).toContainText(TYPED.trim())
  expect(errors).toEqual([])
})
