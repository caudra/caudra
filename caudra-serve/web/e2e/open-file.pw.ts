import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { startSession } from "./actions"

const DRAG_STEPS = 8
const EDGE_INSET = 12
const LINES = ["export const one = 1", "export const two = 2", "export const three = 3", ""].join("\n")
const THIRD_LINE = "export const three = 3"
const FIRST_CELL = { x: 4, y: 4 }
const PRINTED_PATH = "a.ts:3"
const exec = promisify(execFile)

interface Runtime {
  binary: string
  env: NodeJS.ProcessEnv
  project: string
}

async function runtime(): Promise<Runtime> {
  return JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
}

async function signIn(page: Page, cwd: string) {
  const { binary, env, project } = await runtime()
  const { stdout } = await exec(binary, ["serve"], { env, cwd: project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, cwd)
}

async function repository(name: string, files: string[]): Promise<string> {
  const { env, project } = await runtime()
  const root = join(project, name)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env })
  await mkdir(root, { recursive: true })
  for (const file of files) await writeFile(join(root, file), LINES)
  await git("init", "-b", "main")
  await git("config", "user.name", "Open test")
  await git("config", "user.email", "open@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-m", "test: fixture")
  return root
}

async function openTerminal(page: Page) {
  await page.getByRole("button", { name: "New tab", exact: true }).click()
  await page.getByTestId("new-terminal").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
}

/** Runs `command` in the focused terminal. */
async function run(page: Page, command: string) {
  await page.keyboard.type(command)
  await page.keyboard.press("Enter")
}

async function dragToRightEdge(page: Page, tab: Locator, pane: Locator) {
  const box = (await pane.boundingBox())!
  await tab.hover()
  await page.mouse.down()
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2, { steps: DRAG_STEPS })
  await expect(page.getByTestId("pane-drop-target")).toBeVisible()
  await page.mouse.move(box.x + box.width - EDGE_INSET, box.y + box.height / 2, { steps: DRAG_STEPS })
  await page.mouse.up()
}

function fileTab(scope: Page | Locator, path: string): Locator {
  return scope.locator(`[data-testid="file-tab"][data-path="${path}"]`)
}

function activeLine(page: Page, path: string): Locator {
  return page.getByRole("textbox", { name: `Editor for ${path}`, exact: true }).locator(".cm-activeLine")
}

test("caudra open and a ctrl-clicked path open the file beside the terminal at its line", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "dragging tabs and ctrl-clicking need a fine pointer")
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const { binary } = await runtime()
  const root = await repository(`open-file-${info.project.name}`, ["a.ts"])
  const loose = join(process.env.E2E_ARTIFACTS!, `open-file-loose-${info.project.name}`)
  await mkdir(loose, { recursive: true })
  await writeFile(join(loose, "b.ts"), LINES)
  await signIn(page, root)
  await openTerminal(page)
  const panes = page.getByTestId("center-pane")
  const terminalTab = page.getByTestId("terminal-tab")
  await dragToRightEdge(page, terminalTab, panes)
  await expect(panes).toHaveCount(2)
  const first = page.getByRole("region", { name: "Pane 1", exact: true })
  await page.locator(".xterm-helper-textarea").focus()

  await run(page, `'${binary}' open a.ts:3`)
  await expect(fileTab(first, "a.ts")).toHaveAttribute("aria-selected", "true")
  await expect(fileTab(first, "a.ts")).not.toHaveAttribute("data-preview")
  await expect(activeLine(page, "a.ts")).toHaveText(THIRD_LINE)
  await expect(page.getByTestId("loose-banner")).toHaveCount(0)

  await page.locator(".xterm-helper-textarea").focus()
  await run(page, `'${binary}' open '${join(loose, "b.ts")}'`)
  await expect(fileTab(first, "b.ts")).toHaveAttribute("aria-selected", "true")
  await expect(page.getByTestId("loose-banner")).toBeVisible()
  await first.getByRole("button", { name: "Close b.ts", exact: true }).click()
  await first.getByRole("button", { name: "Close a.ts", exact: true }).click()
  await expect(fileTab(page, "a.ts")).toHaveCount(0)

  await page.locator(".xterm-helper-textarea").focus()
  await run(page, `clear; printf '${PRINTED_PATH}\\n'`)
  await expect(page.locator(".xterm-rows > div").first()).toHaveText(PRINTED_PATH)
  const screen = (await page.getByTestId("terminal-screen").locator(".xterm-screen").boundingBox())!
  await page.keyboard.down("Control")
  await page.mouse.move(screen.x + FIRST_CELL.x, screen.y + FIRST_CELL.y)
  await page.mouse.click(screen.x + FIRST_CELL.x, screen.y + FIRST_CELL.y)
  await page.keyboard.up("Control")
  await expect(fileTab(first, "a.ts")).toHaveAttribute("aria-selected", "true")
  await expect(activeLine(page, "a.ts")).toHaveText(THIRD_LINE)

  await first.getByRole("button", { name: "Close a.ts", exact: true }).click()
  await page.getByTestId("close-terminal").click()
  await expect(terminalTab).toHaveCount(0)
  await expect(panes).toHaveCount(1)
  expect(errors).toEqual([])
})

