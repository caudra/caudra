import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from "react"
import { AppState } from "react-native"
import { router } from "expo-router"
import { useStore } from "zustand"

import { randomId } from "@/lib/random-id"
import { pairingFailureNote } from "~/servers/recovery"
import { StoreContext } from "@/store"
import { DEVICE_TOKEN } from "@/store/shell"
import { pairedKind } from "~/servers/address"
import { createConnection, type ConnectionDeps, type ServerConnection } from "~/servers/connection"
import { nativeNotifier } from "~/servers/notifier"
import { parsePairingLink } from "~/servers/pairing-link"
import type { Registry, ServerRecord } from "~/servers/registry"
import { serverFiles, sweepPreviews, sweepServerFiles } from "~/servers/server-files"
import { createPushManager, PushProvider } from "~/push/provider"

/** How long signing out waits on a server before the app forgets it all the same. */
const SIGN_OUT_WAIT_MS = 5000
const NOT_PROVIDED = "useServers needs a ServersProvider"

export interface Servers {
  registry: Registry
  /** The server the app shows, null with none paired. */
  active: ServerConnection | null
  pairing: ServerConnection | null
  connectionFor: (id: string) => ServerConnection | null
  /** Shows server `id` from the home screen, so no screen of the server shown before stays open. */
  show: (id: string) => void
  /** Signs in with a pasted or scanned sign-in link, then shows that server. */
  pair: (link: string, signal?: AbortSignal) => Promise<void>
  /** Signs the server shown out, as far as it can be reached, and forgets it. */
  signOut: (id?: string) => Promise<void>
}

const ServersContext = createContext<Servers | null>(null)

export function useServers(): Servers {
  const servers = useContext(ServersContext)
  if (servers === null) throw new Error(NOT_PROVIDED)
  return servers
}

function waitAtMost(work: Promise<void>, ms: number): Promise<void> {
  return Promise.race([work, new Promise<void>((resolve) => setTimeout(resolve, ms))])
}

/** Keeps one connection per paired server, wakes the one shown, and puts it to sleep in the background. */
export function ServersProvider({ registry, children }: { registry: Registry; children: ReactNode }) {
  const [connections] = useState(() => new Map<string, ServerConnection>())
  const [pairing, setPairing] = useState<ServerConnection | null>(null)
  const activeId = useStore(registry.state, (state) => state.activeId)
  const backgrounded = useRef(false)
  const [notifications] = useState(() => createPushManager(registry, (id) => connectionFor(id)?.request))

  useEffect(() => sweepServerFiles(registry.state.getState().servers.map((server) => server.id)), [registry])

  function connect(server: ServerRecord, changed: ConnectionDeps["changed"], pairingSignal?: AbortSignal): ServerConnection {
    return createConnection(server, {
      ...(pairingSignal && { pairingSignal }),
      storage: registry.storageFor(server.id),
      notify: nativeNotifier,
      changed,
      files: serverFiles(server.id),
      followTurn: (node, session) => notifications.followTurn(server.id, node, session),
    })
  }

  function connectionFor(id: string): ServerConnection | null {
    const known = connections.get(id)
    if (known) return known
    const server = registry.state.getState().servers.find((candidate) => candidate.id === id)
    if (!server) return null
    const made = connect(server, (change) => registry.update(server.id, change))
    connections.set(id, made)
    return made
  }

  const active = activeId === null ? null : connectionFor(activeId)

  useEffect(() => {
    if (active === null) return
    void active.wake()
    return () => active.suspend()
  }, [active])

  useEffect(() => {
    const subscription = AppState.addEventListener("change", (state) => {
      if (state === "background") {
        backgrounded.current = true
        active?.suspend()
        void registry.flush()
      } else if (state === "active" && backgrounded.current) {
        backgrounded.current = false
        sweepPreviews()
        void active?.wake()
      }
    })
    return () => subscription.remove()
  }, [active, registry])

  function show(id: string) {
    if (id === registry.state.getState().activeId) return
    if (router.canDismiss()) router.dismissAll()
    registry.activate(id)
  }

  async function pair(text: string, signal?: AbortSignal) {
    const link = parsePairingLink(text)
    let server: ServerRecord = {
      id: randomId(),
      name: new URL(link.origin).host,
      addresses: [{ kind: pairedKind(link.origin), url: link.origin }],
      lastWorking: link.origin,
    }
    const connection = connect(server, (change) => {
      if (signal?.aborted) return
      server = { ...server, ...change }
      registry.update(server.id, change)
    }, signal)
    setPairing(connection)
    try {
      await connection.store.getState().connect(link.code)
      if (signal?.aborted) throw signal.reason
      const { connection: reached, connectionFailure, refusal } = connection.store.getState()
      if (reached !== "online") throw new Error(refusal?.trim() || pairingFailureNote(connectionFailure ?? (reached === "signed-out" ? "signed-out" : "unreachable"), link.origin))
    } catch (error) {
      if (signal?.aborted && registry.storageFor(server.id).getItem(DEVICE_TOKEN)) {
        await waitAtMost(connection.signOut().catch(() => {}), SIGN_OUT_WAIT_MS)
      }
      connection.suspend()
      serverFiles(server.id).wipe()
      registry.remove(server.id)
      throw error
    } finally {
      setPairing((current) => current === connection ? null : current)
    }
    for (const previous of registry.state.getState().servers.filter((known) => known.name === server.name)) forget(previous.id)
    connections.set(server.id, connection)
    registry.save(server)
    registry.activate(server.id)
  }

  function forget(id: string) {
    notifications.forget(id)
    connections.get(id)?.suspend()
    connections.delete(id)
    serverFiles(id).wipe()
    registry.remove(id)
  }

  async function signOut(id = active?.id) {
    const connection = id ? connectionFor(id) : null
    if (connection === null) return
    try {
      await waitAtMost(connection.signOut(), SIGN_OUT_WAIT_MS)
    } catch (error) {
      console.debug("Caudra forgets a server it could not sign out of", error)
    }
    if (connection.id === active?.id && router.canDismiss()) router.dismissAll()
    forget(connection.id)
  }

  return (
    <ServersContext.Provider value={{ registry, active, pairing, connectionFor, show, pair, signOut }}>
      <PushProvider manager={notifications} registry={registry} show={show} shown={active?.store}>
        <StoreContext.Provider value={active?.store ?? null}>{children}</StoreContext.Provider>
      </PushProvider>
    </ServersContext.Provider>
  )
}
