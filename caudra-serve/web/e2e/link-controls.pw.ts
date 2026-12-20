import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { expect, test, type Locator, type Page } from "@playwright/test"

import { lastLogged, loggedSince } from "./actions"
import { trayRows } from "./queue"
import { heldBy, startTui, watchLinkStatuses, type Tui } from "./tui"
import { targetKey } from "../client/src/nodes/routing"
import { HOLD_PROMPT, HOLD_STATUS, IMAGE_PROMPT, IMAGE_REPLY, NODE_NOTE, NODE_NOTE_TEXT, NODE_PROMPT, NODE_REPLY, TUI_IMAGE_PROMPT, TUI_JPEG } from "./model"

const exec = promisify(execFile)
const DEVICE_TOKEN = "caudra-device-token"
const TUI_TIMEOUT = 30_000
const ALT_SCREEN = "\x1b[?1049h"
const PRIVATE_CHIP = "ADE · private"
const MIN_TOUCH_TARGET = 44
const REVIEW_APPROVAL = "Review"
const TURN_ACTIONS = /^Actions for prompt · /
const QUEUED_IN_TUI = "Queued in the TUI while a run goes."

interface Instance { instance: string; pid: number }

/** The link instances the serve's nodes list for the process `pid`. */
async function instancesOf(page: Page, pid: number): Promise<string[]> {
  const nodes: { instances: Instance[] }[] = await page.evaluate(async (key) => (await fetch("/api/nodes", { headers: { Authorization: `Bearer ${localStorage.getItem(key)}` } })).json(), DEVICE_TOKEN)
  return nodes.flatMap((node) => node.instances).filter((instance) => instance.pid === pid).map((instance) => instance.instance)
}

/** What the serve tells this device of the session `id`: its detail's status, the held
 * sessions and the projects. */
function served(page: Page, id: string) {
  return page.evaluate(async ({ id, key }) => {
    const headers = { Authorization: `Bearer ${localStorage.getItem(key)}` }
    const detail = await fetch(`/api/n/self/sessions/${id}`, { headers })
    const held = await fetch("/api/n/self/sessions/held", { headers }).then((response) => response.json())
    const projects = await fetch("/api/n/self/projects", { headers }).then((response) => response.json())
    return { detail: detail.status, held, projects }
  }, { id, key: DEVICE_TOKEN })
}

