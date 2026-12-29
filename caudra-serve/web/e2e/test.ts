import { test as base, type Browser, type BrowserContext } from "@playwright/test"

import { CRASH_PREFIX } from "../src/lib/crash-log"

export * from "@playwright/test"

/** Playwright's `test`, which also fails when any page of the test's browser throws an error that nothing handles, or
 * React gives up on a part of it. `expectedCrashes` matches the first line of the ones a spec causes on purpose.
 * `watchCrashes` adds a browser that the test starts itself. */
export const test = base.extend<{ expectedCrashes: RegExp | null; watchCrashes: (browser: Browser) => void }>({
  expectedCrashes: [null, { option: true }],
  watchCrashes: [async ({ browser, expectedCrashes }, use) => {
    const crashes: string[] = []
    const watch = (context: BrowserContext) => {
      context.on("weberror", (error) => crashes.push(error.error().stack || error.error().message))
      context.on("console", (message) => { if (message.text().startsWith(CRASH_PREFIX)) crashes.push(message.text()) })
    }
    const watchCrashes = (browser: Browser) => void browser.on("context", watch)
    watchCrashes(browser)
    await use(watchCrashes)
    browser.off("context", watch)
    base.expect(crashes.filter((crash) => !expectedCrashes?.test(crash.split("\n", 1)[0]!)), "no part of the page crashed").toEqual([])
  }, { auto: true }],
})
