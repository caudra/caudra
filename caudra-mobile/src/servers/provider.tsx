import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from "react"
import { AppState } from "react-native"
import { router } from "expo-router"
import { useStore } from "zustand"

import { randomId } from "@/lib/random-id"
import { pairingFailureNote } from "~/servers/recovery"
import { StoreContext } from "@/store"
import { OUTBOX_UNSAVED } from "@/store/chat-runtime"
import { DEVICE_TOKEN } from "@/store/shell"
import { sharedAtLaunch } from "~/intents/launch-share"
import { LastScreenOpener } from "~/navigation/remember-screen"
import { SETTINGS_ROUTE } from "~/navigation/routes"
import { pairedKind } from "~/servers/address"
import { createConnection, type ConnectionDeps, type ServerConnection } from "~/servers/connection"
import { carryFiles, carryHeld, carryItems, deviceOf, hubOf, keptOf, MERGED, mergedRecord, NOT_SIGNED_OUT, PAIRED_AGAIN, retire } from "~/servers/merge"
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
  /** Folds entries `ids`, which reach one hub, into the one that worked last, signing the others' devices out of the hub. */
  merge: (ids: readonly string[]) => Promise<void>
  /** Names server `id` on this phone, or goes back to its host name with null. */
  rename: (id: string, label: string | null) => void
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
  const [opensElsewhere] = useState(() => (notifications.launched === null ? sharedAtLaunch : Promise.resolve(true)))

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
    const hub = hubOf(registry.storageFor(server.id))
    const { servers: known } = registry.state.getState()
    const same = hub === null ? [] : known.filter((entry) => hubOf(registry.storageFor(entry.id)) === hub)
    for (const previous of known.filter((entry) => entry.name === server.name && !same.includes(entry))) forget(previous.id)
    if (same.length === 0) {
      connections.set(server.id, connection)
      registry.save(server)
      registry.activate(server.id)
      return
    }
    const signedOut = await retireAll(same, connection)
    for (const old of same) {
      carryItems(registry.items(old.id), registry.storageFor(server.id))
      carryFiles(serverFiles(old.id), serverFiles(server.id))
    }
    connection.suspend()
    if (same.some(({ id }) => id === registry.state.getState().activeId) && router.canDismiss()) router.dismissAll()
    fold(server, same)
    registry.activate(server.id)
    nativeNotifier.message(signedOut ? PAIRED_AGAIN : `${PAIRED_AGAIN} ${NOT_SIGNED_OUT}`)
  }

  /** Signs each of `dropped` out of the hub that `staying` reaches too; true once the hub confirmed every sign-out. */
  async function retireAll(dropped: readonly ServerRecord[], staying: ServerConnection): Promise<boolean> {
    const signedOut = await Promise.all(dropped.map((old) => {
      const leaving = connectionFor(old.id)
      return leaving === null ? true : retire({ request: leaving.request, signOut: leaving.signOut, device: deviceOf(registry.storageFor(old.id)) }, staying.request, SIGN_OUT_WAIT_MS)
    }))
    return signedOut.every(Boolean)
  }

  /** Replaces `dropped` with `kept`, holding the addresses of all of them, in one change of the list. */
  function fold(kept: ServerRecord, dropped: readonly ServerRecord[]) {
    const ids = dropped.map(({ id }) => id).filter((id) => id !== kept.id)
    for (const id of ids) release(id)
    registry.replace(ids, mergedRecord(kept, dropped))
  }

  async function merge(ids: readonly string[]) {
    const { servers, activeId: shown } = registry.state.getState()
    const group = servers.filter(({ id }) => ids.includes(id))
    if (group.length < 2) return
    const kept = keptOf(group, registry.storageFor, shown)
    const dropped = group.filter(({ id }) => id !== kept.id)
    const staying = connectionFor(kept.id)
    if (staying === null) return
    for (const { id } of dropped) {
      const leaving = connectionFor(id)
      if (leaving !== null && !carryHeld(leaving.store.getState(), staying.store)) {
        nativeNotifier.error(OUTBOX_UNSAVED)
        return
      }
    }
    const notified = dropped.some(({ id }) => notifications.registration(id).state.getState().enabled === true)
    const signedOut = await retireAll(dropped, staying)
    if (dropped.some(({ id }) => id === registry.state.getState().activeId) && router.canDismiss()) {
      router.dismissAll()
      router.push(SETTINGS_ROUTE)
    }
    fold(kept, dropped)
    if (notified && notifications.registration(kept.id).state.getState().enabled !== true) void notifications.enable(kept.id, true)
    nativeNotifier.message(signedOut ? MERGED : `${MERGED} ${NOT_SIGNED_OUT}`)
  }

  function rename(id: string, label: string | null) {
    registry.update(id, { label: label ?? undefined })
  }

  function release(id: string) {
    notifications.forget(id)
    const connection = connections.get(id)
    connection?.store.getState().incognito.discardAll()
    connection?.suspend()
    connections.delete(id)
    serverFiles(id).wipe()
  }

  function forget(id: string) {
    release(id)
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
    <ServersContext.Provider value={{ registry, active, pairing, connectionFor, show, pair, signOut, merge, rename }}>
      <PushProvider manager={notifications} registry={registry} show={show} shown={active?.store}>
        <StoreContext.Provider value={active?.store ?? null}>{children}</StoreContext.Provider>
        <LastScreenOpener registry={registry} show={show} opensElsewhere={opensElsewhere} />
      </PushProvider>
    </ServersContext.Provider>
  )
}