test("a same-state TUI accepts linked control, hides private tabs, and offers Move to server after unlinking", async ({ page }, info) => {
  test.skip(process.platform !== "linux", "The native PTY fixture requires Linux")
  test.setTimeout(90_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await watchLinkStatuses(page)
  const sockets: { url: string; methods: string[] }[] = []
  page.on("websocket", (socket) => {
    const observed = { url: socket.url(), methods: [] as string[] }
    sockets.push(observed)
    socket.on("framesent", ({ payload }) => {
      const message = JSON.parse(payload.toString())
      if (typeof message.method === "string") observed.methods.push(message.method)
    })
  })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  const root = join(runtime.project, `linked-tui-${info.project.name}`)
  const tui = await startTui(
    runtime,
    root,
    join(process.env.E2E_ARTIFACTS!, `tui-config-${info.project.name}`),
    ["--permission-mode", "ask", "--prompt", IMAGE_PROMPT],
  )
  try {
    await expect.poll(tui.stderr, { timeout: TUI_TIMEOUT }).toMatch(/PTY_PID=\d+/)
    const pid = Number(tui.stderr().match(/PTY_PID=(\d+)/)![1])
    const owner = () => heldBy(page, pid)
    await expect.poll(owner, { timeout: TUI_TIMEOUT }).toMatchObject({ holder: "terminal", held_by: { pid, kind: "tui" } })
    const status = (await owner())!
    expect(status.node).not.toBe("self")
    expect(status.held_by!.node).toBe(status.node)
    const nodes = await page.evaluate(async (key) => (await fetch("/api/nodes", { headers: { Authorization: `Bearer ${localStorage.getItem(key)}` } })).json(), DEVICE_TOKEN)
    expect(nodes).toContainEqual(expect.objectContaining({ id: status.node, kind: "local", instances: expect.arrayContaining([
      expect.objectContaining({ instance: status.held_by!.instance, pid, process_kind: "tui", policy: expect.objectContaining({ allow_new_sessions: false }) }),
    ]) }))

    await page.goto(`/sessions/${status.session}`)
    await expect(page.getByTestId("prompt")).toBeVisible()
    await expect(page.getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
    await expect(page.getByTestId("held-banner")).toHaveCount(0)
    tui.command("/link status")
    await expect.poll(tui.screen).toContain("ADE · 1 client")
    tui.process.stdin!.write("\x1b")
    await page.getByTestId("prompt").fill(NODE_PROMPT)
    await page.getByTestId("send").click()
    const approval = page.getByTestId("permission-card")
    await expect(approval).toBeVisible()
    if (info.project.use.hasTouch) {
      for (const target of [page.getByRole("button", { name: REVIEW_APPROVAL, exact: true }), approval.locator('[data-kind="allow_once"]'), page.getByRole("button", { name: TURN_ACTIONS }).last()]) {
        const box = (await target.boundingBox())!
        expect.soft(Math.min(box.width, box.height), await target.evaluate((element) => element.outerHTML.slice(0, 160))).toBeGreaterThanOrEqual(MIN_TOUCH_TARGET)
      }
    } else {
      const allow = approval.locator('[data-kind="allow_once"]')
      const sizes = async () => [await allow.evaluate((element) => element.getBoundingClientRect().width), await page.getByTestId("attention-seat").evaluate((element) => element.getBoundingClientRect().height)]
      const unhinted = await sizes()
      await page.keyboard.press("Shift")
      await allow.focus()
      await expect.poll(() => allow.evaluate((element) => getComputedStyle(element, "::after").content)).toBe('"1"')
      expect.soft(await sizes(), "a digit hint moves nothing").toEqual(unhinted)
    }
    await approval.locator('[data-kind="allow_once"]').click()
    await expect(page.getByText(NODE_REPLY, { exact: true })).toBeVisible()
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
    expect(await readFile(join(root, NODE_NOTE), "utf8")).toBe(NODE_NOTE_TEXT)
    await expect.poll(tui.screen).toContain(NODE_PROMPT)
    expect(sockets.flatMap((socket) => socket.methods)).not.toContain("_caudra/session/read")
    const route = sockets.find((socket) => socket.methods.includes("session/prompt"))!
    expect(new URL(route.url).searchParams.get("node")).toBe(status.node)
    expect(new URL(route.url).searchParams.get("session")).toBe(status.session)
    expect(new URL(route.url).searchParams.has("instance")).toBe(false)
    await expect(page.getByTestId("held-banner")).toHaveCount(0)

    const row = page.locator(`[data-testid="session-row"][data-session-id="${status.session}"]`)
    const phone = info.project.name === "phone"
    if (phone) await page.getByRole("button", { name: "Toggle Sidebar", exact: true }).click()
    await expect(row).toBeVisible()
    tui.command("/link private")
    await expect.poll(() => page.evaluate((id) => window.linkStatuses[id], status.session)).toBeUndefined()
    await expect(row).toHaveCount(0)
    const hidden = await served(page, status.session)
    expect(hidden.detail).toBe(404)
    expect(hidden.held).not.toContainEqual(expect.objectContaining({ id: status.session }))
    expect(JSON.stringify(hidden.projects)).not.toContain(status.session)
    if (phone) await page.keyboard.press("Escape")
    await page.goto(`/sessions/${status.session}`)
    await expect(page.getByTestId("held-banner")).toHaveCount(0)
    await expect(page.getByText(IMAGE_REPLY, { exact: true })).toHaveCount(0)

    let drawnSinceReload = ""
    tui.process.stdout!.on("data", (bytes) => { drawnSinceReload += bytes.toString() })
    tui.command("/reload")
    const redrawn = () => drawnSinceReload.slice(Math.max(drawnSinceReload.lastIndexOf(ALT_SCREEN), 0))
    await expect.poll(() => drawnSinceReload.includes(ALT_SCREEN) && redrawn().includes(PRIVATE_CHIP), { timeout: TUI_TIMEOUT }).toBe(true)
    const relinked = async () => (await instancesOf(page, pid)).find((instance) => instance !== status.held_by!.instance)
    await expect.poll(relinked, { timeout: TUI_TIMEOUT }).toBeDefined()
    const reloaded = (await relinked())!
    expect(await page.evaluate((id) => window.linkStatuses[id], status.session)).toBeUndefined()
    const reloadedHidden = await served(page, status.session)
    expect(reloadedHidden.detail).toBe(404)
    expect(reloadedHidden.held).not.toContainEqual(expect.objectContaining({ id: status.session }))
    expect(JSON.stringify(reloadedHidden.projects)).not.toContain(status.session)
    await page.goto(`/sessions/${status.session}`)
    await expect(page.getByTestId("held-banner")).toHaveCount(0)
    await expect(page.getByText(IMAGE_REPLY, { exact: true })).toHaveCount(0)

    const loads = () => sockets.filter((socket) => new URL(socket.url).searchParams.get("session") === status.session && socket.methods.includes("session/load")).length
    const loadedBefore = loads()
    tui.command("/link public")
    await expect.poll(owner).toMatchObject({ session: status.session, held_by: { pid } })
    expect((await owner())!.held_by!.instance).toBe(reloaded)
    await page.goto(`/sessions/${status.session}`)
    await expect(page.getByText(NODE_REPLY, { exact: true })).toBeVisible()
    await expect
      .poll(loads)
      .toBeGreaterThan(loadedBefore)

    const beforeOff = await lastLogged(page)
    tui.command("/link off")
    await expect.poll(() => page.evaluate((id) => window.linkStatuses[id], status.session)).toMatchObject({ node: "self", holder: "terminal" })
    const fallback = await page.evaluate((id) => window.linkStatuses[id], status.session)
    expect(fallback!.held_by).toBeUndefined()
    const linkedKey = targetKey({ node: status.held_by!.node, session: status.session })
    const held = page.getByTestId("held-banner")
    await expect(held).toContainText(`TUI (pid ${pid})`)
    await expect
      .poll(async () => (await loggedSince(page, beforeOff)).map((entry) => entry.msg))
      .toContainEqual(expect.objectContaining({ type: "SocketClosed", key: linkedKey }))
    const afterOff = (await loggedSince(page, beforeOff)).flatMap((entry) => entry.effects)
    expect(afterOff).not.toContainEqual(expect.objectContaining({ type: "OpenSocket", key: linkedKey }))
    expect(afterOff).not.toContainEqual(expect.objectContaining({ type: "StartTimer", then: { type: "RetryElapsed", key: linkedKey } }))

    await page.goto(`/sessions/${status.session}`)
    await expect(held).toContainText(`TUI (pid ${pid})`)
    await expect(page.getByTestId("prompt")).toBeDisabled()
    await expect(page.getByText(IMAGE_REPLY, { exact: true })).toHaveCount(0)
    await expect(page.getByTestId("take-over-now")).toBeVisible()
    await page.getByTestId("take-over").click()
    await expect(held).toHaveCount(0)
    await expect(page.getByTestId("prompt")).toBeEnabled()
    await expect(page.getByText(NODE_REPLY, { exact: true })).toBeVisible()
    await expect.poll(() => page.evaluate((id) => window.linkStatuses[id], status.session)).toMatchObject({ node: "self", holder: "server" })
    expect(sockets.flatMap((socket) => socket.methods)).not.toContain("_caudra/session/read")
    expect(sockets.flatMap((socket) => socket.methods)).not.toContain("_caudra/session/unfollow")
  } finally {
    await tui.stop()
    await info.attach("native-tui", { body: tui.screen() + "\n" + tui.stderr(), contentType: "text/plain" })
  }
})

async function expectJpeg(stage: Locator) {
  await expect.poll(() => stage.locator("canvas").evaluate((canvas: HTMLCanvasElement) => {
    const [red, , blue] = canvas.getContext("2d")!.getImageData(0, 0, 1, 1).data
    return [canvas.width, canvas.height, red > blue]
  })).toEqual([1080, 960, true])
}

test("a linked TUI shows its viewed image before the turn ends", async ({ page }, info) => {
  test.skip(process.platform !== "linux", "The native PTY fixture requires Linux")
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await watchLinkStatuses(page)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  const root = join(runtime.project, `image-tui-${info.project.name}`)
  await mkdir(root, { recursive: true })
  const image = await page.evaluate((large) => {
    const canvas = document.createElement("canvas")
    canvas.width = 1080
    canvas.height = 960
    const context = canvas.getContext("2d")!
    const step = large ? 2 : 19
    for (let x = 0; x < canvas.width; x += step) {
      context.fillStyle = x % (step * 2) ? "#15217e" : "#ce500e"
      context.fillRect(x, 0, step, canvas.height)
    }
    return canvas.toDataURL("image/jpeg").split(",")[1]
  }, info.project.name === "phone")
  await writeFile(join(root, TUI_JPEG), Buffer.from(image, "base64"))
  const active: Tui[] = []
  const start = async (name: string, prompt: string) => {
    const tui = await startTui(runtime, root, join(process.env.E2E_ARTIFACTS!, `${name}-${info.project.name}`), ["--prompt", prompt])
    active.push(tui)
    await expect.poll(tui.stderr, { timeout: TUI_TIMEOUT }).toMatch(/PTY_PID=\d+/)
    const pid = Number(tui.stderr().match(/PTY_PID=(\d+)/)![1])
    await expect.poll(() => heldBy(page, pid), { timeout: TUI_TIMEOUT }).toMatchObject({ holder: "terminal" })
    return (await heldBy(page, pid))!
  }
  try {
    const first = await start("first-config", IMAGE_PROMPT)
    const second = await start("image-config", TUI_IMAGE_PROMPT)
    expect(second.node).toBe(first.node)
    const reads: URL[] = []
    const media = /\/api\/n\/[^/]+\/media\/[a-f0-9]{64}(?:\?|$)/
    page.on("request", (request) => {
      if (request.method() === "GET" && media.test(request.url())) reads.push(new URL(request.url()))
    })
    await page.goto(`/sessions/${second.session}`)
    await expect(page.getByText(HOLD_STATUS, { exact: true })).toBeVisible()
    const call = page.locator('[data-tool="view_image"]')
    const toggle = call.locator(".tool-toggle")
    if (await toggle.getAttribute("aria-expanded") === "false") await toggle.click()
    const thumbnail = call.locator("img")
    await expect.poll(() => thumbnail.evaluate((img: HTMLImageElement) => [img.naturalWidth, img.naturalHeight])).toEqual([1080, 960])
    await thumbnail.click()
    await expectJpeg(page.getByRole("dialog"))
    await page.getByRole("button", { name: "Open in Artifacts" }).click()
    const panel = page.getByTestId("media-panel")
    await expectJpeg(panel)
    expect(reads).toHaveLength(1)
    expect(reads[0].pathname).toContain(`/n/${second.held_by!.node}/`)
    expect(reads[0].searchParams.get("session")).toBe(second.session)
    expect(reads[0].searchParams.get("in_session")).toBe(second.session)
    await fetch(`${runtime.modelOrigin}/release`, { method: "POST" })
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
    let attempts = 0
    await page.route(media, (route) => {
      if (route.request().method() !== "GET") return route.continue()
      attempts++
      if (attempts === 1) return route.abort("connectionreset")
      if (attempts === 2) return route.fulfill({ status: 502, body: "Bad Gateway" })
      return route.continue()
    })
    await page.reload()
    await expectJpeg(panel)
    expect(attempts).toBe(3)
  } finally {
    await fetch(`${runtime.modelOrigin}/release`, { method: "POST" })
    await Promise.all(active.map((tui) => tui.stop()))
  }
})

test("a prompt queued in a linked TUI shows in the browser's queue tray", async ({ page }, info) => {
  test.skip(process.platform !== "linux", "The native PTY fixture requires Linux")
  test.setTimeout(90_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await watchLinkStatuses(page)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  const tui = await startTui(
    runtime,
    join(runtime.project, `queued-tui-${info.project.name}`),
    join(process.env.E2E_ARTIFACTS!, `queued-tui-config-${info.project.name}`),
    ["--prompt", HOLD_PROMPT],
  )
  try {
    await expect.poll(tui.stderr, { timeout: TUI_TIMEOUT }).toMatch(/PTY_PID=\d+/)
    const pid = Number(tui.stderr().match(/PTY_PID=(\d+)/)![1])
    await expect.poll(() => heldBy(page, pid), { timeout: TUI_TIMEOUT }).toMatchObject({ holder: "terminal", held_by: { pid, kind: "tui" } })
    await page.goto(`/sessions/${(await heldBy(page, pid))!.session}`)
    await expect(page.getByText(HOLD_STATUS, { exact: true })).toBeVisible()

    tui.command(QUEUED_IN_TUI)
    const queued = (await trayRows(page, info.project.name === "phone")).filter({ hasText: QUEUED_IN_TUI })
    await expect(queued).toHaveAttribute("data-lane", "queue")
  } finally {
    await fetch(`${runtime.modelOrigin}/release`, { method: "POST" })
    await tui.stop()
    await info.attach("queued-tui", { body: tui.screen() + "\n" + tui.stderr(), contentType: "text/plain" })
  }
})
