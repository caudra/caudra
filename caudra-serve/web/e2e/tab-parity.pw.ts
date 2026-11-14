import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { expect, test } from "@playwright/test"

import { AFTER_COMPACT_PROMPT, AFTER_COMPACT_REPLY, HOLD_DONE, HOLD_PROMPT, HOLD_STATUS, IMAGE_PROMPT, IMAGE_REPLY, QUEUE_PROMPT, QUEUE_REPLY, STEER_PROMPT, STEER_REPLY } from "./model"
import { trayRows } from "./queue"
import { heldBy, startTui, watchLinkStatuses } from "./tui"
import { ACTION_LABELS, ROW_MENU_LABEL } from "../src/composer/lanes"

const exec = promisify(execFile)
const TUI_TIMEOUT = 30_000
const QUEUED_EDIT = "Edit this prompt the browser queued."
const BROWSER_COMPACTED = "Context compacted"
const SESSION_PROMPT = "session/prompt"
const TUI_COMPACTED = "Context compacted - the turns above were replaced by the summary below."

/** `text` as a terminal draws it, where moving the cursor stands in for spaces. */
const drawn = (text: string) => text.replace(/\s/g, "")

test("a TUI tab and the browser agree on a steer, a queue edit and a compaction", async ({ page }, info) => {
  test.skip(process.platform !== "linux", "The native PTY fixture requires Linux")
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await watchLinkStatuses(page)
  const deliveries: { text: string; delivery?: string }[] = []
  page.on("websocket", (socket) => socket.on("framesent", ({ payload }) => {
    const frame = JSON.parse(payload.toString())
    if (frame.method !== SESSION_PROMPT) return
    const text = frame.params.prompt.map((block: { text?: string }) => block.text ?? "").join("")
    deliveries.push({ text, delivery: frame.params._meta?.caudra?.delivery })
  }))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  const tui = await startTui(
    runtime,
    join(runtime.project, `parity-tui-${info.project.name}`),
    join(process.env.E2E_ARTIFACTS!, `parity-tui-config-${info.project.name}`),
    ["--prompt", IMAGE_PROMPT],
  )
  const screen = () => {
    tui.redraw()
    return drawn(tui.screen())
  }
  try {
    await expect.poll(tui.stderr, { timeout: TUI_TIMEOUT }).toMatch(/PTY_PID=\d+/)
    const pid = Number(tui.stderr().match(/PTY_PID=(\d+)/)![1])
    await expect.poll(() => heldBy(page, pid), { timeout: TUI_TIMEOUT }).toMatchObject({ holder: "terminal", held_by: { pid, kind: "tui" } })
    await page.goto(`/sessions/${(await heldBy(page, pid))!.session}`)
    await expect(page.getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
    const phone = info.project.name === "phone"
    const input = page.getByTestId("prompt")
    await input.fill(HOLD_PROMPT)
    await input.press("Enter")
    await expect(page.getByText(HOLD_STATUS, { exact: true })).toBeVisible()
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "true")
    await expect.poll(screen).toContain(drawn(HOLD_STATUS))

    await input.fill(STEER_PROMPT)
    await input.press("Control+Enter")
    await expect((await trayRows(page, phone)).filter({ hasText: STEER_PROMPT })).toHaveAttribute("data-lane", "steer")
    expect(deliveries.filter(({ text }) => text === STEER_PROMPT)).toEqual([{ text: STEER_PROMPT, delivery: "steer" }])
    if (phone) await page.keyboard.press("Escape")
    await expect.poll(screen).toContain(drawn(STEER_PROMPT))

    await input.fill(QUEUED_EDIT)
    await input.press("Enter")
    const queued = (await trayRows(page, phone)).filter({ hasText: QUEUED_EDIT })
    await expect(queued).toHaveAttribute("data-lane", "queue")
    await expect.poll(screen).toContain(drawn(QUEUED_EDIT))
    await queued.getByRole("button", { name: ROW_MENU_LABEL, exact: true }).click()
    await page.getByRole("menuitem", { name: ACTION_LABELS.edit, exact: true }).click()
    await expect(page.getByTestId("queue-editing")).toBeVisible()
    await expect(input).toHaveValue(QUEUED_EDIT)
    await input.fill(QUEUE_PROMPT)
    await page.getByTestId("queue-edit-save").click()
    await expect(page.getByTestId("queue-editing")).toHaveCount(0)
    await expect((await trayRows(page, phone)).filter({ hasText: QUEUE_PROMPT })).toHaveAttribute("data-lane", "queue")
    if (phone) await page.keyboard.press("Escape")
    await expect.poll(screen).toContain(drawn(QUEUE_PROMPT))

    await fetch(`${runtime.modelOrigin}/release`, { method: "POST" })
    await expect(page.getByText(STEER_REPLY, { exact: true })).toBeVisible()
    await expect(page.getByText(QUEUE_REPLY, { exact: true })).toBeVisible()
    await expect(page.getByTestId("user-message").filter({ hasText: QUEUE_PROMPT })).toBeVisible()
    await expect(page.getByTestId("user-message").filter({ hasText: QUEUED_EDIT })).toHaveCount(0)
    await expect(page.getByTestId("owner-queued-prompt")).toHaveCount(0)
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
    await expect.poll(screen).toContain(drawn(STEER_REPLY))
    await expect.poll(screen).toContain(drawn(QUEUE_REPLY))

    tui.command("/compact")
    await expect.poll(screen, { timeout: TUI_TIMEOUT }).toContain(drawn(TUI_COMPACTED))
    await expect(page.getByRole("status").filter({ hasText: BROWSER_COMPACTED })).toBeVisible()
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")

    await input.fill(AFTER_COMPACT_PROMPT)
    await input.press("Enter")
    await expect(page.getByText(AFTER_COMPACT_REPLY, { exact: true })).toBeVisible()
    await expect.poll(screen).toContain(drawn(AFTER_COMPACT_REPLY))
  } finally {
    await fetch(`${runtime.modelOrigin}/release`, { method: "POST" })
    await tui.stop()
    await info.attach("parity-tui", { body: tui.screen() + "\n" + tui.stderr(), contentType: "text/plain" })
  }
})

