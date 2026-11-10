import { expect, test, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { PREVIEWS_PROMPT, PREVIEWS_REPLY, previewWav } from "./model"

const exec = promisify(execFile)

async function expandPreviews(page: Page) {
  await expect(page.getByText(PREVIEWS_REPLY, { exact: true })).toBeVisible()
  for (const group of await page.getByTestId("work-group").all()) {
    const button = group.getByRole("button").first()
    if ((await button.getAttribute("aria-expanded")) === "false") await button.click()
  }
  for (const card of await page.getByTestId("tool-card").all()) {
    const button = card.getByRole("button").first()
    if ((await button.getAttribute("aria-expanded")) === "false") await button.click()
  }
  for (const summary of await page
    .locator('[data-tool="code"] details:not([open]) > summary')
    .all())
    await summary.click()
}

async function checkPreview(scope: Locator, extension: string) {
  if (extension === "csv") {
    await expect(scope.getByRole("columnheader", { name: "Name", exact: true })).toBeVisible()
    await expect(scope.getByRole("cell", { name: "Build, local", exact: true })).toBeVisible()
    await expect(
      scope.getByRole("cell", { name: 'Passed "all" checks', exact: true })
    ).toBeAttached()
    await expect(scope.getByRole("status")).toHaveText("300 rows")
    expect(await scope.getByRole("row").count()).toBeLessThan(50)
  } else if (extension === "svg") {
    const frame = scope.locator("iframe")
    await expect(frame).toHaveAttribute("sandbox", "")
    await expect(frame).not.toHaveAttribute("allow")
    await expect(frame).not.toHaveAttribute("srcdoc")
    await expect(frame.contentFrame().locator("svg")).toBeVisible()
    await expect(
      frame.contentFrame().locator("text").filter({ hasText: "Local build results" })
    ).toBeVisible()
    await expect(frame.contentFrame().locator("#styled-bar")).toHaveCSS(
      "fill",
      "rgb(142, 210, 181)"
    )
    await expect(frame.contentFrame().locator("#classed-bar")).toHaveCSS(
      "fill",
      "rgb(165, 188, 223)"
    )
    await scope.getByRole("button", { name: "Zoom in", exact: true }).click()
    await expect(scope).toContainText("125%")
    expect(await frame.evaluate((element) => element.style.transform)).toBe("scale(1.25)")
    await scope.getByRole("button", { name: "Fit", exact: true }).click()
    const original = await frame.getAttribute("src")
    await scope.getByRole("button", { name: "Reload preview", exact: true }).click()
    await expect(frame).not.toHaveAttribute("src", original!)
    await expect(frame.contentFrame().locator("#styled-bar")).toHaveCSS(
      "fill",
      "rgb(142, 210, 181)"
    )
  } else if (extension === "md") {
    await expect(scope.getByRole("heading", { name: "Preview notes", exact: true })).toBeVisible()
    await expect(scope.locator(".katex")).toBeVisible()
    await expect(scope.getByRole("img", { name: "Diagram", exact: true })).toBeVisible()
    await expect(scope.locator("img:not([aria-hidden])")).toHaveCount(0)
  } else {
    const audio = scope.locator("audio")
    await expect(audio).toHaveAttribute("controls", "")
    await expect(audio).toHaveAttribute("preload", "none")
    await expect(audio).toHaveAttribute("src", /\/play\?.*ticket=/)
    await audio.evaluate((element: HTMLAudioElement) => element.play())
    await expect
      .poll(() => audio.evaluate((element: HTMLAudioElement) => element.currentTime))
      .toBeGreaterThan(0)
    await audio.evaluate((element: HTMLAudioElement) => {
      element.currentTime = 4
    })
    await expect
      .poll(() => audio.evaluate((element: HTMLAudioElement) => element.currentTime))
      .toBeGreaterThan(4)
    await audio.evaluate((element: HTMLAudioElement) => element.pause())
  }
}

test("shared previews in Files and chat, with themed auto-sized HTML", async ({
  page,
  context
}, info) => {
  test.setTimeout(240_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `previews-${info.project.name}`)
  await mkdir(root)
  await exec("git", ["init", "-b", "preview-fixtures"], { cwd: root, env: runtime.env })
  const errors: string[] = []
  const external: string[] = []
  const playbackRanges: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("console", (message) => {
    if (/Content Security Policy|violates.*directive/i.test(message.text()))
      errors.push(message.text())
  })
  context.on("request", (request) => {
    if (new URL(request.url()).origin !== runtime.origin) external.push(request.url())
  })
  page.on("response", (response) => {
    if (
      response.url().includes("/play?") &&
      response.status() === 206 &&
      response.request().headers().range
    )
      playbackRanges.push(response.url())
  })
  const { stdout } = await exec(runtime.binary, ["serve"], {
    env: runtime.env,
    cwd: runtime.project
  })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!(await page.getByTestId("cwd").isVisible()))
    await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(root)
  await page.getByTestId("new-session").click()
  await page.getByTestId("prompt").fill(PREVIEWS_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(PREVIEWS_REPLY, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  const session = new URL(page.url()).pathname
  const screenshot = async (name: string) =>
    page.screenshot({
      path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-preview-${name}.png`),
      animations: "disabled"
    })

  for (const extension of ["csv", "svg", "wav", "md"]) {
    await page.goto(`${session}?file=preview.${extension}`)
    const panel = page.getByTestId("center-pane")
    await checkPreview(panel, extension)
    if (extension !== "wav") {
      await panel.getByRole("button", { name: "Source", exact: true }).click()
      await expect(
        panel.getByRole("textbox", { name: `Editor for preview.${extension}`, exact: true })
      ).toBeVisible()
      await panel.getByRole("button", { name: "Preview", exact: true }).click()
      await checkPreview(panel, extension)
    } else {
      await expect(panel.getByRole("textbox", { name: /Editor for/ })).toHaveCount(0)
      const downloaded = page.waitForEvent("download")
      await panel.getByRole("button", { name: "Download", exact: true }).click()
      const download = await downloaded
      expect(download.suggestedFilename()).toBe("preview.wav")
      expect(await readFile((await download.path())!)).toEqual(previewWav())
    }
    await screenshot(`files-${extension}`)
    await page.reload()
    await checkPreview(panel, extension)
  }

  await writeFile(join(root, "preview.tsv"), 'Name\tValue\nQuoted\t"one\ttwo"\n')
  await page.goto(`${session}?file=preview.tsv`)
  await expect(page.getByRole("cell", { name: "one\ttwo", exact: true })).toBeVisible()
  await writeFile(join(root, "capped.csv"), `Name,Value\n${"row,1\n".repeat(10_100)}`)
  await page.goto(`${session}?file=capped.csv`)
  await expect(
    page.getByRole("status").filter({ hasText: "Showing the first 10,000 rows" })
  ).toBeVisible()
  await writeFile(join(root, "preview.mp4"), "Text bytes do not turn a video into a source editor.")
  await page.goto(`${session}?file=preview.mp4`)
  await expect(page.getByTestId("center-pane").locator("video")).toHaveAttribute("controls", "")
  await expect(
    page.getByTestId("center-pane").getByRole("button", { name: "Source", exact: true })
  ).toHaveCount(0)
  await expect(
    page.getByRole("textbox", { name: "Editor for preview.mp4", exact: true })
  ).toHaveCount(0)

  await page.goto(`${session}?panel=chat`)
  await page.getByTestId("center-pane").getByRole("tab", { name: "Chat", exact: true }).click()
  for (const extension of ["csv", "svg", "wav", "md"]) {
    await expandPreviews(page)
    await page
      .getByRole("button", {
        name: `preview.${extension} ${extension === "md" ? "Markdown" : extension === "wav" ? "AUDIO" : extension.toUpperCase()}`,
        exact: true
      })
      .click()
    const dialog = page.getByRole("dialog", { name: `preview.${extension}`, exact: true })
    await checkPreview(dialog, extension)
    await screenshot(`chat-${extension}`)
    await page.keyboard.press("Escape")
    await page.reload()
  }
  expect(await readFile(join(root, "preview.wav"))).toEqual(previewWav())
  await expandPreviews(page)
  const inline = page.getByTestId("html-preview").first()
  await expect(inline).toBeAttached()
  await inline.scrollIntoViewIfNeeded()
  const frame = inline.locator("iframe")
  await expect(frame.contentFrame().locator("#theme")).toHaveText(/theme$/)
  await expect(frame).toHaveAttribute("sandbox", "allow-scripts")
  const before = (await frame.boundingBox())!.height
  expect(before).not.toBe(360)
  await page.evaluate(() => document.documentElement.classList.add("dark"))
  await expect(frame.contentFrame().locator("body")).toHaveAttribute("data-theme", "dark")
  const background = await page
    .locator("html")
    .evaluate((element) => getComputedStyle(element).getPropertyValue("--background").trim())
  expect(
    await frame
      .contentFrame()
      .locator("html")
      .evaluate((element) => (element as HTMLElement).style.getPropertyValue("--background"))
  ).toBe(background)
  if (info.project.name === "phone")
    await inline.getByRole("button", { name: "Tap to interact" }).click()
  await frame.contentFrame().getByRole("button", { name: "Show details" }).click()
  await expect.poll(async () => (await frame.boundingBox())!.height).toBeGreaterThan(before + 100)
  if (info.project.name === "phone")
    await inline.getByRole("button", { name: "Scroll chat" }).click()
  await screenshot("html-dark")
  await page.evaluate(() => document.documentElement.classList.remove("dark"))
  await expect(frame.contentFrame().locator("body")).toHaveAttribute("data-theme", "light")
  await screenshot("html-light")
  if (info.project.name === "desktop") {
    const box = inline.locator(".media-frame-box")
    await box.scrollIntoViewIfNeeded()
    const bounds = (await box.boundingBox())!
    await page.mouse.move(bounds.x + bounds.width - 4, bounds.y + bounds.height - 4)
    await page.mouse.down()
    await page.mouse.move(bounds.x + bounds.width - 4, bounds.y + bounds.height + 56, { steps: 5 })
    await page.mouse.up()
    await expect
      .poll(async () => (await box.boundingBox())!.height)
      .toBeGreaterThan(bounds.height + 30)
    const manualHeight = (await box.boundingBox())!.height
    await frame.contentFrame().getByRole("button", { name: "Show details" }).click()
    await expect(frame.contentFrame().locator("#details")).not.toBeVisible()
    expect((await box.boundingBox())!.height).toBe(manualHeight)
  }
  await inline.getByRole("button", { name: "Open in Preview" }).click()
  await page.reload()
  await expect(
    page.getByTestId("media-panel").locator("iframe").contentFrame().locator("#theme")
  ).toHaveText(/theme$/)
  expect(playbackRanges.length).toBeGreaterThan(0)
  expect(errors).toEqual([])
  expect(external).toEqual([])
  await writeFile(
    join(process.env.E2E_ARTIFACTS!, `${info.project.name}-preview-results.json`),
    JSON.stringify({ errors, external, playbackRanges: playbackRanges.length })
  )
})
