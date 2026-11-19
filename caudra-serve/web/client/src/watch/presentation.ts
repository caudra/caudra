import { unavailableText, type Availability } from "@/watch/machine"

export const WATCH = "Watch"
export const WATCH_DETAIL = "Read-only. Closing this view leaves the work running."
export const SHOW_WHOLE = "Show whole conversation"
export const SHOW_COMMISSION = "Show only this commission"
export const REMOTE_COMMISSIONS = "Remote commissions"
const READING = "Reading the commission from the hub…"
const CONNECTING = "Connecting to the session…"

export function availabilityText(availability: Availability): string | null {
  switch (availability.kind) {
    case "reading": return READING
    case "connecting": return CONNECTING
    case "live": return null
    case "unavailable": return unavailableText(availability.reason)
  }
}
