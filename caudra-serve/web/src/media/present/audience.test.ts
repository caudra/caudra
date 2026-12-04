import { expect, test } from "bun:test"

import { openAudience, type AudienceWindow, type Opener, type ScreenArea } from "./audience"

const HREF = "/sessions/s?present=1&role=audience"
const LAPTOP: ScreenArea = { availLeft: 0, availTop: 0, availWidth: 1440, availHeight: 900 }
const PROJECTOR: ScreenArea = { availLeft: 1440, availTop: 0, availWidth: 1920, availHeight: 1080 }

type Screens = Opener["getScreenDetails"]

/** An opener whose window records where it went, and whose page may see the screens once `state` is "granted". */
function opener(screens: Screens, state = "granted", opens = true) {
  const moves: number[][] = []
  const opened: string[] = []
  const audience: AudienceWindow = {
    closed: false,
    focus: () => {},
    moveTo: (x, y) => void moves.push([x, y]),
    resizeTo: (width, height) => void moves.push([width, height]),
  }
  const shown: Opener = {
    open: (url, _target, features) => {
      opened.push(`${url} ${features}`)
      return opens ? audience : null
    },
    getScreenDetails: screens,
    navigator: { permissions: { query: async () => ({ state }) } },
  }
  return { shown, moves, opened }
}

test("the audience window opens before the page asks about the screens, then fills a second screen the page may see", async () => {
  const { shown, moves, opened } = opener(async () => ({ screens: [LAPTOP, PROJECTOR], currentScreen: LAPTOP }))
  const { placed } = openAudience(HREF, shown)
  expect(opened).toEqual([`${HREF} popup`])
  expect(await placed).toBe(true)
  expect(moves).toEqual([
    [1440, 0],
    [1920, 1080],
  ])
})

test.each<[string, Screens, string]>([
  ["one screen", async () => ({ screens: [LAPTOP], currentScreen: LAPTOP }), "granted"],
  ["screens hidden", () => Promise.reject(new Error("denied")), "granted"],
  ["no Window Management API", undefined, "granted"],
  ["permission not granted yet", async () => ({ screens: [LAPTOP, PROJECTOR], currentScreen: LAPTOP }), "prompt"],
])("the audience window stays where it opened with %s", async (_, screens, state) => {
  const { shown, moves } = opener(screens, state)
  const opened = openAudience(HREF, shown)
  expect([opened.shown !== null, await opened.placed, moves]).toEqual([true, false, []])
})

test("a blocked audience window says so", async () => {
  const opened = openAudience(HREF, opener(undefined, "granted", false).shown)
  expect([opened.shown, await opened.placed]).toEqual([null, false])
})
