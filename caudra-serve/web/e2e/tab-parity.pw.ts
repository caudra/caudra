import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { expect, test, type Page, type TestInfo } from "./test"

import {
  AFTER_COMPACT_PROMPT,
  AFTER_COMPACT_REPLY,
  ARTIFACTS_LIVE_SECONDS,
  ARTIFACTS_PROMPT,
  ARTIFACTS_REPLY,
  ASK_ANSWER_PROMPT,
  ASK_ANSWER_REPLY,
  ASK_KEYS_PROMPT,
  ASK_LATER_PROMPT,
  ASK_LATER_REPLY,
  ASK_REGION,
  ASK_RELEASE,
  HOLD_DONE,
  HOLD_PROMPT,
  HOLD_STATUS,
  IMAGE_PROMPT,
  IMAGE_REPLY,
  QUEUE_PROMPT,
  QUEUE_REPLY,
  STEER_PROMPT,
  STEER_REPLY,
} from "./model"
import { trayRows } from "./queue"
import { expectDelayTold, REQUEST_DELAYS } from "./timeline"
import { heldBy, startTui, watchLinkStatuses, type Tui } from "./tui"
import { ARTIFACTS_AUTO_OPEN_KEY } from "../src/media/auto-open-setting"
import { asideText, DEFERRED_QUESTION, EDIT_NOTE, MORE_ASK_ACTIONS, NEXT, PUT_ASIDE, SHOW_ASIDE } from "../client/src/chat/ask-words"
import { ACTION_LABELS, ROW_MENU_LABEL } from "../client/src/composer/lanes"

const exec = promisify(execFile)
const TUI_TIMEOUT = 30_000
const QUEUED_EDIT = "Edit this prompt the browser queued."
const BROWSER_COMPACTED = "Context compacted"
const SESSION_PROMPT = "session/prompt"
const TUI_COMPACTED = "Context compacted - the turns above were replaced by the summary below."
const ASK_NOTE = "Deploy to the canary hosts first."
const STOP_NOTE = "Hold the deploy until the freeze ends."
/** Just over the sidebar panel's smallest width, which it keeps open. */
const NARROW_SIDEBAR_PX = 190
const LAYOUT_SLACK_PX = 0.5
const HELD_IN_TERMINAL = "Open in a terminal"
const LAST_CODE_CARD = '[data-testid="tool-card"][data-tool="code"]:not([data-nested])'

/** `text` as a terminal draws it, where moving the cursor stands in for spaces. */
const drawn = (text: string) => text.replace(/\s/g, "")

interface ModelRequest {
  turn: { text?: string }
  userMessages: unknown[]
  toolResults?: string[]
}

/** Each request the scripted model was sent, oldest first. */
async function modelRequests(): Promise<ModelRequest[]> {
  return (await readFile(join(process.env.E2E_ARTIFACTS!, "model.jsonl"), "utf8"))
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line))
}

/** What every tool call the scripted model was told of returned. */
async function toolResults(): Promise<string[]> {
  return (await modelRequests()).flatMap((request) => request.toolResults ?? [])
}

/** What the calls returned in the request of the conversation that `prompt`
 * started where the scripted model said `reply`. */
async function toolResultsAt(prompt: string, reply: string): Promise<string[] | undefined> {
  return (await modelRequests()).findLast((request) => request.turn.text === reply && JSON.stringify(request.userMessages).includes(prompt))?.toolResults
}

/** Signs in, starts a TUI tab named `name` on `prompt`, and opens its session. */
async function openHeld(page: Page, info: TestInfo, name: string, prompt: string): Promise<Tui> {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await watchLinkStatuses(page)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  const tui = await startTui(
    runtime,
    join(runtime.project, `${name}-tui-${info.project.name}`),
    join(process.env.E2E_ARTIFACTS!, `${name}-tui-config-${info.project.name}`),
    ["--prompt", prompt],
  )
  try {
    await expect.poll(tui.stderr, { timeout: TUI_TIMEOUT }).toMatch(/PTY_PID=\d+/)
    const pid = Number(tui.stderr().match(/PTY_PID=(\d+)/)![1])
    await expect.poll(() => heldBy(page, pid), { timeout: TUI_TIMEOUT }).toMatchObject({ holder: "terminal", held_by: { pid, kind: "tui" } })
    await page.goto(`/sessions/${(await heldBy(page, pid))!.session}`)
  } catch (error) {
    await tui.stop()
    throw error
  }
  return tui
}

/** Narrows the sidebar until a terminal-held row runs out of room, then checks how far its
 * holder's text reaches past the holder's box, and the box past what follows it on the line. */
