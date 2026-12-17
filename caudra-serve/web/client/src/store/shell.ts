import type { StateCreator } from "zustand/vanilla"

import type { AppState } from "@/store"
import { CONNECTION_NOTES, responseFailure, transportFailure, type ConnectionFailure } from "@/connection/diagnosis"

export const DEVICE_TOKEN = "caudra-device-token"
export const INFO_PATH = "/api/info"
export const RESTART_PATH = "/api/restart"
export const MIGRATING_RESTART_PATH = `${RESTART_PATH}?migrate=true`
export const MIGRATION_REQUIRED = "Database migration required."
export const LOGIN_PATH = "/auth/login"
const REQUEST_TIMEOUT_MS = 2000
export const UNAUTHORIZED = 401
const CONFLICT = 409
export const SIGNED_OUT = "This browser is signed out"

export type Connection = "connecting" | "online" | "signed-out" | "unreachable"

export interface ServerInfo {
  version: string
  pid: number
  started_at: string
  /** Sessions go with the server, so no `caudra` it starts finds them. */
  ephemeral: boolean
  /** The stamp of the web UI build the server embeds. */
  web_ui?: string
  /** The machine's host name. */
  host?: string
  /** The name the hub goes by, chosen or its host name; absent from a server too old to name itself. */
  name?: string
  /** The hub's own node id; absent while the server has no link key. */
  node_id?: string
}

export type Fetch = (path: string, init?: RequestInit) => Promise<Response>
/** Synchronous storage like the browser's; the app keeps it in memory and
 * writes it through. */
export interface TokenStorage {
  getItem: (key: string) => string | null
  setItem: (key: string, value: string) => void
  removeItem: (key: string) => void
}

export interface ShellState {
  connection: Connection
  connectionFailure: ConnectionFailure | null
  /** The server last seen online, kept while it is unreachable. */
  info: ServerInfo | null
  refusal: string | null
  /** Why the server refused this page's event stream, while it does. */
  streamRefusal: string | null
  connect: (code: string | null) => Promise<void>
  retrySignIn: () => Promise<void>
  refresh: () => Promise<void>
  /** What the event stream found: the server online, unreachable, refusing
   * the stream for `reason`, or this browser signed out. */
  reached: (connection: Connection, reason?: string) => void
  /** Follows the event stream until the returned stop. */
  watch: () => () => void
  /** Asks the server to restart in place, which it refuses with its reason
   * when the binary it would start does not run. With `migrate`, the server
   * also saves and stops its idle session hosts, migrates the database, and
   * starts them again. */
  restartServer: (migrate?: boolean) => Promise<void>
}

type Outcome = Pick<ShellState, "connection"> & Partial<Pick<ShellState, "info" | "connectionFailure">>

/** What a request the server answered 401 throws: the page then shows the
 * sign-in, not an error. */
export class SignedOut extends Error {
  constructor() {
    super(SIGNED_OUT)
  }
}

/** What a restart throws when the database needs a migration that only
 * stopping every session host allows, all of them idle: the server's full
 * reason, which a restart with `migrate` confirms. */
export class MigrationRequired extends Error {}

/** What a refused request throws: `SignedOut` for a 401, or the server's
 * reason. */
export async function refusalOf(response: Response): Promise<Error> {
  if (response.status === UNAUTHORIZED) {
    return new SignedOut()
  }
  return new Error((await response.text()) || `${response.status} ${response.statusText}`)
}

/** The text a failure shows: none for a signed-out browser, which `refresh`
 * then finds signed out, or the failure's message. */
export function failureText(error: unknown, refresh: () => Promise<void>): string | null {
  if (error instanceof SignedOut) {
    void refresh()
    return null
  }
  return error instanceof Error ? error.message : String(error)
}

export function createShellSlice(
  fetch: Fetch,
  storage: TokenStorage
): StateCreator<AppState, [], [], ShellState> {
  return (set, get) => {
    let latest = 0
    let failedLoginCode: string | null = null

    function unreachable(error: unknown): Outcome {
      console.debug("Caudra server unreachable", error)
      return { connection: "unreachable", connectionFailure: transportFailure(error) }
    }

    /**
     * A refusal answers the link just opened, so a check or the event stream
     * changing the connection afterwards supersedes it.
     */
    function settle(outcome: Outcome, keepRefusal: boolean) {
      const superseded = !keepRefusal && outcome.connection !== get().connection
      set({ connectionFailure: null, ...outcome, ...(superseded && { refusal: null }) })
    }

    async function signIn(code: string): Promise<string | null> {
      const response = await fetch(LOGIN_PATH, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ code }),
      })
      if (!response.ok) {
        const body = await response.text()
        const failure = responseFailure(response.status, body)
        return failure === "origin" || failure === "pairing-unavailable" ? CONNECTION_NOTES[failure] : body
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
        const body = response.status === 403 ? await response.text().catch(() => "") : ""
        return { connection: "unreachable", connectionFailure: responseFailure(response.status, body) }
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
    }

    return {
      connection: "connecting",
      connectionFailure: null,
      info: null,
      refusal: null,
      streamRefusal: null,
      connect: async (code) => {
        failedLoginCode = null
        try {
          set({ refusal: code === null ? null : await signIn(code) })
        } catch (error) {
          failedLoginCode = code
          set({ ...unreachable(error), refusal: null })
          return
        }
        await check(true)
      },
      retrySignIn: () => failedLoginCode === null ? check(true) : get().connect(failedLoginCode),
      refresh: () => check(false),
      reached: (connection, reason) => {
        if (connection === "signed-out") {
          void check(false)
          return
        }
        latest++
        settle({ connection }, false)
        set({ streamRefusal: reason ?? null })
      },
      watch: () => {
        get().followEvents()
        return () => get().stopEvents()
      },
      restartServer: async (migrate = false) => {
        const token = storage.getItem(DEVICE_TOKEN)
        const response = await fetch(migrate ? MIGRATING_RESTART_PATH : RESTART_PATH, {
          method: "POST",
          headers: token ? { Authorization: `Bearer ${token}` } : {},
        })
        if (response.ok) return
        const refusal = await refusalOf(response)
        const confirmable = !migrate && response.status === CONFLICT && refusal.message.startsWith(MIGRATION_REQUIRED)
        throw confirmable ? new MigrationRequired(refusal.message) : refusal
      },
    }
  }
}
