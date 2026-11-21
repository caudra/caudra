import { expect, test } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { openSettings } from "./settings"

const exec = promisify(execFile)
const LINK_COMMAND = /^caudra link '([^']+)'$/
const NODE_CONFIG = `version = 7\n[experimental]\nserve = true\n[telemetry]\nenabled = false\n[link]\nauto_local = false\n`
const TUI_ACCESS = "Its TUI can open sessions through this server"
const TUI_ALLOWED = ", TUI allowed"

type Runtime = { binary: string; env: NodeJS.ProcessEnv; project: string }

/** The ids `caudra serve nodes list` prints, each with its line. */
async function listed(runtime: Runtime): Promise<Map<string, string>> {
  const { stdout } = await exec(runtime.binary, ["serve", "nodes", "list"], { env: runtime.env, cwd: runtime.project })
  return new Map(stdout.trim().split("\n").map((line) => [line.split(" ")[0]!, line]))
}

/** Redeems `invitation` from a second Caudra with its own state, which pairs it and exits. */
async function pairNode(runtime: Runtime, name: string, invitation: string) {
  const dir = join(process.env.E2E_ARTIFACTS!, `tui-grant-${name}`)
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
  for (const path of [env.HOME!, env.XDG_STATE_HOME!, env.XDG_DATA_HOME!, env.XDG_CACHE_HOME!, config]) {
    await mkdir(path, { recursive: true, mode: 0o700 })
  }
  await writeFile(join(config, "caudra.toml"), NODE_CONFIG)
  await exec(runtime.binary, ["link", invitation], { env, cwd: dir })
}

test("pairing leaves a node's TUI access off, and the Nodes sheet grants it and takes it away", async ({ page }, info) => {
  const runtime: Runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  const sheet = page.getByRole("dialog", { name: "Nodes", exact: true })
  await openSettings(page)
  await page.getByTestId("open-nodes").click()
  await expect(sheet).toBeVisible()
  await sheet.getByTestId("pair-node").click()
  const pair = page.getByRole("dialog", { name: "Pair a node", exact: true })
  const command = await pair.getByTestId("link-command").locator("code").first().textContent()
  const invitation = command?.match(LINK_COMMAND)?.[1]
  expect(invitation, `the Pair dialog shows a caudra link command, not ${command}`).toBeDefined()
  await page.keyboard.press("Escape")
  await expect(pair).not.toBeVisible()

  const before = await listed(runtime)
  await pairNode(runtime, info.project.name, invitation!)
  const paired = [...(await listed(runtime)).entries()].filter(([id]) => !before.has(id))
  expect(paired, "pairing added one node").toHaveLength(1)
  const [id, line] = paired[0]!
  expect(line).not.toContain(TUI_ALLOWED)

  await page.keyboard.press("Escape")
  await expect(sheet).not.toBeVisible()
  await openSettings(page)
  await page.getByTestId("open-nodes").click()
  const card = sheet.locator(`[data-testid="node-card"][data-node-id="${id}"]`)
  const details = page.getByTestId("node-details")
  const grant = details.getByRole("checkbox", { name: TUI_ACCESS, exact: true })
  await card.getByTestId("node-label").click()
  await expect(grant).not.toBeChecked()

  await grant.click()
  await expect(grant).toBeChecked()
  expect((await listed(runtime)).get(id)).toContain(TUI_ALLOWED)

  await grant.click()
  await expect(grant).not.toBeChecked()
  expect((await listed(runtime)).get(id)).not.toContain(TUI_ALLOWED)

  for (const [state, checked] of [["on", true], ["off", false]] as const) {
    await exec(runtime.binary, ["serve", "nodes", "tui", id, state], { env: runtime.env, cwd: runtime.project })
    await details.getByRole("button", { name: "Close", exact: true }).click()
    await expect(details).not.toBeVisible()
    await sheet.getByRole("button", { name: "Close", exact: true }).click()
    await expect(sheet).not.toBeVisible()
    await openSettings(page)
    await page.getByTestId("open-nodes").click()
    await card.getByTestId("node-label").click()
    await expect(grant).toBeChecked({ checked })
  }
})
