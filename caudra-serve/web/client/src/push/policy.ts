import { z } from "zod"

import { Refused, signedIn } from "@/lib/api"
import type { NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"

export const NOTIFICATIONS_PATH = "/api/devices/self/notifications"
const NOT_FOUND = 404
const MINUTES_PER_HOUR = 60
const MINUTES_PER_DAY = 24 * MINUTES_PER_HOUR
const HOUR_MS = 60 * 60 * 1000
/** The hour "tomorrow morning" means. */
const MORNING_HOUR = 8
const CLOCK = /^([01]?\d|2[0-3]):([0-5]\d)$/
const FALLBACK_TIME_ZONE = "UTC"

/** How a finished turn reaches this device: as any alert, without sound, or in one summary. */
export type Completions = "sound" | "silent" | "digest"
export const COMPLETIONS: readonly Completions[] = ["sound", "silent", "digest"]
export const COMPLETIONS_LABELS: Record<Completions, string> = {
  sound: "With sound",
  silent: "Silently",
  digest: "In one summary",
}
export const COMPLETIONS_DETAILS: Record<Completions, string> = {
  sound: "An alert like any other.",
  silent: "In the notification shade, without sound or a banner.",
  digest: "One alert for every turn that finished in the 15 minutes after the first.",
}

export const MUTED = "Muted"
export const SNOOZE_HOUR = "Snooze for 1 hour"
export const SNOOZE_MORNING = "Snooze until tomorrow morning"
export const MUTE = "Mute"
export const UNMUTE = "Turn notifications back on"
export const SESSION_SNOOZED = "Notifications snoozed"
export const SESSION_MUTED = "Notifications muted"
export const SESSION_UNMUTED = "Notifications back on"

/** Quiet hours in minutes after midnight in `timeZone`; they span midnight when `end` comes first. */
export interface QuietHours {
  start: number
  end: number
  timeZone: string
}

export interface NotificationPolicy {
  quietHours: QuietHours | null
  completions: Completions
}

export interface SessionNotifications {
  muted: boolean
  /** Unix milliseconds. */
  snoozedUntil: number | null
}

/** What this device set for its notifications, and for each session it mutes or snoozes, by session id. */
export interface Notifications {
  policy: NotificationPolicy
  sessions: Record<string, SessionNotifications>
}

export const NO_SETTING: SessionNotifications = { muted: false, snoozedUntil: null }

const quietHoursSchema = z.object({ start: z.number(), end: z.number(), time_zone: z.string() })
const policySchema = z.object({
  quiet_hours: quietHoursSchema.nullable(),
  completions: z.enum(["sound", "silent", "digest"]),
})
const sessionSchema = z.object({ node: z.string(), session: z.string(), muted: z.boolean(), snoozed_until: z.number().nullable() })
export const notificationsSchema = policySchema.extend({ sessions: z.array(sessionSchema) })

function policyOf(reply: z.infer<typeof policySchema>): NotificationPolicy {
  const quiet = reply.quiet_hours
  return { quietHours: quiet && { start: quiet.start, end: quiet.end, timeZone: quiet.time_zone }, completions: reply.completions }
}

export function sessionNotificationsPath(node: NodeId, session: string): string {
  return `${NOTIFICATIONS_PATH}/${encodeURIComponent(node)}/${encodeURIComponent(session)}`
}

/** A server too old to keep notification settings answers their routes with 404. */
export function keepsNoNotifications(error: unknown): boolean {
  return error instanceof Refused && error.status === NOT_FOUND
}

export interface NotificationsApi {
  list: () => Promise<Notifications>
  setPolicy: (policy: NotificationPolicy) => Promise<NotificationPolicy>
  setSession: (node: NodeId, session: string, setting: SessionNotifications) => Promise<SessionNotifications>
}

export function notificationsApi(fetch: Fetch, storage: TokenStorage): NotificationsApi {
  const send = signedIn(fetch, storage)
  const put = (path: string, body: unknown) => send(path, { method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })
  return {
    list: async () => {
      const reply = notificationsSchema.parse(await (await send(NOTIFICATIONS_PATH)).json())
      return {
        policy: policyOf(reply),
        sessions: Object.fromEntries(reply.sessions.map((entry) => [entry.session, { muted: entry.muted, snoozedUntil: entry.snoozed_until }])),
      }
    },
    setPolicy: async ({ quietHours, completions }) => {
      const body = { quiet_hours: quietHours && { start: quietHours.start, end: quietHours.end, time_zone: quietHours.timeZone }, completions }
      return policyOf(policySchema.parse(await (await put(NOTIFICATIONS_PATH, body)).json()))
    },
    setSession: async (node, session, { muted, snoozedUntil }) => {
      const reply = sessionSchema.parse(await (await put(sessionNotificationsPath(node, session), { muted, snoozed_until: snoozedUntil })).json())
      return { muted: reply.muted, snoozedUntil: reply.snoozed_until }
    },
  }
}

/** The phone's or browser's IANA time zone. */
export function deviceTimeZone(): string {
  return Intl.DateTimeFormat().resolvedOptions().timeZone || FALLBACK_TIME_ZONE
}

/** Minutes after midnight of a clock time such as "22:00", or null. */
export function parseClock(text: string): number | null {
  const match = CLOCK.exec(text.trim())
  return match ? Number(match[1]) * MINUTES_PER_HOUR + Number(match[2]) : null
}

/** A minute of the day as a clock time such as "07:00". */
export function formatClock(minutes: number): string {
  const minute = ((minutes % MINUTES_PER_DAY) + MINUTES_PER_DAY) % MINUTES_PER_DAY
  const pad = (value: number) => String(value).padStart(2, "0")
  return `${pad(Math.floor(minute / MINUTES_PER_HOUR))}:${pad(minute % MINUTES_PER_HOUR)}`
}

/** Whether `setting` keeps the session's notifications away at `now`. */
export function silenced(setting: SessionNotifications | undefined, now: number): boolean {
  return !!setting && (setting.muted || (setting.snoozedUntil !== null && setting.snoozedUntil > now))
}

/** How the session's notifications stand at `now`, such as "Snoozed until 14:30", or null while they come. */
export function silenceLabel(setting: SessionNotifications | undefined, now: number): string | null {
  if (!silenced(setting, now)) return null
  if (setting!.muted) return MUTED
  const until = new Date(setting!.snoozedUntil!)
  return `Snoozed until ${formatClock(until.getHours() * MINUTES_PER_HOUR + until.getMinutes())}`
}

export interface SnoozePreset {
  label: string
  until: number
}

/** The snoozes the app offers at `now`: an hour, and until the next morning at eight, local time. */
export function snoozePresets(now: Date): SnoozePreset[] {
  const morning = new Date(now)
  morning.setHours(MORNING_HOUR, 0, 0, 0)
  if (morning.getTime() <= now.getTime()) morning.setDate(morning.getDate() + 1)
  return [
    { label: SNOOZE_HOUR, until: now.getTime() + HOUR_MS },
    { label: SNOOZE_MORNING, until: morning.getTime() },
  ]
}
