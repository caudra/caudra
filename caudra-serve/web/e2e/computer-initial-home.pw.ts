import { test, expect, type Page, type Route, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { promisify } from "node:util"

import { EXCLUDED_IMPORT, EXCLUDED_INITIAL, SEALED_READ } from "../client/src/computers/initial-home"

const COMPUTERS_PAGE = "/hub/computers"
const DEVICE_TOKEN = "caudra-device-token"
const TEMPLATES = "/api/n/self/computers/_templates"
const COMPUTERS = "/api/n/self/computers"
const INITIAL_HOME = "/api/n/self/computers/_initial_home"
const RELEASE_BUILD = /[\\/]release[\\/]/
const NEW_FILE = "bin/hello.sh"
const NEW_FILE_TEXT = "echo hello\n"
const UPLOAD = "starter.txt"
const MOVED = `bin/${UPLOAD}`
const TOUCH_TARGET = 44

interface Runtime {
  binary: string
  env: Record<string, string>
  project: string
}

interface Entry {
  path: string
  kind: "file" | "directory" | "excluded"
  size: number
  executable: boolean
  token: string
  warning?: string
}

interface Template {
  id: string
  name: string
  revision: number
  systems: { id: number }[]
}

interface Listed {
  name: string
  id: string
  lifecycle?: { template: string | null; system: number | null; boot: number } | null
}

type Body = { action: string; area?: string; path?: string; token?: string; to?: string; content?: string; expected?: string | null; executable?: boolean; paths?: string[]; changes?: { path: string }[] }

const runtimeOf = async (): Promise<Runtime> => JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))

async function signIn(page: Page, runtime: Runtime) {
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await page.waitForFunction((key) => localStorage.getItem(key) !== null, DEVICE_TOKEN)
}

async function shot(page: Page, state: string, testInfo: TestInfo) {
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS ?? tmpdir(), `${testInfo.project.name}-initial-home-${state}.png`), animations: "disabled" })
}

async function installKernel(page: Page) {
  const runtimeCard = page.getByTestId("computers-runtime")
  await expect(runtimeCard.or(page.locator('[data-testid="computer-new"]:enabled'))).toBeVisible()
  if (await runtimeCard.isVisible()) {
    await page.getByTestId("computers-download-kernel").click()
    await expect(runtimeCard).toBeHidden()
  }
}

async function removeTemplate(page: Page, name: string) {
  await page.evaluate(async ([key, templates, computers, name]) => {
    const headers = { Authorization: `Bearer ${localStorage.getItem(key)}`, "Content-Type": "application/json" }
    const read = async <T,>(path: string) => (await (await fetch(path, { headers })).json()) as T
    const template = (await read<{ templates: Template[] }>(templates)).templates.find((candidate) => candidate.name === name)
    if (!template) return
    const listed = await read<Listed[]>(computers)
    const remove = (computer: Listed) => fetch(`${computers}/${computer.name}?stop=true${computer.lifecycle ? `&id=${computer.id}&boot=${computer.lifecycle.boot}` : ""}`, { method: "DELETE", headers })
    for (const computer of listed.filter((candidate) => candidate.id !== template.id && candidate.lifecycle?.template === template.id)) await remove(computer)
    let { revision } = template
    for (const system of template.systems.toSorted((left, right) => right.id - left.id)) {
      const answer = await fetch(templates, { method: "POST", headers, body: JSON.stringify({ protocol: 1, action: "retire", template: template.id, revision, system: system.id }) })
      if (answer.ok) revision = (await answer.json() as { revision: number }).revision
    }
    const draft = listed.find((candidate) => candidate.id === template.id)
    if (draft) await remove(draft)
  }, [DEVICE_TOKEN, TEMPLATES, COMPUTERS, name] as const)
}

async function catalogInitialHome(page: Page): Promise<unknown> {
  return page.evaluate(async ([key, templates]) => {
    const answer = await fetch(templates, { headers: { Authorization: `Bearer ${localStorage.getItem(key)}` } })
    return ((await answer.json()) as { initial_home?: unknown }).initial_home
  }, [DEVICE_TOKEN, TEMPLATES] as const)
}

