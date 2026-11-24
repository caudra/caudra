import { expect, test, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { EFFECTS_KEY, REDUCED_EFFECTS } from "../src/components/effects"
import { appAction } from "./menus"

const exec = promisify(execFile)
const UNMASKED_RENDERER = 0x9246
const SOFTWARE_GPU = "llvmpipe (LLVM 15.0.7, 256 bits)"
const SEARCH = "Search everything"
const BLUR = /blur\(/
const FROM_PX = 10
const TO_PX = 50

/** Opens the palette, returns the `backdrop-filter` of its overlay, and runs `action` from it. */
async function paletteOverlay(page: Page, action: string): Promise<string> {
  await appAction(page, SEARCH)
  const search = page.getByRole("combobox", { name: SEARCH })
  await expect(search).toBeVisible()
  const filter = await page.locator('[data-slot="dialog-overlay"]').evaluate((overlay) => getComputedStyle(overlay).backdropFilter)
  await search.fill(`>${action}`)
  await page.getByRole("option", { name: action, exact: true }).click()
  await expect(search).not.toBeVisible()
  return filter
}

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
}

test("Auto drops the overlay blur where the GPU is emulated on the CPU, and Full brings it back", async ({ page }) => {
  await page.addInitScript(({ unmasked, gpu }) => {
    const getParameter = WebGL2RenderingContext.prototype.getParameter
    WebGL2RenderingContext.prototype.getParameter = function (this: WebGL2RenderingContext, name: number) {
      return name === unmasked ? gpu : getParameter.call(this, name)
    }
  }, { unmasked: UNMASKED_RENDERER, gpu: SOFTWARE_GPU })
  await signIn(page)
  await page.evaluate((key) => localStorage.removeItem(key), EFFECTS_KEY)
  await page.goto("/")
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  const html = page.locator("html")

  await expect(html).toHaveAttribute(REDUCED_EFFECTS)
  expect(await paletteOverlay(page, "Effects: Full")).toBe("none")
  await expect(html).not.toHaveAttribute(REDUCED_EFFECTS)

  expect(await paletteOverlay(page, "Effects: Auto")).toMatch(BLUR)
  await expect(html).toHaveAttribute(REDUCED_EFFECTS)
})

const REDUCERS: [string, (page: Page) => Promise<void>][] = [
  ["reduced effects", page => page.evaluate(key => localStorage.setItem(key, "reduced"), EFFECTS_KEY)],
  ["reduced motion", page => page.emulateMedia({ reducedMotion: "reduce" })],
]

for (const [name, reduce] of REDUCERS) {
  test(`with ${name}, a height a script sets reads back at once and runs no transition`, async ({ page }) => {
    await signIn(page)
    await reduce(page)
    await page.goto("/")
    await expect(page.getByTestId("new-session-flow")).toBeVisible()
    const shown = await page.evaluate(([from, to]) => {
      const box = document.body.appendChild(document.createElement("div"))
      box.style.transition = "height 200ms, transform 200ms"
      box.style.height = `${from}px`
      const before = box.getBoundingClientRect().height
      box.style.height = `${to}px`
      box.style.transform = "translateX(10px)"
      const after = box.getBoundingClientRect().height
      const transitions = document.getAnimations().filter(animation => animation instanceof CSSTransition).length
      const { transitionDuration } = getComputedStyle(box)
      box.remove()
      return { before, after, transitions, transitionDuration }
    }, [FROM_PX, TO_PX])
    expect(shown).toEqual({ before: FROM_PX, after: TO_PX, transitions: 0, transitionDuration: "0s" })
  })
}
