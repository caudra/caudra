import type { PushStatus } from "~/push/registration"

export type Tone = "muted" | "warning"
export interface Summary { text: string; tone: Tone }

const JOIN = " · "
export const FULL_SCREEN = "Full screen"
export const SCREEN_STAYS_ON = "Screen stays on"
export const FULL_SCREEN_OFF = "Full screen off"
export const VOLUME_KEYS = "Volume keys"
export const BACK_SENDS_ESCAPE = "Back sends Escape"
export const PUSH_UNAVAILABLE = "Not available on this phone"
export const PUSH_BLOCKED = "Blocked in the phone's settings"
export const NO_PUSH_SERVICE = "No push service installed"
export const CHOOSE_PUSH_SERVICE = "Choose a push service"
export const PUSH_ALLOWED = "Allowed"
export const CONNECTED = "Connected"
export const NOT_CONNECTED = "Not connected"
export const SERVER_PUSH: Record<"off" | "blocked" | "on" | "starting" | "failed", Summary> = {
  off: { text: "Notifications off", tone: "muted" },
  blocked: { text: "Notifications blocked", tone: "warning" },
  on: { text: "Notifications on", tone: "muted" },
  starting: { text: "Notifications starting", tone: "muted" },
  failed: { text: "Notifications need attention", tone: "warning" },
}

/** The labels of the choices that are on, or that full screen is off when none is. */
export function choicesSummary(labels: readonly (string | false)[]): string {
  const on = labels.filter((label) => label !== false)
  return on.length === 0 ? FULL_SCREEN_OFF : on.join(JOIN)
}

export interface PhonePush {
  supported: boolean
  allowed: boolean
  /** The push services the phone offers, or null where the platform picks its own. */
  channels: readonly { name: string; saved: boolean }[] | null
}

/** Whether this phone can receive pushes, and through which service. */
export function phonePushSummary({ supported, allowed, channels }: PhonePush): Summary {
  if (!supported) return { text: PUSH_UNAVAILABLE, tone: "muted" }
  if (!allowed) return { text: PUSH_BLOCKED, tone: "warning" }
  if (channels === null) return { text: PUSH_ALLOWED, tone: "muted" }
  if (channels.length === 0) return { text: NO_PUSH_SERVICE, tone: "warning" }
  const saved = channels.find((channel) => channel.saved)
  return saved ? { text: `${PUSH_ALLOWED}${JOIN}${saved.name}`, tone: "muted" } : { text: CHOOSE_PUSH_SERVICE, tone: "warning" }
}

export interface ServerPush { supported: boolean; allowed: boolean; enabled: boolean; status: PushStatus }

/** Whether a paired server's notifications reach this phone, null where the phone has no push. */
export function serverPushSummary({ supported, allowed, enabled, status }: ServerPush): Summary | null {
  if (!supported) return null
  if (!enabled) return SERVER_PUSH.off
  if (!allowed) return SERVER_PUSH.blocked
  if (status === "on" || status === "starting") return SERVER_PUSH[status]
  return SERVER_PUSH.failed
}

/** How the phone reaches a paired server, and its notifications, in one line. */
export function serverSummary(reached: boolean, route: string | null, push: Summary | null): Summary {
  const connection = reached ? route ?? CONNECTED : NOT_CONNECTED
  return push === null ? { text: connection, tone: "muted" } : { text: `${connection}${JOIN}${push.text}`, tone: push.tone }
}