test("a browser guide joins the turn a TUI tab leads", async ({ page }, info) => {
  test.skip(process.platform !== "linux", "The native PTY fixture requires Linux")
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await watchLinkStatuses(page)
  const deliveries: { text: string; delivery?: string }[] = []
  page.on("websocket", (socket) => socket.on("framesent", ({ payload }) => {
    const frame = JSON.parse(payload.toString())
    if (frame.method !== SESSION_PROMPT) return
    const text = frame.params.prompt.map((block: { text?: string }) => block.text ?? "").join("")
    deliveries.push({ text, delivery: frame.params._meta?.caudra?.delivery })
  }))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  const tui = await startTui(
    runtime,
    join(runtime.project, `turn-tui-${info.project.name}`),
    join(process.env.E2E_ARTIFACTS!, `turn-tui-config-${info.project.name}`),
    ["--prompt", HOLD_PROMPT],
  )
  const screen = () => {
    tui.redraw()
    return drawn(tui.screen())
  }
  try {
    await expect.poll(tui.stderr, { timeout: TUI_TIMEOUT }).toMatch(/PTY_PID=\d+/)
    const pid = Number(tui.stderr().match(/PTY_PID=(\d+)/)![1])
    await expect.poll(() => heldBy(page, pid), { timeout: TUI_TIMEOUT }).toMatchObject({ holder: "terminal", held_by: { pid, kind: "tui" } })
    await expect.poll(screen, { timeout: TUI_TIMEOUT }).toContain(drawn(HOLD_STATUS))
    await page.goto(`/sessions/${(await heldBy(page, pid))!.session}`)
    await expect(page.getByText(HOLD_STATUS, { exact: true })).toBeVisible()
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "true")
    await expect(page.getByTestId("stop")).toBeVisible()

    const phone = info.project.name === "phone"
    const input = page.getByTestId("prompt")
    await input.fill(STEER_PROMPT)
    await input.press("Control+Enter")
    await expect((await trayRows(page, phone)).filter({ hasText: STEER_PROMPT })).toHaveAttribute("data-lane", "steer")
    expect(deliveries).toEqual([{ text: STEER_PROMPT, delivery: "steer" }])
    if (phone) await page.keyboard.press("Escape")
    await expect.poll(screen).toContain(drawn(STEER_PROMPT))

    await fetch(`${runtime.modelOrigin}/release`, { method: "POST" })
    await expect(page.getByText(STEER_REPLY, { exact: true })).toBeVisible()
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
    await expect.poll(screen).toContain(drawn(STEER_REPLY))
    await expect(page.getByText(HOLD_DONE, { exact: true })).toHaveCount(0)
    expect(screen()).not.toContain(drawn(HOLD_DONE))
  } finally {
    await fetch(`${runtime.modelOrigin}/release`, { method: "POST" })
    await tui.stop()
    await info.attach("turn-tui", { body: tui.screen() + "\n" + tui.stderr(), contentType: "text/plain" })
  }
})
