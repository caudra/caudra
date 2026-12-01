import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { createHash } from "node:crypto"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { finger } from "./finger"
import {
  IMAGE_PROMPT,
  IMAGE_REPLY,
  MEDIA_CHILD_ALT,
  MEDIA_CHILD_LABEL,
  MEDIA_CHILD_PROMPT,
  MEDIA_CHILD_REPLY,
  MEDIA_CHILD_STARTED,
  MEDIA_FIXTURE,
  MEDIA_PROMPT,
  MEDIA_REPLY,
  MEDIA_SIDE_ANSWER,
  MEDIA_SIDE_QUESTION,
  PREVIEW_SVG,
  previewWav
} from "./model"
import { backToLatest, closeConversation, delegationCard, openConversation, revealEarlier } from "./timeline"
import { chatAction } from "./menus"
import { NEAR_MARGIN } from "../src/chat/near"
import { startSession } from "./actions"
import { pdfFile } from "./pdf"

/** Rows enough to push the image far out of what the timeline draws. */
const FILLER_ROWS = 120
/** Within the timeline's loading margin. */
const NEAR_GAP_PX = Number.parseInt(NEAR_MARGIN) / 2
const OPEN_IMAGE = "Open image: "
const ATTACHED_IMAGE = `${OPEN_IMAGE}Attached image`
/** Past two of the viewer's 64 KiB ranges, so it reads the PDF in ranges. */
const RANGED_PDF_BYTES = 320_000
const PDF_PAGES = ["Caudra media review", "Second page: ranges and search"].map((heading, index) => ({
  lines: [heading, `Selectable PDF text. Page ${index + 1}.`]
}))

interface MediaWindow extends Window {
  mediaSocket: WebSocket
}

async function expandMedia(scope: Page | Locator) {
  for (const group of await scope.getByTestId("work-group").all()) {
    const button = group.getByRole("button").first()
    if ((await button.getAttribute("aria-expanded")) === "false") await button.click()
  }
  for (const card of await scope.getByTestId("tool-card").all()) {
    const button = card.getByRole("button").first()
    if ((await button.getAttribute("aria-expanded")) === "false") await button.click()
  }
  for (const toggle of await scope
    .locator('[data-tool="code"] [data-testid="nested-call"] .tool-toggle[aria-expanded="false"]')
    .all())
    await toggle.click()
}

/**
 * Puts the file at `path` in the media store, named by a saved session of its own as an unsent
 * attachment. The media routes open a stored file only for what a saved session names in a typed
 * place, and a row the running session's writer never rewrites keeps its version honest.
 */
async function storeMedia(runtime: { env: NodeJS.ProcessEnv }, path: string, mediaType: string) {
  await promisify(execFile)("python3", [
    "-c",
    `import hashlib,json,pathlib,sqlite3,sys\nroot=pathlib.Path(sys.argv[1]); data=pathlib.Path(sys.argv[2]).read_bytes(); h=hashlib.sha256(data).hexdigest()\ndb=next(root.rglob('caudra.db')); dest=db.parent/'media'/'sha256'/h[:2]/h[2:]; dest.parent.mkdir(parents=True,exist_ok=True,mode=0o700); dest.write_bytes(data)\ndraft=json.dumps([{'type':'media','media_type':sys.argv[3],'sha256':h,'bytes':len(data)}])\ncon=sqlite3.connect(db); con.execute("INSERT INTO sessions (id,format_version,title,cwd,model,created_at,updated_at,token_usage,metadata,workspace_binding,workspace_source,workspace_authority,workspace_principal,workspace_project,workspace_cursor) SELECT randomblob(16),format_version,'Stored media fixture',cwd,model,created_at,updated_at,token_usage,json_set(metadata,'$.input_draft_images',json(?)),workspace_binding,workspace_source,workspace_authority,workspace_principal,workspace_project,workspace_cursor FROM sessions ORDER BY updated_at DESC LIMIT 1",(draft,)); con.commit(); con.close()`,
    runtime.env.XDG_STATE_HOME!,
    path,
    mediaType
  ])
}