function mutations(sent: Body[]) {
  let initial: Entry[] = []
  let draft: Entry[] = []
  const written = new Map<string, string>()
  let tick = 0
  const token = () => `mock-${++tick}`
  return async (route: Route) => {
    const body = route.request().postDataJSON() as Body
    sent.push(body)
    if (body.action === "list") {
      const response = await route.fetch()
      const json = (await response.json()) as { entries: Entry[] }
      if (body.area === "draft") draft = json.entries
      else initial = json.entries
      return route.fulfill({ response, json })
    }
    if (body.action === "read") {
      const content = written.get(`${body.path}:${body.token}`)
      return content === undefined ? route.fallback() : route.fulfill({ json: { content } })
    }
    if (body.action === "write") {
      const entry: Entry = { path: body.path!, kind: "file", size: atob(body.content!).length, executable: body.executable!, token: token() }
      written.set(`${entry.path}:${entry.token}`, body.content!)
      initial = [...initial.filter((other) => other.path !== entry.path), entry]
    }
    if (body.action === "mkdir") initial = [...initial, { path: body.path!, kind: "directory", size: 0, executable: false, token: token() }]
    if (body.action === "rename") initial = initial.map((entry) => entry.path === body.path && entry.token === body.token ? { ...entry, path: body.to!, token: token() } : entry)
    if (body.action === "remove") initial = initial.filter((entry) => entry.path !== body.path && !entry.path.startsWith(`${body.path}/`))
    if (body.action === "review") {
      const changes = draft.filter((entry) => body.paths!.includes(entry.path) && entry.kind === "file").map((entry) => ({ path: entry.path, kind: "file", size: entry.size, source: entry.token, destination: null }))
      return route.fulfill({ json: { changes, exclusions: draft.filter((entry) => entry.kind === "excluded") } })
    }
    if (body.action === "import") initial = [...initial, ...body.changes!.map((change) => ({ path: change.path, kind: "file" as const, size: 1, executable: false, token: token() }))]
    return route.fulfill({ json: { entries: initial } })
  }
}

async function expectTouchTarget(page: Page, testId: string) {
  const box = await page.getByTestId(testId).first().boundingBox()
  expect(box!.height).toBeGreaterThanOrEqual(TOUCH_TARGET)
}

