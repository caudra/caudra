import { expect, test } from "bun:test"

import { createUpgrade, UPGRADE_FIRST_MS, UPGRADE_MAX_MS, UPGRADE_RETRY_MS, type UpgradeState } from "~/servers/upgrade"

const HOME_LAN = "http://192.168.1.20:22837"

/** An upgrade whose timers and looks the test runs by hand. */
function harness() {
  const timers: { run: () => void; ms: number; live: boolean }[] = []
  const looks: ((url: string | null) => void)[] = []
  const heard: UpgradeState[] = []
  const found: string[] = []
  const upgrade = createUpgrade({
    look: () => new Promise((resolve) => looks.push(resolve)),
    found: (url) => found.push(url),
    heard: (state) => heard.push(state),
    later: (run, ms) => {
      const timer = { run, ms, live: true }
      timers.push(timer)
      return () => {
        timer.live = false
      }
    },
  })
  const live = () => timers.filter((timer) => timer.live)
  /** Fires the one pending timer, which starts a look. */
  function fire() {
    const [timer] = live()
    timer!.live = false
    timer!.run()
  }
  /** Fires the one pending timer and answers the look it starts with `url`. */
  async function lookAndAnswer(url: string | null) {
    fire()
    looks.shift()!(url)
    await settle()
  }
  return { upgrade, live, looks, heard, found, fire, lookAndAnswer }
}

async function settle() {
  for (let turn = 0; turn < 10; turn += 1) await Promise.resolve()
}

test("looks soon after it starts, then waits longer after each look that finds nothing, up to the longest wait", async () => {
  const { upgrade, live, heard, lookAndAnswer } = harness()
  upgrade.start()
  const waits = [live()[0]!.ms]
  for (let look = 0; look < 6; look += 1) {
    await lookAndAnswer(null)
    waits.push(live()[0]!.ms)
  }

  expect(waits).toEqual([UPGRADE_FIRST_MS, UPGRADE_RETRY_MS, UPGRADE_RETRY_MS * 2, UPGRADE_RETRY_MS * 4, UPGRADE_RETRY_MS * 8, UPGRADE_RETRY_MS * 16, UPGRADE_MAX_MS])
  expect(heard.slice(0, 3)).toEqual(["checking", "checking", "relay-only"])
})

test("a look that finds a closer address moves there and stops looking", async () => {
  const { upgrade, live, found, lookAndAnswer } = harness()
  upgrade.start()
  await lookAndAnswer(null)
  await lookAndAnswer(HOME_LAN)

  expect([found, live()]).toEqual([[HOME_LAN], []])
})

test("stopping, as the app goes to the background, cancels the next look and ignores the one in flight", async () => {
  const { upgrade, live, looks, found, heard, fire } = harness()
  upgrade.start()
  fire()
  upgrade.stop()
  looks.shift()!(HOME_LAN)
  await settle()

  expect([found, live(), heard.at(-1)]).toEqual([[], [], "checking"])
})

test("starting again, as after a network change or a return to the foreground, looks soon again and forgets the look in flight", async () => {
  const { upgrade, live, looks, found, fire, lookAndAnswer } = harness()
  upgrade.start()
  await lookAndAnswer(null)
  await lookAndAnswer(null)
  fire()
  upgrade.start()
  looks.shift()!(HOME_LAN)
  await settle()

  expect([found, live().map((timer) => timer.ms)]).toEqual([[], [UPGRADE_FIRST_MS]])
  await lookAndAnswer(null)
  expect(live()[0]!.ms).toBe(UPGRADE_RETRY_MS)
})
