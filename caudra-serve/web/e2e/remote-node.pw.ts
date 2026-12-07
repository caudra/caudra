import { expect, test, type Page } from "@playwright/test"
import { execFile, spawn, type ChildProcess } from "node:child_process"
import { once } from "node:events"
import { appendFile, mkdir, readFile, realpath, writeFile } from "node:fs/promises"
import { basename, join } from "node:path"
import { promisify } from "node:util"

import { LIMITS_SAVED } from "../client/src/limits/form"
import { NODE_NOTE, NODE_NOTE_TEXT, NODE_PROMPT, NODE_REPLY } from "./model"
import { checkMachineChip } from "./menus"
import { openSettings } from "./settings"
import { expectTabCount, openNewTab } from "./tabs"

const exec = promisify(execFile)
const LINK_COMMAND = /^caudra link '([^']+)'$/
const LINKED = /^Linked to hub /m
const TOLD_REVOKED = /revoked this machine, so caudra node no longer dials it$/m
const TOLD_REMOVED = /removed this machine, so caudra node no longer dials it\./m
const NODE_CONFIG = `version = 7\n[experimental]\nserve = true\n[provider]\ndefault_model = "scripted/scripted"\nallowed_models = ["scripted/*"]\n[models]\nrefresh = false\n[telemetry]\nenabled = false\n[link]\nauto_local = false\n`
const FIXTURE = "node-fixture.txt"
const FIXTURE_TEXT = "Hello from the linked node.\n"
const PWD_FILE = "pwd.txt"
const NODE_LOG = "node.log"
const ONLINE = "Online"
const REVOKED = "Revoked"
const DRAFT = "A draft for the revoked node"
const OUTSIDE_ROOTS = "is outside the directories this machine lets a hub reach"
const DEVICE_TOKEN = "caudra-device-token"
const MEMORY = "memory"
const LINK_TIMEOUT = 30_000
const REPLY_TIMEOUT = 40_000
const STOP_TIMEOUT = 5_000

interface NodeMachine {
  dir: string
  root: string
  env: NodeJS.ProcessEnv
}

/** A second Caudra with its own owner-only state, config and root, a git
 * checkout with one committed file. */
async function nodeMachine(runtime: { env: NodeJS.ProcessEnv }, name: string): Promise<NodeMachine> {
  const dir = join(process.env.E2E_ARTIFACTS!, `node-${name}`)
  const env: NodeJS.ProcessEnv = {
    ...runtime.env,
    HOME: join(dir, "home"),
    TMPDIR: dir,
    XDG_CONFIG_HOME: join(dir, "c"),
    XDG_STATE_HOME: join(dir, "s"),
    XDG_DATA_HOME: join(dir, "d"),
    XDG_CACHE_HOME: join(dir, "k"),
  }
  const config = join(env.XDG_CONFIG_HOME!, env.CAUDRA_NAMESPACE!)
  const root = join(dir, "root")
  for (const path of [env.HOME!, env.XDG_STATE_HOME!, env.XDG_DATA_HOME!, env.XDG_CACHE_HOME!, config, root]) {
    await mkdir(path, { recursive: true, mode: 0o700 })
  }
  const providers = join(runtime.env.XDG_CONFIG_HOME!, runtime.env.CAUDRA_NAMESPACE!, "providers.toml")
  await writeFile(join(config, "providers.toml"), await readFile(providers))
  await writeFile(join(config, "caudra.toml"), NODE_CONFIG)
  await writeFile(join(root, FIXTURE), FIXTURE_TEXT)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env })
  await git("init", "-b", "node-test")
  await git("add", ".")
  await git("-c", "user.name=Node test", "-c", "user.email=node@example.invalid", "-c", "commit.gpgsign=false", "commit", "-m", "test: node fixture")
  return { dir, root: await realpath(root), env }
}

/** Resolves once `process` prints a line matching `line` on stdout. */
function printed(process: ChildProcess, line: RegExp): Promise<void> {
  return new Promise((resolve, reject) => {
    let output = ""
    const timeout = setTimeout(() => reject(new Error(`caudra node printed no ${line} within ${LINK_TIMEOUT} ms: ${output}`)), LINK_TIMEOUT)
    process.stdout!.on("data", (chunk) => {
      output += chunk.toString()
      if (line.test(output)) { clearTimeout(timeout); resolve() }
    })
    process.once("exit", (code) => { clearTimeout(timeout); reject(new Error(`caudra node exited (${code}): ${output}`)) })
  })
}

