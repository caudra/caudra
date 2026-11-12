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
