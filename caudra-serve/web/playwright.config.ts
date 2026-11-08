import { defineConfig } from "@playwright/test"
import { join } from "node:path"
import { tmpdir } from "node:os"

import { ACTION_LOG_FLAG } from "./src/lib/action-log"

const EXPECT_TIMEOUT_MS = 15_000
const DEVICE_SPECS = /(mobile|a11y)\.pw\.ts$/
const ORIGIN = process.env.E2E_ORIGIN
const LOGGING = ORIGIN === undefined ? {} : { storageState: { cookies: [], origins: [{ origin: ORIGIN, localStorage: [{ name: ACTION_LOG_FLAG, value: "1" }] }] } }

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
