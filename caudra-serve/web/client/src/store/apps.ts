import type { StateCreator } from "zustand/vanilla"

import { appsApi, AppsOff, type AppsApi, type AppSessionUser, type AppSummary } from "@/apps/api"
import type { AppChange } from "@/events/stream"
import type { AppState } from "@/store"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"

/** How long the agent's `apps.open` of an app it just opened is ignored. */
export const APP_OPEN_QUIET_MS = 5_000

/** The server's apps, or `off` while it runs none. */
export type AppsListing = { kind: "listed"; apps: AppSummary[] } | { kind: "off" }

export interface AppsState {
  appsApi: AppsApi
  /** Once listed. */
  appsListing: AppsListing | null
  appsError: string | null
  /** The last change the server told of each app it runs, by name. */
  appChanges: Record<string, AppChange>
  /** The sessions that used each app, by name, as read last. */
  appSessionUsers: Record<string, AppSessionUser[]>
  /** Lists the apps again, once more after a listing in flight when asked meanwhile. */
  refreshApps: () => Promise<void>
  hearAppChange: (change: AppChange) => void
  /** Reads the sessions that used `app` again, keeping what was read before when that fails. */
  readAppSessionUsers: (app: string) => Promise<void>
  /** Where every app stands as an events stream opens. */
  hearApps: (apps: AppChange[]) => void
}

/** The app `name` as the server listed it last, when it did. */
export function listedApp(state: Pick<AppsState, "appsListing">, name: string): AppSummary | undefined {
  return state.appsListing?.kind === "listed" ? state.appsListing.apps.find((app) => app.name === name) : undefined
}

/** `listing` without the apps `gone` names. */
function without(listing: AppsListing | null, gone: (name: string) => boolean): AppsListing | null {
  return listing?.kind === "listed" ? { kind: "listed", apps: listing.apps.filter((app) => !gone(app.name)) } : listing
}

/** Opens an app's tab when a session's agent asks: brought to the front only when that session is
 * the one the page shows, else beside the others, and not again while it was opened just now. */
export function appOpener(get: () => Pick<AppState, "activeSessionId" | "openCenterTab">, now: () => number = Date.now): (app: string, sessionId: string) => void {
  const opened = new Map<string, number>()
  return (app, sessionId) => {
    const at = now()
    const last = opened.get(app)
    if (last !== undefined && at - last < APP_OPEN_QUIET_MS) return
    opened.set(app, at)
    const state = get()
    state.openCenterTab({ kind: "app", app }, { focus: state.activeSessionId === sessionId })
  }
}

export function createAppsSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], AppsState> {
  return (set, get) => {
    const api = appsApi(fetch, storage)
    let running: Promise<void> | null = null
    let stale = false
    /** The latest read of each app's users, so an earlier one answering last keeps none of its own. */
    const userReads = new Map<string, number>()

    async function list() {
      try {
        set({ appsListing: { kind: "listed", apps: await api.list() }, appsError: null })
      } catch (error) {
        if (error instanceof AppsOff) set({ appsListing: { kind: "off" }, appsError: null })
        else set({ appsError: failureText(error, get().refresh) })
      }
    }

    function refreshApps(): Promise<void> {
      if (running !== null) {
        stale = true
        return running
      }
      running = (async () => {
        do {
          stale = false
          await list()
        } while (stale)
      })().finally(() => (running = null))
      return running
    }

    /** Refreshes the listing when it is behind `changes`: once more after a listing in flight,
     * which may predate them, and not at all before one was asked for. */
    function follow(changes: AppChange[]) {
      if (running !== null) {
        stale = true
        return
      }
      if (get().appsListing === null) return
      if (changes.some((change) => change.revision !== null && listedApp(get(), change.app)?.revision !== change.revision)) void refreshApps()
    }

    return {
      appsApi: api,
      appsListing: null,
      appsError: null,
      appChanges: {},
      appSessionUsers: {},
      refreshApps,
      readAppSessionUsers: async (app) => {
        const read = (userReads.get(app) ?? 0) + 1
        userReads.set(app, read)
        try {
          const users = await api.sessionUsers(app)
          if (userReads.get(app) === read) set({ appSessionUsers: { ...get().appSessionUsers, [app]: users } })
        } catch (error) {
          console.debug("Caudra did not read the sessions that used an app", error)
        }
      },
      hearAppChange: (change) => {
        const { [change.app]: _, ...others } = get().appChanges
        if (change.revision === null) set({ appChanges: others, appsListing: without(get().appsListing, (name) => name === change.app) })
        else set({ appChanges: { ...others, [change.app]: change } })
        follow([change])
      },
      hearApps: (apps) => {
        const present = new Set(apps.map((change) => change.app))
        set({ appChanges: Object.fromEntries(apps.map((change) => [change.app, change])), appsListing: without(get().appsListing, (name) => !present.has(name)) })
        follow(apps)
      },
    }
  }
}
