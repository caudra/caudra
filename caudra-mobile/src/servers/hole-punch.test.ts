import { expect, test } from "bun:test"

import type { Punched } from "../../modules/quic/protocol"
import { createHolePunch, DIRECT_PUNCH_PATH, PUNCH_MAX_MS, PUNCH_RETRY_MS } from "~/servers/hole-punch"

const RELAY_HOST = "quiet-otter.d.caudra.net"
const RELAY = `https://${RELAY_HOST}`
const HTTPS_PORT = 443
const CANDIDATE = "203.0.113.7:51234"
const SIGNED = { Authorization: "Bearer token" }
const THROUGH: Punched = { type: "through", address: CANDIDATE }
const MISSED: Punched = { type: "missed" }

/** A hole punch whose timers and rounds the test runs by hand. */
function harness({ canPunch = true, signed = true } = {}) {
  const timers: { run: () => void; ms: number; live: boolean }[] = []
  const rounds: { url: string; headers: Record<string, string>; answer: (punched: Punched) => void }[] = []
  const preferred: [string, number, string[]][] = []
  const moved: string[] = []
  let begun = 0
  const native = canPunch
    ? {
        punch: (url: string, headers: Record<string, string>) => new Promise<Punched>((answer) => rounds.push({ url, headers, answer })),
        prefer: (host: string, port: number, candidates: string[]) => void preferred.push([host, port, candidates]),
      }
    : {}
  const holePunch = createHolePunch({
    native,
    signed: () => (signed ? SIGNED : null),
    later: (run, ms) => {
      const timer = { run, ms, live: true }
      timers.push(timer)
      return () => {
        timer.live = false
      }
    },
    begun: () => begun,
    punched: (origin) => void moved.push(origin),
  })
  /** Begins opening a socket, and answers its number. */
  const begin = () => begun++
  const live = () => timers.filter((timer) => timer.live)
  function fire() {
    const [timer] = live()
    timer!.live = false
    timer!.run()
  }
  /** Answers the one round in flight with `punched`. */
  async function answer(punched: Punched) {
    rounds.shift()!.answer(punched)
    await settle()
  }
  return { holePunch, live, rounds, preferred, moved, begin, fire, answer }
}

async function settle() {
  for (let turn = 0; turn < 10; turn += 1) await Promise.resolve()
}

test("QUIC through the relay punches at once, signed, and a round that got through moves the open sockets through the hole", async () => {
  const { holePunch, rounds, moved, live, answer } = harness()

  holePunch.heard(RELAY, "quic")

  expect(rounds.map(({ url, headers }) => [url, headers])).toEqual([[`${RELAY}${DIRECT_PUNCH_PATH}`, SIGNED]])
  expect(moved).toEqual([])
  await answer(THROUGH)
  expect([moved, live()]).toEqual([[RELAY], []])
})

test("more sockets over QUIC while a round runs start no other round", () => {
  const { holePunch, rounds } = harness()

  holePunch.heard(RELAY, "quic")
  holePunch.heard(RELAY, "quic")

  expect(rounds).toHaveLength(1)
})

test("rounds that got no hole wait longer before each next one, up to the longest wait", async () => {
  const { holePunch, live, rounds, moved, fire, answer } = harness()
  holePunch.heard(RELAY, "quic")
  const waits: number[] = []

  for (let round = 0; round < 7; round += 1) {
    await answer(round % 2 === 0 ? MISSED : { type: "failed", reason: "refused" })
    waits.push(live()[0]!.ms)
    fire()
  }

  expect(waits).toEqual([PUNCH_RETRY_MS, PUNCH_RETRY_MS * 2, PUNCH_RETRY_MS * 4, PUNCH_RETRY_MS * 8, PUNCH_RETRY_MS * 16, PUNCH_RETRY_MS * 32, PUNCH_MAX_MS])
  expect(rounds).toHaveLength(1)
  expect(moved).toEqual([])
})

test("a socket that began after a hole carried sockets and opens through the relay shows it closed, and the app punches again after the shortest wait each time", async () => {
  const { holePunch, live, rounds, begin, fire, answer } = harness()
  holePunch.heard(RELAY, "quic")
  const waits: number[] = []

  for (let round = 0; round < 3; round += 1) {
    await answer(THROUGH)
    holePunch.opened(RELAY, "punched", begin())
    holePunch.opened(RELAY, "quic", begin())
    expect(rounds).toHaveLength(0)
    waits.push(...live().map((timer) => timer.ms))
    fire()
  }

  expect(waits).toEqual([PUNCH_RETRY_MS, PUNCH_RETRY_MS, PUNCH_RETRY_MS])
  expect(rounds).toHaveLength(1)
})