test("a person edits a draft's Initial home, imports from its home folder and inspects the sealed copy", async ({ page }, testInfo) => {
  const runtime = await runtimeOf()
  test.skip(RELEASE_BUILD.test(runtime.binary), "a release build runs no in-memory computers")
  const phone = testInfo.project.name !== "desktop"
  const name = `e2e-home-${testInfo.project.name}`
  const sent: Body[] = []
  await signIn(page, runtime)
  try {
    await page.goto(COMPUTERS_PAGE)
    await installKernel(page)
    expect(await catalogInitialHome(page)).toBe(1)
    await page.getByTestId("computers-tab-templates").click()
    await page.getByTestId("template-new").click()
    const dialog = page.getByTestId("template-new-dialog")
    await dialog.getByTestId("template-new-name").fill(name)
    await expect(dialog.getByTestId("template-new-base")).toBeVisible()
    await dialog.getByTestId("template-new-submit").click()
    await expect(page).toHaveURL(/\/templates\//)
    await expect(page.getByTestId("template-draft").getByTestId("computer-state")).toHaveAttribute("data-state", "running")

    await page.route(INITIAL_HOME, mutations(sent))
    await page.getByTestId("template-initial-home").click()
    const sheet = page.getByTestId("initial-home-sheet")
    const entries = sheet.getByTestId("initial-home-entry")
    await expect(entries.and(page.locator('[data-path="README.txt"]'))).toBeVisible()
    await expect(entries.and(page.locator('[data-path=".bashrc"]'))).toBeVisible()
    if (phone) await expectTouchTarget(page, "initial-home-new-file")
    await shot(page, "files", testInfo)

    await sheet.locator('[data-testid="initial-home-entry"][data-path="README.txt"] button').first().click()
    await expect(sheet.getByTestId("initial-home-editor")).toBeVisible()
    await shot(page, "file", testInfo)
    if (phone) await sheet.getByTestId("initial-home-back").click()

    await sheet.getByTestId("initial-home-new-folder").click()
    await page.getByTestId("initial-home-path").fill("bin")
    await page.getByTestId("initial-home-path-submit").click()
    await expect(sheet.getByTestId("initial-home-breadcrumbs")).toContainText("bin")
    await sheet.getByTestId("initial-home-new-file").click()
    await page.getByTestId("initial-home-path").fill(NEW_FILE)
    await page.getByTestId("initial-home-path-submit").click()
    await expect(sheet.getByTestId("initial-home-file")).toHaveAttribute("data-path", NEW_FILE)
    await sheet.locator(".cm-content").click()
    await page.keyboard.insertText(NEW_FILE_TEXT)
    await sheet.getByTestId("initial-home-executable").click()
    await sheet.getByTestId("initial-home-save").click()
    await expect(sheet.getByTestId("initial-home-save")).toBeDisabled()
    expect(sent.filter((body) => body.action === "write").map(({ path, expected, executable, content }) => ({ path, expected, executable, content }))).toEqual([
      { path: NEW_FILE, expected: null, executable: false, content: "" },
      { path: NEW_FILE, expected: "mock-2", executable: true, content: Buffer.from(NEW_FILE_TEXT).toString("base64") },
    ])
    if (phone) await sheet.getByTestId("initial-home-back").click()
    await sheet.getByTestId("initial-home-breadcrumbs").getByRole("button").first().click()

    await sheet.getByTestId("initial-home-upload-input").setInputFiles({ name: UPLOAD, mimeType: "text/plain", buffer: Buffer.from(NEW_FILE_TEXT) })
    const uploaded = sheet.locator(`[data-testid="initial-home-entry"][data-path="${UPLOAD}"]`)
    await uploaded.getByTestId("initial-home-entry-menu").click()
    const downloaded = page.waitForEvent("download")
    await page.getByTestId("initial-home-entry-download").click()
    const file = await downloaded
    expect(file.suggestedFilename()).toBe(UPLOAD)
    expect(await readFile(await file.path(), "utf8")).toBe(NEW_FILE_TEXT)
    await expect(page.getByTestId("initial-home-entry-download")).toHaveCount(0)
    await uploaded.getByTestId("initial-home-entry-menu").click()
    await page.getByTestId("initial-home-entry-rename").click()
    await page.getByTestId("initial-home-path").fill(MOVED)
    await page.getByTestId("initial-home-path-submit").click()
    await expect(uploaded).toBeHidden()
    expect(sent.find((body) => body.action === "rename")?.to).toBe(MOVED)

    const readme = sheet.locator('[data-testid="initial-home-entry"][data-path="README.txt"]')
    await readme.getByTestId("initial-home-entry-menu").click()
    await page.getByTestId("initial-home-entry-delete").click()
    await page.getByTestId("initial-home-delete-confirm").click()
    await expect(readme).toBeHidden()

    await sheet.getByTestId("initial-home-import").click()
    const ssh = sheet.locator('[data-testid="initial-home-draft-entry"][data-path=".ssh"]')
    await expect(ssh).toContainText(EXCLUDED_IMPORT)
    await expect(ssh.getByTestId("initial-home-draft-pick")).toBeDisabled()
    expect(sent.some((body) => body.action === "read" && body.area === "draft")).toBe(false)
    await sheet.locator('[data-testid="initial-home-draft-entry"][data-path="notes.txt"]').getByTestId("initial-home-draft-pick").click()
    await sheet.getByTestId("initial-home-review-submit").click()
    await expect(sheet.getByTestId("initial-home-exclusion")).toHaveAttribute("data-path", ".ssh")
    const notes = sheet.locator('[data-testid="initial-home-change"][data-path="notes.txt"]')
    await notes.getByTestId("initial-home-compare").click()
    await expect(notes.getByTestId("initial-home-diff").getByText("Notes", { exact: true }).first()).toBeVisible()
    await shot(page, "review", testInfo)
    await sheet.getByTestId("initial-home-import-submit").click()
    await expect(sheet.locator('[data-testid="initial-home-entry"][data-path="notes.txt"]')).toBeVisible()
    expect(sent.find((body) => body.action === "import")!.changes!.map((change) => change.path)).toEqual(["notes.txt"])
    await page.keyboard.press("Escape")
    await expect(sheet).toBeHidden()
    await page.unroute(INITIAL_HOME)

    await page.getByTestId("template-seal").click()
    await page.getByTestId("template-seal-confirm").click()
    const candidate = page.getByTestId("template-candidate").first()
    await expect(candidate).toBeVisible()
    await expect(page.getByTestId("template-initial-home")).toBeDisabled()
    await candidate.getByTestId("template-system-menu").click()
    await page.getByTestId("template-initial-home-view").click()
    await expect(sheet).toHaveAttribute("data-editable", "false")
    await expect(sheet).toContainText(SEALED_READ)
    await expect(sheet.getByTestId("initial-home-new-file")).toHaveCount(0)
    await expect(sheet.getByTestId("initial-home-entries")).toBeVisible()
    await shot(page, "sealed", testInfo)
    const excluded = sheet.locator('[data-testid="initial-home-entry"][data-kind="excluded"]')
    if (await excluded.count() > 0) await expect(excluded.first()).toContainText(EXCLUDED_INITIAL)
  } finally {
    await removeTemplate(page, name)
  }
})
