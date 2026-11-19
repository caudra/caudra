import { expect, test } from "bun:test"

import { watchNetwork, type NetworkEvents, type NetworkReading } from "~/servers/network-watch"

const WIFI = "WIFI"
const CELLULAR = "CELLULAR"
const HOME_IP = "192.168.1.30"
const OTHER_IP = "192.168.1.31"
const ONLINE: NetworkReading = { type: WIFI, isConnected: true }

/** A phone's network that the test changes, with the address `ip` reads. */
function phone(ip: string) {
  const listeners = new Set<(state: NetworkReading) => void>()
  const network: NetworkEvents = {
    addNetworkStateListener: (listener) => {
      listeners.add(listener)
      return { remove: () => void listeners.delete(listener) }
    },
    getNetworkStateAsync: async () => ONLINE,
    getIpAddressAsync: async () => ip,
  }
  return {
    network,
    listeners,
    move: (state: NetworkReading, to = ip) => {
      ip = to
      for (const listener of listeners) listener(state)
    },
  }
}

async function settle() {
  for (let turn = 0; turn < 20; turn += 1) await Promise.resolve()
}

test.each<[string, NetworkReading, string, number, number]>([
  ["another network type counts within the event", { type: CELLULAR, isConnected: true }, HOME_IP, 1, 1],
  ["losing the connection counts within the event", { type: WIFI, isConnected: false }, HOME_IP, 1, 1],
  ["a new address on the same network type counts once it is read", ONLINE, OTHER_IP, 0, 1],
  ["an update that changes none of them does not count", ONLINE, HOME_IP, 0, 0],
])("%s", async (_case, state, ip, atOnce, settled) => {
  const { network, move } = phone(HOME_IP)
  let changes = 0
  watchNetwork(network, () => (changes += 1))
  await settle()

  move(state, ip)
  const within = changes
  await settle()

  expect([within, changes]).toEqual([atOnce, settled])
})

test("an event before the first reading counts, since the network may have changed since the app woke", () => {
  const { network, move } = phone(HOME_IP)
  let changes = 0
  watchNetwork(network, () => (changes += 1))

  move(ONLINE)

  expect(changes).toBe(1)
})

test("a stopped watch hears nothing and leaves no listener", async () => {
  const { network, move, listeners } = phone(HOME_IP)
  let changes = 0
  const stop = watchNetwork(network, () => (changes += 1))
  await settle()

  stop()
  move({ type: CELLULAR, isConnected: true }, OTHER_IP)
  await settle()

  expect([changes, listeners.size]).toEqual([0, 0])
})
