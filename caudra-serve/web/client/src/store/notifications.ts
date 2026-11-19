import type { StateCreator } from "zustand/vanilla"

import { nodeOf } from "@/lib/node"
import { offerUndo, type Notifier } from "@/lib/notifier"
import { keepsNoNotifications, NO_SETTING, notificationsApi, type NotificationPolicy, type Notifications, type SessionNotifications } from "@/push/policy"
import type { AppState } from "@/store"
import type { Fetch, TokenStorage } from "@/store/shell"

export const SETTINGS_UNKNOWN = "The notification settings have not loaded yet."

/** Why the notification settings are not known: a server that keeps none, or a read that failed. */
export type NotificationsProblem = "unsupported" | "failed"

export interface NotificationsState {
  /** What this device set for its notifications, as the server last told.
   * Null until a read succeeds, and on a server that keeps no such settings. */
  notifications: Notifications | null
  /** Why `notifications` is null after a read, or null. */
  notificationsProblem: NotificationsProblem | null
  /** Reads the settings, and moves quiet hours kept in another time zone
   * to `timeZone`, the device's own now. A read that started before a
   * change of this device's settings is dropped, as it may predate it. */
  refreshNotifications: (timeZone: string) => Promise<void>
  /** Keeps `policy`. Refused until the settings are known. */
  setNotificationPolicy: (policy: NotificationPolicy) => Promise<void>
  /** Keeps `setting` for session `id` and offers to undo it under `label`.
   * Refused until the settings are known. */
  setSessionNotifications: (id: string, setting: SessionNotifications, label: string) => Promise<void>
}

export function createNotificationsSlice(fetch: Fetch, storage: TokenStorage, notify: Notifier): StateCreator<AppState, [], [], NotificationsState> {
  return (set, get) => {
    const api = notificationsApi(fetch, storage)
    let writes = 0

    function known(): Notifications {
      const current = get().notifications
      if (current === null) throw new Error(SETTINGS_UNKNOWN)
      return current
    }

    async function keepSession(id: string, setting: SessionNotifications) {
      known()
      writes += 1
      const state = get()
      const kept = await api.setSession(nodeOf(state.sessions[id] ?? state.known[id] ?? state.statuses[id]), id, setting)
      const current = known()
      const sessions = { ...current.sessions }
      if (kept.muted || kept.snoozedUntil !== null) sessions[id] = kept
      else delete sessions[id]
      set({ notifications: { ...current, sessions } })
    }

    return {
      notifications: null,
      notificationsProblem: null,
      refreshNotifications: async (timeZone) => {
        const started = writes
        try {
          const notifications = await api.list()
          if (writes !== started) return
          set({ notifications, notificationsProblem: null })
          const quiet = notifications.policy.quietHours
          if (quiet !== null && quiet.timeZone !== timeZone) await get().setNotificationPolicy({ ...notifications.policy, quietHours: { ...quiet, timeZone } })
        } catch (error) {
          if (keepsNoNotifications(error)) set({ notifications: null, notificationsProblem: "unsupported" })
          else {
            console.debug("could not reach the notification settings", error)
            if (get().notifications === null) set({ notificationsProblem: "failed" })
          }
        }
      },
      setNotificationPolicy: async (policy) => {
        known()
        writes += 1
        const kept = await api.setPolicy(policy)
        set({ notifications: { ...known(), policy: kept } })
      },
      setSessionNotifications: async (id, setting, label) => {
        const before = known().sessions[id] ?? NO_SETTING
        await keepSession(id, setting)
        offerUndo(notify, label, () => keepSession(id, before))
      },
    }
  }
}
