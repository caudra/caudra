import { createContext, useContext } from "react"
import { useStore } from "zustand"
import { createStore, type StoreApi } from "zustand/vanilla"

export const DEVICE_TOKEN = "caudra-device-token"
export const INFO_PATH = "/api/info"
export const LOGIN_PATH = "/auth/login"
export const POLL_INTERVAL_MS = 2000
const REQUEST_TIMEOUT_MS = 2000
export const UNAUTHORIZED = 401

export type Connection = "connecting" | "online" | "signed-out" | "unreachable"

export interface ServerInfo {
  version: string
  pid: number
  started_at: string
}

export type Fetch = (path: string, init?: RequestInit) => Promise<Response>
export type TokenStorage = Pick<Storage, "getItem" | "setItem" | "removeItem">

export interface ShellState {
  connection: Connection
  /** The server last seen online, kept while it is unreachable. */
  info: ServerInfo | null
  refusal: string | null
  connect: (code: string | null) => Promise<void>
  refresh: () => Promise<void>
  watch: () => () => void
}

type Outcome = Pick<ShellState, "connection"> & Partial<Pick<ShellState, "info">>

export type ShellStore = StoreApi<ShellState>

export function createShellStore(fetch: Fetch, storage: TokenStorage): ShellStore {
  return createStore<ShellState>()((set, get) => {
    let latest = 0
    let watching = false
    let timer: ReturnType<typeof setInterval> | null = null

    /** A signed-out browser polls nothing until a sign-in link brings it back. */
    function schedule() {
      const polling = watching && get().connection !== "signed-out"
      if (polling && timer === null) {
        timer = setInterval(() => void check(false), POLL_INTERVAL_MS)
      } else if (!polling && timer !== null) {
        clearInterval(timer)
        timer = null
      }
    }

    function unreachable(error: unknown): Outcome {
      console.debug("Caudra server unreachable", error)
      return { connection: "unreachable" }
    }

    /**
     * A refusal answers the link just opened, so a poll that changes the
     * connection afterwards supersedes it.
     */
    function settle(outcome: Outcome, keepRefusal: boolean) {
      const superseded = !keepRefusal && outcome.connection !== get().connection
      set(superseded ? { ...outcome, refusal: null } : outcome)
    }

    async function signIn(code: string): Promise<string | null> {
      const response = await fetch(LOGIN_PATH, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ code }),
      })
      if (!response.ok) {
        return response.text()
      }
      const { token } = (await response.json()) as { token: string }
      storage.setItem(DEVICE_TOKEN, token)
      return null
    }

    async function ask(token: string | null): Promise<Outcome> {
      let response: Response
      try {
        response = await fetch(INFO_PATH, {
          headers: token ? { Authorization: `Bearer ${token}` } : {},
          signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
        })
      } catch (error) {
        return unreachable(error)
      }
      if (response.status === UNAUTHORIZED) {
        return { connection: "signed-out", info: null }
      }
      if (!response.ok) {
        return unreachable(`${response.status} ${response.statusText}`)
      }
      try {
        return { connection: "online", info: (await response.json()) as ServerInfo }
      } catch (error) {
        return unreachable(error)
      }
    }

    async function check(keepRefusal: boolean) {
      const attempt = ++latest
      const token = storage.getItem(DEVICE_TOKEN)
      const outcome = await ask(token)
      if (attempt !== latest) {
        return
      }
      const refused = outcome.connection === "signed-out" && token !== null
      if (refused && storage.getItem(DEVICE_TOKEN) === token) {
        storage.removeItem(DEVICE_TOKEN)
      }
      settle(outcome, keepRefusal)
      schedule()
    }

    return {
      connection: "connecting",
      info: null,
      refusal: null,
      connect: async (code) => {
        try {
          set({ refusal: code === null ? null : await signIn(code) })
        } catch (error) {
          set({ ...unreachable(error), refusal: null })
          schedule()
          return
        }
        await check(true)
      },
      refresh: () => check(false),
      watch: () => {
        watching = true
        schedule()
        return () => {
          watching = false
          schedule()
        }
      },
    }
  })
}

export const ShellContext = createContext<ShellStore | null>(null)

export function useShell<T>(select: (state: ShellState) => T): T {
  const store = useContext(ShellContext)
  if (store === null) {
    throw new Error("useShell needs a ShellContext provider")
  }
  return useStore(store, select)
}
