import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { pathToFileURL } from "node:url"
import { promisify } from "node:util"
import { hideSidebarSheet, openSettings } from "./settings"
import { LIVE_SERVICE } from "./live"

const exec = promisify(execFile)
const HOST = "github.com"
const REPO = "octo/hello"
const REMOTE = `https://${HOST}/${REPO}.git`
const TOKEN = "fixture-token"
const LAYOUTS_KEY = "caudra-center-layouts"
type Runtime = { binary: string; env: Record<string, string>; project: string }

test.skip(LIVE_SERVICE, "Checkout tests require service fixtures and a local bare remote")

async function fixture(name: string, conflict: boolean) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8")) as Runtime
  const root = join(runtime.project, name)
  const bare = join(runtime.project, `${name}.git`)
  const env = { ...runtime.env, GIT_AUTHOR_NAME: "Ada Lovelace", GIT_AUTHOR_EMAIL: "ada@example.invalid", GIT_COMMITTER_NAME: "Ada Lovelace", GIT_COMMITTER_EMAIL: "ada@example.invalid" }
  const gitAt = async (cwd: string, ...args: string[]) => (await exec("git", args, { cwd, env })).stdout.trim()
  const git = (...args: string[]) => gitAt(root, ...args)
  await mkdir(root, { recursive: true })
  await git("init", "-q", "-b", "main")
  await git("config", "commit.gpgsign", "false")
  await writeFile(join(root, "greeting.txt"), "Hello\n")
  await git("add", "greeting.txt")
  await git("commit", "-qm", "Add greeting")
  await git("switch", "-c", "feature")
  await writeFile(join(root, "greeting.txt"), "Hello, world\n")
  await git("commit", "-qam", "Name the greeting")
  const head = await git("rev-parse", "HEAD")
  await exec("git", ["init", "--bare", "-q", bare], { env })
  await git("push", bare, "main", "feature")
  await gitAt(bare, "update-ref", "refs/pull/7/head", head)
  await gitAt(bare, "update-ref", "refs/pull/11/head", head)
  await git("switch", "main")
  await git("branch", "-D", "feature")
  await git("remote", "add", "origin", REMOTE)
  await git("config", "--local", `url.${pathToFileURL(bare).href}.insteadOf`, REMOTE)
  if (conflict) {
    await git("remote", "add", "other", bare)
    await git("fetch", "other", "feature")
    await git("branch", "--track", "feature", "other/feature")
  }
  return { runtime, root, head, git, gitAt }
}

interface SavedLayout {
  used: number
  layout: { tabs: Record<string, unknown>, activeGroup: string, groups: Record<string, { tabs: string[], active: string, recent: string[] }> }
}

async function openRequest(page: Page, runtime: Runtime, root: string, number: number) {
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow").filter({ visible: true })).toBeVisible()
  if (!await page.getByTestId("cwd").filter({ visible: true }).isVisible()) await page.getByText("Advanced directory", { exact: true }).filter({ visible: true }).click()
  await page.getByTestId("cwd").filter({ visible: true }).fill(root)
  await page.getByTestId("new-session").filter({ visible: true }).click()
  await expect(page.getByTestId("prompt").filter({ visible: true })).toBeVisible()
  await openSettings(page)
  await page.getByTestId("open-integrations").click()
  const settings = page.getByRole("dialog", { name: "Integrations", exact: true })
  const service = settings.locator("section").filter({ has: page.getByRole("heading", { name: "GitHub", exact: true }) })
  await service.getByRole("radio", { name: "Token", exact: true }).check()
  await service.locator('input[type="password"]').fill(TOKEN)
  const connected = page.waitForResponse(response => new URL(response.url()).pathname === "/api/integrations/connections" && response.request().method() === "POST")
  await service.getByRole("button", { name: "Connect", exact: true }).click()
  expect((await connected).status()).toBe(201)
  await settings.getByRole("button", { name: "Close", exact: true }).click()
  await hideSidebarSheet(page)
  await page.evaluate(({ key, host, repo, number }) => {
    const stored = JSON.parse(localStorage.getItem(key)!)
    const { layout } = Object.values<SavedLayout>(stored.sets).sort((a, b) => b.used - a.used)[0]
    const id = `change-request:${encodeURIComponent(host)}/${encodeURIComponent(repo)}/${number}`
    layout.tabs[id] = { kind: "change-request", host, repo, number }
    const group = layout.groups[layout.activeGroup]
    group.tabs.push(id); group.active = id; group.recent.unshift(id)
    localStorage.setItem(key, JSON.stringify(stored))
  }, { key: LAYOUTS_KEY, host: HOST, repo: REPO, number })
  await page.reload()
  await hideSidebarSheet(page)
  await expect(page.getByRole("heading", { name: new RegExp(`^#${number} `) }).filter({ visible: true })).toBeVisible()
}

test.describe("local git checkout", { tag: "@checkout" }, () => {
  for (const scenario of [
    { name: "same repository", number: 7, branch: "feature", conflict: false },
    { name: "fork", number: 11, branch: "pr/11-typo", conflict: false },
    { name: "conflicting upstream", number: 7, branch: "feature", conflict: true },
  ]) {
    test(`checks out ${scenario.name} through a local bare remote`, async ({ page }, info) => {
      test.setTimeout(120_000)
      const { runtime, root, head, git, gitAt } = await fixture(`checkout-${scenario.number}-${scenario.conflict}-${info.project.name}-${info.retry}`, scenario.conflict)
      const errors: string[] = []
      page.on("pageerror", error => errors.push(error.message))
      await openRequest(page, runtime, root, scenario.number)
      await page.getByRole("button", { name: "Check out", exact: true }).filter({ visible: true }).click()
      const fetched = page.waitForResponse(response => new URL(response.url()).pathname.endsWith("/git/fetch") && response.request().method() === "POST")
      const created = page.waitForResponse(response => /\/projects\/[^/]+\/worktrees$/.test(new URL(response.url()).pathname) && response.request().method() === "POST")
      await page.getByRole("menuitem", { name: /^In a new worktree/ }).click()
      const fetchResponse = await fetched
      expect(fetchResponse.status(), await fetchResponse.text()).toBe(200)
      expect(fetchResponse.request().postDataJSON()).toEqual({ remote: "origin", refspec: scenario.number === 7 ? "refs/heads/feature:refs/remotes/origin/feature" : "refs/pull/11/head:refs/heads/pr/11-typo" })
      const response = await created
      if (scenario.conflict) {
        expect(response.status()).toBe(409)
        expect(await response.text()).toMatch(/^Branch feature already exists and tracks other\/feature, not origin\/feature\./)
        await expect(page.getByRole("alert").filter({ visible: true }).last()).toContainText((await response.text()).trim())
        expect(await git("config", "branch.feature.remote")).toBe("other")
      } else {
        expect(response.status(), await response.text()).toBe(201)
        const tree = await response.json() as { root: string }
        expect(await gitAt(tree.root, "branch", "--show-current")).toBe(scenario.branch)
        expect(await gitAt(tree.root, "rev-parse", "HEAD")).toBe(head)
        if (scenario.number === 7) expect(await gitAt(tree.root, "rev-parse", "--abbrev-ref", "@{upstream}")).toBe("origin/feature")
        else expect(await gitAt(tree.root, "for-each-ref", "--format=%(upstream)", "refs/heads/pr/11-typo")).toBe("")
      }
      expect(await git("branch", "--show-current")).toBe("main")
      expect(errors).toEqual([])
    })
  }
})
