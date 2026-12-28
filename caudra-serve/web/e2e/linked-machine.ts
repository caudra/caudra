import { expect, type Page } from "@playwright/test"
import { execFile, spawn, type ChildProcess } from "node:child_process"
import { once } from "node:events"
import { appendFile, mkdir, readFile, realpath, rm, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { SPACES_PATH, type NewSpace, type SpacePatch } from "../client/src/spaces/api"

const exec = promisify(execFile)
const LINK_COMMAND = /^caudra link '([^']+)'$/
const LINKED = /^Linked to hub /m
const NODE_CONFIG = `version = 7\n[provider]\ndefault_model = "scripted/scripted"\nallowed_models = ["scripted/*"]\n[models]\nrefresh = false\n[telemetry]\nenabled = false\n[ui]\ndefault_mode = "build"\n[link]\nauto_local = false\n`
const NODE_LOG = "node.log"
const DEVICE_TOKEN = "caudra-device-token"
const LINK_TIMEOUT = 30_000
const STOP_TIMEOUT = 5_000
interface Runtime { binary: string; env: NodeJS.ProcessEnv; project: string }
interface NodeMachine { dir: string; root: string; env: NodeJS.ProcessEnv }

export async function runtime(): Promise<Runtime> {
  return JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
}

export async function nodeMachine(hub: Runtime, name: string): Promise<NodeMachine> {
  const dir = join(process.env.E2E_ARTIFACTS!, `linked-node-${name}`)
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

export async function stop(process: ChildProcess | undefined) {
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
export async function linkNode(page: Page, hub: Runtime, machine: NodeMachine, label: string): Promise<{ node: ChildProcess; id: string }> {
  await exec(hub.binary, ["link", await invitation(page), "--pair-only"], { env: machine.env, cwd: machine.root })
  const node = spawn(hub.binary, ["node", "--root", machine.root, "--name", label], { env: machine.env, cwd: machine.root, stdio: ["ignore", "pipe", "pipe"] })
  node.stderr!.on("data", (chunk) => { void appendFile(join(machine.dir, NODE_LOG), chunk) })
  await printed(node, LINKED)
  const card = page.getByTestId("fleet").getByTestId("node-card").filter({ has: page.getByTestId("node-label").getByText(label, { exact: true }) })
  await expect(card).toContainText("Online", { timeout: LINK_TIMEOUT })
  return { node, id: (await card.getAttribute("data-node-id"))! }
}

export async function signIn(page: Page, hub: Runtime) {
  const { stdout } = await exec(hub.binary, ["serve"], { env: hub.env, cwd: hub.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

/** Asks the spaces API as the signed-in browser does. A write names the revision the spaces are at. */
export async function asOwner<Answer>(page: Page, method: "GET" | "POST" | "PATCH" | "DELETE", path: string, body?: NewSpace | SpacePatch): Promise<Answer> {
  const { ok, answer } = await page.evaluate(async ({ token, spaces, method, path, body }) => {
    const headers: Record<string, string> = { Authorization: `Bearer ${localStorage.getItem(token)}` }
    if (method !== "GET") headers["If-Match"] = `"${(await (await fetch(spaces, { headers })).json()).revision}"`
    if (body) headers["Content-Type"] = "application/json"
    const response = await fetch(path, { method, headers, body: body && JSON.stringify(body) })
    return { ok: response.ok, answer: await response.text() }
  }, { token: DEVICE_TOKEN, spaces: SPACES_PATH, method, path, body })
  expect(ok, `${method} ${path}: ${answer}`).toBe(true)
  return JSON.parse(answer || "null")
}
