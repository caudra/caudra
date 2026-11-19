import type { NotSaved } from "@/devices/api"

const HOUR_MS = 60 * 60 * 1000
const TIME_FORMAT: Intl.DateTimeFormatOptions = { dateStyle: "medium", timeStyle: "short" }

export const UNSAVED_SIGN_OUTS: Record<NotSaved, string> = {
  file_removed:
    "Caudra couldn't save a sign-out below, so it removed its list of signed-in browsers instead: a restart of the server would sign every browser out. Check that the state directory is writable, then retry.",
  file_kept:
    "Caudra couldn't save a sign-out below, so a restart of the server would sign that browser back in. Check that the state directory is writable, then retry.",
}
export const NOT_SAVED = "Signed out, not saved"
export const RECENT = "in the last hour"

/** An ISO time, or UTC milliseconds. */
export function formatTime(time: string | number): string {
  return new Date(time).toLocaleString(undefined, TIME_FORMAT)
}

/** The server keeps a device's last use to the hour. */
export function lastUsed(iso: string, now: number): string {
  return now - Date.parse(iso) < HOUR_MS ? RECENT : formatTime(iso)
}

export function pushText(service: string): string {
  return `Notifications through ${service}`
}