async function holderOverflow(page: Page): Promise<{ text: number; box: number }> {
  const handle = (await page.getByRole("separator", { name: "Resize sidebar" }).boundingBox())!
  await page.mouse.move(handle.x + handle.width / 2, handle.y + handle.height / 2)
  await page.mouse.down()
  await page.mouse.move(NARROW_SIDEBAR_PX, handle.y + handle.height / 2, { steps: 5 })
  await page.mouse.up()
  const holder = page.getByTestId("session-row").locator('[data-testid="session-status"][data-holder="terminal"]').first()
  await expect(holder).toBeVisible()
  return holder.evaluate((box) => {
    const right = box.getBoundingClientRect().right
    const text = Math.max(...[...box.querySelectorAll("*")].map((inner) => inner.getBoundingClientRect().right))
    const next = box.nextElementSibling?.getBoundingClientRect().left ?? right
    return { text: text - right, box: right - next }
  })
}

for (const delay of REQUEST_DELAYS) {
  test(`a TUI tab tells the server its request is ${delay.kind}`, async ({ page }, info) => {
    test.skip(process.platform !== "linux", "The native PTY fixture requires Linux")
    test.skip(info.project.name === "phone", "the status stream is the same on every screen")
    test.setTimeout(120_000)
    const tui = await openHeld(page, info, `delay-${delay.kind}`, delay.prompt)
    try {
      await expectDelayTold(page, new URL(page.url()).pathname.split("/").at(-1)!, delay)
    } finally {
      await tui.stop()
    }
  })
}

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

test("a note written on a TUI tab's question reaches the agent with the answer", async ({ page }, info) => {
  test.skip(process.platform !== "linux", "The native PTY fixture requires Linux")
  test.setTimeout(120_000)
  const tui = await openHeld(page, info, "ask-note", ASK_ANSWER_PROMPT)
  try {
    const seat = page.getByTestId("attention-seat")
    await expect(seat.getByText(ASK_REGION.question, { exact: true })).toBeVisible()
    await seat.getByRole("radio").first().check()
    await seat.getByTestId("ask-note-toggle").click()
    await seat.getByTestId("ask-note").fill(ASK_NOTE)
    await seat.getByRole("button", { name: "Answer", exact: true }).click()

    await expect(page.getByText(ASK_ANSWER_REPLY, { exact: true })).toBeVisible()
    await expect.poll(async () => (await toolResults()).some((result) => result.includes(ASK_NOTE) && result.includes(ASK_REGION.options[0].label))).toBe(true)

    if (info.project.name !== "phone") {
      const heldRow = page.getByTestId("session-row").filter({ has: page.locator('[data-holder="terminal"]') }).first()
      await expect(heldRow, "the row has left its working section, whose move would close its menu").not.toHaveAttribute("data-attention")
      const overflow = await holderOverflow(page)
      expect(overflow.text).toBeLessThanOrEqual(LAYOUT_SLACK_PX)
      expect(overflow.box).toBeLessThanOrEqual(LAYOUT_SLACK_PX)
      await heldRow.locator("..").getByRole("button", { name: /^Actions for / }).click()
      const deleteItem = page.getByRole("menuitem", { name: /^Delete…/ })
      await expect(deleteItem).toHaveAttribute("aria-disabled", "true")
      await expect(deleteItem).toContainText(HELD_IN_TERMINAL)
      await page.keyboard.press("Escape")
    }
  } finally {
    await tui.stop()
    await info.attach("ask-note-tui", { body: tui.screen() + "\n" + tui.stderr(), contentType: "text/plain" })
  }
})

