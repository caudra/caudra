import { expect, test } from "bun:test"

import { openAudience, type Opener, type ScreenArea } from "./audience"

const HREF = "/sessions/s?present=1&role=audience"
const LAPTOP: ScreenArea = { availLeft: 0, availTop: 0, availWidth: 1440, availHeight: 900 }
const PROJECTOR: ScreenArea = { availLeft: 1440, availTop: 0, availWidth: 1920, availHeight: 1080 }

function opener(screens: Opener["getScreenDetails"], opens = true) {
  const features: string[] = []
  const shown: Opener = {
    open: (_url, _target, given) => {
      features.push(given)
      return opens ? {} : null
    },
    getScreenDetails: screens,
  }
  return { shown, features }
}

test("the audience window fills a second screen when the page may see the screens", async () => {
  const { shown, features } = opener(async () => ({ screens: [LAPTOP, PROJECTOR], currentScreen: LAPTOP }))
  expect(await openAudience(HREF, shown)).toBe("placed")
  expect(features).toEqual(["popup,left=1440,top=0,width=1920,height=1080"])
})

test("the audience window opens as a window of its own on one screen, or when the screens stay hidden", async () => {
  for (const screens of [async () => ({ screens: [LAPTOP], currentScreen: LAPTOP }), () => Promise.reject(new Error("denied")), undefined]) {
    const { shown, features } = opener(screens)
    expect(await openAudience(HREF, shown)).toBe("opened")
    expect(features).toEqual(["popup"])
  }
})

test("a blocked audience window says so", async () => {
  expect(await openAudience(HREF, opener(undefined, false).shown)).toBe("blocked")
})