/** The root of the scratch folder of the project at `root`, as the workbench lists Caudra's folders. */
async function scratchRoot(page: Page, root: string): Promise<string> {
  return page.evaluate(async (root) => {
    const headers = { Authorization: `Bearer ${localStorage.getItem("caudra-device-token")}` }
    const get = async (path: string) => (await fetch(path, { headers })).json()
    const projects: { worktrees: { id: string; root: string }[] | null }[] = await get("/api/n/self/projects")
    const tree = projects.flatMap((project) => project.worktrees ?? []).find((tree) => tree.root === root)!
    const { mounts }: { mounts: { kind: string; root: string }[] } = await get(`/api/n/self/worktrees/${encodeURIComponent(tree.id)}/caudra`)
    return mounts.find((mount) => mount.kind === "scratch")!.root
  }, root)
}

test("a link to an absolute path opens it from the project or Caudra's scratch folder, and says why not elsewhere", async ({ page }, info) => {
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const root = await repository(`open-file-absolute-${info.project.name}`, ["a.ts"])
  await signIn(page, root)
  const session = new URL(page.url()).pathname
  const scratch = await scratchRoot(page, root)
  const draft = "apps/todo-5f6b42056837/ui/index.tsx"
  await mkdir(join(scratch, "apps/todo-5f6b42056837/ui"), { recursive: true })
  await writeFile(join(scratch, draft), LINES)

  await page.goto(`${session}?file=${encodeURIComponent(`${join(scratch, draft)}:3`)}`)
  await expect(fileTab(page, draft)).toHaveAttribute("aria-selected", "true")
  await expect(activeLine(page, draft)).toHaveText(THIRD_LINE)

  await page.goto(`${session}?file=${encodeURIComponent(join(root, "a.ts"))}`)
  await expect(fileTab(page, "a.ts")).toHaveAttribute("aria-selected", "true")

  const outside = join(process.env.E2E_ARTIFACTS!, "outside.ts")
  await page.goto(`${session}?file=${encodeURIComponent(outside)}`)
  await expect(page.getByText(`${outside} is outside the session's project and Caudra's folders`)).toBeVisible()
  expect(errors).toEqual([])
})

test("an open goes only to the page that typed into the terminal last", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers which page an open reaches")
  const { binary } = await runtime()
  const root = await repository(`open-file-pages-${info.project.name}`, ["a.ts", "b.ts"])
  await signIn(page, root)
  await openTerminal(page)
  const other = await context.newPage()
  await other.goto(page.url())
  await other.getByTestId("terminal-tab").click()
  await expect(other.getByTestId("terminal-screen")).toBeVisible()

  await page.getByTestId("terminal-tab").click()
  await page.locator(".xterm-helper-textarea").focus()
  await run(page, `'${binary}' open a.ts`)
  await expect(fileTab(page, "a.ts")).toBeVisible()
  await other.locator(".xterm-helper-textarea").focus()
  await run(other, `'${binary}' open b.ts`)
  await expect(fileTab(other, "b.ts")).toBeVisible()
  await expect(fileTab(page, "b.ts")).toHaveCount(0)
  await expect(fileTab(other, "a.ts")).toHaveCount(0)

  await other.close()
  await page.getByRole("button", { name: "Close a.ts", exact: true }).click()
  await page.getByTestId("terminal-tab").click()
  await page.getByTestId("close-terminal").click()
  await expect(page.getByTestId("terminal-tab")).toHaveCount(0)
})
