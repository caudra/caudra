import { expect, test, type BrowserContext, type Page } from "@playwright/test"
import { readFile, symlink } from "node:fs/promises"
import { join } from "node:path"

import { DOT_PNG, expectLoaded, loadedWidth, openWorktree } from "./worktree-files"

const PAGE = "index.html"
const REMOTE_PAGE = "remote.html"
const SPLIT_PAGE = "split.html"
const SIBLING_PAGE = "sibling.html"
const NOTES = "notes.txt"
const INNER_PAGE = "inner.html"
const MODULE_DEPENDENCY = "lib/said.js"
const SECRET_LINK = "cfg.js"
const REMOTE_ORIGIN = "https://remote.example"
const REMOTE_HOST = "remote.example"
const REMOTE_DOCS = `${REMOTE_ORIGIN}/docs`
const STYLED = "rgb(1, 2, 3)"
const REMOTE_STYLED = "rgb(4, 5, 6)"
const OPAQUE_ORIGIN = "null"
const LOAD_REMOTE = "Load remote content"
const ALWAYS_REMOTE = "Always for this file"
const BLOCK_REMOTE = "Block again"
const ALLOWED_FOR_VIEW = "Remote content is allowed for this view"
const ALLOWED_FOR_FILE = "Remote content is allowed for this file"
const FETCH_BLOCKED = "This page tried to fetch data. Previews block network requests."
const BLOCKED_TWO = `Remote content blocked: 2 items from ${REMOTE_HOST}. Loading it tells those servers you opened this file.`
const NOT_FOUND = 404
const OK = 200
const LINES = 200
const LAST_LINE = `Line ${LINES}`
const EDITED = " edited"
/** How far down a page scrolled to its last lines sits, at least. */
const SCROLLED_FAR = 1000
const VIEWPORT_WIDTHS = [1280, 768, 390]

const PROBES = `<script>
  const say = (id, text) => { document.getElementById(id).textContent = text }
  say("inline", "inline ran")
  say("origin", self.origin)
  try { void parent.localStorage.length; say("storage", "reachable") } catch { say("storage", "blocked") }
  fetch("/api/n/self/worktrees").then(() => say("fetch", "reached"), () => say("fetch", "failed"))
</script>`
const ISOLATED_PAGE = `<!doctype html>
<html><head><meta charset="utf-8"><title>Fixture page</title><link rel="stylesheet" href="style.css"></head>
<body>
<h1>Fixture page</h1>
<p id="inline">waiting</p><p id="external">waiting</p>
<p id="origin"></p><p id="storage"></p><p id="fetch"></p>
<p id="styled">Styled from the worktree</p>
<img id="local" src="images/dot.png" alt="Local dot">
<p><a href="${REMOTE_DOCS}">Remote docs</a> <a href="${NOTES}">Notes</a></p>
<p id="module">waiting</p>
<button id="popup" onclick="window.open('${INNER_PAGE}', '_blank')">Open a popup</button>
<iframe id="inner" src="${INNER_PAGE}" title="Inner page"></iframe>
${PROBES}
<script src="app.js"></script>
<script type="module" src="module.mjs"></script>
</body></html>
`
const INNER = `<!doctype html><meta charset="utf-8"><p id="inner-text">inner page</p><p id="inner-origin"></p>
<script>document.getElementById("inner-origin").textContent = self.origin</script>
`
const REMOTE_CONTENT_PAGE = `<!doctype html>
<html><head><meta charset="utf-8"><link rel="stylesheet" href="${REMOTE_ORIGIN}/remote.css"></head>
<body><p id="remote-styled">Styled from afar</p><img id="remote" src="${REMOTE_ORIGIN}/pixel.png" alt="Remote pixel">
<p><a href="${SIBLING_PAGE}">Sibling</a></p></body></html>
`
const SIBLING = `<!doctype html><meta charset="utf-8"><p id="sibling">sibling page</p><img id="sibling-remote" src="${REMOTE_ORIGIN}/sibling.png" alt="Sibling pixel">
`
const LONG_PAGE = `<!doctype html>
<html><head><meta charset="utf-8"><style>p { margin: 0; line-height: 40px }</style></head>
<body>
${Array.from({ length: LINES }, (_, index) => `<p>Line ${index + 1}</p>`).join("\n")}
</body></html>
`
const FILES = {
  [PAGE]: ISOLATED_PAGE,
  "app.js": 'document.getElementById("external").textContent = "app.js ran"\n',
  "module.mjs": `import { said } from "./${MODULE_DEPENDENCY}"\ndocument.getElementById("module").textContent = said\n`,
  [MODULE_DEPENDENCY]: 'export const said = "module ran"\n',
  [INNER_PAGE]: INNER,
  "style.css": `#styled { color: ${STYLED} }\n`,
  "images/dot.png": DOT_PNG,
  ".env": "SECRET=never-served\n",
  [NOTES]: "Notes beside the page.\n",
  [REMOTE_PAGE]: REMOTE_CONTENT_PAGE,
  [SIBLING_PAGE]: SIBLING,
  [SPLIT_PAGE]: LONG_PAGE,
}

