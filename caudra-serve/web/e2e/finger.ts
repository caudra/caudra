import type { Page } from "@playwright/test"

/** How long a finger rests before it lifts, so the release reads as a stop rather than a flick. */
export const STILL_FINGER_MS = 250

type At = readonly [number, number]

/** One finger on `page`, sent through Chromium's touch input as a phone sends it. */
export async function finger(page: Page) {
  const cdp = await page.context().newCDPSession(page)
  const send = (type: "touchStart" | "touchMove" | "touchEnd", [x, y]: At = [0, 0]) =>
    cdp.send("Input.dispatchTouchEvent", { type, touchPoints: type === "touchEnd" ? [] : [{ x, y, id: 1 }] })
  /** Moves the finger, still down, through `points`. */
  const move = async (...points: At[]) => {
    for (const point of points) await send("touchMove", point)
  }
  return {
    /** Puts the finger down on the first of `points` and moves it through the rest. */
    async hold(...points: At[]) {
      await send("touchStart", points[0])
      await move(...points.slice(1))
    },
    move,
    /** Rests the finger, then lifts it. */
    async lift() {
      await page.waitForTimeout(STILL_FINGER_MS)
      await send("touchEnd")
    },
    detach: () => cdp.detach()
  }
}

/** Two fingers on `page` either side of `[x, y]`, `from` pixels apart, spread to `to` apart in
 * `steps` moves, then lifted together. */
export async function pinch(page: Page, [x, y]: At, from: number, to: number, steps = 5) {
  const cdp = await page.context().newCDPSession(page)
  const apart = (gap: number) => [{ x: x - gap / 2, y, id: 1 }, { x: x + gap / 2, y, id: 2 }]
  await cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: apart(from) })
  for (let step = 1; step <= steps; step++) {
    await cdp.send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: apart(from + ((to - from) * step) / steps) })
  }
  await cdp.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] })
  await cdp.detach()
}