test("holes whose sockets all fell back to the relay wait longer before each next round, as rounds that got no hole do", async () => {
  const { holePunch, live, rounds, moved, begin, fire, answer } = harness()
  holePunch.heard(RELAY, "quic")
  const waits: number[] = []

  for (let round = 0; round < 3; round += 1) {
    await answer(THROUGH)
    holePunch.opened(RELAY, "quic", begin())
    holePunch.opened(RELAY, "quic", begin())
    waits.push(...live().map((timer) => timer.ms))
    fire()
  }
  await answer(MISSED)

  expect(moved).toEqual([RELAY, RELAY, RELAY])
  expect(waits).toEqual([PUNCH_RETRY_MS, PUNCH_RETRY_MS * 2, PUNCH_RETRY_MS * 4])
  expect(live().map((timer) => timer.ms)).toEqual([PUNCH_RETRY_MS * 8])
  expect(rounds).toHaveLength(0)
})

test("a hole that carries a socket again brings the wait back to the shortest", async () => {
  const { holePunch, live, begin, fire, answer } = harness()
  holePunch.heard(RELAY, "quic")
  await answer(THROUGH)
  holePunch.opened(RELAY, "quic", begin())
  fire()
  await answer(THROUGH)

  holePunch.opened(RELAY, "punched", begin())
  holePunch.opened(RELAY, "quic", begin())

  expect(live().map((timer) => timer.ms)).toEqual([PUNCH_RETRY_MS])
})

test("the relay the last socket opened over before a round got through starts no other round", async () => {
  const { holePunch, live, rounds, answer } = harness()
  holePunch.heard(RELAY, "quic")
  await answer(THROUGH)

  holePunch.heard(RELAY, "quic")

  expect([rounds, live()]).toEqual([[], []])
})

test("a socket that began before the round got through and opens through the relay after it starts no other round", async () => {
  const { holePunch, live, rounds, begin, answer } = harness()
  holePunch.heard(RELAY, "quic")
  const early = begin()
  await answer(THROUGH)

  holePunch.opened(RELAY, "quic", early)

  expect([rounds, live()]).toEqual([[], []])
})

test("a socket that opens through the hole calls off the round that waits", async () => {
  const { holePunch, live, rounds, begin, answer } = harness()
  holePunch.heard(RELAY, "quic")
  await answer(THROUGH)
  holePunch.opened(RELAY, "quic", begin())

  holePunch.opened(RELAY, "punched", begin())
  holePunch.heard(RELAY, "punched")

  expect([rounds, live()]).toEqual([[], []])
})

test("a round that answers after the app stopped punching opens nothing, and punching again starts anew", async () => {
  const { holePunch, rounds, moved, answer } = harness()
  holePunch.heard(RELAY, "quic")

  holePunch.stop()
  await answer(THROUGH)
  holePunch.heard(RELAY, "quic")

  expect(moved).toEqual([])
  expect(rounds).toHaveLength(1)
})

test("stopping cancels the wait before the next round", async () => {
  const { holePunch, live, answer } = harness()
  holePunch.heard(RELAY, "quic")
  await answer(MISSED)

  holePunch.stop()

  expect(live()).toEqual([])
})

test("after a network change later sockets open through the relay again, and the next socket over QUIC punches at once", async () => {
  const { holePunch, rounds, preferred, answer } = harness()
  holePunch.heard(RELAY, "quic")
  await answer(THROUGH)

  holePunch.forget()
  holePunch.heard(RELAY, "quic")

  expect(preferred).toEqual([[RELAY_HOST, HTTPS_PORT, []]])
  expect(rounds).toHaveLength(1)
})

test("sockets as WebSockets, or before the server's address may have the token, punch nothing", () => {
  const unsigned = harness({ signed: false })
  unsigned.holePunch.heard(RELAY, "quic")
  const websocket = harness()
  websocket.holePunch.heard(RELAY, "websocket")
  websocket.holePunch.heard(RELAY, undefined)

  expect([unsigned.rounds, websocket.rounds]).toEqual([[], []])
})

test("a platform whose quic module cannot punch punches nothing", () => {
  const { holePunch, live, preferred } = harness({ canPunch: false })

  holePunch.heard(RELAY, "quic")
  holePunch.forget()

  expect([live(), preferred]).toEqual([[], []])
})
