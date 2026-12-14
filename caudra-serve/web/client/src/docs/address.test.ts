import { expect, test } from "bun:test"

import { docsAddress, placeSearch, releaseNotesPlace, sectionHeading, siteAddress } from "@/docs/address"
import type { DocsHeading } from "@/docs/api"
import { panelSearch } from "#web/lib/layout"

const RELEASE_NOTES = "release-notes"

const HEADINGS: DocsHeading[] = [
  { level: 1, title: "Web UI", anchor: "web-ui", line: 0 },
  { level: 2, title: "Devices", anchor: "devices", line: 4 },
  { level: 2, title: "Device codes", anchor: "Device-codes", line: 9 },
]

test.each([
  ["https://caudra.ai/docs/serve/#devices", { doc: "serve", section: "devices" }],
  ["https://caudra.ai/docs/serve/", { doc: "serve", section: null }],
  ["https://caudra.ai/docs/serve", { doc: "serve", section: null }],
  ["https://caudra.ai/docs/", { doc: null, section: null }],
  ["/docs/permissions/#modes", { doc: "permissions", section: "modes" }],
  ["serve#devices", { doc: "serve", section: "devices" }],
  ["serve", { doc: "serve", section: null }],
  ["serve#caf%C3%A9", { doc: "serve", section: "café" }],
  ["https://caudra.ai/docs/serve/browser/#browser-runs", { doc: "serve/browser", section: "browser-runs" }],
  ["/docs/serve/browser/", { doc: "serve/browser", section: null }],
  ["serve/browser#browser-runs", { doc: "serve/browser", section: "browser-runs" }],
])("%p points at a docs place", (address, place) => {
  expect(docsAddress(address)).toEqual(place)
})

test.each([
  "https://caudra.ai/",
  "https://caudra.ai/docs/serve/browser/deeper/",
  "https://caudra.ai/docs/serve/?tab=1",
  "https://example.com/docs/serve/",
  "#devices",
  "Serve",
  "serve#%E0%A4%A",
])("%p points elsewhere", (address) => {
  expect(docsAddress(address)).toBeNull()
})

test.each([
  [{ doc: "serve", section: "devices" }, "https://caudra.ai/docs/serve/#devices"],
  [{ doc: "serve", section: null }, "https://caudra.ai/docs/serve/"],
  [{ doc: null, section: null }, "https://caudra.ai/docs/"],
  [{ doc: "serve", section: "café" }, "https://caudra.ai/docs/serve/#caf%C3%A9"],
  [{ doc: "serve/browser", section: "browser-runs" }, "https://caudra.ai/docs/serve/browser/#browser-runs"],
])("%p is %p on the site, and reads back", (place, address) => {
  expect(siteAddress(place)).toBe(address)
  expect(docsAddress(address)).toEqual(place)
})

test.each([
  ["devices", "devices"],
  ["DEVICES", "devices"],
  ["device-codes", "Device-codes"],
  ["missing", undefined],
  [null, undefined],
])("section %p finds heading %p", (section, anchor) => {
  expect(sectionHeading(HEADINGS, section)?.anchor).toBe(anchor)
})

test.each([
  ["0.2.0-preview.17", "v0-2-0-preview-17"],
  ["0.2.0", "v0-2-0"],
  ["0.3.0-RC.1+build", "v0-3-0-rc-1-build"],
  [null, null],
])("version %p opens the release notes at %p", (version, section) => {
  expect(releaseNotesPlace(version)).toEqual({ doc: RELEASE_NOTES, section })
})

test("a docs place survives the panel's link", () => {
  const place = { doc: "serve", section: "devices" }
  expect(panelSearch({ panel: "docs", ...placeSearch(place) })).toEqual({ panel: "docs", ...place })
  expect(panelSearch({ panel: "docs", doc: "x".repeat(4097), section: {} })).toEqual({ panel: "docs" })
})