async function stop(process: ChildProcess | undefined) {
  if (!process?.pid || process.exitCode !== null || process.signalCode !== null) return
  const exited = once(process, "exit")
  process.kill("SIGTERM")
  const force = setTimeout(() => process.kill("SIGKILL"), STOP_TIMEOUT)
  await exited
  clearTimeout(force)
}

/** The invitation in the command the Pair dialog shows, once closed again. */
async function invitation(page: Page): Promise<string> {
  await page.getByTestId("fleet").getByTestId("pair-node").click()
  const pair = page.getByRole("dialog", { name: "Pair a node", exact: true })
  const command = await pair.getByTestId("link-command").locator("code").first().textContent()
  const url = command?.match(LINK_COMMAND)?.[1]
  expect(url, `the Pair dialog shows a caudra link command, not ${command}`).toBeDefined()
  await page.keyboard.press("Escape")
  await expect(pair).not.toBeVisible()
  return url!
}

/** Pairs `machine` with the hub through `url` as `caudra link` does, then
 * starts `caudra node` there and waits until it linked. */
async function linkNode(runtime: { binary: string }, machine: NodeMachine, url: string, label: string): Promise<ChildProcess> {
  await exec(runtime.binary, ["link", url, "--pair-only"], { env: machine.env, cwd: machine.root })
  const node = spawn(runtime.binary, ["node", "--root", machine.root, "--name", label], { env: machine.env, cwd: machine.root, stdio: ["ignore", "pipe", "pipe"] })
  node.stderr!.on("data", (chunk) => { void appendFile(join(machine.dir, NODE_LOG), chunk) })
  await printed(node, LINKED)
  return node
}