/** Answers every request for the remote origin, in this page and the tabs it opens, and records
 * each path asked for. */
async function serveRemote(context: BrowserContext): Promise<string[]> {
  const hits: string[] = []
  await context.route(`${REMOTE_ORIGIN}/**`, async (route) => {
    const path = new URL(route.request().url()).pathname
    hits.push(path)
    if (path.endsWith(".png")) await route.fulfill({ contentType: "image/png", body: DOT_PNG })
    else if (path === "/remote.css") await route.fulfill({ contentType: "text/css", body: `#remote-styled { color: ${REMOTE_STYLED} }` })
    else await route.fulfill({ contentType: "text/html", body: "<title>Remote docs</title><p>Remote docs</p>" })
  })
  return hits
}

function pagePreview(page: Page) {
  const preview = page.getByTestId("page-preview").filter({ visible: true })
  const frame = preview.locator("iframe:not([inert])")
  return { preview, frame, inside: frame.contentFrame() }
}

async function openFile(page: Page, session: string, path: string) {
  await page.goto(`${session}?file=${encodeURIComponent(path)}`)
  return pagePreview(page)
}

test("an HTML file runs its scripts in an isolated frame and loads what it links to from the worktree", async ({ page, context }, info) => {
  test.setTimeout(120_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const remote = await serveRemote(context)
  const { root, session } = await openWorktree(page, info, "html-isolation", FILES)
  const { preview, frame, inside } = await openFile(page, session, PAGE)

  await expect(frame).toHaveAttribute("sandbox", /allow-scripts/)
  await expect(frame).not.toHaveAttribute("sandbox", /allow-same-origin/)
  await expect(frame).not.toHaveAttribute("srcdoc")
  await expect(inside.locator("#inline")).toHaveText("inline ran")
  await expect(inside.locator("#external")).toHaveText("app.js ran")
  await expect.soft(inside.locator("#module"), "a module script and what it imports load").toHaveText("module ran")
  const inner = inside.locator("#inner").contentFrame()
  await expect.soft(inner.locator("#inner-text"), "a page shows another page of the worktree in a frame of its own").toHaveText("inner page")
  await expect.soft(inner.locator("#inner-origin")).toHaveText(OPAQUE_ORIGIN)
  await expect(inside.locator("#origin")).toHaveText(OPAQUE_ORIGIN)
  await expect(inside.locator("#storage")).toHaveText("blocked")
  await expect(inside.locator("#fetch")).toHaveText("failed")
  await expect(preview.getByText(FETCH_BLOCKED, { exact: true })).toBeVisible()
  await expect(inside.locator("#styled")).toHaveCSS("color", STYLED)
  await expectLoaded(inside.locator("#local"))

  const served = new URL((await frame.getAttribute("src"))!, page.url())
  expect((await page.request.get(new URL("style.css", served).href)).status()).toBe(OK)
  for (const hidden of [".env", ".git/config", "images/../.env"])
    expect((await page.request.get(new URL(hidden, served).href)).status(), hidden).toBe(NOT_FOUND)
  expect((await page.request.get(`${served.href.slice(0, served.href.lastIndexOf("/") + 1)}%2Eenv`)).status()).toBe(NOT_FOUND)
  await symlink(".env", join(root, SECRET_LINK))
  expect.soft((await page.request.get(new URL(SECRET_LINK, served).href)).status(), "a link to a dot file").toBe(NOT_FOUND)
  expect.soft((await page.request.get(new URL(NOTES, served).href)).status(), "a type a page cannot load without fetching").toBe(NOT_FOUND)

  const popup = context.waitForEvent("page")
  await inside.getByRole("button", { name: "Open a popup", exact: true }).click()
  const own = await popup
  await expect(own.locator("#inner-text")).toHaveText("inner page")
  expect(await own.evaluate(() => self.origin), "a page's own popup stays sandboxed").toBe(OPAQUE_ORIGIN)
  await own.close()

  const opened = context.waitForEvent("page")
  await preview.getByRole("button", { name: "Open preview in new tab", exact: true }).click()
  const tab = await opened
  await expect(tab.locator("#inline")).toHaveText("inline ran")
  expect(await tab.evaluate(() => self.origin)).toBe(OPAQUE_ORIGIN)
  await expect(tab.locator("#origin")).toHaveText(OPAQUE_ORIGIN)
  await tab.close()

  const downloaded = page.waitForEvent("download")
  await preview.getByRole("button", { name: "Download", exact: true }).click()
  const download = await downloaded
  expect(download.suggestedFilename()).toBe(PAGE)
  expect(await readFile((await download.path())!, "utf8")).toBe(await readFile(join(root, PAGE), "utf8"))

  const away = context.waitForEvent("page")
  await inside.getByRole("link", { name: "Remote docs", exact: true }).click()
  const docs = await away
  await expect(docs).toHaveURL(REMOTE_DOCS)
  expect(await docs.evaluate(() => window.opener), "a website a page links to gets no handle on the app").toBeNull()
  await docs.close()
  expect(remote).toEqual(["/docs"])

  await inside.getByRole("link", { name: "Notes", exact: true }).click()
  await expect(page.locator(`[data-testid="file-tab"][data-path="${NOTES}"]`)).toHaveCount(1)
  await expect(page.getByRole("textbox", { name: `Editor for ${NOTES}`, exact: true }).filter({ visible: true })).toContainText("Notes beside the page.")
  expect(errors).toEqual([])
})

test("remote content stays blocked until the person loads it for the view or always for the file", async ({ page, context }, info) => {
  test.setTimeout(120_000)
  const remote = await serveRemote(context)
  const { session } = await openWorktree(page, info, "html-remote", FILES)
  const { preview, inside } = await openFile(page, session, REMOTE_PAGE)
  const bar = preview.getByRole("status").filter({ hasText: "Remote content blocked" })
  const image = inside.locator("#remote")
  const expectBlocked = async () => {
    await expect(bar).toHaveText(new RegExp(`^${BLOCKED_TWO.replaceAll(".", "\\.")}`))
    expect(await loadedWidth(image)).toBe(0)
    await expect(inside.locator("#remote-styled")).not.toHaveCSS("color", REMOTE_STYLED)
  }
  const expectLoadedRemote = async (said: string) => {
    await expect(preview.getByRole("button", { name: said, exact: true })).toBeVisible()
    await expect(bar).toHaveCount(0)
    await expectLoaded(image)
    await expect(inside.locator("#remote-styled")).toHaveCSS("color", REMOTE_STYLED)
  }

  await expectBlocked()
  expect(remote).toEqual([])

  await bar.getByRole("button", { name: LOAD_REMOTE, exact: true }).click()
  await expectLoadedRemote(ALLOWED_FOR_VIEW)
  expect(remote.sort()).toEqual(["/pixel.png", "/remote.css"])

  await page.reload()
  await expectBlocked()
  expect(remote).toHaveLength(2)

  await bar.getByRole("button", { name: ALWAYS_REMOTE, exact: true }).click()
  await expectLoadedRemote(ALLOWED_FOR_FILE)
  await page.reload()
  await expectLoadedRemote(ALLOWED_FOR_FILE)
  await inside.getByRole("link", { name: "Sibling", exact: true }).click()
  await expect(inside.locator("#sibling")).toHaveText("sibling page")
  await expect.poll(() => inside.locator("#sibling-remote").evaluate((element: HTMLImageElement) => element.complete)).toBe(true)
  expect.soft(await loadedWidth(inside.locator("#sibling-remote")), "another page the frame goes to asks on its own").toBe(0)
  expect.soft(remote).not.toContain("/sibling.png")

  await preview.getByRole("button", { name: ALLOWED_FOR_FILE, exact: true }).click()
  await page.getByRole("dialog").getByRole("button", { name: BLOCK_REMOTE, exact: true }).click()
  await expectBlocked()
  const seen = remote.length
  await page.reload()
  await expectBlocked()
  expect(remote).toHaveLength(seen)
})

test("edits show in the preview before they are saved, at the place it was scrolled to", async ({ page }, info) => {
  test.setTimeout(120_000)
  const phone = info.project.name === "phone"
  const { root, session } = await openWorktree(page, info, "html-draft", FILES)
  const { inside } = await openFile(page, session, SPLIT_PAGE)
  const views = page.getByRole("radiogroup", { name: "View", exact: true }).filter({ visible: true })
  const editor = page.getByRole("textbox", { name: `Editor for ${SPLIT_PAGE}`, exact: true }).filter({ visible: true })
  const lastLine = inside.getByText(LAST_LINE, { exact: true })
  const frameScroll = () => inside.locator("html").evaluate(() => scrollY)
  await expect(lastLine).toBeAttached()

  if (phone) {
    await expect(views.getByRole("radio", { name: "Split", exact: true })).toHaveCount(0)
    await views.getByRole("radio", { name: "Source", exact: true }).click()
    await editor.locator(".cm-line").first().click()
    await page.keyboard.press("ControlOrMeta+End")
    await page.keyboard.press("ArrowUp")
    await page.keyboard.press("ArrowUp")
    await page.keyboard.press("End")
  } else {
    await views.getByRole("radio", { name: "Split", exact: true }).click()
    await expect(page.getByTestId("text-split")).toBeVisible()
    await expect(editor).toBeVisible()
    await page.getByTestId("text-split").locator(".cm-scroller").evaluate((scroller) => { scroller.scrollTop = scroller.scrollHeight })
    await expect.poll(frameScroll, "scrolling the editor scrolls the page").toBeGreaterThan(SCROLLED_FAR)
    await editor.locator(".cm-line").filter({ hasText: LAST_LINE }).click()
    await page.keyboard.press("End")
  }
  for (let step = 0; step < "</p>".length; step++) await page.keyboard.press("ArrowLeft")
  await page.keyboard.type(EDITED)
  await expect(editor).toContainText(`${LAST_LINE}${EDITED}`)
  if (phone) await views.getByRole("radio", { name: "Preview", exact: true }).click()

  await expect(inside.getByText(`${LAST_LINE}${EDITED}`, { exact: true })).toBeAttached()
  if (!phone) await expect.poll(frameScroll, "the page shows the place it was scrolled to").toBeGreaterThan(SCROLLED_FAR)
  expect(await readFile(join(root, SPLIT_PAGE), "utf8")).toBe(LONG_PAGE)
})

test("viewport widths size the page, and fullscreen shows it alone", async ({ page }, info) => {
  test.skip(info.project.name === "phone", "a phone has no room for wider viewports, and the pane is the phone's width")
  const { session } = await openWorktree(page, info, "html-viewport", FILES)
  const { preview, frame, inside } = await openFile(page, session, PAGE)
  const widths = preview.getByRole("group", { name: "Viewport width", exact: true })
  await expect(inside.locator("#inline")).toHaveText("inline ran")
  const fit = (await frame.boundingBox())!.width

  for (const width of VIEWPORT_WIDTHS) {
    await widths.getByRole("button", { name: String(width), exact: true }).click()
    await expect(widths.getByRole("button", { name: String(width), exact: true })).toHaveAttribute("aria-pressed", "true")
    await expect.poll(async () => (await frame.boundingBox())!.width).toBe(width)
    await expect.poll(async () => (await inside.locator("html").evaluate(() => innerWidth)) - (await frame.evaluate((element) => element.clientWidth)), "the page lays out at the width").toBe(0)
  }
  await widths.getByRole("button", { name: "Fit", exact: true }).click()
  await expect.poll(async () => (await frame.boundingBox())!.width).toBe(fit)

  await preview.getByRole("button", { name: "Enter fullscreen", exact: true }).click()
  await expect.poll(() => page.evaluate(() => document.fullscreenElement?.classList.contains("media-frame-box") ?? false)).toBe(true)
  await page.getByRole("button", { name: "Exit fullscreen", exact: true }).click()
  await expect.poll(() => page.evaluate(() => document.fullscreenElement === null)).toBe(true)
})
