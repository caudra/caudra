import { defineConfig } from "@playwright/test"
import { join } from "node:path"
import { tmpdir } from "node:os"

import { EFFECTS_KEY } from "./src/components/effects"
import { ARTIFACTS_AUTO_OPEN_KEY } from "./src/media/auto-open-setting"
import { ACTION_LOG_FLAG } from "./client/src/lib/action-log"
import { RECENT_SHELF, SHELF_KEY, SHELF_OPEN } from "./src/sessions/shelves"

const EXPECT_TIMEOUT_MS = 15_000
const DEVICE_SPECS = /(mobile|a11y)\.pw\.ts$/
const ORIGIN = process.env.E2E_ORIGIN
/**
 * The browser draws on the CPU, where Auto would reduce effects, so specs see what a GPU shows.
 * Recent starts open, since most specs click its rows. New artifacts leave the panel as it was,
 * so a spec opens it itself, except the spec of that behaviour.
 */
const PAGE_STORAGE = [
  { name: ACTION_LOG_FLAG, value: "1" },
  { name: EFFECTS_KEY, value: "full" },
  { name: `${SHELF_KEY}${RECENT_SHELF}`, value: SHELF_OPEN },
  { name: ARTIFACTS_AUTO_OPEN_KEY, value: "off" },
]
const LOGGING = ORIGIN === undefined ? {} : { storageState: { cookies: [], origins: [{ origin: ORIGIN, localStorage: PAGE_STORAGE }] } }

export default defineConfig({
  testDir: "./e2e",
  testMatch: "**/*.pw.ts",
  fullyParallel: false,
  workers: 1,
  retries: 0,
  timeout: 60_000,
  expect: { timeout: EXPECT_TIMEOUT_MS },
  outputDir: join(process.env.E2E_ARTIFACTS ?? tmpdir(), "playwright"),
  reporter: "list",
  use: { baseURL: ORIGIN, trace: "retain-on-failure", screenshot: "only-on-failure", ...LOGGING },
  projects: [
    { name: "desktop", use: { viewport: { width: 1440, height: 900 } } },
    { name: "phone", use: { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true } },
    { name: "phone-small", testMatch: DEVICE_SPECS, use: { viewport: { width: 375, height: 812 }, isMobile: true, hasTouch: true } },
    { name: "tablet", testMatch: DEVICE_SPECS, use: { viewport: { width: 768, height: 1024 }, isMobile: true, hasTouch: true } },
  ],
})
