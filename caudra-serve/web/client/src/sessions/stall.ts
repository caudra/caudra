import type { SessionStall } from "@/events/stream"

const NOT_ANSWERING = "The model provider is not answering"

/** A moment within a week, such as "Mon, 9:00 AM". */
export function weekdayTime(ms: number): string {
  return new Date(ms).toLocaleString(undefined, { weekday: "short", hour: "numeric", minute: "2-digit" })
}

/** Who is stuck and why, such as "Review auth · OpenAI has no quota left · resets Mon, 9:00 AM". A
 * holder that does not say what stalls its session, as a terminal, leaves only that something does. */
export function stallText(stall: SessionStall | undefined, now = Date.now()): string {
  if (stall === undefined) return NOT_ANSWERING
  const resets = stall.until_ms !== undefined && stall.until_ms > now ? `resets ${weekdayTime(stall.until_ms)}` : null
  return [
    stall.subagent?.name,
    ...(stall.cause === "spent" ? [`${stall.provider} has no quota left`, resets] : [`${stall.provider} keeps failing`, "retrying"]),
    stall.more > 0 && `${stall.more} more stuck`,
  ].filter(Boolean).join(" · ")
}