/** Opens a new session in the runtime's project, keeping its ACP socket on `window.mediaSocket`. */
async function openSession(page: Page, runtime: { binary: string; env: NodeJS.ProcessEnv; project: string }) {
  await page.addInitScript(() => {
    const NativeSocket = WebSocket
    window.WebSocket = class extends NativeSocket {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols)
        if (String(url).endsWith("/api/acp?node=self")) (window as unknown as MediaWindow).mediaSocket = this
      }
    }
  })
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], {
    env: runtime.env,
    cwd: runtime.project
  })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
  const input = page.getByTestId("prompt")
  await expect(input).toBeVisible()
  return input
}

test("images, range PDFs, and real sandboxed HTML survive replay", async ({
  page,
  context
}, info) => {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const errors: string[] = []
  const external: string[] = []
  const ranges: string[] = []
  const tickets: string[] = []
  const playbackRanges: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("console", (message) => {
    if (
      message.type() === "error" &&
      /Content Security Policy|violates.*directive/i.test(message.text())
    )
      errors.push(message.text())
  })
  context.on("request", (request) => {
    if (new URL(request.url()).origin !== runtime.origin) external.push(request.url())
    if (request.headers().range) ranges.push(request.headers().range)
    if (request.url().includes("/frame?")) tickets.push(request.url())
  })
  page.on("response", (response) => {
    if (response.url().includes("/play?") && response.status() === 206 && response.request().headers().range)
      playbackRanges.push(response.url())
  })
  const input = await openSession(page, runtime)
  const images = await input.evaluate((element) => {
    const output: string[] = []
    for (let image = 0; image < 2; image++) {
      const canvas = document.createElement("canvas")
      canvas.width = 720
      canvas.height = 420
      const context = canvas.getContext("2d")!
      context.fillStyle = image ? "#253952" : "#184f46"
      context.fillRect(0, 0, 720, 420)
      context.fillStyle = "#eef4ee"
      context.font = "bold 36px sans-serif"
      context.fillText(image ? "Session memory" : "Build throughput", 40, 65)
      for (let bar = 0; bar < 7; bar++) {
        context.fillStyle = image ? "#a5bcdf" : "#b1dfc6"
        context.fillRect(40 + bar * 90, 360 - 30 * (bar + 1), 55, 30 * (bar + 1))
      }
      const data = canvas.toDataURL("image/png").split(",")[1]
      output.push(data)
      const transfer = new DataTransfer()
      transfer.items.add(
        new File(
          [Uint8Array.from(atob(data), (char) => char.charCodeAt(0))],
          `chart-${image}.png`,
          { type: "image/png" }
        )
      )
      element.dispatchEvent(
        new ClipboardEvent("paste", { clipboardData: transfer, bubbles: true, cancelable: true })
      )
    }
    return output
  })
  await writeFile(join(runtime.project, MEDIA_FIXTURE), Buffer.from(images[0], "base64"))
  await input.fill(MEDIA_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(MEDIA_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  const promptImage = page
    .getByTestId("user-message")
    .filter({ hasText: MEDIA_PROMPT })
    .getByRole("button", { name: ATTACHED_IMAGE })
    .first()
  const openPromptImage = async () => {
    await revealEarlier(page, promptImage)
    await promptImage.scrollIntoViewIfNeeded()
    await expect(promptImage.locator("img")).toBeVisible()
    await expect(promptImage.locator(".media-placeholder")).toHaveCount(0)
    await promptImage.click()
  }
  await openPromptImage()
  const dialog = page.getByRole("dialog", { name: "Attached image", exact: true })
  await expect(dialog.getByRole("button", { name: "Download", exact: true })).toBeEnabled()
  await dialog.getByRole("button", { name: "Zoom in", exact: true }).click()
  await expect(dialog).toContainText("125%")
  await dialog.getByRole("button", { name: "Fit", exact: true }).click()
  await page.keyboard.press("ArrowRight")
  await expect(dialog).toContainText("2 / 3")
  await expect(dialog.getByRole("button", { name: "Download", exact: true })).toBeEnabled()
  if (info.project.name === "phone") {
    const box = (await page.getByTestId("image-stage").boundingBox())!
    const session = await context.newCDPSession(page)
    const points = (distance: number) => [
      { x: box.x + box.width / 2 - distance, y: box.y + box.height / 2, id: 1 },
      { x: box.x + box.width / 2 + distance, y: box.y + box.height / 2, id: 2 }
    ]
    await session.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: points(40) })
    await session.send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: points(80) })
    await session.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] })
    await expect(dialog).toContainText("200%")
    await dialog.getByRole("button", { name: "Fit", exact: true }).click()
    await session.detach()

    const lightbox = page.getByRole("dialog").filter({ has: page.getByTestId("image-stage") })
    const touch = await finger(page)
    const across = (...xs: number[]) => xs.map(x => [box.x + box.width * x, box.y + box.height / 2] as const)
    await touch.hold(...across(0.8, 0.75, 0.6, 0.45))
    await expect(page.getByTestId("image-peek").and(page.locator('[data-side="next"]'))).toBeInViewport()
    await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-media-lightbox-drag.png`) })
    await touch.move(...across(0.3, 0.2))
    await touch.lift()
    await expect(lightbox).toContainText("3 / 3")
    await touch.hold(...across(0.2, 0.25, 0.4, 0.55, 0.8))
    await touch.lift()
    await expect(dialog).toContainText("2 / 3")
    await touch.detach()
  }
  const download = page.waitForEvent("download")
  await dialog.getByRole("button", { name: "Download", exact: true }).click()
  expect((await download).suggestedFilename()).toBe("image.png")
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-media-lightbox.png`)
  })
  await page.keyboard.press("Escape")
  await expect(promptImage).toBeFocused()
  await backToLatest(page)

  const pdf = pdfFile(PDF_PAGES, { bytes: RANGED_PDF_BYTES })
  const hash = createHash("sha256").update(pdf).digest("hex")
  const pdfPath = join(process.env.E2E_ARTIFACTS!, `${info.project.name}-fixture.pdf`)
  await writeFile(pdfPath, pdf)
  await storeMedia(runtime, pdfPath, "application/pdf")
  const attachDocument = () =>
    page.evaluate(
      ({ hash, bytes }) => {
        const socket = (window as unknown as MediaWindow).mediaSocket
        socket.dispatchEvent(
          new MessageEvent("message", {
            data: JSON.stringify({
              jsonrpc: "2.0",
              method: "session/update",
              params: {
                sessionId: decodeURIComponent(location.pathname.split("/").at(-1)!),
                update: {
                  sessionUpdate: "user_message_chunk",
                  messageId: "pdf-fixture",
                  content: { type: "text", text: "Review the stored document." },
                  _meta: {
                    caudra: {
                      documents: [
                        {
                          url: "attachment:media-review",
                          filename: "media-review.pdf",
                          page_count: 2,
                          stored: { sha256: hash, bytes }
                        }
                      ]
                    }
                  }
                }
              }
            })
          })
        )
      },
      { hash, bytes: pdf.length }
    )
  await attachDocument()
  await page.getByRole("button", { name: /media-review.pdf/ }).click()
  const pdfDialog = page.getByRole("dialog", { name: "media-review.pdf", exact: true })
  const shownPdfPage = pdfDialog.locator('[data-testid="pdf-page"][data-current]')
  const pageNumber = pdfDialog.getByRole("spinbutton", { name: "Page number" })
  const pdfPages = pdfDialog.locator(".pdf-stage")
  const thumbnails = pdfDialog.getByRole("navigation", { name: "PDF pages" })
  await expect(shownPdfPage.locator(".textLayer")).toContainText("Caudra media review")
  const thumbnailsButton = pdfDialog.getByRole("button", { name: "Page thumbnails" })
  /** A phone's viewer is too narrow for the strip to open on its own. */
  const narrow = info.project.name === "phone"
  if (narrow) await expect(thumbnailsButton, "the strip stays closed on a narrow screen").toHaveAttribute("aria-pressed", "false")
  else await expect(thumbnails.locator('canvas[data-ready="true"]'), "the strip opens on its own for a PDF of two pages").toHaveCount(2)
  await expect(thumbnails).toHaveCount(narrow ? 0 : 1)
  const zoomIn = pdfDialog.getByRole("button", { name: "Zoom in" })
  await zoomIn.click()
  await zoomIn.click()
  await pdfDialog.getByRole("button", { name: "Next page", exact: true }).click()
  await expect(pageNumber).toHaveValue("2")
  await expect(shownPdfPage.locator(".textLayer")).toContainText("Second page")
  await pdfPages.evaluate((element) => element.scrollTo({ top: 0 }))
  await expect(pageNumber, "scrolling up shows the first page").toHaveValue("1")
  if (!narrow) await expect(thumbnails.getByRole("button", { name: "Go to page 1" })).toHaveAttribute("aria-current", "page")
  await pdfPages.evaluate((element) => element.scrollTo({ top: element.scrollHeight }))
  await expect(pageNumber, "scrolling down shows the second page").toHaveValue("2")
  await pdfPages.evaluate((element) => element.scrollTo({ top: 0 }))
  await expect(pageNumber).toHaveValue("1")
  await pdfDialog.getByRole("button", { name: "Fit", exact: true }).click()

  await pdfPages.focus()
  await page.keyboard.press("ControlOrMeta+f")
  const find = pdfDialog.getByRole("textbox", { name: "Find in PDF" })
  const found = pdfDialog.getByRole("search").getByRole("status")
  await expect(find).toBeFocused()
  await find.fill("page")
  await expect(found).toHaveText("1 of 3")
  await expect(shownPdfPage.locator(".highlight.selected")).toHaveText("Page")
  await find.press("Enter")
  await expect(found).toHaveText("2 of 3")
  await expect(pageNumber).toHaveValue("2")
  await find.press("Shift+Enter")
  await expect(found).toHaveText("1 of 3")
  await expect(pageNumber).toHaveValue("1")
  await find.press("Escape")
  await expect(pdfDialog.getByRole("search")).toHaveCount(0)
  await expect(pdfPages).toBeFocused()
  await expect(pdfDialog.locator(".highlight")).toHaveCount(0)
  await pdfDialog.getByRole("button", { name: "Find in PDF" }).click()
  await expect(find).toBeFocused()
  await find.press("Escape")
  await expect(pdfDialog.getByRole("button", { name: "Find in PDF" })).toBeFocused()

  await thumbnailsButton.click()
  await expect(thumbnails).toHaveCount(narrow ? 1 : 0)
  await page.keyboard.press("Escape")
  await page.getByRole("button", { name: /media-review.pdf/ }).click()
  await expect(shownPdfPage.locator(".textLayer")).toContainText("Caudra media review")
  await expect(thumbnails, "the strip keeps the choice made").toHaveCount(narrow ? 1 : 0)
  if (!narrow) await thumbnailsButton.click()
  await expect(thumbnails.locator('canvas[data-ready="true"]')).toHaveCount(2)
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-media-pdf.png`)
  })
  expect(ranges.length).toBeGreaterThan(0)
  await page.emulateMedia({ media: "print" })
  await expect(shownPdfPage.locator("canvas")).toHaveCSS("visibility", "visible")
  await expect(pdfDialog.locator('[data-testid="pdf-page"]:not([data-current])'), "only the current page prints").toBeHidden()
  await expect(page.locator('[aria-label="Page thumbnails"]')).toHaveCSS("visibility", "hidden")
  await page.emulateMedia({ media: "screen" })
  await page.keyboard.press("Escape")

  for (const [kind, bytes] of [["audio", previewWav()], ["svg", Buffer.from(PREVIEW_SVG)]] as const) {
    const hash = createHash("sha256").update(bytes).digest("hex")
    if (kind === "audio") {
      let first = true
      await page.route(`**/api/n/self/media/${hash}/play-ticket`, async (route) => {
        const response = await route.fetch()
        const ticket = await response.json()
        if (first) ticket.expiresAt = new Date(Date.now() + 3_000).toISOString()
        first = false
        await route.fulfill({ response, json: ticket })
      })
    }
    const fixture = join(process.env.E2E_ARTIFACTS!, `${info.project.name}-stored-${kind}`)
    await writeFile(fixture, bytes)
    await storeMedia(runtime, fixture, kind === "audio" ? "audio/wav" : "image/svg+xml")
    await page.evaluate(({ hash, bytes, kind }) => {
      (window as unknown as MediaWindow).mediaSocket.dispatchEvent(new MessageEvent("message", {
        data: JSON.stringify({ jsonrpc: "2.0", method: "session/update", params: {
          sessionId: decodeURIComponent(location.pathname.split("/").at(-1)!),
          update: { sessionUpdate: "user_message_chunk", messageId: `stored-${kind}`,
            content: { type: kind === "audio" ? "audio" : "image", data: "", mimeType: kind === "audio" ? "audio/wav" : "image/svg+xml", _meta: { caudra: { media: { sha256: hash, bytes } } } }
          }
        } })
      }))
    }, { hash, bytes: bytes.length, kind })
    await page.getByRole("button", { name: `Attached ${kind} ${kind.toUpperCase()}`, exact: true }).click()
    const stored = page.getByRole("dialog", { name: `Attached ${kind}`, exact: true })
    if (kind === "audio") {
      const audio = stored.locator("audio")
      await expect(audio).toHaveAttribute("src", new RegExp(`/f/self/media/${hash}/play\\?ticket=`))
      await expect(audio).toHaveAttribute("preload", "none")
      expect(playbackRanges).toHaveLength(0)
      const original = await audio.getAttribute("src")
      await audio.evaluate((player: HTMLAudioElement) => player.play())
      await expect.poll(() => audio.evaluate((player: HTMLAudioElement) => player.currentTime)).toBeGreaterThan(0)
      await audio.evaluate((player: HTMLAudioElement) => { player.currentTime = 4 })
      await expect.poll(() => audio.evaluate((player: HTMLAudioElement) => player.currentTime)).toBeGreaterThan(4)
      await expect(audio).not.toHaveAttribute("src", original!)
      await expect.poll(() => audio.evaluate((player: HTMLAudioElement) => player.currentTime)).toBeGreaterThan(4)
      await expect(audio).toHaveJSProperty("paused", false)
      await audio.evaluate((player: HTMLAudioElement) => player.pause())
      expect(playbackRanges.length).toBeGreaterThan(0)
    } else {
      const svg = stored.locator("iframe")
      await expect(svg).toHaveAttribute("sandbox", "")
      await expect(svg).not.toHaveAttribute("allow")
      await expect(svg.contentFrame().locator("#styled-bar")).toHaveCSS("fill", "rgb(142, 210, 181)")
      await expect(svg.contentFrame().locator("#classed-bar")).toHaveCSS("fill", "rgb(165, 188, 223)")
    }
    const tokenInUrl = await stored.evaluate((element) => {
      const token = localStorage.getItem("caudra-device-token")!
      return Array.from(element.querySelectorAll("[src],[href]")).some((node) => [node.getAttribute("src"), node.getAttribute("href")].some((url) => url?.includes(token)))
    })
    expect(tokenInUrl).toBe(false)
    await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-media-${kind}.png`) })
    await page.keyboard.press("Escape")
  }

  await expandMedia(page)
  const inline = page.getByTestId("html-preview").first()
  await revealEarlier(page, inline)
  await inline.scrollIntoViewIfNeeded()
  const frame = inline.locator("iframe")
  await expect(frame).toHaveAttribute("sandbox", "allow-scripts")
  await expect(frame.contentFrame().locator("#status")).toHaveText("Script ran")
  await expect(frame.contentFrame().locator("body")).toHaveAttribute("data-storage", "blocked")
  if (info.project.name === "phone") {
    await inline.getByRole("button", { name: "Tap to interact" }).click()
    await frame.contentFrame().getByRole("button", { name: "Add build" }).click()
    await inline.getByRole("button", { name: "Scroll chat" }).click()
  }
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-media-inline.png`)
  })
  const firstTicket = await frame.getAttribute("src")
  await inline.getByRole("button", { name: "Reload preview" }).click()
  await expect(frame).not.toHaveAttribute("src", firstTicket!)
  await expect(frame.contentFrame().locator("#status")).toHaveText("Script ran")
  await inline.getByRole("button", { name: "Open in Artifacts" }).click()
  await expect(page).toHaveURL(/panel=preview&media=[0-9a-f]{64}/)
  const panel = page.getByTestId("media-panel")
  await expect(panel.locator("iframe").contentFrame().locator("#status")).toHaveText("Script ran")
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-media-panel.png`)
  })
  const newTab = context.waitForEvent("page")
  await panel.getByRole("link", { name: "Open preview in new tab" }).click()
  const opened = await newTab
  await expect(
    opened.getByTestId("media-panel").locator("iframe").contentFrame().locator("#status")
  ).toHaveText("Script ran")
  await opened.close()
  const linked = page.url()
  await page.reload()
  await expect(page).toHaveURL(linked)
  await expect(panel.locator("iframe").contentFrame().locator("#status")).toHaveText("Script ran")
  await page.getByRole("button", { name: "Close panel", exact: true }).click()
  await openPromptImage()
  await expect(dialog.getByRole("button", { name: "Download", exact: true })).toBeEnabled()
  await page.keyboard.press("Escape")
  await backToLatest(page)
  await attachDocument()
  await page.getByRole("button", { name: /media-review.pdf/ }).click()
  await expect(shownPdfPage.locator(".textLayer")).toContainText("Caudra media review")
  await page.keyboard.press("Escape")
  await page.goto(`${new URL(page.url()).pathname}?panel=preview&media=${"0".repeat(64)}`)
  await expect(page.getByText("No longer available", { exact: true })).toBeVisible()
  expect(new Set(tickets).size).toBe(tickets.length)
  expect(errors).toEqual([])
  expect(external).toEqual([])
  await writeFile(
    join(process.env.E2E_ARTIFACTS!, `${info.project.name}-media-results.json`),
    JSON.stringify({ errors, external, rangeRequests: ranges.length, playbackRanges: playbackRanges.length, frameLoads: tickets.length })
  )
})

