import * as SecureStore from "expo-secure-store"
import { z } from "zod"
import { createStore, type StoreApi } from "zustand/vanilla"

import type { TokenStorage } from "@/store"
import { addressSchema } from "~/servers/address"
import { createWriteBehind } from "~/servers/write-behind"

const SERVERS_KEY = "caudra.servers"
const ACTIVE_KEY = "caudra.active"
const STORAGE_KEY_PREFIX = "caudra.storage."
/** How long a burst of storage changes, such as a draft being typed, waits before it is saved. */
const PERSIST_DELAY_MS = 250

const serverSchema = z.object({
  id: z.string(),
  /** The host the server was paired at, which matches a server too old to send its ID. */
  name: z.string(),
  /** The name chosen on this phone, which no server sees. */
  label: z.string().optional(),
  /** The name the server gives itself, its host name on a server too old to name itself. */
  hostName: z.string().optional(),
  addresses: z.array(addressSchema),
  /** The origin that answered last, which the app tries first. */
  lastWorking: z.string().nullable(),
  /** When the app last reached the server, in Unix milliseconds. */
  lastOnline: z.number().optional(),
})
const itemsSchema = z.record(z.string(), z.string())

export type ServerRecord = z.output<typeof serverSchema>

export interface RegistryState {
  servers: ServerRecord[]
  /** The server the app shows, null with none paired. */
  activeId: string | null
}

/** The paired servers, kept in the platform's secure storage. */
export interface Registry {
  state: StoreApi<RegistryState>
  /** What the web keeps in `localStorage` for server `id`, the device token among it: in memory, saved behind. */
  storageFor: (id: string) => TokenStorage
  /** Adds `server`, or replaces the one with its id, and saves what its storage holds. */
  save: (server: ServerRecord) => void
  /** Changes a saved server; one not saved yet is left alone. */
  update: (id: string, change: Partial<Omit<ServerRecord, "id">>) => void
  remove: (id: string) => void
  /** Saves `server` in place of the first of `dropped` and removes the others, in one change, so the list never shows both. The server shown moves to `server` when it was one of `dropped`. */
  replace: (dropped: readonly string[], server: ServerRecord) => void
  /** What server `id`'s storage holds, key by key. */
  items: (id: string) => ReadonlyMap<string, string>
  activate: (id: string) => void
  /** Saves every storage change still waiting, as before the app may be stopped. */
  flush: () => Promise<void>
}

function storageKey(id: string): string {
  return `${STORAGE_KEY_PREFIX}${id}`
}

function warnUnsaved(what: string) {
  return (error: unknown) => console.warn(`Caudra could not save ${what}`, error)
}

async function readJson<T>(key: string, schema: z.ZodType<T>, fallback: T): Promise<T> {
  const text = await SecureStore.getItemAsync(key)
  if (text === null) return fallback
  try {
    return schema.parse(JSON.parse(text))
  } catch (error) {
    console.warn(`Caudra ignored the unreadable ${key}`, error)
    return fallback
  }
}

/** Reads every paired server and its storage, before any store is made from them. */
export async function loadRegistry(): Promise<Registry> {
  const servers = await readJson(SERVERS_KEY, z.array(serverSchema), [])
  const storedActive = await SecureStore.getItemAsync(ACTIVE_KEY)
  const contents = new Map(
    await Promise.all(
      servers.map(async (server) => [server.id, new Map(Object.entries(await readJson(storageKey(server.id), itemsSchema, {})))] as const)
    )
  )
  const activeId = servers.some((server) => server.id === storedActive) ? storedActive : (servers[0]?.id ?? null)
  const state = createStore<RegistryState>()(() => ({ servers, activeId }))
  const storages = new Map<string, TokenStorage>()
  let persistTimer: ReturnType<typeof setTimeout> | null = null

  const saved = (id: string) => state.getState().servers.some((server) => server.id === id)

  function saveServers() {
    void SecureStore.setItemAsync(SERVERS_KEY, JSON.stringify(state.getState().servers)).catch(warnUnsaved("the paired servers"))
  }

  const storageWrites = createWriteBehind(
    async (id) => {
      if (saved(id)) await SecureStore.setItemAsync(storageKey(id), JSON.stringify(Object.fromEntries(contents.get(id) ?? [])))
    },
    (id, error) => warnUnsaved(`server ${id}'s storage`)(error)
  )

  function flush() {
    if (persistTimer !== null) clearTimeout(persistTimer)
    persistTimer = null
    return storageWrites.flush()
  }

  function changed(id: string) {
    storageWrites.change(id)
    persistTimer ??= setTimeout(() => void flush(), PERSIST_DELAY_MS)
  }

  function storageFor(id: string): TokenStorage {
    const existing = storages.get(id)
    if (existing) return existing
    const items = contents.get(id) ?? new Map<string, string>()
    contents.set(id, items)
    const storage: TokenStorage = {
      getItem: (key) => items.get(key) ?? null,
      setItem: (key, value) => {
        if (items.get(key) === value) return
        items.set(key, value)
        changed(id)
      },
      removeItem: (key) => {
        if (items.delete(key)) changed(id)
      },
    }
    storages.set(id, storage)
    return storage
  }

  function activate(id: string) {
    state.setState({ activeId: id })
    void SecureStore.setItemAsync(ACTIVE_KEY, id).catch(warnUnsaved("the server shown"))
  }

  function dropStorage(id: string) {
    contents.delete(id)
    storages.delete(id)
    storageWrites.forget(id)
    void SecureStore.deleteItemAsync(storageKey(id)).catch(warnUnsaved(`the removal of server ${id}`))
  }

  return {
    state,
    storageFor,
    save: (server) => {
      const { servers: current } = state.getState()
      const replaced = current.some((known) => known.id === server.id)
      state.setState({ servers: replaced ? current.map((known) => (known.id === server.id ? server : known)) : [...current, server] })
      saveServers()
      changed(server.id)
    },
    update: (id, change) => {
      if (!saved(id)) return
      state.setState({ servers: state.getState().servers.map((server) => (server.id === id ? { ...server, ...change } : server)) })
      saveServers()
    },
    remove: (id) => {
      const servers = state.getState().servers.filter((server) => server.id !== id)
      const { activeId } = state.getState()
      state.setState({ servers })
      saveServers()
      dropStorage(id)
      if (activeId === id) {
        const next = servers[0]?.id ?? null
        if (next === null) {
          state.setState({ activeId: null })
          void SecureStore.deleteItemAsync(ACTIVE_KEY).catch(warnUnsaved("the server shown"))
        } else {
          activate(next)
        }
      }
    },
    replace: (dropped, server) => {
      const { servers: current, activeId } = state.getState()
      const gone = new Set(dropped.filter((id) => id !== server.id))
      const replaced = (known: ServerRecord) => known.id === server.id || gone.has(known.id)
      const at = current.findIndex(replaced)
      const kept = current.filter((known) => !replaced(known))
      const moved = activeId !== null && gone.has(activeId)
      state.setState({ servers: at === -1 ? [...kept, server] : kept.toSpliced(at, 0, server), ...(moved && { activeId: server.id }) })
      saveServers()
      changed(server.id)
      for (const id of gone) dropStorage(id)
      if (moved) void SecureStore.setItemAsync(ACTIVE_KEY, server.id).catch(warnUnsaved("the server shown"))
    },
    items: (id) => new Map(contents.get(id)),
    activate,
    flush,
  }
}
