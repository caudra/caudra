import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { expect, test, type Page } from "@playwright/test"

import { BTW_ANSWER, BTW_FOLLOWUP, BTW_FOLLOWUP_ANSWER, BTW_QUESTION, IMAGE_PROMPT, IMAGE_REPLY, NODE_PROMPT, NODE_REPLY } from "./model"
import { chatHeaderAction } from "./menus"
import { heldBy, startTui, watchLinkStatuses } from "./tui"
import { TERMINAL_ASKER } from "../src/btw/reducer"

const exec = promisify(execFile)
const DEVICE_TOKEN = "caudra-device-token"
const TUI_TIMEOUT = 30_000
const ASKED_FROM = "Asked from "

/** `text` as a terminal draws it, where moving the cursor stands in for spaces. */
const drawn = (text: string) => text.replace(/\s/g, "")

/** The name the Devices panel gives the device this page signed in as. */
function deviceLabel(page: Page): Promise<string> {
  return page.evaluate(async (key) => {
    const devices: { label: string; current: boolean }[] = await (await fetch("/api/devices", {
      headers: { Authorization: `Bearer ${localStorage.getItem(key)}` },
    })).json()
    return devices.find((device) => device.current)!.label
  }, DEVICE_TOKEN)
}

test("a side question asked in the TUI or the browser is one thread both show and drive", async ({ page }, info) => {
  test.skip(process.platform !== "linux", "The native PTY fixture requires Linux")
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await watchLinkStatuses(page)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  const tui = await startTui(
    runtime,
    join(runtime.project, `btw-tui-${info.project.name}`),
    join(process.env.E2E_ARTIFACTS!, `btw-tui-config-${info.project.name}`),
    ["--permission-mode", "ask", "--prompt", IMAGE_PROMPT],
  )
  try {
    await expect.poll(tui.stderr, { timeout: TUI_TIMEOUT }).toMatch(/PTY_PID=\d+/)
    const pid = Number(tui.stderr().match(/PTY_PID=(\d+)/)![1])
    await expect.poll(() => heldBy(page, pid), { timeout: TUI_TIMEOUT }).toMatchObject({ holder: "terminal" })
    const { session } = (await heldBy(page, pid))!
    await page.goto(`/sessions/${session}`)
    await expect(page.getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
    const device = await deviceLabel(page)
    const notice = (action: string) => `${action} in ADE · ${device}`
    const screen = () => {
      tui.redraw()
      return drawn(tui.screen())
    }

    await page.getByTestId("prompt").fill(NODE_PROMPT)
    await page.getByTestId("send").click()
    await page.getByTestId("permission-card").locator('[data-kind="allow_once"]').click()
    await expect(page.getByText(NODE_REPLY, { exact: true })).toBeVisible()
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
    await expect.poll(screen).toContain(drawn(notice("Prompt received")))
    await expect.poll(screen).toContain(drawn(notice("Permission answered")))

    await chatHeaderAction(page, "open-btw", info.project.name !== "desktop")
    const panel = page.getByTestId("btw-panel")
    const exchanges = panel.getByTestId("btw-exchange")
    tui.command(`/btw ${BTW_QUESTION}`)
    await expect(exchanges.first()).toContainText(BTW_QUESTION)
    await expect(exchanges.first().getByTestId("btw-from")).toHaveText(`${ASKED_FROM}${TERMINAL_ASKER}`)
    await expect(exchanges.first().getByText(BTW_ANSWER, { exact: true })).toBeVisible()
    await expect(exchanges.first()).toHaveAttribute("data-outcome", "answered")
    await expect.poll(screen).toContain(drawn(BTW_ANSWER))

    const side = panel.getByTestId("btw-input")
    await side.fill(BTW_FOLLOWUP)
    await side.press("Enter")
    await expect(exchanges.last().getByText(BTW_FOLLOWUP_ANSWER, { exact: true })).toBeVisible()
    await expect(exchanges.last().getByTestId("btw-from")).toHaveCount(0)
    await expect(panel.getByTestId("btw-thread-break")).toHaveCount(0)
    await expect.poll(screen).toContain(drawn(`${ASKED_FROM}${device}`))
    await expect.poll(screen).toContain(drawn(BTW_FOLLOWUP_ANSWER))
    await expect(page.getByTestId("user-message")).toHaveCount(2)
  } finally {
    await tui.stop()
    await info.attach("btw-tui", { body: tui.screen() + "\n" + tui.stderr(), contentType: "text/plain" })
  }
})
