import { test, expect, type Page, type Request } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

/** Long enough for any of the old polls, the slowest every 2 s, to ask
 * several times. */
const IDLE_MS = 20_000
const POLLED = /\/api\/info$|\/browser\/[^/]+\/status$|\/git\/status$|\/tree$/
const TREE = /\/worktrees\/[^/]+\/tree$/
const GIT_STATUS = /\/git\/status$/
const exec = promisify(execFile)

/** A git repository with `src` and `docs` tracked and `dist` ignored. */
async function repository(root: string, env: NodeJS.ProcessEnv) {
  const git = (...args: string[]) => exec("git", args, { cwd: root, env })
  await mkdir(join(root, "src"), { recursive: true })
  await mkdir(join(root, "docs"), { recursive: true })
  await mkdir(join(root, "dist"), { recursive: true })
  await writeFile(join(root, "src", "main.ts"), "export const main = 1\n")
  await writeFile(join(root, "docs", "index.md"), "# Docs\n")
  await writeFile(join(root, ".gitignore"), "dist/\n")
  await git("init", "-b", "requests-test")
  await git("config", "user.name", "Requests test")
  await git("config", "user.email", "requests@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-m", "test: initial fixture")
}

/** Signs in and opens a session in `root`, returning its path. */
async function openSession(page: Page, runtime: { binary: string; env: NodeJS.ProcessEnv; project: string }, root: string) {
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!(await page.getByTestId("cwd").isVisible())) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(root)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
  return new URL(page.url()).pathname
}

/** The paths of the requests `page` makes from now on, with their query. */
function record(page: Page) {
  const seen: URL[] = []
  const listener = (request: Request) => seen.push(new URL(request.url()))
  page.on("request", listener)
  return seen
}

test("an idle page asks the server nothing it is told", async ({ page }, info) => {
  test.setTimeout(90_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `requests-idle-${info.project.name}`)
  await repository(root, runtime.env)
  await page.route("**/api/n/self/browser/*/status", (route) =>
    route.fulfill({
      json: {
        executable: null,
        missing: "No Chromium executable found",
        refused: null,
        unsandboxed: null,
        running: false,
        devtools: false,
        tabs: [],
        install: { state: "idle" },
      },
    })
  )
  const session = await openSession(page, runtime, root)
  const phone = info.project.name === "phone"
  const workspace = page.getByRole("navigation", { name: "Workspace", exact: true })

  await page.goto(`${session}?panel=files`)
  await expect(page.getByRole("tree", { name: "Worktree files" })).toBeVisible()
  if (phone) await workspace.getByRole("button", { name: "Chat", exact: true }).click()
  else await page.getByRole("button", { name: "Close right panel", exact: true }).click()
  await expect(page.getByRole("tree", { name: "Worktree files" })).toHaveCount(0)
  await page.getByRole("button", { name: "New tab", exact: true }).click()
  await page.getByTestId("new-browser-tab").click()
  await expect(page.getByRole("heading", { name: "No browser found" })).toBeVisible()
  await page.getByRole("tab", { name: "Chat", exact: true }).click()
  await expect(page.getByRole("region", { name: "Built-in browser" })).toHaveCount(0)

  const seen = record(page)
  await page.waitForTimeout(IDLE_MS)

  expect(seen.filter((url) => POLLED.test(url.pathname)).map((url) => url.pathname)).toEqual([])
})

test("a file written beside the open Files panel reads its folder once, and an ignored one reads nothing", async ({ page }, info) => {
  test.setTimeout(90_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `requests-write-${info.project.name}`)
  await repository(root, runtime.env)
  const session = await openSession(page, runtime, root)
  await page.goto(`${session}?panel=files`)
  const tree = page.getByRole("tree", { name: "Worktree files" })
  await tree.getByRole("treeitem", { name: "src", exact: true }).click()
  await expect(tree.getByRole("treeitem", { name: "main.ts", exact: true })).toBeVisible()
  await tree.getByRole("treeitem", { name: "docs", exact: true }).click()
  await expect(tree.getByRole("treeitem", { name: "index.md", exact: true })).toBeVisible()

  const seen = record(page)
  await writeFile(join(root, "dist", "bundle.js"), "export {}\n")
  await writeFile(join(root, "src", "added.ts"), "export const added = 1\n")
  await expect(page.getByRole("button", { name: "Actions for src/added.ts", exact: true })).toBeVisible()
  await writeFile(join(root, "docs", "added.md"), "# Added\n")
  await expect(page.getByRole("button", { name: "Actions for docs/added.md", exact: true })).toBeVisible()

  const trees = seen.filter((url) => TREE.test(url.pathname)).map((url) => url.searchParams.get("path"))
  expect(trees.filter((path) => path === "src")).toHaveLength(1)
  expect(trees.filter((path) => path?.startsWith("dist"))).toEqual([])
  expect(seen.filter((url) => GIT_STATUS.test(url.pathname))).toEqual([])
})
