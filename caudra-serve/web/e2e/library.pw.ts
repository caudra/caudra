import { expect, test, type Locator, type Page } from "@playwright/test"
import { execFile, spawn, type ChildProcess } from "node:child_process"
import { once } from "node:events"
import { appendFile, mkdir, readFile, realpath, rm, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { HUB_LIBRARY_ENTRIES_PATH, HUB_LIBRARY_IMPORT_PATH, HUB_LIBRARY_PATH, type HubLibraryReply } from "../client/src/library/api"
import { CANCEL, shareOwnCount, SOURCE_LABELS } from "../client/src/library/text"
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
const ZIPPED_DESCRIPTION = "Writes release notes from the log."
const CRC_POLYNOMIAL = 0xedb88320
const ZIP_DOS_DATE = 0x21
const ZIP_VERSION = 20
const LOCAL_HEADER = 0x04034b50
const CENTRAL_HEADER = 0x02014b50
const END_OF_CENTRAL = 0x06054b50
const CRC_TABLE = Array.from({ length: 256 }, (_, byte) => {
  let crc = byte
  for (let bit = 0; bit < 8; bit++) crc = crc & 1 ? (crc >>> 1) ^ CRC_POLYNOMIAL : crc >>> 1
  return crc >>> 0
})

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

function crc32(bytes: Buffer): number {
  let crc = 0xffffffff
  for (const byte of bytes) crc = CRC_TABLE[(crc ^ byte) & 0xff]! ^ (crc >>> 8)
  return (crc ^ 0xffffffff) >>> 0
}

/** A zip that stores each of `files`, by path, uncompressed. */
function zipped(files: Record<string, string>): Buffer {
  const parts: Buffer[] = []
  const directory: Buffer[] = []
  let offset = 0
  for (const [path, text] of Object.entries(files)) {
    const name = Buffer.from(path)
    const data = Buffer.from(text)
    const crc = crc32(data)
    const local = Buffer.alloc(30)
    local.writeUInt32LE(LOCAL_HEADER, 0)
    local.writeUInt16LE(ZIP_VERSION, 4)
    local.writeUInt16LE(ZIP_DOS_DATE, 12)
    local.writeUInt32LE(crc, 14)
    local.writeUInt32LE(data.length, 18)
    local.writeUInt32LE(data.length, 22)
    local.writeUInt16LE(name.length, 26)
    const central = Buffer.alloc(46)
    central.writeUInt32LE(CENTRAL_HEADER, 0)
    central.writeUInt16LE(ZIP_VERSION, 4)
    central.writeUInt16LE(ZIP_VERSION, 6)
    central.writeUInt16LE(ZIP_DOS_DATE, 14)
    central.writeUInt32LE(crc, 16)
    central.writeUInt32LE(data.length, 20)
    central.writeUInt32LE(data.length, 24)
    central.writeUInt16LE(name.length, 28)
    central.writeUInt32LE(offset, 42)
    parts.push(local, name, data)
    directory.push(central, name)
    offset += local.length + name.length + data.length
  }
  const listing = Buffer.concat(directory)
  const count = Object.keys(files).length
  const end = Buffer.alloc(22)
  end.writeUInt32LE(END_OF_CENTRAL, 0)
  end.writeUInt16LE(count, 8)
  end.writeUInt16LE(count, 10)
  end.writeUInt32LE(listing.length, 12)
  end.writeUInt32LE(offset, 16)
  return Buffer.concat([...parts, listing, end])
}

const skillText = (name: string, description: string) => `---\nname: ${name}\ndescription: ${description}\n---\n\nRead the diff and say what breaks.\n`

test("the hub's own skill shows as its own, reaches every managed node, and the library imports, uploads and deletes in bulk", async ({ page }, info) => {
  test.setTimeout(420_000)
  const hub = await runtime()
  const name = `e2e-review-${info.project.name}`
  const zippedName = `e2e-notes-${info.project.name}`
  const boxLabel = `library box ${info.project.name}`
  const renamed = `${name}-library-box-${info.project.name}`
  const machine = await nodeMachine(hub, info.project.name)
  let box: ChildProcess | undefined
  try {
    await signIn(page, hub)
    await openServerPage(page, "nodes")
    const linked = await linkNode(page, hub, machine, boxLabel)
    box = linked.node

    await test.step("a skill written on the hub's own node page is the hub library's own", async () => {
      await openLibrary(page, "self")
      await page.getByTestId("library-new-skills").click()
      const confirm = page.getByTestId("library-first-skill-confirm")
      const editor = page.getByTestId("library-editor")
      await expect(confirm.or(editor)).toBeVisible()
      if (await confirm.isVisible()) await confirm.click()
      await editor.getByTestId("library-editor-name").fill(name)
      await replaceText(page, skillText(name, FIRST_DESCRIPTION))
      await editor.getByTestId("library-editor-save").click()
      await expect(editor).toHaveCount(0)
      await expect(ownRow(page, name).getByTestId("library-entry-description")).toHaveText(FIRST_DESCRIPTION)

      await page.goto("/hub/library")
      await expect(hubEntry(page, name)).toHaveAttribute("data-source", "own")
      await expect(hubEntry(page, name).getByTestId("hub-library-source")).toHaveText(SOURCE_LABELS.own)
    })

    await test.step("an edit in the hub library edits the hub's own file", async () => {
      await hubEntry(page, name).getByTestId("hub-library-edit").click()
      const editor = page.getByTestId("library-editor")
      await expect(editor.getByTestId("library-editor-text")).toBeVisible()
      await replaceText(page, skillText(name, EDITED_DESCRIPTION))
      await editor.getByTestId("library-editor-save").click()
      await expect(editor).toHaveCount(0)
      await expect(hubEntry(page, name).getByTestId("hub-library-entry-description")).toHaveText(EDITED_DESCRIPTION)
      await openLibrary(page, "self")
      await expect(ownRow(page, name).getByTestId("library-entry-description")).toHaveText(EDITED_DESCRIPTION)
    })

    await test.step("All managed nodes puts it in the node's From the hub list", async () => {
      await page.goto("/hub/library")
      const toggle = hubEntry(page, name).getByTestId("hub-library-all-nodes")
      const select = hubEntry(page, name).getByTestId("hub-library-select")
      await select.check()
      await page.getByTestId("hub-library-bulk-all_nodes_on").click()
      const bulk = page.getByTestId("hub-library-bulk")
      await expect(bulk).toContainText(shareOwnCount(1))
      await bulk.getByRole("button", { name: CANCEL, exact: true }).click()
      await select.uncheck()
      await expect(toggle).not.toBeChecked()
      await toggle.click()
      await page.getByTestId("hub-library-share-confirm").click()
      await expect(toggle).toBeChecked()
      await expect.poll(async () => {
        const listing = page.waitForResponse((response) => new URL(response.url()).pathname === HUB_LIBRARY_PATH)
        await page.getByTestId("hub-library-refresh").click()
        const reply: HubLibraryReply = await (await listing).json()
        return reply.entries.find((entry) => entry.name === name)?.holders.find((candidate) => candidate.holder === linked.id)?.status
      }, { timeout: SYNC_TIMEOUT, message: "the linked node acknowledges the skill" }).toBe("current")
      const reached = holder(hubEntry(page, name), linked.id)
      await expect(reached).toHaveAttribute("data-via", "all_nodes")
      await expect(reached).toHaveAttribute("data-status", "current")
      await openLibrary(page, linked.id)
      await expect(page.locator(`[data-testid="library-hub"][data-name="hub:${name}"]`).getByTestId("library-entry-description")).toHaveText(EDITED_DESCRIPTION)
    })

    await test.step("copy the hub's own skill to a node, then again over the copy there", async () => {
      await openLibrary(page, "self")
      await copyTo(page, name, linked.id, boxLabel, "create")
      await copyTo(page, name, linked.id, boxLabel, "replace")
      await openLibrary(page, linked.id)
      await expect(ownRow(page, name).getByTestId("library-entry-description")).toHaveText(EDITED_DESCRIPTION)
    })

    await test.step("import the node's skill, renamed past the hub's own of the name", async () => {
      await page.goto("/hub/library")
      await page.getByTestId("hub-library-import-open").click()
      const wizard = page.getByTestId("library-import")
      await wizard.locator(`[data-testid="library-import-node"][data-node="${linked.id}"]`).getByRole("checkbox").check()
      await wizard.getByTestId("library-import-next").click()
      await wizard.locator(`[data-testid="library-import-entry"][data-key="${linked.id}:skills:${name}"]`).getByRole("checkbox").check()
      await wizard.getByTestId("library-import-next").click()
      await expect(wizard).toHaveAttribute("data-step", "clashes")
      const clash = wizard.locator(`[data-testid="library-import-clash"][data-key="${linked.id}:skills:${name}"]`)
      await clash.getByTestId("library-import-choice-rename").click()
      await expect(clash.getByTestId("library-import-rename")).toHaveValue(renamed)
      await wizard.getByTestId("library-import-next").click()
      const imported = page.waitForRequest((request) => new URL(request.url()).pathname === HUB_LIBRARY_IMPORT_PATH && request.method() === "POST")
      await wizard.getByTestId("library-import-run").click()
      expect((await imported).postDataJSON()).toMatchObject({ name, rename: renamed, all_nodes: true })
      await expect(wizard.getByTestId("library-import-result")).toHaveAttribute("data-outcome", "created")
      await wizard.getByTestId("library-import-done").click()
      await expect(wizard).toHaveCount(0)
      await expect(hubEntry(page, renamed)).toHaveAttribute("data-source", "library")
      await expect(hubEntry(page, renamed).getByTestId("hub-library-entry-description")).toHaveText(EDITED_DESCRIPTION)
    })

    await test.step("upload a zip into the hub library", async () => {
      await page.getByTestId("hub-library-upload-open").click()
      const wizard = page.getByTestId("library-upload")
      await wizard.getByTestId("library-upload-files-input").setInputFiles({
        name: "pack.zip",
        mimeType: "application/zip",
        buffer: zipped({ [`pack/skills/${zippedName}/SKILL.md`]: skillText(zippedName, ZIPPED_DESCRIPTION) }),
      })
      await expect(wizard).toHaveAttribute("data-step", "review")
      await expect(wizard.getByTestId("library-upload-entry")).toHaveAttribute("data-name", zippedName)
      const created = page.waitForRequest((request) => new URL(request.url()).pathname === HUB_LIBRARY_ENTRIES_PATH && request.method() === "POST")
      await wizard.getByTestId("library-upload-run").click()
      expect((await created).postDataJSON()).toMatchObject({ name: zippedName, all_nodes: true })
      await expect(wizard.getByTestId("library-upload-result")).toHaveAttribute("data-outcome", "created")
      await wizard.getByTestId("library-upload-done").click()
      await expect(wizard).toHaveCount(0)
      await expect(hubEntry(page, zippedName).getByTestId("hub-library-entry-description")).toHaveText(ZIPPED_DESCRIPTION)
    })

    await test.step("delete both from the action bar", async () => {
      for (const entry of [renamed, zippedName]) await hubEntry(page, entry).getByTestId("hub-library-select").check()
      await page.getByTestId("hub-library-selection-bar").getByTestId("hub-library-bulk-delete").click()
      const dialog = page.getByTestId("hub-library-bulk")
      await expect(dialog.getByTestId("hub-library-bulk-deleting").locator("li")).toHaveCount(2)
      await dialog.getByTestId("hub-library-bulk-run").click()
      await expect(dialog.locator('[data-testid="hub-library-bulk-results-row"][data-ok="true"]')).toHaveCount(2)
      await dialog.getByTestId("hub-library-bulk-done").click()
      await expect(dialog).toHaveCount(0)
      await expect(hubEntry(page, renamed)).toHaveCount(0)
      await expect(hubEntry(page, zippedName)).toHaveCount(0)
      await expect(hubEntry(page, name)).toBeVisible()
    })
  } finally {
    await stop(box)
  }
})
