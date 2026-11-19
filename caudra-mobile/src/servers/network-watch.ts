/** What the app reads of the phone's network, as `expo-network` reports it. */
export interface NetworkReading {
  type?: string
  isConnected?: boolean
}

/** The parts of `expo-network` the watch uses, so a test can drive it. */
export interface NetworkEvents {
  addNetworkStateListener: (listener: (state: NetworkReading) => void) => { remove: () => void }
  getNetworkStateAsync: () => Promise<NetworkReading>
  getIpAddressAsync: () => Promise<string>
}

export interface NetworkHandlers {
  /** Every event, within it: two Wi-Fi networks can look the same, so any event may mean another network. */
  heard: () => void
  /** A change of the network's type, its connectivity, or the phone's IP address. */
  changed: () => void
}

type Seen = { type: string | undefined; connected: boolean | undefined; ip: string | null }

/**
 * Calls `heard` on every network event, and `changed` when the phone's network changes its type, its connectivity,
 * or the phone's IP address, until the returned function stops it. A type or connectivity change calls `changed`
 * within the event. An address change calls it once the address is read. An event before the first reading counts as
 * a change, so nothing proved on another network survives it.
 */
export function watchNetwork(network: NetworkEvents, { heard, changed }: NetworkHandlers): () => void {
  let seen: Seen | null = null
  let reads = 0
  let stopped = false

  async function readAddress(read: number) {
    const ip = await network.getIpAddressAsync().catch(() => null)
    if (stopped || read !== reads || seen === null) return
    const moved = seen.ip !== null && ip !== seen.ip
    seen = { ...seen, ip }
    if (moved) changed()
  }

  const subscription = network.addNetworkStateListener((state) => {
    if (stopped) return
    heard()
    const same = seen !== null && seen.type === state.type && seen.connected === state.isConnected
    seen = { type: state.type, connected: state.isConnected, ip: same ? (seen?.ip ?? null) : null }
    if (!same) changed()
    reads += 1
    void readAddress(reads)
  })
  void Promise.all([network.getNetworkStateAsync(), network.getIpAddressAsync()]).then(
    ([state, ip]) => {
      if (stopped || reads > 0) return
      seen = { type: state.type, connected: state.isConnected, ip }
    },
    () => undefined,
  )
  return () => {
    stopped = true
    subscription.remove()
  }
}
