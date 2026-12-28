import { expect, test, type Page } from "@playwright/test"
import { createServer, type Server } from "node:http"
import { once } from "node:events"
import type { AddressInfo } from "node:net"

import { DOT_PNG, expectLoaded, loadedWidth, openWorktree } from "./worktree-files"

const DOCUMENT = "guide.md"
const OTHER = "docs/other.md"
const REMOTE_IMAGE = "/remote.png"
const REMOTE_IMAGES_ROUTE = "/api/remote-images"
const LOAD_REMOTE = "Load remote content"
const ALLOWED_FOR_VIEW = "Remote content is allowed for this view"
const OUTLINE = "Outline"
const FILLER = Array.from({ length: 80 }, (_, index) => `Filler paragraph ${index + 1}.`).join("\n\n")

function guide(remote: string) {
  return `# Guide

![Dot](images/dot.png)

[Jump to details](#details-and-more) or read [the other notes](${OTHER}).

![Remote dot](${remote})

## Setup

${FILLER}

## Details and more

The details.
`
}

/** Serves `REMOTE_IMAGE` from loopback, as a remote server, and records each request. Those to `localhost` are left out:
 *  they come from the port list of some Caudra on this host, which asks every port for its page. */
async function imageServer(): Promise<{ server: Server; origin: string; hits: string[] }> {
  const hits: string[] = []
  const server = createServer((request, response) => {
    if (!request.headers.host?.startsWith("localhost:")) hits.push(request.url ?? "")
    if (request.url === REMOTE_IMAGE) response.writeHead(200, { "Content-Type": "image/png" }).end(DOT_PNG)
    else response.writeHead(404).end()
  })
  server.listen(0, "127.0.0.1")
  await once(server, "listening")
  return { server, origin: `http://127.0.0.1:${(server.address() as AddressInfo).port}`, hits }
}

function markdownPreview(page: Page) {
  const pane = page.getByTestId("center-pane").filter({ visible: true })
  return { pane, article: pane.getByRole("article", { name: "Markdown preview", exact: true }) }
}

test("a Markdown preview loads images beside it, follows its links, lists its headings, and fetches remote images through the hub once allowed", async ({ page }, info) => {
  test.setTimeout(120_000)
  const { server, origin, hits } = await imageServer()
  try {
    const host = new URL(origin).host
    const browserReached: string[] = []
    const proxied: string[] = []
    page.on("request", (request) => {
      const url = new URL(request.url())
      if (url.origin === origin) browserReached.push(request.url())
      if (url.pathname === REMOTE_IMAGES_ROUTE) proxied.push(request.postData() ?? "")
    })
    const { session } = await openWorktree(page, info, "markdown-preview", {
      [DOCUMENT]: guide(`${origin}${REMOTE_IMAGE}`),
      [OTHER]: "# Other notes\n",
      "images/dot.png": DOT_PNG,
    })
    await page.goto(`${session}?file=${DOCUMENT}`)
    const { pane, article } = markdownPreview(page)
    await expect(article.getByRole("heading", { name: "Guide", exact: true })).toBeVisible()

    await expectLoaded(article.getByRole("button", { name: /Dot$/ }).locator("img"))

    const chip = article.getByText("Remote image: Remote dot", { exact: true })
    await expect(chip).toBeVisible()
    const bar = pane.getByRole("status").filter({ hasText: "Remote content blocked" })
    await expect(bar).toContainText(`Remote content blocked: 1 item from ${host}.`)
    expect(hits).toEqual([])
    await bar.getByRole("button", { name: LOAD_REMOTE, exact: true }).click()
    const remote = article.getByRole("img", { name: "Remote dot", exact: true })
    await expectLoaded(remote)
    expect(await loadedWidth(remote)).toBe(1)
    await expect(bar).toHaveCount(0)
    await expect(pane.getByRole("button", { name: ALLOWED_FOR_VIEW, exact: true })).toBeVisible()
    expect(hits).toEqual([REMOTE_IMAGE])
    expect(proxied.map((body) => JSON.parse(body).url)).toEqual([`${origin}${REMOTE_IMAGE}`])
    expect(browserReached, "the browser never reaches the image's server").toEqual([])

    const details = article.getByRole("heading", { name: "Details and more", exact: true })
    const top = article.getByRole("heading", { name: "Guide", exact: true })
    await expect(details).not.toBeInViewport()
    await article.getByRole("link", { name: "Jump to details", exact: true }).click()
    await expect(details).toBeInViewport()

    await pane.getByRole("button", { name: OUTLINE, exact: true }).click()
    const outline = page.getByRole("navigation", { name: OUTLINE, exact: true }).filter({ visible: true })
    await expect(outline.getByRole("button")).toHaveText(["Guide", "Setup", "Details and more"])
    await outline.getByRole("button", { name: "Guide", exact: true }).click()
    await expect(top).toBeInViewport()
    await expect(details).not.toBeInViewport()

    await article.getByRole("link", { name: "the other notes", exact: true }).click()
    await expect(page.locator(`[data-testid="file-tab"][data-path="${OTHER}"]`)).toHaveCount(1)
    await expect(markdownPreview(page).article.getByRole("heading", { name: "Other notes", exact: true })).toBeVisible()
  } finally {
    server.close()
  }
})
