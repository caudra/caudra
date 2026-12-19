import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { HEALTHY, nextHealth, SLOW_INTERVALS, SLOW_RTT_MS, type DesktopStats, type Health } from "@/computers/desktop"
import { CONNECTING, DISCONNECTED, framesText, pictureText, rateText, RECONNECTING, screenText, slowText, timingText } from "@/computers/text"
import { SELF_NODE } from "@/lib/node"
import type { ConnectionState } from "#web/browser/connection"
import { seated } from "#web/test/seat"
import { ConnectionBadge, Identity } from "./desktop-header"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const SLOW_MS = SLOW_RTT_MS + 40
const NAME = "dev-box"
const IMAGE = "Ubuntu desktop"
const MACHINE = "studio"
const SCREEN = { width: 1280, height: 800 }
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function render(node: ReactNode) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(node))
}

const stats = (rttMs: number): DesktopStats => ({
  produced: 5, sent: 5, acked: 5, bytes: 900, rttMs, level: 0, quality: 70, scale: 1, changedPixels: 0, refused: 0, encodeMs: 10, codec: "jpeg",
})
const next = (health: Health, interval: DesktopStats) => nextHealth(health, interval, "auto")
const slow: Health = Array.from({ length: SLOW_INTERVALS }, () => stats(SLOW_MS)).reduce(next, HEALTHY)
const badge = () => document.querySelector<HTMLElement>('[data-testid="desktop-connection"]')

test.each<[string, ConnectionState, Health, string | null, boolean]>([
  ["a healthy live connection shows nothing", "live", next(HEALTHY, stats(SLOW_MS)), null, false],
  ["a connection slow for long enough says so", "live", slow, slowText(SLOW_MS), false],
  ["connecting tells only screen readers, as the canvas says it", "connecting", HEALTHY, CONNECTING, true],
  ["reconnecting spins and tells only screen readers", "reconnecting", HEALTHY, RECONNECTING, true],
  ["a lost connection leaves Retry to the canvas", "failed", HEALTHY, DISCONNECTED, true],
])("the connection badge: %s", async (_, connection, health, text, hidden) => {
  await render(<ConnectionBadge connection={connection} health={health} />)
  expect(badge()?.textContent ?? null).toBe(text)
  expect(badge()?.querySelector(".sr-only") != null).toBe(hidden)
  expect(badge()?.querySelector("button") ?? null).toBeNull()
})

test.each<[string, string | null, string]>([
  ["a tab names the computer and tells the rest beside it", NAME, NAME],
  ["a page titled with the name tells only the rest", null, `${MACHINE} · ${IMAGE} · ${screenText(SCREEN.width, SCREEN.height)}`],
])("the identity: %s", async (_, name, shown) => {
  await render(seated(<Identity node={SELF_NODE} name={name} computer={null} image={IMAGE} machine={MACHINE} connection="live" health={HEALTHY} decodeMs={null} size={SCREEN} />))
  expect(document.querySelector('[data-testid="desktop-name"]')!.textContent).toBe(shown)
  expect(document.body.textContent!.includes(NAME)).toBe(name !== null)
})

test.each<[number, string]>([
  [900, "1 KiB/s"],
  [100 * 1024, "100 KiB/s"],
  [125_000, "1.0 Mbit/s"],
  [1_500_000, "12.0 Mbit/s"],
])("%p bytes a second read as %p", (bytes, text) => {
  expect(rateText(bytes)).toBe(text)
})

test.each<[string, string, string]>([
  ["a JPEG tells its quality", pictureText(45, 0.7, false), "Quality 45, 70% scale"],
  ["a lossless still says so", pictureText(80, 1, true), "Lossless, 100% scale"],
  ["frames held back are told", framesText(12, 10, 9, 2), "12 fps, 10 sent, 9 acked a second, 2 held back"],
  ["a decode not yet timed shows a dash", timingText(4.25, null), "4.3 ms, –"],
])("the stats: %s", (_, shown, expected) => {
  expect(shown).toBe(expected)
})

test("only reconnecting spins, and not under reduced motion", async () => {
  await render(<ConnectionBadge connection="reconnecting" health={HEALTHY} />)
  expect(badge()!.querySelector("svg")!.getAttribute("class")).toContain("motion-reduce:animate-none")
})
