import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { LINK_VARIABLE } from "./slow-link"

/** Half the round trip the page adds to its terminal sockets, unless a slow
 * link already delays them. */
const HALF_RTT_MS = process.env[LINK_VARIABLE] === undefined ? 150 : 0
const PREDICTION = ".terminal-prediction"

interface Wire {
  output: string
  echoAcks: number
  pongs: number
  predictions: { char: string; outputLength: number }[]
}

type WireWindow = Window & { wire: Wire }

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(runtime.project)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
}

const wire = (page: Page) => page.evaluate(() => structuredClone((window as unknown as WireWindow).wire))

/** Types `text`, then Enter if `enter`, and waits for the server's next echo ack. */
async function typeEchoed(page: Page, text: string, enter = false) {
  const before = (await wire(page)).echoAcks
  await page.keyboard.type(text)
  if (enter) await page.keyboard.press("Enter")
  await expect.poll(async () => (await wire(page)).echoAcks).toBeGreaterThan(before)
}

test("typing shows before the echo on a slow link, and never at a prompt that hides it", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers prediction")
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await page.addInitScript((delay) => {
    const state: Wire = { output: "", echoAcks: 0, pongs: 0, predictions: [] }
    ;(window as unknown as WireWindow).wire = state
    const decoder = new TextDecoder()
    const NativeSocket = WebSocket
    window.WebSocket = class extends NativeSocket {
      private readonly terminal: boolean
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols)
        this.terminal = String(url).includes("/terminals/")
        if (!this.terminal) return
        super.addEventListener("message", (event: MessageEvent) => {
          setTimeout(() => {
            const frame = new Uint8Array(event.data as ArrayBuffer)
            const body = decoder.decode(frame.subarray(1))
            if (frame[0] === 1) state.output += body
            else if (body.includes('"echoAck"')) state.echoAcks++
            else if (body.includes('"pong"')) state.pongs++
          }, delay)
        })
      }
      override addEventListener(type: string, listener: EventListenerOrEventListenerObject, options?: boolean | AddEventListenerOptions) {
        if (!this.terminal || type !== "message" || typeof listener !== "function") return super.addEventListener(type, listener, options)
        super.addEventListener(type, (event) => setTimeout(() => listener.call(this, event), delay), options)
      }
      override send(data: Parameters<WebSocket["send"]>[0]) {
        if (this.terminal) setTimeout(() => super.send(data), delay)
        else super.send(data)
      }
    }
    new MutationObserver((mutations) => {
      for (const mutation of mutations) {
        const target = mutation.target
        if (target instanceof HTMLElement && target.matches(".terminal-prediction") && target.textContent) {
          state.predictions.push({ char: target.textContent, outputLength: state.output.length })
        }
      }
    }).observe(document, { subtree: true, attributes: true, attributeFilter: ["class"] })
  }, HALF_RTT_MS)
  await signIn(page)
  await page.getByRole("button", { name: "New tab", exact: true }).click()
  await page.getByTestId("new-terminal").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  await expect.poll(async () => (await wire(page)).pongs).toBeGreaterThan(0)

  await typeEchoed(page, "7")
  const before = (await wire(page)).output.length
  await page.keyboard.type("8")
  await expect.poll(async () => (await wire(page)).predictions.some((shown) => shown.char === "8")).toBe(true)
  const { output, predictions } = await wire(page)
  const shownAt = predictions.find((shown) => shown.char === "8")!.outputLength
  expect(output.slice(before, shownAt)).not.toContain("8")
  await expect(page.locator(PREDICTION)).toHaveCount(0)

  await page.keyboard.press("Control+u")
  await typeEchoed(page, "stty -echo; read hidden; stty echo", true)
  const shownBefore = (await wire(page)).predictions.length
  await typeEchoed(page, "secret")
  expect((await wire(page)).predictions.length).toBe(shownBefore)
  await typeEchoed(page, "", true)

  await page.getByTestId("terminal-tab").click({ button: "right" })
  await page.getByRole("menuitem", { name: "Local echo", exact: true }).click()
  await page.getByRole("menuitemradio", { name: "Never", exact: true }).click()
  await expect(page.getByRole("menu")).toHaveCount(0)
  await page.getByTestId("terminal-screen").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  const shownBeforeNever = (await wire(page)).predictions.length
  await typeEchoed(page, "9")
  await typeEchoed(page, "0")
  expect((await wire(page)).predictions.length).toBe(shownBeforeNever)

  await page.getByTestId("close-terminal").click()
  await expect(page.getByTestId("terminal-tab")).toHaveCount(0)
  expect(errors).toEqual([])
})