async function signIn(page: Page, runtime: { binary: string; env: NodeJS.ProcessEnv; project: string }) {
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

test("pair a node, work on it from the browser, and revoke it", async ({ page }, info) => {
  test.setTimeout(240_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const phone = info.project.name.startsWith("phone")
  const machine = await nodeMachine(runtime, info.project.name)
  const label = `Build box ${info.project.name} in the third rack of the east data hall`
  const hubName = `Studio ${info.project.name}`
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("console", (message) => { if (message.type() === "error" && message.text().includes("Content Security Policy")) errors.push(message.text()) })
  const sidebar = page.getByRole("dialog", { name: "Sidebar", exact: true })
  const showSidebar = async () => {
    if (phone && !await sidebar.isVisible()) await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()
  }
  const hideSidebar = async () => {
    if (phone && await sidebar.isVisible()) await page.keyboard.press("Escape")
    await expect(sidebar).not.toBeVisible()
  }
  const scope = page.getByTestId("scope").filter({ visible: true })
  const showProjects = async () => {
    await showSidebar()
    await scope.click()
    await expect(page.getByTestId("scope-projects")).toBeVisible()
  }
  const hideProjects = async () => {
    await page.keyboard.press("Escape")
    await expect(page.getByTestId("scope-projects")).not.toBeVisible()
    await hideSidebar()
  }
  const sheet = page.getByTestId("fleet")
  const panels = page.getByRole("navigation", { name: phone ? "Workspace" : "Right panel", exact: true })
  const showPanel = async (name: string) => {
    if (!phone && !await panels.isVisible()) await page.getByRole("button", { name: "Open right panel", exact: true }).click()
    await panels.getByRole("button", { name, exact: true }).click()
  }
  let node: ChildProcess | undefined
  let id = ""
  try {
    await signIn(page, runtime)

    await test.step("1. pair, link, and see the node online in Nodes", async () => {
      await openSettings(page)
      await page.getByTestId("open-nodes").click()
      await expect(sheet).toBeVisible()
      node = await linkNode(runtime, machine, await invitation(page), label)

      const ours = sheet.getByTestId("node-card").filter({ has: page.getByTestId("node-label").getByText(label, { exact: true }) })
      await expect(ours).toContainText(ONLINE, { timeout: LINK_TIMEOUT })
      id = (await ours.getAttribute("data-node-id"))!
      const hub = sheet.getByTestId("hub-card")
      await expect(hub.getByTestId("hub-chip")).toHaveText("Hub")
      await hub.getByRole("button", { name: /^Actions for / }).click()
      await page.getByTestId("rename-hub").click()
      await hub.getByRole("textbox", { name: "Server name", exact: true }).fill(hubName)
      await hub.getByRole("button", { name: "Save", exact: true }).click()
      await expect(hub.getByTestId("hub-label")).toHaveText(hubName)

      await ours.getByTestId("node-label").click()
      await expect(page).toHaveURL(new RegExp(`/nodes/${id}/overview$`))
      const policy = page.getByTestId("node-details").getByTestId("node-policy")
      await expect(policy).toContainText(MEMORY)
      const limits = page.getByTestId("node-limits")
      await limits.locator(`input[data-service="${MEMORY}"]`).uncheck()
      await limits.getByTestId("save-limits").click()
      await expect(page.getByTestId("node-limits-saved")).toHaveText(LIMITS_SAVED)
      await expect(policy, "the running caudra node applies the limits the hub saved").not.toContainText(MEMORY)
      await page.getByTestId("leave-fleet").click()
      await expect(sheet).not.toBeVisible()
      await showProjects()
      await expect(page.locator(`[data-testid="machine-projects"][data-node="${id}"]`).filter({ visible: true })).toContainText(label)
      await expect(page.locator('[data-testid="machine-projects"][data-node="self"]').filter({ visible: true })).toContainText(hubName)
      await hideProjects()
    })

    const projects = page.locator(`[data-testid="machine-projects"][data-node="${id}"]`).filter({ visible: true })
    await test.step("2. start a session in the node's root, prompt, and approve a tool call", async () => {
      await hideSidebar()
      const flow = page.getByTestId("new-session-flow").filter({ visible: true })
      const chip = flow.getByTestId("place-chip")
      await expect(chip).toBeVisible()
      if ((await chip.getAttribute("aria-expanded")) !== "true") await chip.click()
      await flow.getByRole("combobox", { name: "Machine", exact: true }).selectOption(id)
      const project = flow.getByRole("combobox", { name: "Project", exact: true })
      await expect(project.getByRole("option", { name: machine.root, exact: true })).toBeAttached()
      await project.selectOption({ label: machine.root })
      await flow.getByTestId("use-place").click()
      await expect(chip).toContainText(label)
      await flow.getByTestId("new-session").click()
      await expect(page.getByTestId("prompt")).toBeVisible()
      await checkMachineChip(page, (chip) => expect(chip).toContainText(label))
      await showProjects()
      await expect(projects.getByTestId("project")).toHaveText(basename(machine.root))
      await hideProjects()

      await page.getByTestId("prompt").fill(NODE_PROMPT)
      await page.getByTestId("send").click()
      const ask = page.getByTestId("permission-card")
      await expect(ask).toBeVisible({ timeout: REPLY_TIMEOUT })
      await ask.locator('[data-kind="allow_once"]').click()
      await expect(page.getByText(NODE_REPLY, { exact: true })).toBeVisible({ timeout: REPLY_TIMEOUT })
      await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
      expect(await readFile(join(machine.root, NODE_NOTE), "utf8")).toBe(NODE_NOTE_TEXT)
    })

    await test.step("3. Files lists the node's root, and a path outside it is refused", async () => {
      await showPanel("Files")
      const tree = page.getByRole("tree", { name: "Worktree files" }).filter({ visible: true })
      await expect(tree.getByRole("treeitem", { name: FIXTURE, exact: true })).toBeVisible()
      await expect(tree.getByRole("treeitem", { name: new RegExp(`^${NODE_NOTE.replace(".", "\\.")}`) })).toBeVisible()
      await expect(page.getByTestId("panel-machine").filter({ visible: true }).first()).toContainText(label)

      await showProjects()
      await projects.getByTestId("add-project").click()
      const picker = page.getByTestId("folder-picker")
      const path = picker.getByTestId("folder-path")
      await expect(path).toHaveValue(machine.root)
      await path.fill(machine.dir)
      await path.press("Enter")
      await expect(picker.getByRole("alert")).toContainText(OUTSIDE_ROOTS)
      await expect(path).toHaveValue(machine.dir)
      await picker.getByRole("button", { name: "Cancel", exact: true }).click()
      await expect(picker).toHaveCount(0)
      await hideProjects()

      const addressed = await page.evaluate(async ({ id, path, tokenKey }) => {
        const headers = { Authorization: `Bearer ${localStorage.getItem(tokenKey)}`, "Content-Type": "application/json" }
        const nodes = await (await fetch("/api/nodes", { headers })).json()
        const instance = nodes.find((node: { id: string }) => node.id === id).instances[0].instance
        const reply = await fetch(`/api/n/${id}/projects?instance=${encodeURIComponent(instance)}`, {
          method: "POST", headers, body: JSON.stringify({ path }),
        })
        return { status: reply.status, body: await reply.text() }
      }, { id, path: machine.dir, tokenKey: DEVICE_TOKEN })
      expect(addressed.status).toBe(403)
      expect(addressed.body).toContain(`${machine.dir} ${OUTSIDE_ROOTS}`)

      await tree.getByRole("treeitem", { name: FIXTURE, exact: true }).click({ button: "right" })
      const downloaded = page.waitForEvent("download")
      await page.getByRole("menuitem", { name: "Download", exact: true }).click()
      const download = await downloaded
      expect(new URL(download.url()).pathname, "the node's frame content serves the download").toMatch(new RegExp(`^/f/${id}/worktrees/[^/]+/download$`))
      expect(await readFile((await download.path())!, "utf8")).toBe(FIXTURE_TEXT)
    })

    await test.step("4. a Terminal on the node runs pwd inside its root", async () => {
      const socket = page.waitForEvent("websocket", (socket) => socket.url().includes(`/api/n/${id}/terminals/`))
      if (phone) await panels.getByRole("button", { name: "Tabs", exact: true }).click()
      await openNewTab(page, "new-terminal")
      await socket
      await expect(page.locator(`[data-testid="terminal-tab"][data-node="${id}"]`).filter({ visible: true })).toBeVisible()
      const input = page.locator(".xterm-helper-textarea").filter({ visible: true })
      if (phone) await page.getByTestId("terminal-keyboard").filter({ visible: true }).click()
      await expect(input).toBeFocused()
      await page.keyboard.type(`pwd > ${join(machine.dir, PWD_FILE)}`)
      await page.keyboard.press("Enter")
      await expect.poll(() => readFile(join(machine.dir, PWD_FILE), "utf8").catch(() => "")).toBe(`${machine.root}\n`)
    })

    await test.step("5. revoke it in Nodes, and every surface shows it revoked", async () => {
      await openSettings(page)
      await page.getByTestId("open-nodes").click()
      const ours = sheet.locator(`[data-testid="node-card"][data-node-id="${id}"]`)
      const told = printed(node!, TOLD_REVOKED)
      const menu = ours.getByRole("button", { name: /^Actions for / })
      await menu.click()
      await page.getByTestId("revoke-node").click()
      await page.getByTestId("confirm-revoke-node").click()
      await told
      await expect(ours).toContainText(REVOKED)
      await menu.click()
      await expect(page.getByTestId("revoke-node")).toHaveCount(0)
      await page.keyboard.press("Escape")
      await expect(page.getByRole("menu")).toHaveCount(0)
      await page.getByTestId("leave-fleet").click()
      await expect(sheet).not.toBeVisible()
      await showProjects()
      await expect(page.locator(`[data-testid="machine-projects"][data-node="${id}"]`)).toHaveCount(0)
      await hideProjects()

      if (phone) await panels.getByRole("button", { name: "Tabs", exact: true }).click()
      await expectTabCount(page, (scope) => scope.locator(`[data-testid="terminal-tab"][data-node="${id}"]`), 0)
      await expect(page.getByTestId("machine-notice").filter({ visible: true })).toHaveAttribute("data-reach", "revoked")
      await checkMachineChip(page, (chip) => expect(chip).toHaveAttribute("data-reach", "revoked"))
      await page.getByTestId("prompt").fill(DRAFT)
      await expect(page.getByTestId("send").filter({ visible: true })).toBeDisabled()
      await expect(page.getByTestId("prompt")).toHaveValue(DRAFT)
    })
    expect(errors).toEqual([])
  } finally {
    await stop(node)
  }
})

test("remove a node from its page, and a new invitation pairs it again", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const machine = await nodeMachine(runtime, `${info.project.name}-removed`)
  const label = `Removed box ${info.project.name}`
  const sheet = page.getByTestId("fleet")
  const ours = sheet.getByTestId("node-card").filter({ has: page.getByTestId("node-label").getByText(label, { exact: true }) })
  let node: ChildProcess | undefined
  try {
    await signIn(page, runtime)
    await openSettings(page)
    await page.getByTestId("open-nodes").click()
    node = await linkNode(runtime, machine, await invitation(page), label)
    await expect(ours).toContainText(ONLINE, { timeout: LINK_TIMEOUT })
    const id = (await ours.getAttribute("data-node-id"))!

    await ours.getByTestId("node-label").click()
    await expect(page).toHaveURL(new RegExp(`/nodes/${id}/overview$`))
    const told = printed(node, TOLD_REMOVED)
    await page.getByTestId("node-details-remove").click()
    await page.getByTestId("confirm-remove-node").click()
    await told
    await expect(page).toHaveURL(/\/nodes$/)
    await expect(ours).toHaveCount(0)
    await expect(page.getByTestId("node-details-revoke")).toHaveCount(0)
    await stop(node)

    node = await linkNode(runtime, machine, await invitation(page), label)
    await expect(ours).toContainText(ONLINE, { timeout: LINK_TIMEOUT })
    await expect(ours).toHaveAttribute("data-node-id", id)
    await expect(ours).not.toContainText(REVOKED)
  } finally {
    await stop(node)
  }
})
