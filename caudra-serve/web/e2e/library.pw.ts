import { expect, test, type Locator, type Page } from "@playwright/test"
import { execFile, spawn, type ChildProcess } from "node:child_process"
import { once } from "node:events"
import { appendFile, mkdir, readFile, realpath, rm, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { sameNameWarning, THIS_HUB } from "../client/src/library/text"
import { openServerPage } from "./settings"

const exec = promisify(execFile)
const LINK_COMMAND = /^caudra link '([^']+)'$/
const LINKED = /^Linked to hub /m
const NODE_CONFIG = `version = 7\n[experimental]\nserve = true\n[provider]\ndefault_model = "scripted/scripted"\nallowed_models = ["scripted/*"]\n[models]\nrefresh = false\n[telemetry]\nenabled = false\n[link]\nauto_local = false\n`
const NODE_LOG = "node.log"
const LINK_TIMEOUT = 30_000
const SYNC_TIMEOUT = 30_000
const STOP_TIMEOUT = 5_000
const FIRST_DESCRIPTION = "Reviews a diff before it lands."
const EDITED_DESCRIPTION = "Reviews a diff the way the team agreed."

interface Runtime { binary: string; env: NodeJS.ProcessEnv; project: string }
interface NodeMachine { dir: string; root: string; env: NodeJS.ProcessEnv }

async function runtime(): Promise<Runtime> {
  return JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
}

async function nodeMachine(hub: Runtime, name: string): Promise<NodeMachine> {
  const dir = join(process.env.E2E_ARTIFACTS!, `library-node-${name}`)
  await rm(dir, { recursive: true, force: true })
  const env: NodeJS.ProcessEnv = {
    ...hub.env,
    HOME: join(dir, "home"),
    TMPDIR: dir,
    XDG_CONFIG_HOME: join(dir, "c"),
    XDG_STATE_HOME: join(dir, "s"),
    XDG_DATA_HOME: join(dir, "d"),
    XDG_CACHE_HOME: join(dir, "k"),
  }
  const config = join(env.XDG_CONFIG_HOME!, env.CAUDRA_NAMESPACE!)
  const root = join(dir, "root")
  for (const path of [env.HOME!, env.XDG_STATE_HOME!, env.XDG_DATA_HOME!, env.XDG_CACHE_HOME!, config, root]) await mkdir(path, { recursive: true, mode: 0o700 })
  await writeFile(join(config, "providers.toml"), await readFile(join(hub.env.XDG_CONFIG_HOME!, hub.env.CAUDRA_NAMESPACE!, "providers.toml")))
  await writeFile(join(config, "caudra.toml"), NODE_CONFIG)
  return { dir, root: await realpath(root), env }
}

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

/** Pairs `machine` as `label`, starts `caudra node` there, and answers its id once the hub lists it online. */
async function linkNode(page: Page, hub: Runtime, machine: NodeMachine, label: string): Promise<{ node: ChildProcess; id: string }> {
  await exec(hub.binary, ["link", await invitation(page), "--pair-only"], { env: machine.env, cwd: machine.root })
  const node = spawn(hub.binary, ["node", "--root", machine.root, "--name", label], { env: machine.env, cwd: machine.root, stdio: ["ignore", "pipe", "pipe"] })
  node.stderr!.on("data", (chunk) => { void appendFile(join(machine.dir, NODE_LOG), chunk) })
  await printed(node, LINKED)
  const card = page.getByTestId("fleet").getByTestId("node-card").filter({ has: page.getByTestId("node-label").getByText(label, { exact: true }) })
  await expect(card).toContainText("Online", { timeout: LINK_TIMEOUT })
  return { node, id: (await card.getAttribute("data-node-id"))! }
}

