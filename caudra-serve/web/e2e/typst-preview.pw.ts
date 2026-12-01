import { test, expect } from "@playwright/test"
import { execFile } from "node:child_process"
import { access, mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { startSession } from "./actions"

const FILE = "report.typ"
const PDF = "report.pdf"
const COMPILES = "= Report\n\nThe first version.\n"
const BROKEN = "#nowhere-defined"
const UNKNOWN_VARIABLE = "unknown variable"
const KEPT_PDF = "Showing the last version that compiled."
const COMPILE_TIMEOUT = 60_000
const exec = promisify(execFile)

test("a .typ file previews its PDF, marks errors after a save, and keeps the last PDF that compiled", async ({ page }, info) => {
  test.setTimeout(180_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `typst-preview-${info.project.name}`)
  await mkdir(root, { recursive: true })
  await exec("git", ["init", "-q", "-b", "main"], { cwd: root, env: runtime.env })
  await writeFile(join(root, FILE), COMPILES)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  await page.goto(`${new URL(page.url()).pathname}?file=${FILE}`)

  const editor = page.getByRole("textbox", { name: `Editor for ${FILE}`, exact: true })
  const preview = page.getByRole("region", { name: "Typst preview", exact: true })
  const firstPage = preview.locator('canvas[aria-label="Page 1"]')
  await expect(editor).toContainText("The first version.")
  await expect(firstPage).toHaveAttribute("data-ready", "true", { timeout: COMPILE_TIMEOUT })

  await editor.press("ControlOrMeta+End")
  await page.keyboard.type(BROKEN)
  await editor.press("ControlOrMeta+s")
  await expect.poll(() => readFile(join(root, FILE), "utf8")).toContain(BROKEN)

  await expect(editor.locator(".cm-lintRange-error")).toHaveCount(1, { timeout: COMPILE_TIMEOUT })
  await expect(preview.getByRole("list", { name: "Typst problems", exact: true })).toContainText(UNKNOWN_VARIABLE)
  await expect(preview.getByRole("status")).toHaveText(KEPT_PDF)
  await expect(firstPage).toHaveAttribute("data-ready", "true")
  await expect(access(join(root, PDF))).rejects.toThrow()
  expect(errors).toEqual([])
})
