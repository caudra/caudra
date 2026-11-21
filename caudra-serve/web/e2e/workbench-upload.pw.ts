import { test, expect, type FileChooser } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { startSession } from "./actions"

const OLD_LOGO = "old logo\n"
const NEW_LOGO = "new logo\n"
const DISK_TIMEOUT = 20_000
const exec = promisify(execFile)

const upload = (name: string, contents: string) => ({ name, mimeType: "text/plain", buffer: Buffer.from(contents) })

test("upload files and folders into the Files tree from its menus and by dropping them", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `workbench-upload-${info.project.name}`)
  await mkdir(join(root, "assets"), { recursive: true })
  await writeFile(join(root, "assets", "logo.txt"), OLD_LOGO)
  await writeFile(join(root, "README.md"), "# Upload fixture\n")
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  const session = new URL(page.url()).pathname
  await page.goto(`${session}?panel=files`)
  const tree = page.getByRole("tree", { name: "Worktree files" })
  const space = page.getByLabel("File tree", { exact: true }).filter({ has: tree })
  const row = (name: string) => tree.getByRole("treeitem", { name, exact: true })
  const disk = (path: string) => expect.poll(() => readFile(join(root, path), "utf8").catch(() => null), { timeout: DISK_TIMEOUT })
  const card = (title: string) => page.getByTestId("upload-card").filter({ hasText: title })
  const choose = async (open: () => Promise<void>, item: string, files: Parameters<FileChooser["setFiles"]>[0]) => {
    const chooser = page.waitForEvent("filechooser")
    await open()
    await page.getByRole("menuitem", { name: item, exact: true }).click()
    await (await chooser).setFiles(files)
  }
  /** Holds the card of a finished upload open, as it closes itself after a moment, then dismisses it. */
  const dismiss = async (title: string) => {
    await card(title).hover()
    await card(title).getByRole("button", { name: "Dismiss", exact: true }).click()
  }
  const emptySpace = async () => {
    const box = (await space.boundingBox())!
    await space.click({ button: "right", position: { x: box.width / 2, y: box.height - 8 } })
  }
  await expect(row("assets")).toBeVisible()

  await choose(() => row("assets").click({ button: "right" }), "Upload files…", [upload("one.txt", "one\n"), upload("two.txt", "two\n")])
  await card("Uploaded 2 files").hover()
  await disk("assets/one.txt").toBe("one\n")
  await disk("assets/two.txt").toBe("two\n")
  await card("Uploaded 2 files").getByRole("button", { name: "Show in Files", exact: true }).click()
  await expect(row("assets")).toHaveAttribute("aria-expanded", "true")
  await expect(row("one.txt")).toBeVisible()

  await choose(() => row("assets").click({ button: "right" }), "Upload files…", [upload("logo.txt", NEW_LOGO), upload("three.txt", "three\n")])
  const conflict = page.getByRole("alertdialog", { name: "A file already exists in assets", exact: true })
  await expect(conflict.getByRole("list", { name: "Files already there" })).toHaveText("assets/logo.txt")
  await conflict.getByRole("button", { name: "Skip existing", exact: true }).click()
  await disk("assets/three.txt").toBe("three\n")
  await expect(card("Uploaded 1 file")).toContainText("1 skipped")
  await dismiss("Uploaded 1 file")
  expect(await readFile(join(root, "assets", "logo.txt"), "utf8")).toBe(OLD_LOGO)

  await choose(() => row("assets").click({ button: "right" }), "Upload files…", [upload("logo.txt", NEW_LOGO)])
  await page.getByRole("alertdialog").getByRole("button", { name: "Replace", exact: true }).click()
  await disk("assets/logo.txt").toBe(NEW_LOGO)
  await dismiss("Uploaded 1 file")

  await choose(emptySpace, "Upload files…", [upload("root.txt", "root\n")])
  await disk("root.txt").toBe("root\n")
  await expect(row("root.txt")).toBeVisible()
  await dismiss("Uploaded 1 file")

  const picked = join(runtime.project, `picked-${info.project.name}`)
  await mkdir(join(picked, "deep"), { recursive: true })
  await writeFile(join(picked, "deep", "nested.txt"), "nested\n")
  await choose(emptySpace, "Upload folder…", picked)
  await disk(`picked-${info.project.name}/deep/nested.txt`).toBe("nested\n")
  await dismiss("Uploaded 1 file")

  await row("assets").evaluate(target => {
    const transfer = new DataTransfer()
    transfer.items.add(new File(["dropped\n"], "dropped.txt", { type: "text/plain" }))
    for (const type of ["dragenter", "dragover", "drop"]) target.dispatchEvent(new DragEvent(type, { bubbles: true, cancelable: true, dataTransfer: transfer }))
  })
  await disk("assets/dropped.txt").toBe("dropped\n")

  expect(errors).toEqual([])
})
