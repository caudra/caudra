import { expect, test } from "bun:test"

import { docsAddress, placeSearch, sectionHeading } from "@/docs/address"
import type { DocsHeading } from "@/docs/api"
import { panelSearch } from "@/lib/layout"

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
])("%p points at a docs place", (address, place) => {
  expect(docsAddress(address)).toEqual(place)
})

test.each([
  "https://caudra.ai/",
  "https://caudra.ai/docs/serve/deeper/",
  "https://caudra.ai/docs/serve/?tab=1",
  "https://example.com/docs/serve/",
  "#devices",
  "Serve",
  "serve#%E0%A4%A",
])("%p points elsewhere", (address) => {
  expect(docsAddress(address)).toBeNull()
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

test("a docs place survives the panel's link", () => {
  const place = { doc: "serve", section: "devices" }
  expect(panelSearch({ panel: "docs", ...placeSearch(place) })).toEqual({ panel: "docs", ...place })
  expect(panelSearch({ panel: "docs", doc: "x".repeat(4097), section: {} })).toEqual({ panel: "docs" })
})