async function signIn(page: Page, hub: Runtime) {
  const { stdout } = await exec(hub.binary, ["serve"], { env: hub.env, cwd: hub.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

async function openLibrary(page: Page, node: string) {
  await page.goto(`/nodes/${node}/library`)
  await expect(page.getByTestId("library-skills")).toBeVisible()
}

const ownRow = (page: Page, name: string) => page.locator(`[data-testid="library-own"][data-name="${name}"]`)
const hubEntry = (page: Page, name: string) => page.locator(`[data-testid="hub-library-entry"][data-name="${name}"]`)

/** Replaces the whole text of the open editor's file with `text`. */
async function replaceText(page: Page, text: string) {
  const content = page.getByTestId("library-editor-text").locator(".cm-content")
  await content.click()
  await page.keyboard.press("ControlOrMeta+a")
  await page.keyboard.insertText(text)
}

/** Copies the hub's own `name` to `label` through the review, which says whether it creates or overwrites there. */
async function copyTo(page: Page, name: string, node: string, label: string, plan: "create" | "replace") {
  await ownRow(page, name).getByTestId("library-menu").click()
  await page.getByTestId("library-copy-open").click()
  const dialog = page.getByTestId("library-copy")
  await dialog.getByRole("checkbox", { name: label, exact: true }).check()
  await dialog.getByTestId("library-copy-next").click()
  await expect(dialog.locator(`[data-testid="library-copy-review"][data-node="${node}"]`)).toHaveAttribute("data-plan", plan)
  await dialog.getByTestId("library-copy-confirm").click()
  await expect(dialog.locator(`[data-testid="library-copy-result"][data-node="${node}"]`)).toHaveAttribute("data-outcome", plan === "create" ? "created" : "replaced")
  await dialog.getByTestId("library-copy-done").click()
  await expect(dialog).toHaveCount(0)
}

function holder(entry: Locator, node: string) {
  return entry.locator(`[data-testid="hub-library-holder"][data-holder="${node}"]`)
}

test("a skill written on the hub goes into the hub library, back to the hub as hub:<name>, follows an edit, and copies to a node", async ({ page }, info) => {
  test.setTimeout(300_000)
  const hub = await runtime()
  const name = `e2e-review-${info.project.name}`
  const boxLabel = `library box ${info.project.name}`
  const machine = await nodeMachine(hub, info.project.name)
  let box: ChildProcess | undefined
  try {
    await signIn(page, hub)
    await openServerPage(page, "nodes")
    const linked = await linkNode(page, hub, machine, boxLabel)
    box = linked.node

    await test.step("write a skill on the hub's own node page", async () => {
      await openLibrary(page, "self")
      await page.getByTestId("library-new-skills").click()
      const confirm = page.getByTestId("library-first-skill-confirm")
      const editor = page.getByTestId("library-editor")
      await expect(confirm.or(editor)).toBeVisible()
      if (await confirm.isVisible()) await confirm.click()
      await editor.getByTestId("library-editor-name").fill(name)
      await replaceText(page, `---\nname: ${name}\ndescription: ${FIRST_DESCRIPTION}\n---\n\nRead the diff and say what breaks.\n`)
      await editor.getByTestId("library-editor-save").click()
      await expect(editor).toHaveCount(0)
      await expect(ownRow(page, name).getByTestId("library-entry-description")).toHaveText(FIRST_DESCRIPTION)
    })

    await test.step("import it into the hub library", async () => {
      await page.goto("/hub/library")
      await page.getByTestId("hub-library-import-open").click()
      const dialog = page.getByTestId("hub-library-import")
      await dialog.getByTestId("hub-library-import-entry").click()
      await page.getByRole("option", { name, exact: true }).click()
      await expect(dialog.getByTestId("hub-library-import-name")).toHaveValue(name)
      await dialog.getByTestId("hub-library-import-save").click()
      await expect(dialog).toHaveCount(0)
      await expect(hubEntry(page, name).getByTestId("hub-library-entry-description")).toHaveText(FIRST_DESCRIPTION)
    })

    await test.step("give it to this hub, which keeps its own of the name beside the hub copy", async () => {
      await hubEntry(page, name).getByTestId("manage-nodes").click()
      const dialog = page.getByTestId("manage-nodes-dialog")
      await dialog.getByTestId("manage-nodes-hub").getByRole("checkbox").check()
      await dialog.getByTestId("manage-nodes-review").click()
      await dialog.getByTestId("manage-nodes-save").click()
      await expect(dialog.getByTestId("manage-nodes-same-name")).toHaveText(sameNameWarning(THIS_HUB, name))
      await dialog.getByTestId("manage-nodes-done").click()
      await expect(async () => {
        await page.getByTestId("hub-library-refresh").click()
        await expect(holder(hubEntry(page, name), "self")).toHaveAttribute("data-status", "current", { timeout: 1_000 })
      }).toPass({ timeout: SYNC_TIMEOUT })

      await openLibrary(page, "self")
      const copy = page.locator(`[data-testid="library-hub"][data-name="hub:${name}"]`)
      await expect(copy.getByTestId("library-entry-description")).toHaveText(FIRST_DESCRIPTION)
      await expect(ownRow(page, name)).toBeVisible()
    })

    await test.step("an edit of the hub entry reaches the hub's copy", async () => {
      await page.goto("/hub/library")
      await hubEntry(page, name).getByTestId("hub-library-edit").click()
      const editor = page.getByTestId("library-editor")
      await expect(editor.getByTestId("library-editor-text")).toBeVisible()
      await replaceText(page, `---\nname: ${name}\ndescription: ${EDITED_DESCRIPTION}\n---\n\nRead the diff and say what breaks.\n`)
      await editor.getByTestId("library-editor-save").click()
      await expect(editor).toHaveCount(0)
      await expect(hubEntry(page, name).getByTestId("hub-library-entry-description")).toHaveText(EDITED_DESCRIPTION)
      await expect(async () => {
        await openLibrary(page, "self")
        await expect(page.locator(`[data-testid="library-hub"][data-name="hub:${name}"]`).getByTestId("library-entry-description")).toHaveText(EDITED_DESCRIPTION, { timeout: 1_000 })
      }).toPass({ timeout: SYNC_TIMEOUT })
    })

    await test.step("copy the hub's own skill to a node, then again over the copy there", async () => {
      await openLibrary(page, "self")
      await copyTo(page, name, linked.id, boxLabel, "create")
      await copyTo(page, name, linked.id, boxLabel, "replace")
      await openLibrary(page, linked.id)
      await expect(ownRow(page, name).getByTestId("library-entry-description")).toHaveText(FIRST_DESCRIPTION)
    })
  } finally {
    await stop(box)
  }
})