test("timeline images load once they come within the margin of the visible timeline", async ({ page }, info) => {
  const input = await openSession(page, JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8")))
  await input.evaluate((element) => {
    const canvas = document.createElement("canvas")
    canvas.width = 720
    canvas.height = 420
    const context = canvas.getContext("2d")!
    context.fillStyle = "#184f46"
    context.fillRect(0, 0, 720, 420)
    context.fillStyle = "#eef4ee"
    context.font = "bold 36px sans-serif"
    context.fillText("Loaded before it scrolled into view", 40, 65)
    const bytes = Uint8Array.from(atob(canvas.toDataURL("image/png").split(",")[1]), (char) => char.charCodeAt(0))
    const transfer = new DataTransfer()
    transfer.items.add(new File([bytes], "near.png", { type: "image/png" }))
    element.dispatchEvent(new ClipboardEvent("paste", { clipboardData: transfer, bubbles: true, cancelable: true }))
  })
  await input.fill(IMAGE_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(IMAGE_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  const timeline = page.getByTestId("message-list")
  const addFiller = (rows: number) =>
    page.evaluate((rows) => {
      const socket = (window as unknown as MediaWindow).mediaSocket
      const sessionId = decodeURIComponent(location.pathname.split("/").at(-1)!)
      for (let row = 0; row < rows; row++)
        socket.dispatchEvent(new MessageEvent("message", {
          data: JSON.stringify({ jsonrpc: "2.0", method: "session/update", params: {
            sessionId,
            update: { sessionUpdate: "user_message_chunk", messageId: `filler-${row}`, content: { type: "text", text: `Filler row ${row}.\n\nIt pushes the image above the visible timeline.\n\nOne more line.` } }
          } })
        }))
    }, rows)
  /** Keeps the image's bottom edge `gap` px above the visible timeline until it has loaded there.
   * A virtual list settles its rows' positions as it measures them, so each poll scrolls again. */
  const expectLoadedAbove = (gap: number) =>
    expect(async () => {
      const placed = await timeline.evaluate((list, { gap, label }) => {
        list.dispatchEvent(new WheelEvent("wheel", { deltaY: -1, bubbles: true }))
        const image = list.querySelector(`[aria-label="${label}"]`)
        if (!image) {
          list.scrollTop = 0
          return null
        }
        const offset = () => list.getBoundingClientRect().top - image.getBoundingClientRect().bottom
        list.scrollTop -= offset() - gap
        const shown = image.querySelector("img") !== null
        return { offset: Math.round(offset()), loaded: shown && !image.querySelector(".media-placeholder"), shown }
      }, { gap, label: ATTACHED_IMAGE })
      expect(placed).toEqual({ offset: gap, loaded: true, shown: true })
    }).toPass()

  await addFiller(FILLER_ROWS)
  await timeline.evaluate((list) => { list.scrollTop = list.scrollHeight })
  const image = page.getByTestId("user-message").getByRole("button", { name: ATTACHED_IMAGE })
  await expect(image).toHaveCount(0)
  await expectLoadedAbove(NEAR_GAP_PX)

  await expect(async () => {
    await timeline.evaluate((list) => { list.scrollTop = 0 })
    await expect(image.locator("img")).toBeVisible({ timeout: 1_000 })
  }).toPass()
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-media-near.png`) })
})

/** Opens `image` in the lightbox, sees it load there, and closes it again. */
async function expectLightbox(image: Locator) {
  const page = image.page()
  await image.scrollIntoViewIfNeeded()
  await expect(image.locator("img")).toBeVisible()
  const title = (await image.getAttribute("aria-label"))!.replace(OPEN_IMAGE, "")
  await image.click()
  const dialog = page.getByRole("dialog", { name: title, exact: true })
  await expect(dialog.getByTestId("image-stage")).toBeVisible()
  await expect(dialog.getByTestId("image-stage").locator(".media-placeholder")).toHaveCount(0)
  await expect(dialog.getByRole("button", { name: "Download", exact: true })).toBeEnabled()
  await page.keyboard.press("Escape")
  await expect(dialog).toHaveCount(0)
}

test("images open in the lightbox in a child's conversation, opened from its card and from the Tasks panel, and in the side panel", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const phone = info.project.name !== "desktop"
  const input = await openSession(page, runtime)
  const chart = await input.evaluate(() => {
    const canvas = document.createElement("canvas")
    canvas.width = 640
    canvas.height = 360
    const context = canvas.getContext("2d")!
    context.fillStyle = "#253952"
    context.fillRect(0, 0, 640, 360)
    return canvas.toDataURL("image/png").split(",")[1]
  })
  await writeFile(join(runtime.project, MEDIA_FIXTURE), Buffer.from(chart, "base64"))
  await input.fill(MEDIA_CHILD_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(MEDIA_CHILD_STARTED, { exact: true }).first()).toBeVisible()

  const conversation = await openConversation(delegationCard(page, { label: MEDIA_CHILD_LABEL }))
  await expect(conversation.getByText(MEDIA_CHILD_REPLY, { exact: true })).toBeVisible()
  await expectLightbox(conversation.getByRole("button", { name: `${OPEN_IMAGE}${MEDIA_CHILD_ALT}`, exact: true }))
  await expandMedia(conversation)
  await expectLightbox(conversation.locator('[data-tool="view_image"]').getByRole("button", { name: OPEN_IMAGE }))
  await closeConversation(conversation)

  if (!phone) await page.getByRole("button", { name: "Open right panel" }).click()
  await page
    .getByRole("navigation", { name: phone ? "Workspace" : "Right panel", exact: true })
    .getByRole("button", { name: "Tasks", exact: true })
    .click()
  const panel = page.getByTestId("orchestration-panel")
  await panel.getByRole("list", { name: "Task lineage" }).getByRole("button", { name: new RegExp(MEDIA_CHILD_LABEL) }).click()
  const listed = conversation.getByTestId("message-list")
  await expect(listed).toContainText(MEDIA_CHILD_REPLY)
  await expectLightbox(listed.getByRole("button", { name: `${OPEN_IMAGE}${MEDIA_CHILD_ALT}`, exact: true }))
  await expandMedia(listed)
  await expectLightbox(listed.locator('[data-tool="view_image"]').getByRole("button", { name: OPEN_IMAGE }))
  await closeConversation(conversation)
  if (!phone) await page.getByRole("button", { name: "Close panel", exact: true }).click()

  await chatAction(page, "open-btw", phone)
  const side = page.getByTestId("btw-panel")
  await side.getByTestId("btw-input").fill(MEDIA_SIDE_QUESTION)
  await side.getByTestId("btw-input").press("Enter")
  await expect(side.getByText(MEDIA_SIDE_ANSWER, { exact: true })).toBeVisible()
  await expandMedia(side)
  await expectLightbox(side.locator('[data-tool="view_image"]').getByRole("button", { name: OPEN_IMAGE }))
  await expect(side).toBeVisible()
})
