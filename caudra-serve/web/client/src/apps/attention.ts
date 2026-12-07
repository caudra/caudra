import type { AppHealth, AppSummary } from "@/apps/api"

/** Health from the weightiest down, as the server ranks it. */
const HEALTH_ORDER: readonly AppHealth[] = ["failing", "unknown", "needs_connection", "limited", "paused", "ok"]

/** Whether `app` waits on the user. Paused means the user paused every trigger, which asks nothing of them. */
export function needsAttention(app: Pick<AppSummary, "health">): boolean {
  return app.health !== "ok" && app.health !== "paused"
}

/** `apps`, the least healthy first, and in the server's order within one health. */
export function byHealth<T extends Pick<AppSummary, "health">>(apps: readonly T[]): T[] {
  return apps.toSorted((a, b) => HEALTH_ORDER.indexOf(a.health) - HEALTH_ORDER.indexOf(b.health))
}
