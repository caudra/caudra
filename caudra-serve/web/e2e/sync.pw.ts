import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

const COMMAND = "echo sync-$((6*7))"
const OUTPUT = "sync-42"
const TITLE = "sync title"
/** The wire's tags: a control message, a frame's last part, a frame's part
 * that more follow, and the bytes of a frame's header. */
const TAGS = { control: 0, frame: 2, framePart: 3, frameHeader: 13 }

interface Wire {
  hellos: { mode: string }[]
  acks: number[]
  frames: string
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

test("a terminal set to the latest screen asks for sync, draws its frames, and acks them", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers screen updates")
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await page.addInitScript((tags) => {
    const state: Wire = { hellos: [], acks: [], frames: "" }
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
          const frame = new Uint8Array(event.data as ArrayBuffer)
          if (frame[0] === tags.frame || frame[0] === tags.framePart) state.frames += decoder.decode(frame.subarray(tags.frameHeader))
        })
      }
      override send(data: Parameters<WebSocket["send"]>[0]) {
        if (this.terminal && data instanceof Uint8Array && data[0] === tags.control) {
          const control = JSON.parse(decoder.decode(data.subarray(1)))
          if ("hello" in control) state.hellos.push(control.hello)
          if ("ack" in control) state.acks.push(control.ack)
        }
        super.send(data)
      }
    }
  }, TAGS)
  await signIn(page)
  await page.getByRole("button", { name: "New tab", exact: true }).click()
  await page.getByTestId("new-terminal").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  await expect(page.getByTestId("terminal-sync")).toHaveCount(0)

  await page.getByTestId("terminal-tab").click({ button: "right" })
  await page.getByRole("menuitem", { name: "Screen updates", exact: true }).click()
  await page.getByRole("menuitemradio", { name: "Latest screen", exact: true }).click()
  await expect(page.getByRole("menu")).toHaveCount(0)
  await expect(page.getByTestId("terminal-sync")).toBeVisible()
  await expect.poll(async () => (await wire(page)).hellos.map((hello) => hello.mode)).toEqual(["raw", "sync"])
  await page.getByTestId("terminal-screen").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()

  await page.keyboard.type(COMMAND)
  await page.keyboard.press("Enter")
  await expect.poll(async () => (await wire(page)).frames).toContain(OUTPUT)
  await page.keyboard.type(`printf '\\033]2;${TITLE}\\007'`)
  await page.keyboard.press("Enter")
  await expect(page.getByTestId("terminal-tab")).toContainText(TITLE)
  const { acks } = await wire(page)
  expect(acks.length).toBeGreaterThan(0)

  await page.getByTestId("close-terminal").click()
  await expect(page.getByTestId("terminal-tab")).toHaveCount(0)
  expect(errors).toEqual([])
})
