import { expect, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { dirname, join } from "node:path"
import { promisify } from "node:util"

import { startSession } from "./actions"

/** A 1×1 PNG. */
export const DOT_PNG = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==", "base64")
const exec = promisify(execFile)

export type Files = Record<string, string | Buffer>

async function writeFiles(root: string, files: Files) {
  for (const [path, contents] of Object.entries(files)) {
    await mkdir(dirname(join(root, path)), { recursive: true })
    await writeFile(join(root, path), contents)
  }
}

/** Signs in and starts a session on a new repository named for `name` and the test's project,
 * which holds `committed` in its first commit and then `files`, and answers its root and the
 * session's path. */
export async function openWorktree(page: Page, info: TestInfo, name: string, files: Files, committed: Files = {}) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `${name}-${info.project.name}`)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await mkdir(root, { recursive: true })
  await git("init", "-q", "-b", "main")
  await git("config", "user.name", "Page preview test")
  await git("config", "user.email", "page-preview@example.invalid")
  await git("config", "commit.gpgsign", "false")
  if (Object.keys(committed).length > 0) {
    await writeFiles(root, committed)
    await git("add", "-A")
    await git("commit", "-q", "-m", "test: page preview fixture")
  }
  await writeFiles(root, files)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  return { root, session: new URL(page.url()).pathname }
}

/** The width an image in `scope` loaded at, 0 until it loads or when it was blocked. */
export function loadedWidth(image: Locator): Promise<number> {
  return image.evaluate((element: HTMLImageElement) => (element.complete ? element.naturalWidth : 0))
}

/** Waits for the image to load. */
export async function expectLoaded(image: Locator) {
  await expect.poll(() => loadedWidth(image)).toBeGreaterThan(0)
}