test("a page a TUI tab renders opens in the browser while its snippet still runs", async ({ page }, info) => {
  test.skip(process.platform !== "linux", "The native PTY fixture requires Linux")
  test.skip(info.project.name === "phone", "Artifacts opens beside the chat on desktop only")
  test.setTimeout(120_000 + ARTIFACTS_LIVE_SECONDS * 1000)
  await page.addInitScript((key) => { if (window === window.top) localStorage.setItem(key, "on") }, ARTIFACTS_AUTO_OPEN_KEY)
  const tui = await openHeld(page, info, "artifacts", IMAGE_PROMPT)
  try {
    await expect(page.getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
    await page.getByTestId("prompt").fill(ARTIFACTS_PROMPT)
    await page.getByTestId("prompt").press("Enter")
    for (const version of [1, 2]) {
      await page.getByTestId("permission-card").locator('[data-kind="allow_once"]').click()
      await expect(page.getByTestId("permission-card"), `render ${version} is allowed`).toHaveCount(0)
    }
    const frame = page.getByTestId("media-panel").locator("iframe").contentFrame()
    await expect(frame.locator("#version")).toHaveText("Dashboard version 2", { timeout: ARTIFACTS_LIVE_SECONDS * 1000 })
    expect(await page.locator(LAST_CODE_CARD).last().getAttribute("data-status"), "the page opens while the TUI's snippet still runs").toBe("running")
    await expect(page.getByText(ARTIFACTS_REPLY, { exact: true })).toBeVisible({ timeout: ARTIFACTS_LIVE_SECONDS * 1000 + TUI_TIMEOUT })
  } finally {
    await tui.stop()
    await info.attach("artifacts-tui", { body: tui.screen() + "\n" + tui.stderr(), contentType: "text/plain" })
  }
})

test("Later puts a TUI tab's question off, keeping its pick, and Next and Put aside move between the questions put off", async ({ page }, info) => {
  test.skip(process.platform !== "linux", "The native PTY fixture requires Linux")
  test.setTimeout(120_000)
  const tui = await openHeld(page, info, "ask-later", ASK_LATER_PROMPT)
  try {
    const seat = page.getByTestId("attention-seat")
    const shown = seat.locator("[data-shown=true]")
    const aside = page.getByTestId("asks-aside")
    await expect(seat.getByText(ASK_REGION.question, { exact: true })).toBeVisible()
    await seat.getByRole("radio").nth(1).check()
    await shown.getByRole("button", { name: MORE_ASK_ACTIONS, exact: true }).click()
    await page.getByRole("menu").getByTestId("ask-later").click()
    await expect(page.getByText(ASK_LATER_REPLY, { exact: true })).toBeVisible()
    await expect(shown.getByText(ASK_RELEASE.question, { exact: true })).toBeVisible()
    await expect(seat.getByText(DEFERRED_QUESTION, { exact: true })).toBeVisible()
    await expect(aside).toContainText(asideText(1))

    await shown.getByRole("button", { name: NEXT, exact: true }).click()
    await expect(shown.getByText(ASK_REGION.question, { exact: true })).toBeVisible()
    await expect(shown.getByRole("radio").nth(1)).toBeChecked()
    await expect(aside).toHaveCount(0)
    await shown.getByRole("button", { name: NEXT, exact: true }).click()
    await expect(shown.getByText(ASK_RELEASE.question, { exact: true })).toBeVisible()

    await shown.getByRole("button", { name: PUT_ASIDE, exact: true }).click()
    await expect(aside).toContainText(asideText(2))
    await expect(seat).toHaveCount(0)
    await aside.getByRole("button", { name: SHOW_ASIDE, exact: true }).click()
    await expect(shown.getByText(ASK_RELEASE.question, { exact: true })).toBeVisible()
  } finally {
    await tui.stop()
    await info.attach("ask-later-tui", { body: tui.screen() + "\n" + tui.stderr(), contentType: "text/plain" })
  }
})

test("an ask's keys put it off from the composer, put it aside, write a note, and stop the agent with the note kept", async ({ page }, info) => {
  test.skip(process.platform !== "linux", "The native PTY fixture requires Linux")
  test.skip(info.project.name === "phone", "A phone has no keyboard for the ask's keys")
  test.setTimeout(120_000)
  const tui = await openHeld(page, info, "ask-keys", ASK_KEYS_PROMPT)
  try {
    const seat = page.getByTestId("attention-seat")
    const shown = seat.locator("[data-shown=true]")
    const aside = page.getByTestId("asks-aside")
    const input = page.getByTestId("prompt")
    await expect(seat.getByText(ASK_REGION.question, { exact: true })).toBeVisible()
    await input.focus()
    await page.keyboard.press("F4")
    await expect(aside).toContainText(asideText(1))
    await expect(shown.getByText(ASK_RELEASE.question, { exact: true })).toBeVisible()

    await aside.getByRole("button", { name: SHOW_ASIDE, exact: true }).click()
    await expect(shown.getByText(ASK_REGION.question, { exact: true })).toBeVisible()
    await shown.getByRole("radio").first().focus()
    await page.keyboard.press("Escape")
    await expect(aside).toContainText(asideText(1))
    await expect(shown.getByText(ASK_RELEASE.question, { exact: true })).toBeVisible()

    await shown.getByRole("radio").first().check()
    await page.keyboard.press("Alt+N")
    await expect(shown.getByTestId("ask-note")).toBeFocused()
    await page.keyboard.type(STOP_NOTE)
    await page.keyboard.press("Escape")
    await expect(shown.getByTestId("ask-note")).toHaveCount(0)
    await expect(shown.getByTestId("ask-note-toggle")).toHaveText(EDIT_NOTE)
    await expect(shown.getByTestId("ask-note-toggle")).toBeFocused()
    await page.keyboard.press("Alt+S")
    await expect(input).toHaveValue(STOP_NOTE)
    await expect(seat.getByText(ASK_RELEASE.question, { exact: true })).toHaveCount(0)
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")

    await input.fill(AFTER_COMPACT_PROMPT)
    await input.press("Enter")
    await expect(page.getByText(AFTER_COMPACT_REPLY, { exact: true })).toBeVisible()
    const told = await toolResultsAt(ASK_KEYS_PROMPT, AFTER_COMPACT_REPLY)
    expect(told).toHaveLength(2)
    expect(told!.filter((result) => result.includes(STOP_NOTE))).toEqual([])
  } finally {
    await tui.stop()
    await info.attach("ask-keys-tui", { body: tui.screen() + "\n" + tui.stderr(), contentType: "text/plain" })
  }
})
